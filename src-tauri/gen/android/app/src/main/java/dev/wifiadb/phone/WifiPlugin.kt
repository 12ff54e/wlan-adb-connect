package dev.wifiadb.phone

import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Intent
import android.content.pm.PackageManager
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.ResultReceiver
import android.os.SystemClock
import android.provider.Settings
import android.util.Log
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.Permission
import app.tauri.annotation.PermissionCallback
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import org.json.JSONObject
import java.io.DataInputStream
import java.net.Inet4Address
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.NetworkInterface
import java.net.Socket
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.ArrayDeque
import java.util.UUID
import kotlin.concurrent.thread

private const val PAIRING = "_adb-tls-pairing._tcp"
private const val CONNECT = "_adb-tls-connect._tcp"
private const val DISCOVERY_MS = 4000L
private const val LOCAL_NETWORK = "android.permission.ACCESS_LOCAL_NETWORK"
private const val LOCAL_NETWORK_ALIAS = "localNetwork"

@InvokeArg
internal class InspectArgs {
    var pairing: Boolean = false
    var connecting: Boolean = false
    var previousPort: Int? = null
    var expectedQrService: String? = null
}

@InvokeArg
internal class QrSessionArgs {
    lateinit var session: String
}

private data class WifiLink(val network: Network?, val addresses: Set<InetAddress>)

private fun isLocalQrAddress(address: InetAddress): Boolean {
    if (address.isLoopbackAddress) return true
    if (address.isAnyLocalAddress || address.isMulticastAddress) return false
    return try {
        NetworkInterface.getByInetAddress(address) != null
    } catch (_: java.net.SocketException) {
        false
    } catch (_: SecurityException) {
        false
    }
}

// adbd answers a CNXN greeting with STLS on its wireless debugging listener. A probe
// ends there. The single-use pairing service must be contacted only by the PC.
private const val ADB_CNXN = 0x4e584e43
private const val ADB_STLS = 0x534c5453
private val greeting = run {
    val banner = "host::".toByteArray(Charsets.US_ASCII)
    ByteBuffer.allocate(24 + banner.size).order(ByteOrder.LITTLE_ENDIAN)
        .putInt(ADB_CNXN).putInt(0x01000001).putInt(1024 * 1024)
        .putInt(banner.size).putInt(banner.sumOf { it.toInt() }).putInt(ADB_CNXN.inv())
        .put(banner).array()
}

private fun isWirelessAdb(addresses: List<InetAddress>, port: Int): Boolean {
    val deadline = SystemClock.elapsedRealtime() + 900
    val local = addresses.sortedBy { it !is Inet4Address } + InetAddress.getLoopbackAddress()
    return local.any { address ->
        val remaining = deadline - SystemClock.elapsedRealtime()
        if (remaining <= 0) return@any false
        try {
            Socket().use { socket ->
                socket.connect(InetSocketAddress(address, port), minOf(remaining, 200L).toInt())
                socket.soTimeout = minOf(remaining, 300L).toInt()
                socket.getOutputStream().write(greeting)
                val header = ByteArray(24)
                DataInputStream(socket.getInputStream()).readFully(header)
                val ack = ByteBuffer.wrap(header).order(ByteOrder.LITTLE_ENDIAN)
                ack.int == ADB_STLS && ack.int >= 0x01000000 && ack.int == 0 &&
                    ack.int == 0 && ack.int == 0 && ack.int == ADB_STLS.inv()
            }
        } catch (_: java.io.IOException) {
            false
        } catch (_: SecurityException) {
            false
        }
    }
}

private fun debug(message: String) {
    if (BuildConfig.DEBUG) Log.d("WifiAdbDiscovery", message)
}

@TauriPlugin(
    permissions = [Permission(strings = [LOCAL_NETWORK], alias = LOCAL_NETWORK_ALIAS)],
)
class WifiPlugin(private val activity: Activity) : Plugin(activity) {
    private val main = Handler(Looper.getMainLooper())
    private var current: Discovery? = null
    private var qrSession: String? = null
    private var qrStart: Invoke? = null
    private var qrLink: WifiLink? = null

    @Command
    fun beginQrAssistance(invoke: Invoke) {
        main.post {
            if (qrSession != null) {
                invoke.reject("QR pairing is already running on this phone.")
                return@post
            }
            val token = UUID.randomUUID().toString()
            qrSession = token
            qrStart = invoke
            qrLink = wifiLink()
            val retry = "Android could not keep QR pairing active. Return to Wi-Fi ADB, tap Pair by QR code and wait for the scan instructions."
            val timeout = Runnable { if (qrSession == token && qrStart != null) endQr(token, retry) }
            val ready = object : ResultReceiver(main) {
                override fun onReceiveResult(resultCode: Int, resultData: Bundle?) {
                    main.removeCallbacks(timeout)
                    if (qrSession != token) {
                        QrPairingService.finish(token)
                    } else if (resultCode != Activity.RESULT_OK) {
                        endQr(token, retry)
                    } else {
                        qrStart = null
                        invoke.resolve(JSObject()
                            .put("session", token)
                            .put("networkHandle", qrLink?.network?.networkHandle ?: JSONObject.NULL))
                    }
                }
            }
            try {
                activity.startForegroundService(Intent(activity, QrPairingService::class.java)
                    .putExtra("session", token).putExtra("ready", ready))
                main.postDelayed(timeout, 8_000L)
            } catch (_: RuntimeException) {
                endQr(token, retry)
            }
        }
    }

    private fun endQr(token: String, reason: String) {
        if (qrSession != token) return
        qrSession = null
        qrLink = null
        qrStart?.reject(reason)
        qrStart = null
        QrPairingService.finish(token)
    }

    @Command
    fun endQrAssistance(invoke: Invoke) {
        val args = invoke.parseArgs(QrSessionArgs::class.java)
        main.post {
            endQr(args.session, "QR pairing stopped.")
            invoke.resolve()
        }
    }

    @Command
    fun wirelessDebuggingState(invoke: Invoke) {
        // Android marks this setting readable but omits the key from the public SDK.
        val status = try {
            when (Settings.Global.getString(activity.contentResolver, "adb_wifi_enabled")) {
                "0" -> "disabled"
                "1" -> "enabled"
                else -> "unknown"
            }
        } catch (_: SecurityException) {
            "unknown"
        }
        invoke.resolve(JSObject().put("status", status))
    }

    @Command
    fun openDeveloperOptions(invoke: Invoke) {
        try {
            activity.startActivity(Intent(Settings.ACTION_APPLICATION_DEVELOPMENT_SETTINGS))
            invoke.resolve()
        } catch (_: ActivityNotFoundException) {
            invoke.reject("Open Developer options in Android Settings.")
        } catch (_: SecurityException) {
            invoke.reject("Open Developer options in Android Settings.")
        }
    }

    private fun discoveryStatus(missing: String): String = when {
        Build.VERSION.SDK_INT < 37 -> "unneeded"
        activity.checkSelfPermission(LOCAL_NETWORK) == PackageManager.PERMISSION_GRANTED -> "granted"
        else -> missing
    }

    @Command
    fun discoveryPermission(invoke: Invoke) {
        invoke.resolve(JSObject().put("status", discoveryStatus("prompt")))
    }

    @Command
    fun requestDiscoveryPermission(invoke: Invoke) {
        val status = discoveryStatus("prompt")
        if (status == "prompt") {
            requestPermissionForAlias(LOCAL_NETWORK_ALIAS, invoke, "localNetworkPermissionResult")
        } else {
            invoke.resolve(JSObject().put("status", status))
        }
    }

    @PermissionCallback
    fun localNetworkPermissionResult(invoke: Invoke) {
        invoke.resolve(JSObject().put("status", discoveryStatus("denied")))
    }

    @Suppress("DEPRECATION")
    private fun wifiLink(): WifiLink {
        val cm = activity.getSystemService(ConnectivityManager::class.java)
        if (cm != null) try {
            val networks = listOfNotNull(cm.activeNetwork) + cm.allNetworks.toList()
            for (network in networks.distinct()) {
                val caps = cm.getNetworkCapabilities(network) ?: continue
                if (!caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) ||
                    !caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)) continue
                val link = cm.getLinkProperties(network) ?: continue
                val addresses = link.linkAddresses.map { it.address }
                    .filter { !it.isLoopbackAddress && !it.isAnyLocalAddress }.toSet()
                if (addresses.isNotEmpty()) return WifiLink(network, addresses)
            }
        } catch (e: RuntimeException) {
            debug("Wi-Fi network lookup failed: " + e.javaClass.simpleName)
        }

        // Some VPNs hide the underlying Network. Accept only an unambiguous physical
        // Wi-Fi interface here. Tunnel, mobile, P2P and hotspot interfaces are excluded.
        val wifiName = Regex("(?:wlan|wifi|swlan|wl)[0-9]+")
        val addresses = try {
            val candidates = NetworkInterface.getNetworkInterfaces()?.toList().orEmpty()
                .filter { wifiName.matches(it.name) && it.isUp && !it.isLoopback }
            candidates.singleOrNull()?.inetAddresses?.toList().orEmpty()
                .filter { !it.isLoopbackAddress && !it.isAnyLocalAddress }.toSet()
        } catch (e: Exception) {
            debug("Wi-Fi interface lookup failed: " + e.javaClass.simpleName)
            emptySet()
        }
        debug("No visible Wi-Fi Network handle; local Wi-Fi addresses=" + addresses.size)
        return WifiLink(null, addresses)
    }

    @Command
    fun inspect(invoke: Invoke) {
        val args = invoke.parseArgs(InspectArgs::class.java)
        main.post {
            val link = if (args.expectedQrService != null) qrLink ?: wifiLink() else wifiLink()
            val types = mutableSetOf<String>()
            if (args.pairing) types.add(PAIRING)
            if (args.connecting) types.add(CONNECT)

            fun reply(ports: Map<String, Int>, pairingService: String? = null) {
                val result = JSObject()
                result.put("networkHandle", link.network?.networkHandle ?: JSONObject.NULL)
                result.put("pairingPort", ports[PAIRING] ?: JSONObject.NULL)
                result.put("pairingService", pairingService ?: JSONObject.NULL)
                result.put("connectPort", ports[CONNECT] ?: JSONObject.NULL)
                invoke.resolve(result)
            }

            val nsd = activity.getSystemService(NsdManager::class.java)
            if (types.isEmpty()) {
                reply(emptyMap())
            } else if (current != null) {
                invoke.reject("Wireless debugging discovery is already running.")
            } else {
                val previous = args.previousPort?.takeIf { args.connecting && it in 1..65535 }
                val discovery = Discovery(nsd, link, types, previous, args.expectedQrService) { ports, name ->
                    current = null
                    reply(ports, name)
                }
                current = discovery
                discovery.start()
            }
        }
    }

    @Suppress("DEPRECATION", "OVERRIDE_DEPRECATION")
    override fun onDestroy() {
        current?.finish()
        qrSession?.let { endQr(it, "QR pairing stopped when Wi-Fi ADB closed.") }
    }

    // All mutable discovery state lives on the main looper. NSD itself is asynchronous.
    private inner class Discovery(
        private val nsd: NsdManager?,
        private val link: WifiLink,
        private val types: Set<String>,
        private val previous: Int?,
        private val expectedQrService: String?,
        private val complete: (Map<String, Int>, String?) -> Unit,
    ) {
        private val qrPairing = expectedQrService != null
        private var pairingService: String? = null
        private val ports = mutableMapOf<String, Int>()
        private val listeners = mutableListOf<NsdManager.DiscoveryListener>()
        private val pending = ArrayDeque<Pair<String, NsdServiceInfo>>()
        private val retried = mutableSetOf<String>()
        private var resolver: NsdManager.ResolveListener? = null
        private var multicast: WifiManager.MulticastLock? = null
        private var finished = false
        private var seenCount = 0
        private var resolveFailures = 0
        private var staleCount = 0
        private val timeout = Runnable { finish() }
        private val broaden = Runnable {
            if (!finished) {
                debug("Checking remaining services with unscoped NSD")
                discover(null)
            }
        }

        fun start() {
            // QR discovery can start before the user opens Settings and scans the PC screen.
            main.postDelayed(timeout, if (qrPairing) 90_000L else DISCOVERY_MS)
            if (previous == null) {
                startDiscovery()
            } else {
                thread(name = "verify-last-adb-port") {
                    val valid = isWirelessAdb(link.addresses.toList(), previous)
                    main.post {
                        if (!finished) {
                            debug("Previous connection port answered ADB TLS: " + valid)
                            if (valid) ports[CONNECT] = previous
                            startDiscovery()
                        }
                    }
                }
            }
        }

        private fun startDiscovery() {
            if (ports.size == types.size || nsd == null || (!qrPairing && link.addresses.isEmpty())) {
                if (ports.size < types.size) debug("NSD unavailable or no verifiable Wi-Fi addresses")
                finish()
                return
            }
            val network = if (Build.VERSION.SDK_INT >= 33) link.network else null
            if (network != null) main.postDelayed(broaden, 1500)
            discover(network)
        }

        private fun discover(network: Network?) {
            val nsd = nsd ?: return
            try {
                // During a QR scan Settings is in front. Android only manages
                // multicast reception automatically for foreground apps.
                if ((qrPairing || Build.VERSION.SDK_INT < 34) && multicast == null) {
                    multicast = activity.applicationContext.getSystemService(WifiManager::class.java)
                        ?.createMulticastLock("wireless-adb-discovery")?.apply { acquire() }
                }
                for (type in types - ports.keys) {
                    val listener = object : NsdManager.DiscoveryListener {
                        override fun onServiceFound(info: NsdServiceInfo) {
                            main.post {
                                if (!finished && type !in ports && pending.size < 64 &&
                                    (!qrPairing || info.serviceName == expectedQrService)) {
                                    seenCount++
                                    pending.addLast(type to info)
                                    resolveNext()
                                }
                            }
                        }
                        override fun onStartDiscoveryFailed(t: String, error: Int) {
                            debug("NSD start failed, error " + error)
                        }
                        override fun onStopDiscoveryFailed(t: String, error: Int) {}
                        override fun onDiscoveryStarted(t: String) {}
                        override fun onDiscoveryStopped(t: String) {}
                        override fun onServiceLost(info: NsdServiceInfo) {}
                    }
                    if (network != null && Build.VERSION.SDK_INT >= 33) {
                        nsd.discoverServices(type, NsdManager.PROTOCOL_DNS_SD, network,
                            activity.mainExecutor, listener)
                    } else {
                        nsd.discoverServices(type, NsdManager.PROTOCOL_DNS_SD, listener)
                    }
                    listeners.add(listener)
                }
            } catch (e: RuntimeException) {
                // Discovery is optional; the PC can still resolve the peer's services.
                debug("NSD discovery failed: " + e.javaClass.simpleName)
                if (network == null && listeners.isEmpty()) finish()
            }
        }

        @Suppress("DEPRECATION")
        private fun resolveNext() {
            val nsd = nsd ?: return
            if (finished || resolver != null) return
            while (pending.isNotEmpty()) {
                val (type, found) = pending.removeFirst()
                if (type in ports) continue
                val listener = object : NsdManager.ResolveListener {
                    override fun onResolveFailed(info: NsdServiceInfo, error: Int) {
                        main.post {
                            resolveFailures++
                            resolved(type, null)
                        }
                    }
                    override fun onServiceResolved(info: NsdServiceInfo) {
                        main.post { resolved(type, info) }
                    }
                }
                resolver = listener
                try {
                    // Older Android versions support only one outstanding resolve operation.
                    nsd.resolveService(found, listener)
                    return
                } catch (_: RuntimeException) {
                    resolver = null
                }
            }
        }

        @Suppress("DEPRECATION")
        private fun resolved(type: String, info: NsdServiceInfo?) {
            if (finished) return
            if (info != null && info.port in 1..65535 &&
                (!qrPairing || info.serviceName == expectedQrService)) {
                val addresses = if (Build.VERSION.SDK_INT >= 34) info.hostAddresses
                    else listOfNotNull(info.host)
                val local = addresses.filter { it in link.addresses || (qrPairing && isLocalQrAddress(it)) }
                if (local.isNotEmpty()) {
                    if (type == CONNECT) {
                        thread(name = "verify-adb-port") {
                            val open = isWirelessAdb(local, info.port)
                            main.post {
                                if (!finished && !open && retried.add(info.serviceName)) {
                                    staleCount++
                                    main.postDelayed({
                                        if (!finished && type !in ports) {
                                            pending.addLast(type to info)
                                            resolveNext()
                                        }
                                    }, 500)
                                }
                                candidateFinished(type, info.port.takeIf { open })
                            }
                        }
                        return
                    }
                    pairingService = info.serviceName
                    candidateFinished(type, info.port)
                    return
                }
            }
            candidateFinished(type, null)
        }

        private fun candidateFinished(type: String, port: Int?) {
            if (finished) return
            resolver = null
            if (port != null) ports[type] = port
            if (ports.size == types.size) finish() else resolveNext()
        }

        fun finish() {
            if (finished) return
            finished = true
            main.removeCallbacks(timeout)
            main.removeCallbacks(broaden)
            debug("Discovery ended: found=" + seenCount + " resolve failures=" + resolveFailures +
                " stale=" + staleCount + " pairing=" + (PAIRING in ports) +
                " connect=" + (CONNECT in ports))
            for (listener in listeners) runCatching { nsd?.stopServiceDiscovery(listener) }
            if (Build.VERSION.SDK_INT >= 34) {
                resolver?.let { runCatching { nsd?.stopServiceResolution(it) } }
            }
            multicast?.let { if (it.isHeld) it.release() }
            pending.clear()
            complete(ports, pairingService)
        }
    }
}
