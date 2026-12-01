mod adb;
mod key;

use std::env;
use std::ffi::OsString;
use std::io::{self, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, UdpSocket};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;
use wlan_adb_protocol::{serve, Request, DEFAULT_PORT};

const MAX_CLIENTS: usize = 8;

struct Options {
    listen: SocketAddrV4,
    adb: PathBuf,
    show_key: bool,
}

fn default_adb() -> PathBuf {
    let name = if cfg!(windows) { "adb.exe" } else { "adb" };
    let mut candidates = Vec::new();
    if let Some(path) = env::var_os("PATH") {
        candidates.extend(env::split_paths(&path).map(|dir| dir.join(name)));
    }
    for variable in ["ANDROID_HOME", "ANDROID_SDK_ROOT"] {
        if let Some(root) = env::var_os(variable) {
            candidates.push(PathBuf::from(root).join("platform-tools").join(name));
        }
    }
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join(name));
            candidates.push(dir.join("platform-tools").join(name));
        }
    }
    #[cfg(windows)]
    if let Some(local) = env::var_os("LOCALAPPDATA") {
        candidates.push(
            PathBuf::from(local)
                .join("Android/Sdk/platform-tools")
                .join(name),
        );
    }
    candidates
        .into_iter()
        .find(|file| file.is_file())
        .unwrap_or_else(|| PathBuf::from(name))
}

fn options() -> Result<Option<Options>, String> {
    let mut options = Options {
        listen: SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, DEFAULT_PORT),
        adb: default_adb(),
        show_key: false,
    };
    let mut args = env::args_os().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || {
            args.next()
                .ok_or_else(|| format!("Missing value for {}.", arg.to_string_lossy()))
        };
        match arg.to_str() {
            Some("--help" | "-h") => {
                println!("wlan-adb-companion [--listen <IPv4:port>] [--adb <path>] [--show-key]\n\n\
                    Run on the PC where you use adb. The default listener is 0.0.0.0:{DEFAULT_PORT}.\n\
                    --adb       Path to adb.exe. By default, search PATH, the Android SDK and alongside this executable.\n\
                    --listen    Bind to a specific local IPv4 address and port.\n\
                    --show-key  Print this user's setup key and exit. Creates a key on first use.");
                return Ok(None);
            }
            Some("--listen") => {
                let address: OsString = value()?;
                options.listen = address
                    .to_str()
                    .and_then(|s| s.parse().ok())
                    .filter(|addr: &SocketAddrV4| addr.port() != 0)
                    .ok_or("Use an IPv4 address and a port from 1 through 65535 for --listen.")?;
            }
            Some("--adb") => options.adb = value()?.into(),
            Some("--show-key") => options.show_key = true,
            _ => {
                return Err(format!(
                    "Unknown argument {}. Run with --help.",
                    arg.to_string_lossy()
                ))
            }
        }
    }
    Ok(Some(options))
}

fn suggested_ip(listen: SocketAddrV4) -> Option<Ipv4Addr> {
    if !listen.ip().is_unspecified() {
        return Some(*listen.ip());
    }
    // UDP connect selects a route without sending a packet.
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    match socket.local_addr().ok()? {
        SocketAddr::V4(addr) => Some(*addr.ip()),
        _ => None,
    }
}

fn port_source(port: Option<u16>) -> String {
    match port {
        Some(port) => format!("{port} from phone"),
        None => "PC discovery".into(),
    }
}

fn log_request(peer: Ipv4Addr, request: &Request) {
    let mut output = io::stdout().lock();
    let _ = match request {
        Request::Connect { port } => writeln!(
            output,
            "Connect from {peer}. Connection port: {}.",
            port_source(*port)
        ),
        Request::Pair {
            port, connect_port, ..
        } => writeln!(
            output,
            "Pair from {peer}. Pairing port: {}. Connection port: {}.",
            port_source(*port),
            port_source(*connect_port)
        ),
    };
}

fn run() -> Result<(), String> {
    let Some(options) = options()? else {
        return Ok(());
    };
    let (secret, created) = key::load()?;
    if options.show_key || created {
        println!("PC setup key: {}", secret.encode());
    }
    if options.show_key {
        return Ok(());
    }
    let adb = Arc::new(options.adb);
    adb::start_server(&adb)?;
    println!("Using ADB at {}", adb.display());
    let listener = TcpListener::bind(options.listen)
        .map_err(|e| format!("Could not listen on {}: {e}", options.listen))?;
    println!(
        "Listening on {}. Allow the companion on your private network if Windows asks.",
        options.listen
    );
    if let Some(ip) = suggested_ip(options.listen) {
        println!(
            "Suggested PC address for the phone: {ip}:{}",
            options.listen.port()
        );
    }
    println!("Use the PC's Wi-Fi or Ethernet IPv4 address (see ipconfig) and port {}.\n\
              Run with --show-key to display the setup key. Keep this window open to receive requests.", options.listen.port());
    let secret = Arc::new(secret);
    let mut clients: Vec<JoinHandle<()>> = Vec::new();
    for incoming in listener.incoming() {
        let mut stream = incoming.map_err(|e| format!("Could not accept a connection: {e}"))?;
        clients.retain(|client| !client.is_finished());
        if clients.len() >= MAX_CLIENTS {
            continue;
        }
        let Ok(SocketAddr::V4(peer)) = stream.peer_addr() else {
            continue;
        };
        let timeout = Some(Duration::from_secs(5));
        if stream.set_read_timeout(timeout).is_err() || stream.set_write_timeout(timeout).is_err() {
            continue;
        }
        let secret = Arc::clone(&secret);
        let adb = Arc::clone(&adb);
        clients.push(thread::spawn(move || {
            let _ = serve(&mut stream, &secret, |request| {
                log_request(*peer.ip(), &request);
                let reply = adb::handle(&adb, *peer.ip(), request);
                let _ = writeln!(io::stdout().lock(), "{} {}", peer.ip(), reply.message);
                reply
            });
        }));
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
