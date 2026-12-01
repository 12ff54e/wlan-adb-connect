#![cfg_attr(windows, windows_subsystem = "windows")]

mod adb;
#[cfg(windows)]
mod desktop;
mod key;
mod qr_pair;
mod service;
mod setup_codes;

use std::env;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::PathBuf;
use std::process::ExitCode;
use wlan_adb_protocol::DEFAULT_PORT;

struct Options {
    listen: SocketAddrV4,
    adb: PathBuf,
    headless: bool,
    show_key: bool,
}

fn options() -> Result<Option<Options>, String> {
    let mut options = Options {
        listen: SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, DEFAULT_PORT),
        adb: service::default_adb(),
        headless: !cfg!(windows),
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
                println!("wlan-adb-companion [--listen <IPv4:port>] [--adb <path>] [--headless] [--show-key]\n\n\
                    Open the Windows companion to view phones and copy a one-minute setup code.\n\
                    --listen    Bind to a local IPv4 address and port (default 0.0.0.0:{DEFAULT_PORT}).\n\
                    --adb       Path to adb.exe from Android SDK Platform-Tools.\n\
                    --headless  Run the companion in a terminal.\n\
                    --show-key  Print the legacy persistent setup key and exit.");
                return Ok(None);
            }
            Some("--listen") => {
                options.listen = value()?
                    .to_str()
                    .and_then(|s| s.parse().ok())
                    .filter(|addr: &SocketAddrV4| addr.port() != 0)
                    .ok_or("Use an IPv4 address and a port from 1 through 65535 for --listen.")?;
            }
            Some("--adb") => options.adb = value()?.into(),
            Some("--headless") => options.headless = true,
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

#[cfg(windows)]
fn attach_console() {
    use windows_sys::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
    // The GUI subsystem stays console-free when started from Explorer.
    unsafe {
        AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

fn run() -> Result<(), String> {
    #[cfg(windows)]
    if env::args_os().len() > 1 {
        attach_console();
    }
    let Some(options) = options()? else {
        return Ok(());
    };
    if options.show_key {
        println!("PC setup key: {}", key::load()?.0.encode());
        return Ok(());
    }
    #[cfg(windows)]
    if !options.headless {
        return desktop::run(options.listen, options.adb);
    }
    println!("Using ADB at {}", options.adb.display());
    let service = service::Service::start(options.listen, options.adb);
    service.wait_for_listener()?;
    let status = service.status();
    println!("{}", status.listener_message);
    for address in status.addresses {
        println!("PC address: {address}");
    }
    loop {
        std::thread::park();
    }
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
