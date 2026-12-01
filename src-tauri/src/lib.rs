mod client;
mod settings;

use serde::Deserialize;
use tauri::AppHandle;
#[cfg(target_os = "android")]
use tauri::{Emitter, Manager};
use wlan_adb_protocol::{Reply, Request};

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LocalAdb {
    network_handle: Option<u64>,
    pairing_port: Option<u16>,
    #[cfg(target_os = "android")]
    pairing_service: Option<String>,
    connect_port: Option<u16>,
}

#[cfg(target_os = "android")]
struct Wifi(tauri::plugin::PluginHandle<tauri::Wry>);

#[cfg(target_os = "android")]
fn inspect(
    app: &AppHandle,
    pairing: bool,
    connecting: bool,
    previous_port: Option<u16>,
) -> LocalAdb {
    app.state::<Wifi>()
        .0
        .run_mobile_plugin(
            "inspect",
            serde_json::json!({
                "pairing": pairing, "connecting": connecting, "previousPort": previous_port
            }),
        )
        .unwrap_or_default()
}

#[cfg(not(target_os = "android"))]
fn inspect(_: &AppHandle, _: bool, _: bool, _: Option<u16>) -> LocalAdb {
    LocalAdb::default()
}

async fn dispatch(app: AppHandle, mut request: Request) -> Result<Reply, String> {
    request.validate()?;
    #[cfg(target_os = "android")]
    if wifi_status(&app, "wirelessDebuggingState")
        .await
        .is_ok_and(|state| state == "disabled")
    {
        return Err("Wireless debugging is off. Turn it on in Developer options.".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let pc = settings::load(&app)?.ok_or("Set up your PC first.")?;
        let previous = settings::last_port(&app);
        let local = match &mut request {
            Request::PrepareQr | Request::QrPort { .. } => inspect(&app, false, false, None),
            Request::Connect { port } => {
                let local = inspect(&app, false, port.is_none(), previous);
                *port = port.or(local.connect_port);
                local
            }
            Request::Pair {
                port, connect_port, ..
            } => {
                let local = inspect(&app, port.is_none(), connect_port.is_none(), previous);
                *port = port.or(local.pairing_port);
                *connect_port = connect_port.or(local.connect_port);
                local
            }
        };
        let reply = client::send(&pc, local.network_handle, &request)?;
        if let Some(port) = reply.connected_port.filter(|p| reply.ok && *p != 0) {
            settings::remember_port(&app, port);
        }
        Ok(reply)
    })
    .await
    .map_err(|_| "The connection task stopped unexpectedly.".to_string())?
}

#[tauri::command]
async fn assist_qr_pairing(app: AppHandle) -> Result<Reply, String> {
    #[cfg(target_os = "android")]
    {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct ForegroundSession {
            session: String,
            network_handle: Option<u64>,
        }
        tauri::async_runtime::spawn_blocking(move || {
            let wifi = app.state::<Wifi>();
            let foreground: ForegroundSession = wifi
                .0
                .run_mobile_plugin("beginQrAssistance", ())
                .map_err(|e| e.to_string())?;
            let result = pair_while_foreground(&app, foreground.network_handle);
            let stopped: Result<(), _> = wifi.0.run_mobile_plugin(
                "endQrAssistance",
                serde_json::json!({ "session": foreground.session }),
            );
            let reply = result?;
            stopped.map_err(|e| e.to_string())?;
            Ok(reply)
        })
        .await
        .map_err(|_| "The QR pairing task stopped unexpectedly.".to_string())?
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = app;
        Err("Open Wi-Fi ADB on your Android phone to find its pairing port.".into())
    }
}

#[cfg(target_os = "android")]
fn pair_while_foreground(app: &AppHandle, network: Option<u64>) -> Result<Reply, String> {
    let pc = settings::load(app)?.ok_or("Set up your PC first.")?;
    // Keep the same PC and Wi-Fi handle while Android Settings has the foreground activity.
    let prepared = client::send(&pc, network, &Request::PrepareQr)
        .map_err(|error| format!("Could not start QR pairing with the saved PC. {error} Check that the updated Windows companion is running."))?;
    if !prepared.ok {
        return Ok(prepared);
    }
    let expected = prepared.qr_service.ok_or(
        "The PC did not send a QR session. Select Show pairing QR in the Windows companion and try again.",
    )?;
    app.emit("qr-scan-ready", ()).map_err(|e| e.to_string())?;
    let local: LocalAdb = app
        .state::<Wifi>()
        .0
        .run_mobile_plugin(
            "inspect",
            serde_json::json!({ "pairing": true, "expectedQrService": expected }),
        )
        .map_err(|e| e.to_string())?;
    match (local.pairing_service, local.pairing_port) {
        (Some(service), Some(port)) if service == expected && port != 0 => {
            client::send(&pc, network, &Request::QrPort { service, port })
        }
        _ => Err("Reached your PC, but Android did not report this QR code’s pairing port on this phone. Check the pairing result on the PC. If it is still waiting, show a fresh QR code and scan it from Wireless debugging in Android Settings.".into()),
    }
}

#[tauri::command]
async fn connect_phone(app: AppHandle, port: Option<u16>) -> Result<Reply, String> {
    dispatch(app, Request::Connect { port }).await
}

#[cfg(target_os = "android")]
async fn wifi_status(app: &AppHandle, method: &str) -> Result<String, String> {
    #[derive(Deserialize)]
    struct Status {
        status: String,
    }
    let reply: Status = app
        .state::<Wifi>()
        .0
        .run_mobile_plugin_async(method, ())
        .await
        .map_err(|e| e.to_string())?;
    Ok(reply.status)
}

#[cfg(not(target_os = "android"))]
async fn wifi_status(_: &AppHandle, method: &str) -> Result<String, String> {
    Ok(match method {
        "wirelessDebuggingState" => "unknown",
        _ => "unneeded",
    }
    .into())
}

#[tauri::command]
async fn get_wireless_debugging_state(app: AppHandle) -> Result<String, String> {
    wifi_status(&app, "wirelessDebuggingState").await
}

#[tauri::command]
async fn open_developer_options(app: AppHandle) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        app.state::<Wifi>()
            .0
            .run_mobile_plugin_async("openDeveloperOptions", ())
            .await
            .map_err(|e| e.to_string())
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = app;
        Err("Open Developer options on your Android phone.".into())
    }
}

#[tauri::command]
async fn get_discovery_permission(app: AppHandle) -> Result<String, String> {
    wifi_status(&app, "discoveryPermission").await
}

#[tauri::command]
async fn request_discovery_permission(app: AppHandle) -> Result<String, String> {
    wifi_status(&app, "requestDiscoveryPermission").await
}

#[tauri::command]
async fn pair_phone(
    app: AppHandle,
    port: Option<u16>,
    connect_port: Option<u16>,
    code: String,
) -> Result<Reply, String> {
    dispatch(
        app,
        Request::Pair {
            port,
            code,
            connect_port,
        },
    )
    .await
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = tauri::Builder::default();
    #[cfg(target_os = "android")]
    let builder = builder.plugin(
        tauri::plugin::Builder::<tauri::Wry>::new("wifi")
            .setup(|app, api| {
                let handle = api.register_android_plugin("dev.wifiadb.phone", "WifiPlugin")?;
                app.manage(Wifi(handle));
                Ok(())
            })
            .build(),
    );
    builder
        .invoke_handler(tauri::generate_handler![
            settings::get_pc,
            settings::save_pc,
            get_discovery_permission,
            request_discovery_permission,
            get_wireless_debugging_state,
            open_developer_options,
            assist_qr_pairing,
            connect_phone,
            pair_phone
        ])
        .run(tauri::generate_context!())
        .expect("Wi-Fi ADB could not start");
}
