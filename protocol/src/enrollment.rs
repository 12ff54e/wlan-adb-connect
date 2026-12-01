use std::io::Write;
use std::net::TcpStream;

use spake2::{Ed25519Group, Group, Identity, Password, Spake2};
use zeroize::Zeroizing;

use super::{handshake, read_frame, receive, send, write_frame, Secret, TAG_LEN};

/// Reserved in the legacy protocol, whose maximum frame length is 8192.
pub const ENROLL_MARKER: [u8; 2] = [0xff, 0xff];
const PROLOGUE: &[u8] = b"wlan-adb-connect/enrollment/v1";
const PHONE_ID: &[u8] = b"wlan-adb-connect/enrollment/v1/phone";
const PC_ID: &[u8] = b"wlan-adb-connect/enrollment/v1/pc";
const SETUP_FAILED: &str =
    "Could not verify the setup code. Check the current code on the PC and try again.";

fn password(code: &str) -> Result<Password, String> {
    if code.len() != 6 || !code.bytes().all(|ch| ch.is_ascii_digit()) {
        return Err("Enter the six digits shown by the PC companion.".into());
    }
    Ok(Password::new(code.as_bytes()))
}

fn shared_key(state: Spake2<Ed25519Group>, peer: &[u8]) -> Result<Secret, String> {
    // This SPAKE2 ciphersuite uses a one-byte role followed by a prime-order
    // Edwards point. Reject noncanonical encodings and points outside the subgroup.
    let encoded = peer.get(1..).ok_or(SETUP_FAILED)?;
    let point = Ed25519Group::bytes_to_element(encoded).ok_or(SETUP_FAILED)?;
    if point.is_small_order() || !point.is_torsion_free() || point.compress().as_bytes() != encoded
    {
        return Err(SETUP_FAILED.into());
    }
    let key = Zeroizing::new(state.finish(peer).map_err(|_| SETUP_FAILED)?);
    Ok(Secret(key.as_slice().try_into().map_err(|_| SETUP_FAILED)?))
}

/// Exchange a short PC code for the credential used by subsequent ADB requests.
/// The caller sets network timeouts and persists the returned secret.
pub fn enroll(stream: &mut TcpStream, code: &str) -> Result<Secret, String> {
    let (state, offer) = Spake2::<Ed25519Group>::start_a(
        &password(code)?,
        &Identity::new(PHONE_ID),
        &Identity::new(PC_ID),
    );
    stream
        .write_all(&ENROLL_MARKER)
        .map_err(|e| e.to_string())?;
    write_frame(stream, &offer)?;
    let response = read_frame(stream).map_err(|_| SETUP_FAILED)?;
    let key = shared_key(state, &response)?;
    let mut transport = handshake(stream, &key, true, PROLOGUE).map_err(|_| SETUP_FAILED)?;
    send(stream, &mut transport, &())?;

    let ciphertext = read_frame(stream).map_err(|_| SETUP_FAILED)?;
    let mut secret = Secret([0; 32]);
    let len = transport
        .read_message(&ciphertext, &mut secret.0)
        .map_err(|_| SETUP_FAILED)?;
    match len {
        32 => Ok(secret),
        0 => Err("This setup code expired or was already used. Enter the current code.".into()),
        _ => Err(SETUP_FAILED.into()),
    }
}

/// Handle enrollment after the listener has consumed ENROLL_MARKER and reserved
/// an attempt. The caller must atomically check expiry and consume the code in
/// `allow`. It runs only after the phone proves possession of the PAKE key.
pub fn serve_enrollment(
    stream: &mut TcpStream,
    code: &str,
    secret: &Secret,
    allow: impl FnOnce() -> bool,
) -> Result<(), String> {
    let offer = read_frame(stream)?;
    let (state, response) = Spake2::<Ed25519Group>::start_b(
        &password(code)?,
        &Identity::new(PHONE_ID),
        &Identity::new(PC_ID),
    );
    let key = shared_key(state, &offer)?;
    write_frame(stream, &response)?;
    let mut transport = handshake(stream, &key, false, PROLOGUE).map_err(|_| SETUP_FAILED)?;
    // This transport message confirms the current Noise handshake at the phone.
    receive::<()>(stream, &mut transport)?;
    let accepted = allow();
    let payload: &[u8] = if accepted { &secret.0 } else { &[] };
    let mut ciphertext = [0; 32 + TAG_LEN];
    let len = transport
        .write_message(payload, &mut ciphertext)
        .map_err(|_| SETUP_FAILED)?;
    write_frame(stream, &ciphertext[..len])?;
    if accepted {
        Ok(())
    } else {
        Err("Setup code expired or already used.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::tcp_pair;
    use std::io::Read;
    use std::thread;

    fn read_marker(stream: &mut TcpStream) {
        let mut marker = [0; 2];
        stream.read_exact(&mut marker).unwrap();
        assert_eq!(marker, ENROLL_MARKER);
    }

    #[test]
    fn fresh_code_transfers_the_persistent_credential() {
        let (mut phone, mut pc) = tcp_pair();
        let secret = Secret::generate().unwrap();
        let expected = secret.clone();
        let worker = thread::spawn(move || {
            read_marker(&mut pc);
            serve_enrollment(&mut pc, "001234", &secret, || true)
        });
        let received = enroll(&mut phone, "001234").unwrap();
        assert!(received.0 == expected.0);
        worker.join().unwrap().unwrap();
    }

    #[test]
    fn wrong_code_never_reaches_authorization() {
        let (mut phone, mut pc) = tcp_pair();
        let secret = Secret::generate().unwrap();
        let worker = thread::spawn(move || {
            read_marker(&mut pc);
            serve_enrollment(&mut pc, "123456", &secret, || panic!("wrong code accepted"))
        });
        assert!(enroll(&mut phone, "000000").is_err());
        assert!(worker.join().unwrap().is_err());
    }

    #[test]
    fn code_expiring_during_handshake_does_not_release_key() {
        let (mut phone, mut pc) = tcp_pair();
        let secret = Secret::generate().unwrap();
        let worker = thread::spawn(move || {
            read_marker(&mut pc);
            serve_enrollment(&mut pc, "000000", &secret, || false)
        });
        let error = enroll(&mut phone, "000000").err().unwrap();
        assert!(error.contains("expired"));
        assert!(worker.join().unwrap().is_err());
    }

    #[test]
    fn malformed_codes_and_spake_messages_are_rejected() {
        for code in ["", "12345", "12x456", "１２３４５６", " 012345"] {
            assert!(password(code).is_err());
        }
        let (mut phone, mut pc) = tcp_pair();
        let key = Secret::generate().unwrap();
        let mut invalid = [0; 33];
        invalid[0] = b'A';
        invalid[1] = 1; // Identity point.
        write_frame(&mut phone, &invalid).unwrap();
        assert!(serve_enrollment(&mut pc, "001234", &key, || panic!(
            "malformed share accepted"
        ))
        .is_err());
    }

    #[test]
    fn client_rejects_authenticated_response_with_wrong_key_length() {
        let (mut phone, mut pc) = tcp_pair();
        let worker = thread::spawn(move || {
            read_marker(&mut pc);
            let offer = read_frame(&mut pc).unwrap();
            let (state, response) = Spake2::<Ed25519Group>::start_b(
                &password("001234").unwrap(),
                &Identity::new(PHONE_ID),
                &Identity::new(PC_ID),
            );
            let key = shared_key(state, &offer).unwrap();
            write_frame(&mut pc, &response).unwrap();
            let mut transport = handshake(&mut pc, &key, false, PROLOGUE).unwrap();
            receive::<()>(&mut pc, &mut transport).unwrap();
            let mut packet = [0; 48];
            let len = transport.write_message(b"short", &mut packet).unwrap();
            write_frame(&mut pc, &packet[..len]).unwrap();
        });
        assert!(enroll(&mut phone, "001234").is_err());
        worker.join().unwrap();
    }
}
