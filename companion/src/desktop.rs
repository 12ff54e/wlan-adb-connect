use crate::{
    qr_pair::QrView,
    service::{Service, Snapshot},
};
use std::net::SocketAddrV4;
use std::path::PathBuf;
use std::sync::Arc;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, State, Window, WindowEvent};

#[tauri::command]
fn companion_status(window: Window, service: State<'_, Arc<Service>>) -> Result<Snapshot, String> {
    if window.is_visible().map_err(|e| e.to_string())?
        && !window.is_minimized().map_err(|e| e.to_string())?
    {
        Ok(service.snapshot())
    } else {
        Ok(service.status())
    }
}

#[tauri::command]
fn copy_setup_code(service: State<'_, Arc<Service>>) -> Result<(), String> {
    let code = service.code_for_copy()?;
    clipboard_win::set_clipboard_string(&code).map_err(|_| {
        "Windows could not open the clipboard. Try copying the code again.".to_string()
    })
}

#[tauri::command]
fn start_qr_pairing(service: State<'_, Arc<Service>>) -> Result<QrView, String> {
    service.start_qr_pairing()
}

#[tauri::command]
fn cancel_qr_pairing(service: State<'_, Arc<Service>>) -> QrView {
    service.cancel_qr_pairing()
}

#[tauri::command]
fn hide_to_tray(window: Window) -> Result<(), String> {
    window.hide().map_err(|e| e.to_string())
}

fn show_main_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

pub fn run(listen: SocketAddrV4, adb: PathBuf) -> Result<(), String> {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| {
            show_main_window(app)
        }))
        .setup(move |app| {
            let show = MenuItem::with_id(app, "show", "Show companion", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "Quit companion", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show, &quit])?;
            let icon = app
                .default_window_icon()
                .ok_or("Missing companion icon")?
                .clone();
            TrayIconBuilder::with_id("companion")
                .icon(icon)
                .tooltip("Wi-Fi ADB Companion")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id().as_ref() {
                    "show" => show_main_window(app),
                    "quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        show_main_window(tray.app_handle());
                    }
                })
                .build(app)?;
            app.manage(Service::start(listen, adb));
            Ok(())
        })
        .on_window_event(|window, event| match event {
            WindowEvent::CloseRequested { api, .. } => {
                api.prevent_close();
                let _ = window.hide();
            }
            WindowEvent::Resized(_) if window.is_minimized().unwrap_or(false) => {
                let _ = window.hide();
            }
            _ => {}
        })
        .invoke_handler(tauri::generate_handler![
            companion_status,
            copy_setup_code,
            start_qr_pairing,
            cancel_qr_pairing,
            hide_to_tray
        ])
        .run(tauri::generate_context!())
        .map_err(|e| e.to_string())
}
