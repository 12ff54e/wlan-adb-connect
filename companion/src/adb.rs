use std::collections::BTreeSet;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};
use wlan_adb_protocol::{Reply, Request};

const PAIR: &str = "_adb-tls-pairing._tcp";
const CONNECT: &str = "_adb-tls-connect._tcp";
const COMMAND_TIMEOUT: Duration = Duration::from_secs(12);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_OUTPUT: usize = 128 * 1024;
type Run<'a> = dyn Fn(&[&str], Option<&str>) -> Result<String, String> + 'a;

// Drain both pipes concurrently so even a noisy adb process can exit.
fn collect(mut pipe: impl Read) -> io::Result<Vec<u8>> {
    let mut kept = Vec::new();
    let mut buffer = [0; 4096];
    let mut overflow = false;
    loop {
        let n = pipe.read(&mut buffer)?;
        if n == 0 {
            if overflow {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "ADB output exceeded its size limit",
                ));
            }
            return Ok(kept);
        }
        let count = n.min(MAX_OUTPUT - kept.len());
        overflow |= count != n;
        kept.extend_from_slice(&buffer[..count]);
    }
}

fn detail(output: &str) -> String {
    output
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .take(400)
        .collect()
}

fn run_command(
    adb: &Path,
    args: &[&str],
    input: Option<&str>,
    deadline: Instant,
) -> Result<String, String> {
    let deadline = deadline.min(Instant::now() + COMMAND_TIMEOUT);
    let timed_out = || {
        "ADB timed out. Check that Wireless debugging is on and your VPN allows LAN traffic."
            .to_owned()
    };
    if Instant::now() >= deadline {
        return Err(timed_out());
    }
    let mut child = Command::new(adb)
        .args(args)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            format!(
                "Could not start {}: {e}. Install Android SDK Platform-Tools or supply --adb.",
                adb.display()
            )
        })?;
    let stdout = child.stdout.take().expect("stdout is piped");
    let stderr = child.stderr.take().expect("stderr is piped");
    let (out_tx, out_rx) = mpsc::channel();
    let (err_tx, err_rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = out_tx.send(collect(stdout));
    });
    thread::spawn(move || {
        let _ = err_tx.send(collect(stderr));
    });
    if let Some(code) = input {
        if let Err(e) = writeln!(child.stdin.take().expect("pair stdin is piped"), "{code}") {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("Could not pass the pairing code to ADB: {e}"));
        }
    }
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(40)),
            other => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(other
                    .err()
                    .map(|e| format!("Could not wait for ADB: {e}"))
                    .unwrap_or_else(timed_out));
            }
        }
    };
    let read = |rx: mpsc::Receiver<io::Result<Vec<u8>>>| -> Result<String, String> {
        let bytes = rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| timed_out())?
            .map_err(|e| format!("Could not read ADB output: {e}"))?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    };
    let stdout = read(out_rx)?;
    let stderr = read(err_rx)?;
    if !status.success() {
        return Err(format!(
            "ADB exited with {status}. {}",
            detail(&format!("{stderr} {stdout}"))
        ));
    }
    Ok(stdout)
}

pub fn start_server(adb: &Path) -> Result<(), String> {
    run_command(
        adb,
        &["start-server"],
        None,
        Instant::now() + COMMAND_TIMEOUT,
    )
    .map(|_| ())
}

fn services(list: &str) -> impl Iterator<Item = (&str, &str, SocketAddrV4)> {
    list.lines().filter_map(|line| {
        let mut fields = line.split_whitespace();
        let name = fields.next()?;
        let service = fields.next()?.trim_end_matches('.');
        let addr: SocketAddrV4 = fields.next()?.parse().ok()?;
        (addr.port() != 0).then_some((name, service, addr))
    })
}

fn advertised_ports(list: &str, peer: Ipv4Addr, kind: &str) -> BTreeSet<u16> {
    services(list)
        .filter_map(|(_, service, addr)| {
            (service == kind && *addr.ip() == peer).then_some(addr.port())
        })
        .collect()
}

fn endpoint(
    peer: Ipv4Addr,
    port: Option<u16>,
    kind: &str,
    run: &Run,
) -> Result<SocketAddrV4, String> {
    if let Some(port) = port {
        if port == 0 {
            return Err("A port must be between 1 and 65535.".into());
        }
        return Ok(SocketAddrV4::new(peer, port));
    }
    let hint = if kind == PAIR {
        "Keep the pairing-code dialog open and use the port in that dialog."
    } else {
        "Use the port beside IP address & Port on the main Wireless debugging screen."
    };
    for attempt in 0..3 {
        if attempt != 0 {
            thread::sleep(Duration::from_millis(450));
        }
        let list = run(&["mdns", "services"], None)
            .map_err(|e| format!("ADB service discovery failed. {hint} {e}"))?;
        let ports = advertised_ports(&list, peer, kind);
        match ports.len() {
            0 => (),
            1 => return Ok(SocketAddrV4::new(peer, *ports.first().unwrap())),
            _ => {
                return Err(format!(
                    "ADB found several matching services for {peer}. {hint}"
                ))
            }
        }
    }
    Err(format!(
        "ADB could not discover the service on {peer}. {hint}"
    ))
}

fn already_online(endpoint: SocketAddrV4, run: &Run) -> bool {
    let Ok(devices) = run(&["devices"], None) else {
        return false;
    };
    let online: BTreeSet<_> = devices
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let serial = fields.next()?.trim_end_matches('.');
            (fields.next()? == "device").then_some(serial)
        })
        .collect();
    if online.contains(endpoint.to_string().as_str()) {
        return true;
    }
    // ADB often auto-connects right after pairing and lists a service name as
    // the serial. Match its endpoint before opening a second device transport.
    if !online.iter().any(|s| s.ends_with(CONNECT)) {
        return false;
    }
    let Ok(list) = run(&["mdns", "services"], None) else {
        return false;
    };
    let found = services(&list).any(|(name, kind, addr)| {
        addr == endpoint && kind == CONNECT && online.contains(format!("{name}.{kind}").as_str())
    });
    found
}

fn connect(peer: Ipv4Addr, port: Option<u16>, run: &Run) -> Result<String, String> {
    let endpoint = endpoint(peer, port, CONNECT, run)?;
    if already_online(endpoint, run) {
        return Ok(format!("Connected to {endpoint}."));
    }
    let address = endpoint.to_string();
    let result = run(&["connect", &address], None)?;
    let connected = format!("connected to {address}");
    let already_connected = format!("already connected to {address}");
    if !result
        .lines()
        .map(str::trim)
        .any(|s| s == connected || s == already_connected)
    {
        return Err(format!("ADB could not connect to {address}. {} Check the connection port, pairing and VPN LAN access.", detail(&result)));
    }
    // Some adb versions exit successfully even when a device fails authentication.
    let state = run(&["-s", &address, "get-state"], None)?;
    if state.trim() != "device" {
        return Err(format!(
            "ADB reports {address} is {}. Check pairing and tap Connect again.",
            detail(&state)
        ));
    }
    Ok(format!("Connected to {address}."))
}

fn perform(peer: Ipv4Addr, request: Request, run: &Run) -> Result<String, String> {
    match request {
        Request::Connect { port } => connect(peer, port, run),
        Request::Pair {
            port,
            connect_port,
            code,
        } => {
            if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
                return Err("Enter the six digits shown in Android's pairing dialog.".into());
            }
            let address = endpoint(peer, port, PAIR, run)?.to_string();
            let output = run(&["pair", &address], Some(&code))
                .map_err(|e| e.replace(&code, "[redacted]"))?;
            let prefix = format!("Successfully paired to {address}");
            if !output.lines().any(|s| {
                let line = s
                    .trim()
                    .trim_start_matches("Enter pairing code:")
                    .trim_start();
                line.strip_prefix(&prefix)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
            }) {
                return Err(format!("ADB could not pair with {address}. Open a fresh pairing code and check the pairing port."));
            }
            match connect(peer, connect_port, run) {
                Ok(message) => Ok(format!("Paired. {message}")),
                Err(reason) => Ok(format!(
                    "Paired. Connection still pending. {reason} Tap Connect to retry."
                )),
            }
        }
    }
}

pub fn handle(adb: &Path, peer: Ipv4Addr, request: Request) -> Reply {
    let deadline = Instant::now() + REQUEST_TIMEOUT;
    let run = |args: &[&str], input: Option<&str>| run_command(adb, args, input, deadline);
    match perform(peer, request, &run) {
        Ok(message) => Reply { ok: true, message },
        Err(message) => Reply { ok: false, message },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const PEER: Ipv4Addr = Ipv4Addr::new(192, 168, 1, 10);
    const LIST: &str = "List of discovered mdns services\n\
        local-a  _adb-tls-pairing._tcp  192.168.1.10:30001\n\
        local-b  _adb-tls-connect._tcp. 192.168.1.10:30002\n\
        local-b  _adb-tls-connect._tcp  192.168.1.10:30002\n\
        another  _adb-tls-connect._tcp  192.168.1.100:31002\n\
        spoofed  _adb-tls-connect._tcp  phone.example:32002\n\
        legacy   _adb._tcp              192.168.1.10:5555";

    #[test]
    fn discovery_uses_only_the_senders_ip_and_requested_service() {
        assert_eq!(advertised_ports(LIST, PEER, PAIR), BTreeSet::from([30001]));
        assert_eq!(
            advertised_ports(LIST, PEER, CONNECT),
            BTreeSet::from([30002])
        );
        let multiple = format!("{LIST}\nother _adb-tls-connect._tcp 192.168.1.10:30003");
        let found = endpoint(PEER, None, CONNECT, &|_, _| Ok(multiple.clone()));
        assert!(found.unwrap_err().contains("several"));
    }

    #[test]
    fn pairing_uses_stdin_and_the_separate_connection_port() {
        let run = |args: &[&str], input: Option<&str>| match (args, input) {
            (["pair", "192.168.1.10:30001"], Some("012345")) => Ok(
                "Enter pairing code: Successfully paired to 192.168.1.10:30001 [guid=adb-id]"
                    .into(),
            ),
            (["devices"], None) => Ok(String::new()),
            (["connect", "192.168.1.10:30002"], None) => {
                Ok("already connected to 192.168.1.10:30002\r\n".into())
            }
            (["-s", "192.168.1.10:30002", "get-state"], None) => Ok("device\r\n".into()),
            _ => panic!("unexpected adb command"),
        };
        let request = Request::Pair {
            port: Some(30001),
            connect_port: Some(30002),
            code: "012345".into(),
        };
        assert_eq!(
            perform(PEER, request, &run).unwrap(),
            "Paired. Connected to 192.168.1.10:30002."
        );
    }

    #[test]
    fn reports_pairing_when_the_separate_connect_fails() {
        let run = |args: &[&str], _: Option<&str>| match args {
            ["pair", _] => Ok("Successfully paired to 192.168.1.10:30001".into()),
            ["devices"] => Ok(String::new()),
            ["mdns", "services"] => Ok(LIST.into()),
            ["connect", "192.168.1.10:30002"] => {
                Ok("failed to authenticate to 192.168.1.10:30002".into())
            }
            _ => panic!("unexpected adb command"),
        };
        let request = Request::Pair {
            port: Some(30001),
            connect_port: None,
            code: "123456".into(),
        };
        assert!(perform(PEER, request, &run)
            .unwrap()
            .starts_with("Paired. Connection still pending."));
    }

    #[test]
    fn invalid_inputs_do_not_start_adb() {
        let run = |_: &[&str], _: Option<&str>| panic!("unexpected adb command");
        let request = Request::Pair {
            port: None,
            connect_port: None,
            code: "12345\n".into(),
        };
        assert!(perform(PEER, request, &run).is_err());
        assert!(perform(PEER, Request::Connect { port: Some(0) }, &run).is_err());
    }

    #[test]
    fn reuses_an_online_mdns_transport_only_for_the_exact_endpoint() {
        let run = |args: &[&str], _: Option<&str>| match args {
            ["devices"] => Ok("local-b._adb-tls-connect._tcp\tdevice\nusb\tdevice".into()),
            ["mdns", "services"] => Ok(LIST.into()),
            _ => panic!("unexpected adb command"),
        };
        assert!(already_online(SocketAddrV4::new(PEER, 30002), &run));
        assert!(!already_online(SocketAddrV4::new(PEER, 30003), &run));
        assert!(perform(PEER, Request::Connect { port: Some(30002) }, &run).is_ok());
    }
}
