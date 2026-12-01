package dev.wifiadb.phone

import android.app.Activity
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.Service
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.ResultReceiver

// The user scans in Android Settings while this app is sending the pairing port to the PC.
class QrPairingService : Service() {
    companion object {
        private const val CHANNEL = "wireless-adb-pairing"
        private const val NOTIFICATION = 1
        private const val MAX_DURATION_MS = 105_000L
        private var running: QrPairingService? = null

        // The plugin and service share a process. An old request must not stop a new one.
        fun finish(session: String) {
            running?.takeIf { it.session == session }?.stop()
        }
    }

    private val main = Handler(Looper.getMainLooper())
    private val deadline = Runnable { stop() }
    private var session: String? = null

    override fun onBind(intent: Intent?): IBinder? = null

    @Suppress("DEPRECATION")
    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val token = intent?.getStringExtra("session")
        val ready = intent?.getParcelableExtra<ResultReceiver>("ready")
        if (token == null || ready == null || session != null) {
            ready?.send(Activity.RESULT_CANCELED, null)
            if (session == null) stopSelf(startId)
            return START_NOT_STICKY
        }
        try {
            getSystemService(NotificationManager::class.java).createNotificationChannel(
                NotificationChannel(CHANNEL, "Wireless debugging pairing", NotificationManager.IMPORTANCE_LOW)
            )
            val notification = Notification.Builder(this, CHANNEL)
                .setSmallIcon(android.R.drawable.stat_notify_sync)
                .setContentTitle("Pairing with your PC")
                .setContentText("Wi-Fi ADB is finding this phone’s wireless debugging port.")
                .setOngoing(true)
                .setOnlyAlertOnce(true)
                .build()
            startForeground(NOTIFICATION, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE)
        } catch (_: RuntimeException) {
            ready.send(Activity.RESULT_CANCELED, null)
            stopSelf(startId)
            return START_NOT_STICKY
        }
        session = token
        running = this
        main.postDelayed(deadline, MAX_DURATION_MS)
        ready.send(Activity.RESULT_OK, null)
        return START_NOT_STICKY
    }

    private fun stop() {
        main.removeCallbacks(deadline)
        session = null
        if (running === this) running = null
        stopForeground(STOP_FOREGROUND_REMOVE)
        stopSelf()
    }

    override fun onDestroy() {
        if (running === this) running = null
        main.removeCallbacks(deadline)
        super.onDestroy()
    }
}
