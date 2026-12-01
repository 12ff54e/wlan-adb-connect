package dev.wifiadb.phone

import android.app.Activity
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import org.json.JSONObject
import java.net.InetAddress
import java.util.ArrayDeque

private const val PAIRING = "_adb-tls-pairing._tcp"
private const val CONNECT = "_adb-tls-connect._tcp"
private const val DISCOVERY_MS = 4000L

@InvokeArg
internal class InspectArgs {
    var pairing: Boolean = false
    var connecting: Boolean = false
}

private data class WifiLink(val network: Network, val addresses: Set<InetAddress>)

@TauriPlugin
class WifiPlugin(private val activity: Activity) : Plugin(activity) {
    private val main = Handler(Looper.getMainLooper())
    private var current: Discovery? = null

    @Suppress("DEPRECATION")
    private fun wifiLink(): WifiLink? {
        val cm = activity.getSystemService(ConnectivityManager::class.java) ?: return null
        val active = cm.activeNetwork
        // Prefer the active network when it is Wi-Fi. A VPN may also report TRANSPORT_WIFI.
        val networks = listOfNotNull(active) + cm.allNetworks.toList()
        for (network in networks.distinct()) {
            val caps = cm.getNetworkCapabilities(network) ?: continue
            if (!caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) ||
                !caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)) continue
            val link = cm.getLinkProperties(network) ?: continue
            val addresses = link.linkAddresses.map { it.address }
                .filter { !it.isLoopbackAddress && !it.isAnyLocalAddress }.toSet()
            if (addresses.isNotEmpty()) return WifiLink(network, addresses)
        }
        return null
    }

    @Command
    fun inspect(invoke: Invoke) {
        val args = invoke.parseArgs(InspectArgs::class.java)
        main.post {
            val link = wifiLink()
            val types = mutableSetOf<String>()
            if (args.pairing) types.add(PAIRING)
            if (args.connecting) types.add(CONNECT)

            fun reply(ports: Map<String, Int>) {
                val result = JSObject()
                result.put("networkHandle", link?.network?.networkHandle ?: JSONObject.NULL)
                result.put("pairingPort", ports[PAIRING] ?: JSONObject.NULL)
                result.put("connectPort", ports[CONNECT] ?: JSONObject.NULL)
                invoke.resolve(result)
            }

            val nsd = activity.getSystemService(NsdManager::class.java)
            if (link == null || nsd == null || types.isEmpty()) {
                reply(emptyMap())
            } else if (current != null) {
                invoke.reject("Wireless debugging discovery is already running.")
            } else {
                val discovery = Discovery(nsd, link, types) { ports ->
                    current = null
                    reply(ports)
                }
                current = discovery
                discovery.start()
            }
        }
    }

    @Suppress("DEPRECATION", "OVERRIDE_DEPRECATION")
    override fun onDestroy() {
        current?.finish()
    }

    // All mutable discovery state lives on the main looper. NSD itself is asynchronous.
    private inner class Discovery(
        private val nsd: NsdManager,
        private val link: WifiLink,
        private val types: Set<String>,
        private val complete: (Map<String, Int>) -> Unit,
    ) {
        private val ports = mutableMapOf<String, Int>()
        private val listeners = mutableListOf<NsdManager.DiscoveryListener>()
        private val pending = ArrayDeque<Pair<String, NsdServiceInfo>>()
        private var resolver: NsdManager.ResolveListener? = null
        private var multicast: WifiManager.MulticastLock? = null
        private var finished = false
        private val timeout = Runnable { finish() }

        fun start() {
            main.postDelayed(timeout, DISCOVERY_MS)
            try {
                if (Build.VERSION.SDK_INT < 34) {
                    multicast = activity.applicationContext.getSystemService(WifiManager::class.java)
                        ?.createMulticastLock("wireless-adb-discovery")?.apply { acquire() }
                }
                for (type in types) {
                    val listener = object : NsdManager.DiscoveryListener {
                        override fun onServiceFound(info: NsdServiceInfo) {
                            main.post {
                                if (!finished && type !in ports && pending.size < 64) {
                                    pending.addLast(type to info)
                                    resolveNext()
                                }
                            }
                        }
                        override fun onStartDiscoveryFailed(t: String, error: Int) {}
                        override fun onStopDiscoveryFailed(t: String, error: Int) {}
                        override fun onDiscoveryStarted(t: String) {}
                        override fun onDiscoveryStopped(t: String) {}
                        override fun onServiceLost(info: NsdServiceInfo) {}
                    }
                    if (Build.VERSION.SDK_INT >= 33) {
                        nsd.discoverServices(type, NsdManager.PROTOCOL_DNS_SD, link.network,
                            activity.mainExecutor, listener)
                    } else {
                        nsd.discoverServices(type, NsdManager.PROTOCOL_DNS_SD, listener)
                    }
                    listeners.add(listener)
                }
            } catch (_: RuntimeException) {
                // Discovery is optional; the PC can still resolve the peer's services.
                finish()
            }
        }

        @Suppress("DEPRECATION")
        private fun resolveNext() {
            if (finished || resolver != null) return
            while (pending.isNotEmpty()) {
                val (type, found) = pending.removeFirst()
                if (type in ports) continue
                val listener = object : NsdManager.ResolveListener {
                    override fun onResolveFailed(info: NsdServiceInfo, error: Int) {
                        main.post { resolved(type, null) }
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
            resolver = null
            if (info != null && info.port in 1..65535) {
                val addresses = if (Build.VERSION.SDK_INT >= 34) info.hostAddresses
                    else listOfNotNull(info.host)
                if (addresses.any { it in link.addresses }) ports[type] = info.port
            }
            if (ports.size == types.size) finish() else resolveNext()
        }

        fun finish() {
            if (finished) return
            finished = true
            main.removeCallbacks(timeout)
            for (listener in listeners) runCatching { nsd.stopServiceDiscovery(listener) }
            if (Build.VERSION.SDK_INT >= 34) {
                resolver?.let { runCatching { nsd.stopServiceResolution(it) } }
            }
            multicast?.let { if (it.isHeld) it.release() }
            pending.clear()
            complete(ports)
        }
    }
}
