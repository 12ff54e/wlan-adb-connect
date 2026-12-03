# Wi-Fi ADB

Connect a Windows PC to your Android 11+ phone with one tap. The phone finds its own Wireless debugging port and contacts a saved PC. The PC uses the address it sees on that connection, so changing the phone's Wi-Fi address requires no setup.

Download the arm64 APK and the Windows x64 ZIP from [GitHub Releases](https://github.com/12ff54e/wlan-adb-connect/releases/latest). The ZIP includes ADB. If the phone already has a locally signed development build, Android requires you to uninstall it before installing the first release APK. Uninstalling clears the phone app's saved PC settings.

## Set up once

1. Open `wlan-adb-companion.exe` on the PC. The Windows folder includes `adb.exe` and its DLLs. Keep these files together if you move it. Under **PC listener**, find the address your phone can reach. The default port is `47831`. If Windows asks about the firewall, allow access on the network you use for debugging.
2. Install the APK and open **Wi-Fi ADB → Set up PC** on the phone. Enter the PC address, port and the six digits under **Phone setup code** in the Windows window. Tap **Save PC** before the countdown ends. If Android asks for Nearby devices access, grant it so Wi-Fi ADB can reach your LAN and find the debugging port. You can also grant it from **Allow local discovery** on Android 17 or newer. [Android local-network permission](https://developer.android.com/privacy-and-security/local-network-permission)
3. Enable **Developer options → Wireless debugging** on the phone. If Android already lists this PC under **Paired devices**, tap **Connect** in Wi-Fi ADB.
4. For a new ADB pairing, click **Show pairing QR** in the Windows companion. On the phone, open **Developer options → Wireless debugging → Pair device with QR code** and scan the square on your PC. Keep the pairing screen open until the companion shows the result. It tries to connect as soon as pairing succeeds. [Android wireless debugging](https://developer.android.com/tools/adb#wireless)

If the PC keeps waiting after a scan, show a fresh QR on Windows. On the linked phone, open the **Wi-Fi ADB** app and tap **Pair by QR code** below **Connect**. When it says **Ready to scan**, switch to Android Settings and scan the QR again. A short-lived Android foreground service keeps the helper active while Settings uses the camera. Wi-Fi ADB watches for the pairing port for up to 90 seconds, sends it to the PC, and stops the service.

When the Windows window shows **Phone at … reached this PC**, the helper has contacted the companion. If the phone instead reports **Cannot reach the PC**, verify its saved IPv4 address and port, the Windows firewall rule for the companion, and whether the phone’s Wi-Fi or VPN allows traffic to that address. A USB debugging connection can help diagnose the route.

To pair by typing instead, put Wi-Fi ADB and Android Settings in split screen. Open **Wireless debugging → Pair device with pairing code** and keep the dialog open. In **Wi-Fi ADB → Pair this phone**, enter the six digits from Android and tap **Pair phone**.

If Wireless debugging is off, the app shows a notice with an **Open developer options** button. Turn the switch on and return to Wi-Fi ADB. **Connect** and **Pair this phone** become available automatically.

Next time, leave Wireless debugging enabled and tap **Connect**. A success message includes the endpoint verified by the PC's ADB server. You can then close the phone app and use your normal ADB tools. After restarting Windows, launch the companion again.

## Windows companion

**Show pairing QR** starts a two-minute ADB pairing session. It generates a fresh service name and password on the PC. Android reads them with its Wireless debugging scanner, and the PC pairs with the matching service. Click **Cancel** to discard a waiting code or **New pairing QR** after it expires. ADB pairing works independently of **Phone setup code**, which links the Wi-Fi ADB app to the companion for future one-tap requests. [Android’s QR pairing protocol](https://android.googlesource.com/platform/packages/modules/adb/+/HEAD/docs/dev/adb_wifi.md#pair-with-qr-code)

The window shows whether the PC is listening, which devices ADB sees, their connection states, and the result of the latest phone request. The window and tray menu use pointer controls and ignore keyboard input. Click **Copy code** to put the current six digits on the Windows clipboard. **Hide to tray**, the minimize button, and the window's close button keep the listener running. Click the tray icon or reopen the executable to restore the window. Right-click the tray icon and choose **Quit companion** to stop it.

The window generates a new code every 60 seconds while visible. Each code allows up to five setup attempts across all phones and can link one phone. After a successful setup or five attempts, the next code appears when the countdown ends. Hiding the window lets the last code expire. Open it again to set up another phone.

The setup code lets the phone and PC establish an encrypted channel using SPAKE2 and Noise. The phone saves the PC's 256-bit credential over that channel and uses it for later connections, including when the companion is in the tray. Existing phones keep their saved credentials after an upgrade. Android's **Pair device with pairing code** dialog supplies a separate code for ADB pairing.

## How the ports work

The Android app uses `NsdManager` to resolve `_adb-tls-connect._tcp` and, during pairing, `_adb-tls-pairing._tcp`. It accepts a service only when its resolved address belongs to the phone's Wi-Fi interface. It sends the ports to the PC over a Noise channel authenticated with the saved credential. The companion builds the ADB target from the sender's IPv4 address and only uses PC-side discovery to find a missing port. Android protects the system call that reads the debugging port directly. [Android NSD](https://developer.android.com/reference/android/net/nsd/NsdManager) · [ADB wireless architecture](https://android.googlesource.com/platform/packages/modules/adb/+/HEAD/docs/dev/adb_wifi.md) · [Android ADB service](https://android.googlesource.com/platform/frameworks/base/+/master/services/core/java/com/android/server/adb/AdbService.java)

The phone remembers the last connection port that the PC verified with ADB. On the next tap, it checks whether the phone's local listener still answers the ADB wireless TLS greeting. A match lets the phone supply the port even on networks that filter multicast. If that port changes, the app looks up the new service. The PC can also use an existing, verified ADB connection from the requesting phone to recover the current port.

Both ports can be entered by hand if discovery fails. **Connection port** is the number after the colon beside **IP address & Port** on the main Wireless debugging screen. **Pairing port** appears beside the six-digit code in the pairing dialog. The app gives the values you enter priority. If Android rotates the port on a network that blocks discovery and the PC has no live connection, enter the new connection port once. After a successful connection, clear the field to return to **Automatic**.

With a VPN active, the app first tries the PC through a socket bound to Wi-Fi, then tries Android's default route. Some VPNs require all app traffic to use the tunnel. If the PC address times out, enable LAN access in the VPN or exclude **Wi-Fi ADB** (`dev.wifiadb.phone`) in the VPN's per-app settings and apply the change. Other apps can keep using the VPN. The PC must also be able to reach the phone's Wi-Fi address. Guest Wi-Fi with client isolation can block that connection. [Android VPN routing](https://developer.android.com/develop/connectivity/vpn#bypass-vpn)

## Companion options

```powershell
.\wlan-adb-companion.exe --help
.\wlan-adb-companion.exe --listen 192.168.1.20:47831
.\wlan-adb-companion.exe --adb "C:\Android\platform-tools\adb.exe"
.\wlan-adb-companion.exe --headless
```

The companion uses the copy of ADB beside its executable first. If you remove it, the companion checks a `platform-tools` subfolder, `PATH`, the configured Android SDK and the default Windows SDK location. Use `--adb` to select a specific copy. ADB runs as your current user, so existing PC pairings still work.

Use `--headless` to serve previously linked phones from a terminal. For legacy clients, `--show-key` prints the persistent credential. Windows stores it in `%LOCALAPPDATA%\wlan-adb-connect\companion.key`. The phone stores it in private app data with Android backup disabled.

## Build from source

The **Build apps** GitHub Actions workflow checks both web frontends and builds them into the apps. Pull requests build both native targets. A manual run also signs the APK with the repository's Android release key. To publish, choose **Run workflow** on the default branch and select **Publish**, or push a version tag such as `v0.1.1` that matches both app versions. Releases contain the signed APK and portable Windows ZIP. The workflow verifies symbol stripping in both native binaries.

Install Rust, Cargo's Tauri 2 CLI, JDK 17 or 21, and the Android SDK. Install platforms 37.0 (app) and 36 (Tauri library), Android Build-Tools and an NDK. Set `JAVA_HOME`, `ANDROID_HOME` and `NDK_HOME` to their installation directories. The native project is included in this repository. [Tauri Android prerequisites](https://v2.tauri.app/start/prerequisites/#android)

For the Windows companion, building with the GNU Rust toolchain requires MinGW's `bin` directory on `PATH` so that `windres` can compile the window icon. With the MSVC Rust toolchain, use Visual Studio C++ Build Tools. The Windows UI requires the Microsoft Edge WebView2 Runtime. [Tauri Windows prerequisites](https://v2.tauri.app/start/prerequisites/#windows)

```powershell
rustup target add aarch64-linux-android
cargo install tauri-cli --version "^2" --locked
cargo test --locked
cargo build --locked --release -p wlan-adb-companion
.\scripts\package-windows.ps1 -PlatformTools "$env:ANDROID_HOME\platform-tools"
Set-Location src-tauri
cargo tauri android build --debug --apk --target aarch64
```

The packaging script copies the Windows executable, its loader (when required), ADB, the ADB DLLs and the Platform-Tools notice into `dist`. To use another output folder, pass `-OutputDirectory`. [Android SDK Platform-Tools](https://developer.android.com/tools/releases/platform-tools)

Tauri prints the signed debug APK path under `src-tauri/gen/android/app/build/outputs/apk`. For an x86-64 emulator, also install the `x86_64-linux-android` Rust target and add `x86_64` to the Tauri target list. The frontend ships inside the app and requires no web server or Node build.
