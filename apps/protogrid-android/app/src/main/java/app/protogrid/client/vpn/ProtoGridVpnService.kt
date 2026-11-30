package app.protogrid.client.vpn

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.net.VpnService
import android.os.Build
import android.os.ParcelFileDescriptor
import android.system.OsConstants
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import app.protogrid.client.MainActivity
import app.protogrid.client.R
import app.protogrid.client.core.CoreBridge
import app.protogrid.client.data.AndroidSettings
import app.protogrid.client.data.BackgroundAccess
import app.protogrid.client.data.PerAppMode
import app.protogrid.client.data.ProfileStore
import app.protogrid.client.data.RULESET_PROXY_PORT
import java.io.File
import java.io.FileOutputStream
import io.nekohasekai.libbox.BridgeOptions
import io.nekohasekai.libbox.BridgeSession
import io.nekohasekai.libbox.CommandServer
import io.nekohasekai.libbox.CommandServerHandler
import io.nekohasekai.libbox.ConnectionOwner
import io.nekohasekai.libbox.InterfaceUpdateListener
import io.nekohasekai.libbox.Libbox
import io.nekohasekai.libbox.LocalDNSTransport
import io.nekohasekai.libbox.NeighborUpdateListener
import io.nekohasekai.libbox.NetworkInterfaceIterator
import io.nekohasekai.libbox.Notification as LibboxNotification
import io.nekohasekai.libbox.OverrideOptions
import io.nekohasekai.libbox.PlatformInterface
import io.nekohasekai.libbox.PlatformUser
import io.nekohasekai.libbox.RoutePrefixIterator
import io.nekohasekai.libbox.ShellSession
import io.nekohasekai.libbox.StringIterator
import io.nekohasekai.libbox.SystemProxyStatus
import io.nekohasekai.libbox.TunOptions
import io.nekohasekai.libbox.WIFIState
import io.nekohasekai.libbox.NetworkInterface as LibboxNetworkInterface
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import org.json.JSONObject
import java.net.Inet6Address
import java.net.InterfaceAddress
import java.net.NetworkInterface as JavaNetworkInterface
import java.util.Locale
import java.util.UUID
import app.protogrid.client.widget.ProtoGridWidget

class ProtoGridVpnService :
    VpnService(),
    PlatformInterface,
    CommandServerHandler {

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val store by lazy { ProfileStore(this) }

    @Volatile
    private var stopping = false

    @Volatile
    private var starting = false

    private var commandServer: CommandServer? = null
    private var tunFd: ParcelFileDescriptor? = null
    private var clashApiSecret: String = ""
    private var notificationJob: Job? = null
    private var widgetJob: Job? = null
    private var failoverJob: Job? = null

    override fun onCreate() {
        super.onCreate()
        createNotificationChannel()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_STOP -> {
                // With the system's "Always-on VPN" enabled the system owns the
                // connection: a manual stop would only trigger a reconnect.
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q && isAlwaysOn()) {
                    VpnState.setNotice(
                        getString(R.string.notice_always_on_stop, getString(R.string.app_name)),
                    )
                    updateNotification(getString(R.string.notification_always_on))
                    return START_STICKY
                }
                stopTunnel()
                return START_NOT_STICKY
            }
            ACTION_REFRESH_NOTIFICATION -> {
                applyNotificationSettings()
                return START_NOT_STICKY
            }
        }

        val force = intent?.action == ACTION_RECONNECT
        stopping = false
        VpnState.setNotice(null)
        startForegroundNotification(getString(R.string.notification_connecting))
        refreshAlwaysOnState()
        try {
            ensureCommandServer()
        } catch (error: Throwable) {
            fail(error.message ?: error.toString())
            return START_NOT_STICKY
        }
        scope.launch { startTunnel(force = force) }
        return START_STICKY
    }

    override fun onDestroy() {
        scope.cancel()
        TrafficMonitor.stop()
        closeEngine()
        DefaultNetworkMonitor.stop(this)
        if (VpnState.status.value != VpnStatus.Error) {
            VpnState.update(VpnStatus.Stopped)
        }
        super.onDestroy()
    }

    override fun onRevoke() {
        stopTunnel()
    }

    private fun ensureCommandServer() {
        if (commandServer != null) return
        val server = CommandServer(this, this)
        server.start()
        commandServer = server
    }

    private suspend fun startTunnel(force: Boolean = false) {
        if (stopping) return
        // BootReceiver and the system's always-on VPN can both start us at
        // boot. Only one tunnel may own the TUN descriptor.
        if (!force && (starting ||
                (VpnState.status.value == VpnStatus.Connected && tunFd != null))) {
            return
        }
        starting = true
        VpnState.setNotice(null)
        try {
            VpnState.update(VpnStatus.Connecting)
            updateNotification(getString(R.string.notification_connecting))
            ProtoGridWidget.updateAll(this)

            val profiles = store.profiles()
            if (profiles.isEmpty()) {
                fail("Сначала добавьте сервер")
                return
            }
            val activeId = store.activeId()
                ?.takeIf { id -> profiles.any { it.id == id } }
                ?: profiles.first().id.also { store.setActive(it) }

            val settings = AndroidSettings(this@ProtoGridVpnService)
            // Full-сборка несёт список РКН в assets; lite его не содержит и
            // докачает через туннель после подключения.
            seedBundledRuleset(settings)
            runCatching {
                CoreBridge.prepareRuleSets(
                    settings.routingJson(),
                    settings.rulesetDir.absolutePath,
                    RULE_SET_MAX_AGE_SECONDS,
                )
            }.onFailure { Log.w(TAG, "GeoIP/GeoSite cache prepare failed", it) }
            clashApiSecret = UUID.randomUUID().toString().replace("-", "")
            val config = CoreBridge.buildConfig(
                store.serversJson(),
                activeId,
                settings.routingJson(),
                clashApiSecret,
            )
            val configJson = JSONObject(config)
            val error = configJson.optString("error")
            if (error.isNotBlank()) {
                fail(error)
                return
            }

            // Keep a core log next to the app's external files so a failed
            // connection can be diagnosed over adb without a debug build.
            configJson.optJSONObject("log")?.apply {
                put("level", "info")
                getExternalFilesDir(null)?.let { dir ->
                    put("output", java.io.File(dir, "core.log").absolutePath)
                }
            }

            val server = commandServer ?: error("libbox не инициализирован")
            server.startOrReloadService(configJson.toString(), perAppOptions(settings))

            VpnState.update(VpnStatus.Connected)
            TrafficMonitor.start(scope, clashApiSecret)
            startFailoverWatch()
            // Наборы правил докачиваем только через туннель: приложение исключено
            // из своего VPN, поэтому идём через локальный SOCKS ядра. Набор
            // применится при следующем подключении.
            scope.launch {
                delay(RULESET_REFRESH_DELAY_MS)
                runCatching {
                    CoreBridge.prepareRuleSets(
                        settings.routingJson("http://127.0.0.1:$RULESET_PROXY_PORT"),
                        settings.rulesetDir.absolutePath,
                        RULE_SET_MAX_AGE_SECONDS,
                    )
                }.onSuccess { Log.i(TAG, "rulesets: $it") }
                    .onFailure { Log.w(TAG, "ruleset refresh failed", it) }
            }
            updateNotification(getString(R.string.notification_connected))
            startNotificationUpdates()
            startWidgetUpdates()
        } catch (error: Throwable) {
            fail(error.message ?: error.toString())
        } finally {
            starting = false
        }
    }

    /**
     * Watchdog mirroring the desktop client: probe the tunnel, and when the
     * node stops carrying traffic rotate to the next saved server. Before
     * reporting "no candidates" the subscription is re-read once — providers
     * move endpoints, and a client that keeps dialling a replaced link reports
     * every node as dead while the subscription already has working ones.
     */
    private fun startFailoverWatch() {
        if (!AndroidSettings(this).autoFailover) {
            failoverJob?.cancel()
            failoverJob = null
            return
        }
        if (failoverJob?.isActive == true) return
        failoverJob = scope.launch { failoverLoop() }
    }

    private suspend fun failoverLoop() {
        var deadRuns = 0
        var degradedRuns = 0
        val failedAt = mutableMapOf<String, Long>()
        var lastSwitchAt = 0L
        var lastRefreshAt = 0L
        while (currentCoroutineContext().isActive) {
            delay(FailoverController.PROBE_INTERVAL_MS)
            // Reconnects and manual restarts pass through "Connecting": wait
            // them out instead of ending the watch (only stopTunnel cancels).
            if (VpnState.status.value != VpnStatus.Connected) {
                deadRuns = 0
                degradedRuns = 0
                continue
            }
            val activeId = store.activeId() ?: continue
            val profiles = store.profiles()
            val current = profiles.firstOrNull { it.id == activeId } ?: continue
            if (FailoverController.probeTunnel()) {
                deadRuns = 0
                degradedRuns = 0
                failedAt.remove(activeId)
                continue
            }
            val endpointAlive = FailoverController.endpointAlive(current)
            if (endpointAlive) degradedRuns += 1 else deadRuns += 1
            val needed = if (endpointAlive) {
                FailoverController.DEGRADED_FAILURES
            } else {
                FailoverController.DEAD_FAILURES
            }
            val runs = if (endpointAlive) degradedRuns else deadRuns
            if (runs < needed) continue
            val now = System.currentTimeMillis()
            val gap = if (endpointAlive) {
                FailoverController.DEGRADED_MIN_GAP_MS
            } else {
                FailoverController.DEAD_MIN_GAP_MS
            }
            if (now - lastSwitchAt < gap) continue
            failedAt[activeId] = now
            var next = FailoverController.nextProfile(profiles, activeId, failedAt, now)
            var refreshed = false
            if (next == null && now - lastRefreshAt >= FailoverController.REFRESH_MIN_GAP_MS) {
                lastRefreshAt = now
                VpnState.setNotice("Узел «${current.name}» не отвечает — перечитываю подписку")
                val before = profiles.associate { it.id to it.endpoint }
                refreshed = refreshSubscriptions()
                val after = store.profiles()
                // Second pass over the refreshed list: links the provider just
                // replaced get a fresh chance instead of inheriting the cooldown.
                FailoverController.changedProfiles(before, after).forEach { failedAt.remove(it) }
                next = FailoverController.nextProfile(after, activeId, failedAt, now)
            }
            if (next == null) {
                val why = if (endpointAlive) "не пропускает трафик" else "не отвечает"
                val tail = if (refreshed) "" else " (подписка не обновилась)"
                VpnState.setNotice("Узел «${current.name}» $why, запасных узлов нет$tail")
                Log.w(TAG, "failover: no candidates after ${current.endpoint}, refreshed=$refreshed")
                return
            }
            deadRuns = 0
            degradedRuns = 0
            lastSwitchAt = System.currentTimeMillis()
            store.setActive(next.id)
            Log.i(TAG, "failover: ${current.endpoint} -> ${next.endpoint}")
            startTunnel(force = true)
            VpnState.setNotice(
                if (endpointAlive) {
                    "Узел «${current.name}» не пропускает трафик — переключился на «${next.name}»"
                } else {
                    "Узел «${current.name}» не отвечает — переключился на «${next.name}»"
                },
            )
        }
    }

    /** Re-downloads every subscription that allows it; true if any succeeded. */
    private fun refreshSubscriptions(): Boolean {
        var refreshed = false
        for (sub in store.subscriptions()) {
            if (!sub.autoUpdate || sub.url.isBlank()) continue
            val result = runCatching { store.refreshSubscription(sub.id) }.getOrNull() ?: continue
            if (result.errors.isEmpty()) refreshed = true
            Log.i(TAG, "failover refresh ${sub.name}: +${result.added}, errors=${result.errors.size}")
        }
        return refreshed
    }

    /// Копирует вшитый список РКН из assets в каталог наборов (если он там есть).
    private fun seedBundledRuleset(settings: AndroidSettings) {
        val dir = settings.rulesetDir
        val target = File(dir, "geosite-rkn-ru.srs")
        if (target.length() > 0L) return
        if (!dir.exists() && !dir.mkdirs()) return
        runCatching {
            assets.open("rulesets/geosite-rkn-ru.srs").use { input ->
                val tmp = File(dir, "geosite-rkn-ru.srs.tmp")
                FileOutputStream(tmp).use { output -> input.copyTo(output) }
                if (!tmp.renameTo(target)) tmp.delete()
            }
            Log.i(TAG, "bundled ruleset seeded: ${target.length()} bytes")
        }.onFailure {
            // Lite-сборка: файла нет, это ожидаемо — набор придёт через туннель.
            Log.i(TAG, "no bundled ruleset (lite build): ${it.message}")
        }
    }

    private fun perAppOptions(settings: AndroidSettings): OverrideOptions {
        val options = OverrideOptions()
        val selected = settings.perAppPackages
        when (settings.perAppMode) {
            PerAppMode.Include -> if (selected.isNotEmpty()) {
                options.setIncludePackage(
                    LibboxStrings(selected.iterator()),
                )
            }

            PerAppMode.Exclude -> if (selected.isNotEmpty()) {
                options.setExcludePackage(
                    LibboxStrings((selected - packageName).iterator()),
                )
            }

            PerAppMode.All -> Unit
        }
        return options
    }

    private fun fail(message: String) {
        Log.e(TAG, message)
        VpnState.setNotice(null)
        VpnState.update(VpnStatus.Error, message)
        stopTunnel()
    }

    private fun stopTunnel() {
        if (stopping) return
        stopping = true
        VpnState.setNotice(null)
        failoverJob?.cancel()
        failoverJob = null
        notificationJob?.cancel()
        notificationJob = null
        widgetJob?.cancel()
        widgetJob = null
        TrafficMonitor.stop()
        closeEngine()
        DefaultNetworkMonitor.stop(this)
        stopForeground(STOP_FOREGROUND_REMOVE)
        stopSelf()
        if (VpnState.status.value != VpnStatus.Error) {
            VpnState.update(VpnStatus.Stopped)
        }
        ProtoGridWidget.updateAll(this)
    }

    private fun closeEngine() {
        notificationJob?.cancel()
        notificationJob = null
        widgetJob?.cancel()
        widgetJob = null
        runCatching { commandServer?.closeService() }
            .onFailure { Log.w(TAG, "closeService failed", it) }
        runCatching { commandServer?.close() }
            .onFailure { Log.w(TAG, "close command server failed", it) }
        commandServer = null
        runCatching { tunFd?.close() }
        tunFd = null
    }

    /**
     * Android has no public API to read the always-on VPN setting from an
     * Activity. Inside VpnService isAlwaysOn() is public from API 29; on older
     * versions the secure setting is still readable.
     */
    private fun refreshAlwaysOnState() {
        val enabled = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            isAlwaysOn()
        } else {
            BackgroundAccess.alwaysOnPackage(this) == packageName
        }
        VpnState.setAlwaysOn(enabled)
        // Persist the exact value while the service is allowed to read it.
        // The settings screen uses it when the service is stopped and Android
        // hides the always-on package from the UI process.
        runCatching { AndroidSettings(this).recordAlwaysOnState(enabled) }
        // The always-on notice only makes sense while the system still owns
        // the tunnel; drop it as soon as the user turns the mode off.
        if (!enabled) VpnState.setNotice(null)
    }

    // --- CommandServerHandler -------------------------------------------------

    override fun serviceStop() {
        stopTunnel()
    }

    override fun serviceReload() {
        scope.launch { startTunnel(force = true) }
    }

    override fun getSystemProxyStatus(): SystemProxyStatus = SystemProxyStatus()

    override fun setSystemProxyEnabled(enabled: Boolean) = Unit

    override fun triggerNativeCrash() = Unit

    override fun writeDebugMessage(message: String?) {
        message?.let { Log.d(TAG, it) }
    }

    override fun connectSSHAgent(): Int = -1

    // --- PlatformInterface ----------------------------------------------------

    override fun localDNSTransport(): LocalDNSTransport? = AndroidLocalResolver

    override fun usePlatformAutoDetectInterfaceControl(): Boolean = true

    override fun autoDetectInterfaceControl(fd: Int) {
        if (!protect(fd)) {
            Log.w(TAG, "protect($fd) failed")
        }
    }

    override fun openTun(options: TunOptions): Int {
        if (prepare(this) != null) {
            error("VPN permission is missing")
        }

        val builder = Builder()
            .setSession(getString(R.string.app_name))
            .setMtu(options.getMTU())
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            builder.setMetered(false)
        }
        builder.allowBypass()
        // The UI process fetches subscriptions and update metadata; keep its
        // own traffic out of the tunnel so those requests never loop through
        // a possibly broken proxy. The core's sockets are protected separately.
        runCatching { builder.addDisallowedApplication(packageName) }

        var hasIpv4 = false
        var hasIpv6 = false
        val inet4Address = options.getInet4Address()
        while (inet4Address.hasNext()) {
            val prefix = inet4Address.next()
            builder.addAddress(prefix.address(), prefix.prefix())
            hasIpv4 = true
        }
        val inet6Address = options.getInet6Address()
        while (inet6Address.hasNext()) {
            val prefix = inet6Address.next()
            builder.addAddress(prefix.address(), prefix.prefix())
            hasIpv6 = true
        }

        val dnsMode = options.getDNSMode().getValue().orEmpty()
        if (dnsMode != Libbox.DNSModeDisabled && (options.getAutoRoute() || dnsMode.isNotEmpty())) {
            val dnsServers = options.getDNSServerAddress()
            while (dnsServers.hasNext()) {
                val address = dnsServers.next()
                builder.addDnsServer(address)
                if (!options.getAutoRoute()) {
                    builder.addRoute(address, if (address.contains(':')) 128 else 32)
                }
            }
        }

        if (options.getAutoRoute()) {
            val hasIpv4Routes = if (hasIpv4) addRoutes(builder, options.getInet4RouteRange()) else false
            val hasIpv6Routes = if (hasIpv6) addRoutes(builder, options.getInet6RouteRange()) else false
            if (!hasIpv4Routes && hasIpv4) builder.addRoute("0.0.0.0", 0)
            if (!hasIpv6Routes && hasIpv6) builder.addRoute("::", 0)
            addPackages(builder, options.getIncludePackage(), allow = true)
            addPackages(builder, options.getExcludePackage(), allow = false)
        }

        val descriptor = builder.establish()
            ?: error("VPN is not prepared or was revoked")
        // startOrReloadService() builds a new TUN on every reload. Keep only
        // the descriptor that the current core instance uses.
        runCatching { tunFd?.close() }
        tunFd = descriptor
        return descriptor.fd
    }

    private fun addRoutes(builder: Builder, ranges: RoutePrefixIterator): Boolean {
        var added = false
        while (ranges.hasNext()) {
            val prefix = ranges.next()
            builder.addRoute(prefix.address(), prefix.prefix())
            added = true
        }
        return added
    }

    private fun addPackages(builder: Builder, packages: StringIterator?, allow: Boolean) {
        if (packages == null) return
        while (packages.hasNext()) {
            val packageName = packages.next()
            try {
                if (allow) {
                    builder.addAllowedApplication(packageName)
                } else {
                    builder.addDisallowedApplication(packageName)
                }
            } catch (_: PackageManager.NameNotFoundException) {
                Log.w(TAG, "unknown package: $packageName")
            }
        }
    }

    override fun findConnectionOwner(
        ipProtocol: Int,
        sourceAddress: String?,
        sourcePort: Int,
        destinationAddress: String?,
        destinationPort: Int,
    ): ConnectionOwner = unsupported("findConnectionOwner")

    override fun startDefaultInterfaceMonitor(listener: InterfaceUpdateListener?) {
        listener?.let { DefaultNetworkMonitor.start(this, it) }
    }

    override fun closeDefaultInterfaceMonitor(listener: InterfaceUpdateListener?) {
        DefaultNetworkMonitor.stop(this)
    }

    override fun getInterfaces(): NetworkInterfaceIterator {
        val manager = getSystemService(ConnectivityManager::class.java)
        val javaInterfaces = runCatching {
            JavaNetworkInterface.getNetworkInterfaces()?.toList().orEmpty()
        }.getOrDefault(emptyList())

        val interfaces = mutableListOf<LibboxNetworkInterface>()
        for (network in manager.allNetworks) {
            val properties = manager.getLinkProperties(network) ?: continue
            val capabilities = manager.getNetworkCapabilities(network) ?: continue
            // Our own tun is part of allNetworks; using it as an outbound
            // interface would send proxy traffic back into the tunnel.
            if (capabilities.hasTransport(NetworkCapabilities.TRANSPORT_VPN)) continue
            val name = properties.interfaceName ?: continue
            val javaInterface = javaInterfaces.firstOrNull { it.name == name } ?: continue

            val box = LibboxNetworkInterface()
            box.setName(name)
            box.setIndex(javaInterface.index)
            box.setMTU(runCatching { javaInterface.getMTU() }.getOrDefault(1500))
            box.setDNSServer(
                StringArray(properties.dnsServers.mapNotNull { it.hostAddress }.iterator()),
            )
            box.setGateway(
                StringArray(
                    properties.routes
                        .filter { it.destination.prefixLength == 0 }
                        .mapNotNull { it.gateway?.hostAddress }
                        .iterator(),
                ),
            )
            box.setType(
                when {
                    capabilities.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) ->
                        Libbox.InterfaceTypeWIFI

                    capabilities.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR) ->
                        Libbox.InterfaceTypeCellular

                    capabilities.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET) ->
                        Libbox.InterfaceTypeEthernet

                    else -> Libbox.InterfaceTypeOther
                },
            )
            box.setAddresses(
                StringArray(javaInterface.interfaceAddresses.map { it.toPrefix() }.iterator()),
            )

            var flags = 0
            if (capabilities.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)) {
                flags = OsConstants.IFF_UP or OsConstants.IFF_RUNNING
            }
            if (javaInterface.isLoopback) flags = flags or OsConstants.IFF_LOOPBACK
            if (javaInterface.isPointToPoint) flags = flags or OsConstants.IFF_POINTOPOINT
            if (javaInterface.supportsMulticast()) flags = flags or OsConstants.IFF_MULTICAST
            box.setFlags(flags)
            box.setMetered(
                !capabilities.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_METERED),
            )

            interfaces += box
        }
        return InterfaceArray(interfaces.iterator())
    }

    override fun underNetworkExtension(): Boolean = false

    override fun includeAllNetworks(): Boolean = false

    override fun readWIFIState(): WIFIState? = null

    override fun clearDNSCache() = Unit

    override fun sendNotification(notification: LibboxNotification?) = Unit

    override fun cancelNotification(identifier: String?, typeID: Int) = Unit

    override fun startNeighborMonitor(listener: NeighborUpdateListener?) = Unit

    override fun closeNeighborMonitor(listener: NeighborUpdateListener?) = Unit

    override fun registerMyInterface(name: String?) = Unit

    override fun usePlatformShell(): Boolean = false

    override fun checkPlatformShell() {
        throw UnsupportedOperationException("checkPlatformShell is not supported on Android")
    }

    override fun openShellSession(
        user: PlatformUser?,
        command: String?,
        environ: StringIterator?,
        term: String?,
        rows: Int,
        cols: Int,
    ): ShellSession = unsupported("openShellSession")

    override fun lookupUser(username: String?): PlatformUser = unsupported("lookupUser")

    override fun lookupSFTPServer(): String = ""

    override fun readSystemSSHHostKey(): String = ""

    override fun tailscaleHostname(): String = "${Build.MANUFACTURER} ${Build.MODEL}"

    override fun usePlatformBridge(): Boolean = false

    override fun createBridge(options: BridgeOptions?): BridgeSession =
        unsupported("createBridge")

    private fun <T> unsupported(name: String): T =
        throw UnsupportedOperationException("$name is not supported on Android")

    private class StringArray(private val iterator: Iterator<String>) : StringIterator {
        override fun len(): Int = 0

        override fun hasNext(): Boolean = iterator.hasNext()

        override fun next(): String = iterator.next()
    }

    private class InterfaceArray(
        private val iterator: Iterator<LibboxNetworkInterface>,
    ) : NetworkInterfaceIterator {
        override fun hasNext(): Boolean = iterator.hasNext()

        override fun next(): LibboxNetworkInterface = iterator.next()
    }

    private fun InterfaceAddress.toPrefix(): String {
        val host = address ?: return ""
        return if (host is Inet6Address) {
            "${Inet6Address.getByAddress(host.address).hostAddress}/$networkPrefixLength"
        } else {
            "${host.hostAddress}/$networkPrefixLength"
        }
    }

    // --- Notifications --------------------------------------------------------

    private fun createNotificationChannel() {
        val manager = getSystemService(NotificationManager::class.java)
        runCatching { manager.deleteNotificationChannel(CHANNEL_ID) }
        val name = getString(R.string.notification_channel)
        manager.createNotificationChannel(
            NotificationChannel(CHANNEL_ID_NORMAL, name, NotificationManager.IMPORTANCE_LOW).apply {
                setShowBadge(false)
            },
        )
        manager.createNotificationChannel(
            NotificationChannel(CHANNEL_ID_SILENT, name, NotificationManager.IMPORTANCE_MIN).apply {
                setShowBadge(false)
            },
        )
    }

    private fun channelId(): String =
        if (AndroidSettings(this).silentNotification) CHANNEL_ID_SILENT else CHANNEL_ID_NORMAL

    private fun startNotificationUpdates() {
        notificationJob?.cancel()
        notificationJob = null
        if (!AndroidSettings(this).notificationSpeed) return
        notificationJob = scope.launch {
            while (isActive) {
                delay(2500)
                val point = TrafficMonitor.points.value.lastOrNull() ?: continue
                updateNotification(
                    "↓ ${formatRate(point.down)} · ↑ ${formatRate(point.up)}",
                )
            }
        }
    }

    /** Applies switched notification settings without reconnecting the tunnel. */
    private fun applyNotificationSettings() {
        createNotificationChannel()
        startNotificationUpdates()
        val text = if (VpnState.status.value == VpnStatus.Connected) {
            getString(R.string.notification_connected)
        } else {
            getString(R.string.notification_connecting)
        }
        updateNotification(text)
    }

    /** Keeps the 4x1 widget's proxy totals fresh while the tunnel is up. */
    private fun startWidgetUpdates() {
        widgetJob?.cancel()
        widgetJob = scope.launch {
            while (isActive) {
                refreshAlwaysOnState()
                ProtoGridWidget.updateAll(this@ProtoGridVpnService)
                delay(WIDGET_UPDATE_MS)
            }
        }
    }

    private fun formatRate(bytes: Long): String {
        if (bytes < 1024) return "$bytes Б/с"
        var value = bytes.toDouble()
        var unit = 0
        while (value >= 1024 && unit < RATE_UNITS.lastIndex) {
            value /= 1024
            unit++
        }
        return String.format(Locale.US, "%.1f %s/с", value, RATE_UNITS[unit])
    }

    private fun startForegroundNotification(text: String) {
        val type = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            ServiceInfo.FOREGROUND_SERVICE_TYPE_SYSTEM_EXEMPTED
        } else {
            0
        }
        ServiceCompat.startForeground(this, NOTIFICATION_ID, buildNotification(text), type)
    }

    private fun updateNotification(text: String) {
        getSystemService(NotificationManager::class.java)
            .notify(NOTIFICATION_ID, buildNotification(text))
    }

    private fun buildNotification(text: String): Notification {
        val openIntent = PendingIntent.getActivity(
            this,
            0,
            Intent(this, MainActivity::class.java),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        val stopIntent = PendingIntent.getService(
            this,
            1,
            Intent(this, ProtoGridVpnService::class.java).setAction(ACTION_STOP),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        return NotificationCompat.Builder(this, channelId())
            .setSmallIcon(R.drawable.ic_stat_vpn)
            .setContentTitle(getString(R.string.app_name))
            .setContentText(text)
            .setContentIntent(openIntent)
            .addAction(0, getString(R.string.notification_stop), stopIntent)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setCategory(NotificationCompat.CATEGORY_SERVICE)
            .setPriority(NotificationCompat.PRIORITY_LOW)
            .build()
    }

    companion object {
        private const val TAG = "ProtoGridVpn"
        private const val RULE_SET_MAX_AGE_SECONDS = 7L * 24 * 60 * 60
        /// Даём ядру подняться и прогрузить правила, прежде чем лезть за наборами.
        private const val RULESET_REFRESH_DELAY_MS = 20_000L
        private const val CHANNEL_ID = "protogrid_vpn"
        private const val CHANNEL_ID_NORMAL = "protogrid_vpn_normal"
        private const val CHANNEL_ID_SILENT = "protogrid_vpn_silent"
        private const val NOTIFICATION_ID = 1
        private const val WIDGET_UPDATE_MS = 3_000L
        private val RATE_UNITS = arrayOf("Б", "КБ", "МБ", "ГБ")

        const val ACTION_STOP = "app.protogrid.client.action.STOP"
        const val ACTION_REFRESH_NOTIFICATION = "app.protogrid.client.action.REFRESH_NOTIFICATION"
        const val ACTION_RECONNECT = "app.protogrid.client.action.RECONNECT"

        /**
         * Reloads the core with the current profile without tearing down the
         * VPN. Works while the system's "Always-on VPN" owns the connection.
         */
        fun reconnect(context: Context) {
            ContextCompat.startForegroundService(
                context,
                Intent(context, ProtoGridVpnService::class.java).setAction(ACTION_RECONNECT),
            )
        }

        /** Rebuilds the foreground notification when its settings change. */
        fun refreshNotification(context: Context) {
            val status = VpnState.status.value
            if (status != VpnStatus.Connected && status != VpnStatus.Connecting) return
            runCatching {
                context.startService(
                    Intent(context, ProtoGridVpnService::class.java)
                        .setAction(ACTION_REFRESH_NOTIFICATION),
                )
            }
        }

        fun start(context: Context) {
            ContextCompat.startForegroundService(
                context,
                Intent(context, ProtoGridVpnService::class.java),
            )
        }

        fun stop(context: Context) {
            context.startService(
                Intent(context, ProtoGridVpnService::class.java).setAction(ACTION_STOP),
            )
        }
    }
}
