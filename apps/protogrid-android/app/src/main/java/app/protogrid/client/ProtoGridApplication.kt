package app.protogrid.client

import android.app.Application
import android.os.Build
import android.util.Log
import app.protogrid.client.data.AndroidSettings
import app.protogrid.client.data.BackgroundAccess
import app.protogrid.client.data.ProfileStore
import app.protogrid.client.data.SubscriptionScheduler
import app.protogrid.client.data.SubscriptionWorker
import app.protogrid.client.vpn.TrafficMonitor
import app.protogrid.client.widget.ProtoGridWidget
import io.nekohasekai.libbox.Libbox
import io.nekohasekai.libbox.SetupOptions
import org.json.JSONObject
import java.io.File
import java.net.Inet4Address
import java.net.InetAddress
import java.net.URI

class ProtoGridApplication : Application() {
    override fun onCreate() {
        super.onCreate()
        instance = this
        // The VPN service may be restarted by the system after the process was
        // killed; restore chart history before any UI or widget reads it.
        TrafficMonitor.restore(this)
        // HyperOS drops running apps from the DeviceIdle whitelist. This is the
        // only reliable moment to read the real battery-exemption state: right
        // after the process starts and before the system hides the entry.
        runCatching {
            AndroidSettings(this).batteryOptimizationIgnoredLastKnown =
                BackgroundAccess.batteryOptimizationIgnored(this)
        }.onFailure { Log.w(TAG, "battery status check failed", it) }
        // Resolve subscription hosts before the VPN is up: while the tunnel is
        // active Android resolves through the VPN DNS, which the app (excluded
        // from its own VPN) cannot use. The cached IPv4 keeps the direct
        // subscription attempt working even if the active node is dead.
        Thread {
            runCatching {
                val store = ProfileStore(this)
                val settings = AndroidSettings(this)
                val ips = buildMap {
                    for (subscription in store.subscriptions()) {
                        val host = runCatching { URI(subscription.url).host }
                            .getOrNull()
                            ?.takeIf { it.isNotBlank() }
                            ?: continue
                        val address = runCatching {
                            InetAddress.getAllByName(host).firstOrNull { it is Inet4Address }
                                ?: InetAddress.getByName(host)
                        }.getOrNull() ?: continue
                        put(host, address.hostAddress ?: continue)
                    }
                }
                if (ips.isNotEmpty()) {
                    settings.subscriptionHostIps = ips
                }
            }.onFailure { Log.w(TAG, "subscription host resolve failed", it) }
        }.start()
        setupLibbox()
        SubscriptionWorker.ensureChannel(this)
        // WorkManager persists periodic work across reboots, but re-syncing on
        // start also picks up subscriptions added before the worker existed.
        runCatching { SubscriptionScheduler.sync(this) }
            .onFailure { Log.w(TAG, "subscription scheduling failed", it) }
        // Existing widgets keep the old RemoteViews after an APK update until
        // the next tunnel state change; refresh them once on app start.
        runCatching { ProtoGridWidget.updateAll(this) }
    }

    private fun setupLibbox() {
        val working = File(filesDir, "libbox").apply { mkdirs() }
        val temp = File(cacheDir, "libbox").apply { mkdirs() }
        val options = SetupOptions().apply {
            basePath = filesDir.path
            workingPath = working.path
            tempPath = temp.path
            fixAndroidStack = false
            logMaxLines = 1000
            debug = BuildConfig.DEBUG
            crashReportSource = "ProtoGrid"
            appVersion = BuildConfig.VERSION_CODE.toString()
            appMarketingVersion = BuildConfig.VERSION_NAME
            platformMetadata = JSONObject().apply {
                put("os", "Android ${Build.VERSION.RELEASE}")
                put("sdk", Build.VERSION.SDK_INT)
                put("manufacturer", Build.MANUFACTURER)
                put("model", Build.MODEL)
                put("app", "ProtoGrid")
            }.toString()
        }
        runCatching { Libbox.setup(options) }
            .onFailure { Log.e(TAG, "libbox setup failed", it) }
    }

    companion object {
        private const val TAG = "ProtoGrid"

        lateinit var instance: ProtoGridApplication
            private set
    }
}
