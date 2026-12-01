use crate::adb;
use qrcodegen::{QrCode, QrCodeEcc};
use serde::Serialize;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use wlan_adb_protocol::Request;
use zeroize::Zeroizing;

const LIFETIME: Duration = Duration::from_secs(120);
const POLL_INTERVAL: Duration = Duration::from_secs(1);
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Serialize)]
pub struct QrView {
    pub state: &'static str,
    pub message: String,
    pub seconds_remaining: u64,
    pub modules: Vec<Vec<bool>>,
}

struct Session {
    name: String,
    password: Zeroizing<String>,
    modules: Vec<Vec<bool>>,
    expires: Instant,
    next_lookup: Instant,
    endpoint: Option<SocketAddrV4>,
    discovery_error: Option<String>,
    prepared_phone: Option<Ipv4Addr>,
}

impl Session {
    fn new(now: Instant) -> Result<Self, String> {
        let mut name_bytes = [0_u8; 8];
        let mut password_bytes = Zeroizing::new([0_u8; 16]);
        getrandom::getrandom(&mut name_bytes)
            .and_then(|()| getrandom::getrandom(password_bytes.as_mut()))
            .map_err(|_| "Could not generate secure QR pairing credentials.".to_string())?;
        // DNS- and QR-safe characters need no escaping in Android's WIFI payload.
        let name = format!("studio-{:016x}", u64::from_be_bytes(name_bytes));
        let password = Zeroizing::new(format!("{:032x}", u128::from_be_bytes(*password_bytes)));
        let payload = Zeroizing::new(format!("WIFI:T:ADB;S:{name};P:{};;", password.as_str()));
        let qr = QrCode::encode_text(&payload, QrCodeEcc::Medium)
            .map_err(|_| "Could not encode the pairing QR code.".to_string())?;
        let modules = (0..qr.size())
            .map(|y| (0..qr.size()).map(|x| qr.get_module(x, y)).collect())
            .collect();
        Ok(Self {
            name,
            password,
            modules,
            expires: now + LIFETIME,
            next_lookup: now,
            endpoint: None,
            discovery_error: None,
            prepared_phone: None,
        })
    }
}

#[derive(Default)]
enum Status {
    #[default]
    Idle,
    Waiting(Session),
    Pairing(SocketAddrV4),
    Paired(String),
    Error(String),
    Expired,
}

impl Status {
    fn expire(&mut self, now: Instant) {
        if matches!(self, Self::Waiting(session) if now >= session.expires) {
            *self = Self::Expired;
        }
    }

    fn view(&self, now: Instant) -> QrView {
        let (state, message) = match self {
            Self::Idle => ("idle", String::new()),
            Self::Waiting(session) => {
                let remaining = session.expires.saturating_duration_since(now);
                return QrView {
                    state: "waiting",
                    message: match session.prepared_phone {
                        Some(peer) => format!("Phone at {peer} reached this PC. Waiting for its QR scan and pairing port…"),
                        None => session.discovery_error.clone().unwrap_or_else(|| "Waiting for the phone’s pairing service…".into()),
                    },
                    seconds_remaining: remaining.as_secs()
                        + u64::from(remaining.subsec_nanos() != 0),
                    modules: session.modules.clone(),
                };
            }
            Self::Pairing(addr) => ("pairing", format!("Pairing with {}…", addr.ip())),
            Self::Paired(msg) => ("paired", msg.clone()),
            Self::Error(msg) => ("error", msg.clone()),
            Self::Expired => (
                "expired",
                "This QR code expired. Show a new code to try again.".into(),
            ),
        };
        QrView {
            state,
            message,
            seconds_remaining: 0,
            modules: Vec::new(),
        }
    }
}

#[derive(Default)]
struct State {
    status: Status,
    worker_active: bool,
}

#[derive(Default)]
pub struct QrPairing {
    state: Mutex<State>,
    wake: Condvar,
}

impl QrPairing {
    pub fn start(self: &Arc<Self>, adb: &Path) -> Result<QrView, String> {
        let now = Instant::now();
        let mut state = self.state.lock().unwrap();
        state.status.expire(now);
        if !matches!(state.status, Status::Waiting(_) | Status::Pairing(_)) {
            state.status = Status::Waiting(Session::new(now)?);
            if !state.worker_active {
                let pairing = self.clone();
                let adb = adb.to_path_buf();
                thread::Builder::new()
                    .name("adb-qr-pairing".into())
                    .spawn(move || pairing.run(adb))
                    .map_err(|error| {
                        state.status = Status::Idle;
                        format!("Could not start QR pairing: {error}")
                    })?;
                state.worker_active = true;
            }
            self.wake.notify_one();
        }
        Ok(state.status.view(now))
    }

    pub fn snapshot(&self) -> QrView {
        let now = Instant::now();
        let mut state = self.state.lock().unwrap();
        state.status.expire(now);
        state.status.view(now)
    }

    pub fn cancel(&self) -> QrView {
        let mut state = self.state.lock().unwrap();
        // Once adb pair has claimed an endpoint it may already have installed the PC key.
        if !matches!(state.status, Status::Pairing(_)) {
            state.status = Status::Idle;
            self.wake.notify_one();
        }
        state.status.view(Instant::now())
    }

    pub fn prepare_phone(&self, peer: Ipv4Addr) -> Option<String> {
        let mut state = self.state.lock().unwrap();
        state.status.expire(Instant::now());
        let Status::Waiting(session) = &mut state.status else {
            return None;
        };
        session.prepared_phone = Some(peer);
        Some(session.name.clone())
    }

    pub fn offer_endpoint(&self, name: &str, address: SocketAddrV4) -> bool {
        let mut state = self.state.lock().unwrap();
        state.status.expire(Instant::now());
        if let Status::Waiting(session) = &mut state.status {
            if name == session.name && valid_address(address) {
                session.endpoint = Some(address);
                self.wake.notify_one();
                return true;
            }
        }
        false
    }

    fn run(&self, adb: PathBuf) {
        let mut state = self.state.lock().unwrap();
        loop {
            let now = Instant::now();
            state.status.expire(now);
            let Status::Waiting(session) = &mut state.status else {
                state.worker_active = false;
                return;
            };
            if let Some(address) = session.endpoint {
                let Status::Waiting(claimed) =
                    std::mem::replace(&mut state.status, Status::Pairing(address))
                else {
                    unreachable!()
                };
                drop(state);
                let result = pair(&adb, address, &claimed.password);
                state = self.state.lock().unwrap();
                state.status = match result {
                    Ok(message) => Status::Paired(message),
                    Err(message) => Status::Error(message),
                };
                continue;
            }
            let wait = session
                .next_lookup
                .min(session.expires)
                .saturating_duration_since(now);
            if !wait.is_zero() {
                state = self.wake.wait_timeout(state, wait).unwrap().0;
                continue;
            }
            let name = session.name.clone();
            let deadline = (now + LOOKUP_TIMEOUT).min(session.expires);
            drop(state);
            let discovery = adb::run_command(&adb, &["mdns", "services"], None, deadline)
                .and_then(|list| advertised_endpoint(&list, &name));
            state = self.state.lock().unwrap();
            if let Status::Waiting(session) = &mut state.status {
                // A cancelled lookup may finish after a new QR is on screen. A phone
                // that reported its own port during discovery takes priority.
                if session.name == name && session.endpoint.is_none() {
                    session.next_lookup = Instant::now() + POLL_INTERVAL;
                    match discovery {
                        Ok(address) => {
                            session.endpoint = address;
                            session.discovery_error = None;
                        }
                        Err(reason) => session.discovery_error = Some(reason),
                    }
                }
            }
        }
    }
}

fn valid_address(address: SocketAddrV4) -> bool {
    let ip = address.ip();
    address.port() != 0 && !ip.is_unspecified() && !ip.is_multicast() && !ip.is_broadcast()
}

fn advertised_endpoint(list: &str, name: &str) -> Result<Option<SocketAddrV4>, String> {
    let mut matches = adb::services(list)
        .filter(|(instance, kind, address)| {
            *instance == name && *kind == "_adb-tls-pairing._tcp" && valid_address(*address)
        })
        .map(|(_, _, address)| address);
    let first = matches.next();
    if matches.any(|address| Some(address) != first) {
        return Err(
            "Several phones advertised this QR code. Cancel and scan a new code on one phone."
                .into(),
        );
    }
    Ok(first)
}

fn pair(adb_path: &Path, address: SocketAddrV4, password: &str) -> Result<String, String> {
    let deadline = Instant::now() + Duration::from_secs(12);
    let run =
        |args: &[&str], input: Option<&str>| adb::run_command(adb_path, args, input, deadline);
    adb::pair_at(address, password, &run).map_err(|error| error.replace(password, "[redacted]"))?;
    let reply = adb::handle(adb_path, *address.ip(), Request::Connect { port: None });
    if reply.ok {
        Ok(format!("Paired. {}", reply.message))
    } else {
        Ok(format!(
            "Paired with {}. Tap Connect in Wi-Fi ADB to connect.",
            address.ip()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_requires_the_exact_instance_and_one_pairing_endpoint() {
        let list = "studio-aa _adb-tls-pairing._tcp. 192.168.0.2:31000\n\
                    studio-a _adb-tls-connect._tcp. 192.168.0.3:31001\n\
                    studio-a _adb-tls-pairing._tcp 192.168.0.3:0\n\
                    studio-a _adb-tls-pairing._tcp. 192.168.0.3:31002\n\
                    studio-a _adb-tls-pairing._tcp. 192.168.0.3:31002";
        assert_eq!(
            advertised_endpoint(list, "studio-a").unwrap(),
            Some("192.168.0.3:31002".parse().unwrap())
        );
        assert_eq!(advertised_endpoint(list, "studio").unwrap(), None);
        assert!(advertised_endpoint(
            &format!("{list}\nstudio-a _adb-tls-pairing._tcp 192.168.0.4:31003"),
            "studio-a"
        )
        .is_err());
    }

    #[test]
    fn phone_preflight_shows_the_peer_and_returns_only_the_active_service_name() {
        let qr = QrPairing::default();
        let peer = Ipv4Addr::new(192, 168, 0, 2);
        assert_eq!(qr.prepare_phone(peer), None);
        let session = Session::new(Instant::now()).unwrap();
        let name = session.name.clone();
        qr.state.lock().unwrap().status = Status::Waiting(session);
        assert_eq!(qr.prepare_phone(peer), Some(name));
        assert_eq!(
            qr.snapshot().message,
            "Phone at 192.168.0.2 reached this PC. Waiting for its QR scan and pairing port…"
        );
        qr.cancel();
        assert_eq!(qr.prepare_phone(peer), None);
        qr.state.lock().unwrap().status = Status::Pairing(SocketAddrV4::new(peer, 40000));
        assert_eq!(qr.prepare_phone(peer), None);
        let mut expired = Session::new(Instant::now()).unwrap();
        expired.expires = Instant::now();
        qr.state.lock().unwrap().status = Status::Waiting(expired);
        assert_eq!(qr.prepare_phone(peer), None);
        assert_eq!(qr.snapshot().state, "expired");
    }

    #[test]
    fn expiry_and_cancel_invalidate_offers_but_do_not_cancel_a_claimed_pairing() {
        let qr = QrPairing::default();
        let address = "192.168.0.2:40000".parse().unwrap();
        let session = Session::new(Instant::now()).unwrap();
        let name = session.name.clone();
        qr.state.lock().unwrap().status = Status::Waiting(session);
        assert!(!qr.offer_endpoint("another-session", address));
        assert!(qr.offer_endpoint(&name, address));
        assert_eq!(qr.cancel().state, "idle");
        assert!(!qr.offer_endpoint(&name, address));
        qr.state.lock().unwrap().status = Status::Pairing(address);
        assert_eq!(qr.cancel().state, "pairing");
        let mut expired = Session::new(Instant::now()).unwrap();
        let expired_name = expired.name.clone();
        expired.expires = Instant::now();
        qr.state.lock().unwrap().status = Status::Waiting(expired);
        assert!(!qr.offer_endpoint(&expired_name, address));
        let view = qr.snapshot();
        assert_eq!(view.state, "expired");
        assert!(view.modules.is_empty());
    }
}
