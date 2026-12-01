# Wi-Fi ADB

Connect a Windows PC to your Android 11+ phone with one tap. The phone finds its own Wireless debugging port and contacts a saved PC. The PC uses the address it sees on that connection, so changing the phone's Wi-Fi address requires no setup.

## Set up once

1. Install Android SDK Platform-Tools on the PC. Run `wlan-adb-companion.exe` and keep it running. The companion prints a suggested PC address and the setup key on first use. If the PC has several adapters, use the IPv4 address the phone can reach. The default companion port is `47831`. If Windows asks about the firewall, allow access on the network you use for debugging. [Android SDK Platform-Tools](https://developer.android.com/tools/releases/platform-tools)
2. Install the APK on the phone. Open **Wi-Fi ADB → Set up PC** and save the PC address, companion port and 43-character key. To display the key again, run `wlan-adb-companion.exe --show-key`. On Android 17 or newer, tap **Allow local discovery** and grant Android's Nearby devices permission so the app can find the port and reach your LAN. [Android local-network permission](https://developer.android.com/privacy-and-security/local-network-permission)
3. Enable **Developer options → Wireless debugging** on the phone. If Android already lists this PC under **Paired devices**, tap **Connect** in Wi-Fi ADB.
4. For a new pairing, put Wi-Fi ADB and Android Settings in split screen first. In Settings, open **Wireless debugging → Pair device with pairing code** and keep the dialog open. In Wi-Fi ADB, tap **Pair this phone**, enter the six digits and tap **Pair phone**. The PC pairs and then tries to connect. [Android wireless debugging](https://developer.android.com/tools/adb#wireless)

If Wireless debugging is off, the app shows a notice with an **Open developer options** button. Turn the switch on and return to Wi-Fi ADB. **Connect** and **Pair this phone** become available automatically.

Next time, leave Wireless debugging enabled and tap **Connect**. A success message includes the endpoint verified by the PC's ADB server. You can then close the phone app and use your normal ADB tools. After restarting Windows, launch the companion again.

## How the ports work

The Android app uses `NsdManager` to resolve `_adb-tls-connect._tcp` and, during pairing, `_adb-tls-pairing._tcp`. It accepts a service only when its resolved address belongs to the phone's Wi-Fi interface. It sends the ports to the PC over a Noise channel authenticated with the setup key. The companion builds the ADB target from the sender's IPv4 address and only uses PC-side discovery to find a missing port. Android protects the system call that reads the debugging port directly. [Android NSD](https://developer.android.com/reference/android/net/nsd/NsdManager) · [ADB wireless architecture](https://android.googlesource.com/platform/packages/modules/adb/+/HEAD/docs/dev/adb_wifi.md) · [Android ADB service](https://android.googlesource.com/platform/frameworks/base/+/master/services/core/java/com/android/server/adb/AdbService.java)

The phone remembers the last connection port that the PC verified with ADB. On the next tap, it checks whether the phone's local listener still answers the ADB wireless TLS greeting. A match lets the phone supply the port even on networks that filter multicast. If that port changes, the app looks up the new service. The PC can also use an existing, verified ADB connection from the requesting phone to recover the current port.

Both ports can be entered by hand if discovery fails. **Connection port** is the number after the colon beside **IP address & Port** on the main Wireless debugging screen. **Pairing port** appears beside the six-digit code in the pairing dialog. The app gives the values you enter priority. If Android rotates the port on a network that blocks discovery and the PC has no live connection, enter the new connection port once. After a successful connection, clear the field to return to **Automatic**.

With a VPN active, the app first tries the PC through a socket bound to Wi-Fi, then tries Android's default route. The PC must also be able to connect back to the phone's Wi-Fi address. If the VPN blocks LAN traffic, enable its LAN-access option or use a network policy that permits local debugging. Guest Wi-Fi with client isolation can also block the return connection. [Android VPN routing](https://developer.android.com/develop/connectivity/vpn#bypass-vpn)

## Companion options

```powershell
.\wlan-adb-companion.exe --help
.\wlan-adb-companion.exe --listen 192.168.1.20:47831
.\wlan-adb-companion.exe --adb "C:\Android\platform-tools\adb.exe"
```

The companion looks for ADB on `PATH`, in the configured Android SDK, beside its executable, and in the default Windows SDK location. It runs ADB as your current user, so your existing PC pairings still work. The setup key is stored in `%LOCALAPPDATA%\wlan-adb-connect\companion.key` on the PC and in private app data on the phone. Android backup is disabled for this app.

## Build from source

Install Rust, Cargo's Tauri 2 CLI, JDK 17 or 21, and the Android SDK. Install platforms 37.0 (app) and 36 (Tauri library), Android Build-Tools and an NDK. Set `JAVA_HOME`, `ANDROID_HOME` and `NDK_HOME` to their installation directories. The native project is included in this repository. [Tauri Android prerequisites](https://v2.tauri.app/start/prerequisites/#android)

```powershell
rustup target add aarch64-linux-android
cargo install tauri-cli --version "^2" --locked
cargo test --locked
cargo build --locked --release -p wlan-adb-companion
cargo tauri android build --debug --apk --target aarch64
```

The Windows executable is in `target/release`. Tauri prints the signed debug APK path under `src-tauri/gen/android/app/build/outputs/apk`. For an x86-64 emulator, also install the `x86_64-linux-android` Rust target and add `x86_64` to the Tauri target list. The frontend ships inside the app and requires no web server or Node build.
