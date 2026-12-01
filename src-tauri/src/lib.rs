mod client;
mod settings;

use serde::Deserialize;
use tauri::AppHandle;
#[cfg(target_os = "android")]
use tauri::Manager;
use wlan_adb_protocol::{Reply, Request};

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LocalAdb {
    network_handle: Option<u64>,
    pairing_port: Option<u16>,
    connect_port: Option<u16>,
}

#[cfg(target_os = "android")]
struct Wifi(tauri::plugin::PluginHandle<tauri::Wry>);

#[cfg(target_os = "android")]
fn inspect(app: &AppHandle, pairing: bool, connecting: bool) -> LocalAdb {
    app.state::<Wifi>()
        .0
        .run_mobile_plugin(
            "inspect",
            serde_json::json!({
                "pairing": pairing, "connecting": connecting
            }),
        )
        .unwrap_or_default()
}

#[cfg(not(target_os = "android"))]
fn inspect(_: &AppHandle, _: bool, _: bool) -> LocalAdb {
    LocalAdb::default()
}

async fn dispatch(app: AppHandle, mut request: Request) -> Result<Reply, String> {
    request.validate()?;
    tauri::async_runtime::spawn_blocking(move || {
        let pc = settings::load(&app)?.ok_or("Save your PC address and key first.")?;
        let local = match &mut request {
            Request::Connect { port } => {
                let local = inspect(&app, false, port.is_none());
                *port = port.or(local.connect_port);
                local
            }
            Request::Pair {
                port, connect_port, ..
            } => {
                let local = inspect(&app, port.is_none(), connect_port.is_none());
                *port = port.or(local.pairing_port);
                *connect_port = connect_port.or(local.connect_port);
                local
            }
        };
        client::send(&pc, local.network_handle, &request)
    })
    .await
    .map_err(|_| "The connection task stopped unexpectedly.".to_string())?
}

#[tauri::command]
async fn connect_phone(app: AppHandle, port: Option<u16>) -> Result<Reply, String> {
    dispatch(app, Request::Connect { port }).await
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
            connect_phone,
            pair_phone
        ])
        .run(tauri::generate_context!())
        .expect("Wi-Fi ADB could not start");
}
