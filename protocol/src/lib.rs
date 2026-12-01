use std::io::{Read, Write};
use std::net::TcpStream;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use snow::{Builder, HandshakeState, TransportState};
use zeroize::Zeroize;

mod enrollment;
pub use enrollment::{enroll, serve_enrollment, ENROLL_MARKER};

pub const DEFAULT_PORT: u16 = 47831;
const NOISE_PATTERN: &str = "Noise_NNpsk0_25519_ChaChaPoly_BLAKE2s";
const PROLOGUE: &[u8] = b"wlan-adb-connect/v1";
const MAX_FRAME: usize = 8192;
const TAG_LEN: usize = 16;

#[derive(Clone)]
pub struct Secret([u8; 32]);

impl Drop for Secret {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl Secret {
    pub fn generate() -> Result<Self, String> {
        let mut secret = Self([0; 32]);
        getrandom::getrandom(&mut secret.0)
            .map_err(|_| "Could not generate a random companion key.".to_owned())?;
        Ok(secret)
    }

    pub fn parse(input: &str) -> Result<Self, String> {
        let input = input.trim();
        let invalid = "Enter the 43-character key shown by the PC companion.";
        let mut secret = Self([0; 32]);
        if input.len() != 43 || URL_SAFE_NO_PAD.decode_slice(input, &mut secret.0).ok() != Some(32)
        {
            return Err(invalid.to_owned());
        }
        Ok(secret)
    }

    pub fn encode(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.0)
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    PrepareQr,
    Connect {
        port: Option<u16>,
    },
    Pair {
        port: Option<u16>,
        #[serde(default)]
        connect_port: Option<u16>,
        code: String,
    },
    QrPort {
        service: String,
        port: u16,
    },
}

impl Request {
    pub fn validate(&self) -> Result<(), String> {
        let port = match self {
            Self::PrepareQr => return Ok(()),
            Self::QrPort { service, port } => {
                // QR service names are DNS labels chosen by the companion.
                if service.len() > 63
                    || !service.strip_prefix("studio-").is_some_and(|suffix| {
                        !suffix.is_empty()
                            && suffix
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                    })
                {
                    return Err("Invalid QR pairing service name.".into());
                }
                if *port == 0 {
                    return Err("Invalid QR pairing port.".into());
                }
                return Ok(());
            }
            Self::Connect { port } => port,
            Self::Pair {
                port,
                connect_port,
                code,
            } => {
                if *connect_port == Some(0) {
                    return Err("Use a connection port between 1 and 65535.".to_owned());
                }
                if code.len() != 6 || !code.bytes().all(|ch| ch.is_ascii_digit()) {
                    return Err("Enter the six-digit Android pairing code.".to_owned());
                }
                port
            }
        };
        if *port == Some(0) {
            return Err("Use a port between 1 and 65535.".to_owned());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    pub ok: bool,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connected_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qr_service: Option<String>,
}

fn read_frame(stream: &mut TcpStream) -> Result<Vec<u8>, String> {
    let mut header = [0; 2];
    stream.read_exact(&mut header).map_err(|e| e.to_string())?;
    let len = u16::from_be_bytes(header) as usize;
    if !(1..=MAX_FRAME).contains(&len) {
        return Err("Invalid companion frame length.".to_owned());
    }
    let mut data = vec![0; len];
    stream.read_exact(&mut data).map_err(|e| e.to_string())?;
    Ok(data)
}

fn write_frame(stream: &mut TcpStream, packet: &[u8]) -> Result<(), String> {
    if !(1..=MAX_FRAME).contains(&packet.len()) {
        return Err("Invalid companion frame length.".to_owned());
    }
    stream
        .write_all(&(packet.len() as u16).to_be_bytes())
        .and_then(|()| stream.write_all(packet))
        .map_err(|e| e.to_string())
}

fn handshake(
    stream: &mut TcpStream,
    secret: &Secret,
    initiator: bool,
    prologue: &[u8],
) -> Result<TransportState, String> {
    let params = NOISE_PATTERN
        .parse()
        .map_err(|e: snow::Error| e.to_string())?;
    let builder = Builder::new(params).prologue(prologue).psk(0, &secret.0);
    let mut state: HandshakeState = if initiator {
        builder.build_initiator()
    } else {
        builder.build_responder()
    }
    .map_err(|e| e.to_string())?;

    // An empty handshake payload keeps operations out of the replayable first flight.
    while !state.is_handshake_finished() {
        if state.is_my_turn() {
            let mut packet = [0; 128];
            let len = state
                .write_message(&[], &mut packet)
                .map_err(|e| e.to_string())?;
            write_frame(stream, &packet[..len])?;
        } else {
            let packet = read_frame(stream).map_err(|e| {
                format!(
                    "Companion handshake interrupted. Check the PC address and companion key. {e}"
                )
            })?;
            let mut payload = [0; MAX_FRAME];
            let len = state
                .read_message(&packet, &mut payload)
                .map_err(|_| "Could not authenticate. Check the companion key.".to_owned())?;
            if len != 0 {
                return Err("Unexpected handshake payload.".to_owned());
            }
        }
    }
    state.into_transport_mode().map_err(|e| e.to_string())
}

fn send<T: Serialize>(
    stream: &mut TcpStream,
    state: &mut TransportState,
    value: &T,
) -> Result<(), String> {
    let plain = serde_json::to_vec(value).map_err(|_| "Could not encode the message.")?;
    if plain.len() > MAX_FRAME - TAG_LEN {
        return Err("Companion message is too large.".to_owned());
    }
    let mut packet = vec![0; plain.len() + TAG_LEN];
    let len = state
        .write_message(&plain, &mut packet)
        .map_err(|e| e.to_string())?;
    write_frame(stream, &packet[..len])
}

fn receive<T: DeserializeOwned>(
    stream: &mut TcpStream,
    state: &mut TransportState,
) -> Result<T, String> {
    let packet = read_frame(stream)?;
    let mut plain = vec![0; packet.len()];
    let len = state
        .read_message(&packet, &mut plain)
        .map_err(|_| "Could not authenticate the companion message.".to_owned())?;
    serde_json::from_slice(&plain[..len]).map_err(|_| "Invalid companion message.".to_owned())
}

/// Exchange one operation per connection. The caller sets socket timeouts.
pub fn exchange(
    stream: &mut TcpStream,
    secret: &Secret,
    request: &Request,
) -> Result<Reply, String> {
    request.validate()?;
    let mut state = handshake(stream, secret, true, PROLOGUE)?;
    send(stream, &mut state, request)?;
    receive(stream, &mut state)
}

/// The handler runs only after the request has been authenticated and validated.
pub fn serve(
    stream: &mut TcpStream,
    secret: &Secret,
    handle: impl FnOnce(Request) -> Reply,
) -> Result<(), String> {
    let mut state = handshake(stream, secret, false, PROLOGUE)?;
    let request: Request = receive(stream, &mut state)?;
    let reply = match request.validate() {
        Ok(()) => handle(request),
        Err(message) => Reply {
            qr_service: None,
            ok: false,
            message,
            connected_port: None,
        },
    };
    send(stream, &mut state, &reply)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;
    use std::time::Duration;

    pub(super) fn tcp_pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, _) = listener.accept().unwrap();
        for stream in [&client, &server] {
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            stream
                .set_write_timeout(Some(Duration::from_secs(5)))
                .unwrap();
        }
        (client, server)
    }

    #[test]
    fn round_trip_pair_and_connect() {
        for request in [
            Request::Pair {
                port: Some(37511),
                connect_port: Some(37777),
                code: "001234".to_owned(),
            },
            Request::Connect { port: None },
            Request::PrepareQr,
            Request::QrPort {
                service: "studio-ownphone123".into(),
                port: 31123,
            },
        ] {
            let (mut client, mut server) = tcp_pair();
            let key = Secret::generate().unwrap();
            let text = key.encode();
            assert_eq!(text.len(), 43);
            let client_key = Secret::parse(&text).unwrap();
            let expected = request.clone();
            let worker = thread::spawn(move || {
                serve(&mut server, &key, |request| {
                    assert!(request == expected);
                    Reply {
                        qr_service: None,
                        ok: true,
                        message: "Connected.".to_owned(),
                        connected_port: Some(37777),
                    }
                })
            });
            let reply = exchange(&mut client, &client_key, &request).unwrap();
            assert!(reply.ok);
            assert_eq!(reply.connected_port, Some(37777));
            assert_eq!(reply.message, "Connected.");
            worker.join().unwrap().unwrap();
        }
    }

    #[test]
    fn wrong_key_cannot_invoke_handler() {
        let (mut client, mut server) = tcp_pair();
        let worker = thread::spawn(move || {
            serve(&mut server, &Secret::generate().unwrap(), |_| {
                panic!("handler invoked")
            })
        });
        let request = Request::Connect { port: None };
        assert!(exchange(&mut client, &Secret::generate().unwrap(), &request).is_err());
        assert!(worker.join().unwrap().is_err());
    }

    #[test]
    fn server_rejects_invalid_authenticated_requests() {
        for request in [
            Request::Pair {
                port: None,
                connect_port: None,
                code: "12 345".to_owned(),
            },
            Request::Pair {
                port: None,
                connect_port: Some(0),
                code: "001234".to_owned(),
            },
            Request::Connect { port: Some(0) },
            Request::QrPort {
                service: "unrelated".into(),
                port: 31123,
            },
            Request::QrPort {
                service: "studio-valid".into(),
                port: 0,
            },
        ] {
            let (mut client, mut server) = tcp_pair();
            let key = Secret::generate().unwrap();
            let server_key = key.clone();
            let worker = thread::spawn(move || {
                serve(&mut server, &server_key, |_| panic!("handler invoked"))
            });
            let mut state = handshake(&mut client, &key, true, PROLOGUE).unwrap();
            send(&mut client, &mut state, &request).unwrap();
            let reply: Reply = receive(&mut client, &mut state).unwrap();
            assert!(!reply.ok);
            worker.join().unwrap().unwrap();
        }
    }

    #[test]
    fn oversized_frame_is_rejected_before_reading_body() {
        let (mut client, mut server) = tcp_pair();
        client.write_all(&u16::MAX.to_be_bytes()).unwrap();
        assert!(read_frame(&mut server).unwrap_err().contains("length"));
    }
}
