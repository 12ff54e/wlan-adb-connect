use crate::settings::Pc;
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;
use wlan_adb_protocol::{enroll, exchange, Reply, Request, Secret};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

#[cfg(target_os = "android")]
fn connect_on_wifi(address: SocketAddr, network: u64) -> std::io::Result<TcpStream> {
    use socket2::{Domain, Protocol, Socket, Type};
    use std::os::fd::AsRawFd;

    #[link(name = "android")]
    extern "C" {
        fn android_setsocknetwork(network: u64, fd: i32) -> i32;
    }
    let socket = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
    // The NDK associates only this unconnected socket with the Android Network.
    if unsafe { android_setsocknetwork(network, socket.as_raw_fd()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    socket.connect_timeout(&address.into(), CONNECT_TIMEOUT)?;
    Ok(socket.into())
}

fn connect(address: SocketAddr, _network: Option<u64>) -> std::io::Result<TcpStream> {
    #[cfg(target_os = "android")]
    if let Some(network) = _network {
        if let Ok(stream) = connect_on_wifi(address, network) {
            return Ok(stream);
        }
    }
    TcpStream::connect_timeout(&address, CONNECT_TIMEOUT)
}

fn companion_stream(
    address: SocketAddr,
    network: Option<u64>,
    response_timeout: Duration,
) -> Result<TcpStream, String> {
    let stream = connect(address, network).map_err(|e| format!(
        "Cannot reach the PC at {address} ({e}). Check the companion, Windows firewall and your VPN’s LAN access."
    ))?;
    stream
        .set_read_timeout(Some(response_timeout))
        .map_err(|e| e.to_string())?;
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .map_err(|e| e.to_string())?;
    Ok(stream)
}

pub fn enroll_phone(
    address: SocketAddr,
    network: Option<u64>,
    code: &str,
) -> Result<Secret, String> {
    let mut stream = companion_stream(address, network, Duration::from_secs(8))?;
    enroll(&mut stream, code)
}

pub fn send(pc: &Pc, network: Option<u64>, request: &Request) -> Result<Reply, String> {
    let secret = Secret::parse(&pc.secret)?;
    let address = SocketAddr::from((pc.host, pc.port));
    let mut stream = companion_stream(address, network, Duration::from_secs(40))?;
    exchange(&mut stream, &secret, request)
}
