use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{ErrorKind, Write},
    net::{Ipv4Addr, SocketAddr},
    path::PathBuf,
};
use tauri::{AppHandle, Manager};
use wlan_adb_protocol::{Secret, DEFAULT_PORT};

#[derive(Serialize, Deserialize)]
pub struct Pc {
    pub host: Ipv4Addr,
    pub port: u16,
    pub secret: String,
}

#[derive(Serialize)]
pub struct PcView {
    host: String,
    port: u16,
    configured: bool,
}

fn file(app: &AppHandle) -> Result<PathBuf, String> {
    app.path()
        .app_data_dir()
        .map(|dir| dir.join("pc.json"))
        .map_err(|e| e.to_string())
}

// This hint belongs to the phone and is checked against the current local ADB listener.
pub fn last_port(app: &AppHandle) -> Option<u16> {
    let path = app.path().app_data_dir().ok()?.join("last-port.json");
    serde_json::from_slice::<u16>(&fs::read(path).ok()?)
        .ok()
        .filter(|p| *p != 0)
}

pub fn remember_port(app: &AppHandle, port: u16) {
    if let Ok(dir) = app.path().app_data_dir() {
        let _ = save_json(dir.join("last-port.json"), &port);
    }
}

pub fn load(app: &AppHandle) -> Result<Option<Pc>, String> {
    match fs::read(file(app)?) {
        Ok(data) => serde_json::from_slice(&data)
            .map(Some)
            .map_err(|_| "Saved PC settings are unreadable. Save the PC again.".into()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("Cannot read PC settings: {e}")),
    }
}

#[tauri::command]
pub fn get_pc(app: AppHandle) -> Result<PcView, String> {
    Ok(match load(&app)? {
        Some(pc) => PcView {
            host: pc.host.to_string(),
            port: pc.port,
            configured: true,
        },
        None => PcView {
            host: String::new(),
            port: DEFAULT_PORT,
            configured: false,
        },
    })
}

#[tauri::command]
pub async fn save_pc(
    app: AppHandle,
    host: String,
    port: u16,
    secret: String,
) -> Result<(), String> {
    let host: Ipv4Addr = host
        .trim()
        .parse()
        .map_err(|_| "Enter the PC’s Wi-Fi IPv4 address.")?;
    if host.is_unspecified() || host.is_broadcast() || host.is_multicast() || port == 0 {
        return Err("Enter a unicast PC address and a port from 1 to 65535.".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let input = secret.trim();
        let secret = if input.is_empty() {
            load(&app)?
                .filter(|pc| (pc.host, pc.port) == (host, port))
                .ok_or("Enter the setup code from the Windows companion.")?
                .secret
        } else if input.len() == 6 && input.bytes().all(|b| b.is_ascii_digit()) {
            let network = crate::inspect(&app, false, false, None).network_handle;
            crate::client::enroll_phone(SocketAddr::from((host, port)), network, input)?.encode()
        } else {
            Secret::parse(input)
                .map_err(|_| "Enter the six-digit PC setup code or a valid legacy key.")?
                .encode()
        };
        save_json(file(&app)?, &Pc { host, port, secret })
    })
    .await
    .map_err(|_| "The PC setup task stopped unexpectedly.".to_string())?
}

fn save_json(path: PathBuf, data: &impl Serialize) -> Result<(), String> {
    let dir = path.parent().ok_or("Missing app data directory.")?;
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
    serde_json::to_writer(&mut tmp, data).map_err(|e| e.to_string())?;
    tmp.flush().map_err(|e| e.to_string())?;
    tmp.persist(path).map_err(|e| e.to_string())?;
    Ok(())
}
