use crate::{
    adb, key,
    qr_pair::{QrPairing, QrView},
    setup_codes::SetupCodes,
};
use serde::Serialize;
use std::env;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream, UdpSocket};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use wlan_adb_protocol::{serve, serve_enrollment, Request, Secret, ENROLL_MARKER};

const MAX_CLIENTS: usize = 8;
const STATUS_INTERVAL: Duration = Duration::from_secs(3);

pub fn default_adb() -> PathBuf {
    let name = if cfg!(windows) { "adb.exe" } else { "adb" };
    let mut candidates = Vec::new();
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join(name));
            candidates.push(dir.join("platform-tools").join(name));
        }
    }
    if let Some(path) = env::var_os("PATH") {
        candidates.extend(env::split_paths(&path).map(|dir| dir.join(name)));
    }
    for variable in ["ANDROID_HOME", "ANDROID_SDK_ROOT"] {
        if let Some(root) = env::var_os(variable) {
            candidates.push(PathBuf::from(root).join("platform-tools").join(name));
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
        .unwrap_or_else(|| name.into())
}

#[derive(Serialize, Clone)]
pub struct Snapshot {
    pub listening: bool,
    pub listener_message: String,
    pub addresses: Vec<String>,
    pub devices: Vec<adb::Device>,
    pub adb_error: Option<String>,
    pub last_activity: Option<String>,
    pub setup_code: Option<String>,
    pub seconds_remaining: u64,
    pub qr_pairing: QrView,
}

struct State {
    listener: Option<Result<(), String>>,
    addresses: Vec<String>,
    devices: Vec<adb::Device>,
    adb_error: Option<String>,
    last_activity: Option<String>,
}

pub struct Service {
    state: Mutex<State>,
    ready: Condvar,
    codes: Mutex<SetupCodes>,
    qr: Arc<QrPairing>,
    listen: SocketAddrV4,
    adb: PathBuf,
}

fn addresses(listen: SocketAddrV4, devices: &[adb::Device]) -> Vec<String> {
    if !listen.ip().is_unspecified() {
        return vec![listen.to_string()];
    }
    let mut ips: Vec<_> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|interface| match interface.ip() {
            IpAddr::V4(ip) if !ip.is_loopback() && !ip.is_unspecified() => Some(ip),
            _ => None,
        })
        .collect();
    // Put the adapter that reaches an online wireless phone first on multi-NIC PCs.
    let peer = devices
        .iter()
        .filter(|d| d.state == "device")
        .find_map(|d| d.serial.parse::<SocketAddrV4>().ok())
        .unwrap_or_else(|| SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 1), 9));
    let preferred = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
        .ok()
        .and_then(|socket| {
            socket.connect(peer).ok()?;
            match socket.local_addr().ok()? {
                SocketAddr::V4(addr) => Some(*addr.ip()),
                _ => None,
            }
        });
    if let Some(ip) = preferred.filter(|ip| !ip.is_loopback() && !ip.is_unspecified()) {
        ips.push(ip);
    }
    ips.sort_unstable_by_key(|ip| (Some(*ip) != preferred, *ip));
    ips.dedup();
    ips.into_iter()
        .map(|ip| SocketAddrV4::new(ip, listen.port()).to_string())
        .collect()
}

impl Service {
    pub fn start(listen: SocketAddrV4, adb: PathBuf) -> Arc<Self> {
        let service = Arc::new(Self {
            listen,
            adb,
            state: Mutex::new(State {
                listener: None,
                addresses: Vec::new(),
                devices: Vec::new(),
                adb_error: Some("Checking ADB…".into()),
                last_activity: None,
            }),
            ready: Condvar::new(),
            codes: Mutex::new(SetupCodes::default()),
            qr: Arc::new(QrPairing::default()),
        });
        let listener = service.clone();
        thread::spawn(move || {
            if let Err(error) = listener.listen() {
                listener.update_listener(Err(error));
            }
        });
        let monitor = service.clone();
        thread::spawn(move || monitor.monitor_adb());
        service
    }

    fn update_listener(&self, result: Result<(), String>) {
        self.state.lock().unwrap().listener = Some(result);
        self.ready.notify_all();
    }

    pub fn wait_for_listener(&self) -> Result<(), String> {
        let state = self
            .ready
            .wait_while(self.state.lock().unwrap(), |s| s.listener.is_none())
            .unwrap();
        state.listener.clone().unwrap()
    }

    pub fn status(&self) -> Snapshot {
        let state = self.state.lock().unwrap();
        let (listening, listener_message) = match &state.listener {
            None => (false, "Starting listener…".into()),
            Some(Ok(())) => (true, format!("Listening on {}", self.listen)),
            Some(Err(error)) => (false, error.clone()),
        };
        Snapshot {
            listening,
            listener_message,
            addresses: state.addresses.clone(),
            devices: state.devices.clone(),
            adb_error: state.adb_error.clone(),
            last_activity: state.last_activity.clone(),
            setup_code: None,
            seconds_remaining: 0,
            qr_pairing: self.qr.snapshot(),
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        let mut snapshot = self.status();
        if snapshot.listening {
            if let Ok((code, seconds)) = self.codes.lock().unwrap().display(Instant::now()) {
                snapshot.setup_code = code;
                snapshot.seconds_remaining = seconds;
            }
        }
        snapshot
    }

    pub fn code_for_copy(&self) -> Result<String, String> {
        if !self.status().listening {
            return Err("The companion listener is unavailable.".into());
        }
        self.codes
            .lock()
            .unwrap()
            .display(Instant::now())?
            .0
            .ok_or_else(|| "Wait for the next setup code.".into())
    }

    pub fn start_qr_pairing(&self) -> Result<QrView, String> {
        self.qr.start(&self.adb)
    }

    pub fn cancel_qr_pairing(&self) -> QrView {
        self.qr.cancel()
    }

    fn monitor_adb(&self) {
        if let Err(error) = adb::start_server(&self.adb) {
            self.state.lock().unwrap().adb_error = Some(error);
        }
        loop {
            let (devices, error) = match adb::devices(&self.adb) {
                Ok(devices) => (devices, None),
                Err(message) => (Vec::new(), Some(message)),
            };
            let current_addresses = addresses(self.listen, &devices);
            {
                let mut state = self.state.lock().unwrap();
                state.devices = devices;
                state.adb_error = error;
                state.addresses = current_addresses;
            }
            thread::sleep(STATUS_INTERVAL);
        }
    }

    fn listen(self: &Arc<Self>) -> Result<(), String> {
        let (secret, _) = key::load()?;
        let secret = Arc::new(secret);
        let listener = TcpListener::bind(self.listen)
            .map_err(|e| format!("Could not listen on {}: {e}", self.listen))?;
        self.state.lock().unwrap().addresses = addresses(self.listen, &[]);
        self.update_listener(Ok(()));
        let mut workers: Vec<JoinHandle<()>> = Vec::new();
        for incoming in listener.incoming() {
            let stream = match incoming {
                Ok(stream) => stream,
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::Interrupted
                            | io::ErrorKind::ConnectionAborted
                            | io::ErrorKind::ConnectionReset
                    ) =>
                {
                    continue
                }
                Err(e) => return Err(format!("The listener stopped: {e}")),
            };
            workers.retain(|worker| !worker.is_finished());
            if workers.len() < MAX_CLIENTS {
                let service = self.clone();
                let secret = secret.clone();
                workers.push(thread::spawn(move || {
                    let _ = service.handle(stream, &secret);
                }));
            }
        }
        Ok(())
    }

    fn handle(&self, mut stream: TcpStream, secret: &Secret) -> Result<(), String> {
        let SocketAddr::V4(peer) = stream.peer_addr().map_err(|e| e.to_string())? else {
            return Err("Expected an IPv4 phone connection.".into());
        };
        let timeout = Some(Duration::from_secs(5));
        stream
            .set_read_timeout(timeout)
            .map_err(|e| e.to_string())?;
        stream
            .set_write_timeout(timeout)
            .map_err(|e| e.to_string())?;
        // The first byte of a legacy Noise frame length is at most 0x20.
        let mut first = [0];
        if stream.peek(&mut first).map_err(|e| e.to_string())? == 0 {
            return Ok(());
        }
        if first[0] == ENROLL_MARKER[0] {
            let mut marker = [0; 2];
            stream.read_exact(&mut marker).map_err(|e| e.to_string())?;
            if marker != ENROLL_MARKER {
                return Err("Invalid enrollment request.".into());
            }
            let attempt = self
                .codes
                .lock()
                .unwrap()
                .begin(Instant::now())
                .ok_or("Setup code unavailable.")?;
            serve_enrollment(&mut stream, &attempt.code, secret, || {
                self.codes.lock().unwrap().consume(&attempt, Instant::now())
            })?;
            self.activity(format!("Phone at {} completed setup.", peer.ip()));
            return Ok(());
        }
        serve(&mut stream, secret, |request| {
            let action = match &request {
                Request::PrepareQr => {
                    let name = self.qr.prepare_phone(*peer.ip());
                    return wlan_adb_protocol::Reply {
                        ok: name.is_some(),
                        message: if name.is_some() {
                            "Ready to scan the QR shown on the PC."
                        } else {
                            "Open Show pairing QR on the PC, then start pairing on the phone."
                        }
                        .into(),
                        connected_port: None,
                        qr_service: name,
                    };
                }
                Request::QrPort { service, port } => {
                    let accepted = self
                        .qr
                        .offer_endpoint(service, SocketAddrV4::new(*peer.ip(), *port));
                    return wlan_adb_protocol::Reply {
                        qr_service: None,
                        ok: accepted,
                        message: if accepted {
                            "Sent the pairing port. Check the result in the Windows companion."
                        } else {
                            "This QR code is no longer waiting. Check the Windows companion for the pairing result."
                        }.into(),
                        connected_port: None,
                    };
                }
                Request::Pair { .. } => "Pairing",
                Request::Connect { .. } => "Connecting",
            };
            self.activity(format!("{action} phone at {}…", peer.ip()));
            let reply = adb::handle(&self.adb, *peer.ip(), request);
            self.activity(format!("{} · {}", peer.ip(), reply.message));
            reply
        })
    }

    fn activity(&self, message: String) {
        let _ = writeln!(io::stdout().lock(), "{message}");
        self.state.lock().unwrap().last_activity = Some(message);
    }
}
