use serde::Serialize;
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
pub(crate) type Run<'a> = dyn Fn(&[&str], Option<&str>) -> Result<String, String> + 'a;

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

pub(crate) fn run_command(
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
    let mut command = Command::new(adb);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // A GUI parent would otherwise open a console for each ADB status check.
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    let mut child = command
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

#[derive(Clone, Serialize, PartialEq, Eq, Debug)]
pub struct Device {
    pub serial: String,
    pub model: String,
    pub state: String,
}

fn device_list(output: &str) -> Result<Vec<Device>, String> {
    let mut lines = output
        .lines()
        .skip_while(|line| line.trim() != "List of devices attached");
    lines
        .next()
        .ok_or("ADB returned an unrecognized device list.")?;
    let mut devices = Vec::new();
    for line in lines {
        let mut fields = line.split_whitespace();
        let (Some(serial), Some(state)) = (fields.next(), fields.next()) else {
            continue;
        };
        let model = fields
            .find_map(|field| field.strip_prefix("model:"))
            .unwrap_or("");
        devices.push(Device {
            serial: serial.into(),
            state: if state == "no" && line.contains("no permissions") {
                "no permissions"
            } else {
                state
            }
            .into(),
            model: model.replace('_', " "),
        });
    }
    devices.sort_by(|a, b| a.serial.cmp(&b.serial));
    Ok(devices)
}

pub fn devices(adb: &Path) -> Result<Vec<Device>, String> {
    let list = run_command(
        adb,
        &["devices", "-l"],
        None,
        Instant::now() + COMMAND_TIMEOUT,
    )?;
    device_list(&list)
}

pub(crate) fn services(list: &str) -> impl Iterator<Item = (&str, &str, SocketAddrV4)> {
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

fn online_serials(devices: &str) -> BTreeSet<&str> {
    devices
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let serial = fields.next()?.trim_end_matches('.');
            (fields.next()? == "device").then_some(serial)
        })
        .collect()
}

fn unique_online_endpoint(peer: Ipv4Addr, online: &BTreeSet<&str>) -> Option<SocketAddrV4> {
    let mut matches = online
        .iter()
        .filter_map(|serial| serial.parse::<SocketAddrV4>().ok())
        .filter(|endpoint| *endpoint.ip() == peer && endpoint.port() != 0);
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

fn online_serial(endpoint: SocketAddrV4, online: &BTreeSet<&str>, run: &Run) -> Option<String> {
    if online.contains(endpoint.to_string().as_str()) {
        return Some(endpoint.to_string());
    }
    // ADB often auto-connects right after pairing and lists a service name as
    // the serial. Match its endpoint before opening a second device transport.
    if !online.iter().any(|s| s.ends_with(CONNECT)) {
        return None;
    }
    let list = run(&["mdns", "services"], None).ok()?;
    let found = services(&list).find_map(|(name, kind, addr)| {
        if addr != endpoint || kind != CONNECT {
            return None;
        }
        let serial = format!("{name}.{kind}");
        online.contains(serial.as_str()).then_some(serial)
    });
    found
}

fn verify_online(serial: &str, run: &Run) -> Result<(), String> {
    let state = run(&["-s", serial, "get-state"], None)?;
    if state.trim() == "device" {
        Ok(())
    } else {
        Err(format!(
            "ADB reports {serial} is {}. Check pairing and tap Connect again.",
            detail(&state)
        ))
    }
}

fn connect(peer: Ipv4Addr, port: Option<u16>, run: &Run) -> Result<SocketAddrV4, String> {
    let devices = run(&["devices"], None).unwrap_or_default();
    let online = online_serials(&devices);
    if port.is_none() {
        if let Some(existing) = unique_online_endpoint(peer, &online) {
            if verify_online(&existing.to_string(), run).is_ok() {
                return Ok(existing);
            }
        }
    }
    let endpoint = endpoint(peer, port, CONNECT, run)?;
    if let Some(serial) = online_serial(endpoint, &online, run) {
        if verify_online(&serial, run).is_ok() {
            return Ok(endpoint);
        }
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
    verify_online(&address, run)?;
    Ok(endpoint)
}

pub(crate) fn pair_at(address: SocketAddrV4, password: &str, run: &Run) -> Result<(), String> {
    let address = address.to_string();
    let output =
        run(&["pair", &address], Some(password)).map_err(|e| e.replace(password, "[redacted]"))?;
    let prefix = format!("Successfully paired to {address}");
    if output.lines().any(|line| {
        line.trim()
            .trim_start_matches("Enter pairing code:")
            .trim_start()
            .strip_prefix(&prefix)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
    }) {
        Ok(())
    } else {
        Err(format!("ADB could not pair with {address}. Start a fresh pairing session and check the pairing port."))
    }
}

fn perform(peer: Ipv4Addr, request: Request, run: &Run) -> Result<Reply, String> {
    request.validate()?;
    let (prefix, connected) = match request {
        Request::QrPort { .. } | Request::PrepareQr => {
            return Err("A QR pairing session on the PC must accept the port.".into())
        }
        Request::Connect { port } => ("", connect(peer, port, run)?),
        Request::Pair {
            port,
            connect_port,
            code,
        } => {
            let address = endpoint(peer, port, PAIR, run)?;
            pair_at(address, &code, run)?;
            match connect(peer, connect_port, run) {
                Ok(endpoint) => ("Paired. ", endpoint),
                Err(reason) => {
                    return Ok(Reply {
                        qr_service: None,
                        ok: true,
                        message: format!(
                            "Paired. Connection still pending. {reason} Tap Connect to retry."
                        ),
                        connected_port: None,
                    })
                }
            }
        }
    };
    Ok(Reply {
        qr_service: None,
        ok: true,
        message: format!("{prefix}Connected to {connected}."),
        connected_port: Some(connected.port()),
    })
}

pub fn handle(adb: &Path, peer: Ipv4Addr, request: Request) -> Reply {
    let deadline = Instant::now() + REQUEST_TIMEOUT;
    let run = |args: &[&str], input: Option<&str>| run_command(adb, args, input, deadline);
    perform(peer, request, &run).unwrap_or_else(|message| Reply {
        qr_service: None,
        ok: false,
        message,
        connected_port: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    const PEER: Ipv4Addr = Ipv4Addr::new(192, 168, 1, 10);

    #[test]
    fn live_device_list_keeps_offline_and_unauthorized_devices() {
        let list = device_list("List of devices attached\r\nphone\tdevice product:foo model:Test_Phone transport_id:2\nother offline\nusb unauthorized\n\n").unwrap();
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].state, "offline");
        assert_eq!(list[1].model, "Test Phone");
        assert_eq!(list[2].state, "unauthorized");
        assert!(device_list("List of devices attached\n\n")
            .unwrap()
            .is_empty());
        assert!(device_list("could not connect to daemon").is_err());
    }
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
        let reply = perform(PEER, request, &run).unwrap();
        assert_eq!(reply.message, "Paired. Connected to 192.168.1.10:30002.");
        assert_eq!(reply.connected_port, Some(30002));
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
        let reply = perform(PEER, request, &run).unwrap();
        assert!(reply
            .message
            .starts_with("Paired. Connection still pending."));
        assert_eq!(reply.connected_port, None);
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
        let rejected = handle(
            Path::new("unused"),
            PEER,
            Request::Connect { port: Some(0) },
        );
        assert!(!rejected.ok);
        assert_eq!(rejected.connected_port, None);
    }

    #[test]
    fn reuses_an_online_mdns_transport_only_for_the_exact_endpoint() {
        let run = |args: &[&str], _: Option<&str>| match args {
            ["devices"] => Ok("local-b._adb-tls-connect._tcp\tdevice\nusb\tdevice".into()),
            ["mdns", "services"] => Ok(LIST.into()),
            ["-s", "local-b._adb-tls-connect._tcp", "get-state"] => Ok("device\n".into()),
            _ => panic!("unexpected adb command"),
        };
        let devices: String = run(&["devices"], None).unwrap();
        let online = online_serials(&devices);
        assert!(online_serial(SocketAddrV4::new(PEER, 30002), &online, &run).is_some());
        assert!(online_serial(SocketAddrV4::new(PEER, 30003), &online, &run).is_none());
        let reply = perform(PEER, Request::Connect { port: Some(30002) }, &run).unwrap();
        assert_eq!(reply.connected_port, Some(30002));
    }

    #[test]
    fn confirms_the_only_online_transport_for_the_requesting_peer_without_mdns() {
        let listing = "192.168.1.10:44301 device\n192.168.1.10:44000 unauthorized\n192.168.1.10:44001 offline\n192.168.1.100:5555 device\nusb-id device";
        let run = |args: &[&str], _: Option<&str>| match args {
            ["devices"] => Ok(listing.into()),
            ["-s", "192.168.1.10:44301", "get-state"] => Ok("device\r\n".into()),
            _ => panic!("unexpected adb command: {args:?}"),
        };
        let reply = perform(PEER, Request::Connect { port: None }, &run).unwrap();
        assert_eq!(reply.connected_port, Some(44301));
        assert_eq!(reply.message, "Connected to 192.168.1.10:44301.");
    }

    #[test]
    fn discovers_current_service_if_online_rows_are_ambiguous_or_stale() {
        for listing in [
            "192.168.1.10:44301 device\n192.168.1.10:44302 device",
            "192.168.1.10:44301 device",
        ] {
            let run = |args: &[&str], _: Option<&str>| match args {
                ["devices"] => Ok(listing.into()),
                ["-s", "192.168.1.10:44301", "get-state"] if !listing.contains('\n') => {
                    Ok("offline".into())
                }
                ["mdns", "services"] => Ok(LIST.into()),
                ["connect", "192.168.1.10:30002"] => Ok("connected to 192.168.1.10:30002".into()),
                ["-s", "192.168.1.10:30002", "get-state"] => Ok("device".into()),
                _ => panic!("unexpected adb command: {args:?}"),
            };
            assert_eq!(
                connect(PEER, None, &run).unwrap(),
                SocketAddrV4::new(PEER, 30002)
            );
        }
    }

    #[test]
    fn phone_supplied_port_wins_over_an_existing_connection() {
        let run = |args: &[&str], _: Option<&str>| match args {
            ["devices"] => Ok("192.168.1.10:44301 device".into()),
            ["connect", "192.168.1.10:30002"] => Ok("connected to 192.168.1.10:30002".into()),
            ["-s", "192.168.1.10:30002", "get-state"] => Ok("device".into()),
            _ => panic!("unexpected adb command: {args:?}"),
        };
        assert_eq!(
            connect(PEER, Some(30002), &run).unwrap(),
            SocketAddrV4::new(PEER, 30002)
        );
    }
}
