package app.protogrid.client.data

import android.content.Context
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.util.UUID

enum class PerAppMode(val id: String) {
    All("all"),
    Include("include"),
    Exclude("exclude");

    companion object {
        fun fromId(id: String?): PerAppMode =
            entries.firstOrNull { it.id == id } ?: All
    }
}

enum class TrafficPreset(val id: String, val label: String, val description: String) {
    Global("global", "Глобальный прокси", "Весь трафик через сервер"),
    Bypass(
        "bypass",
        "Жизнь в РФ",
        "RU-домены, GeoIP/GeoSite RU и локальная сеть напрямую",
    ),
    Direct("direct", "Прямой", "Без прокси"),
    Custom("custom", "Свой профиль", "Свои правила маршрутизации");

    companion object {
        /** Fresh installs start in "Жизнь в РФ"; this is the product default. */
        fun fromId(id: String?): TrafficPreset =
            entries.firstOrNull { it.id == id } ?: Bypass
    }
}

enum class TrafficRuleKind(val id: String, val label: String) {
    Domain("domain", "Домен"),
    DomainSuffix("domain_suffix", "Суффикс"),
    DomainKeyword("domain_keyword", "Ключевое слово"),
    IpCidr("ip_cidr", "IP / CIDR"),
    Geoip("geoip", "GeoIP"),
    Geosite("geosite", "GeoSite");

    companion object {
        fun fromId(id: String?): TrafficRuleKind =
            entries.firstOrNull { it.id == id } ?: DomainSuffix
    }
}

enum class TrafficAction(val id: String, val label: String) {
    Proxy("proxy", "Прокси"),
    Direct("direct", "Напрямую"),
    Block("block", "Блок");

    companion object {
        fun fromId(id: String?): TrafficAction =
            entries.firstOrNull { it.id == id } ?: Proxy
    }
}

data class TrafficRule(
    val id: String,
    val kind: TrafficRuleKind,
    val value: String,
    val action: TrafficAction,
) {
    fun toJson(): JSONObject = JSONObject().apply {
        put("id", id)
        put("name", value)
        put("enabled", true)
        put("action", action.id)
        put("kind", kind.id)
        put("value", value)
    }

    companion object {
        fun fromJson(item: JSONObject): TrafficRule = TrafficRule(
            id = item.optString("id").ifBlank { UUID.randomUUID().toString() },
            kind = TrafficRuleKind.fromId(item.optString("kind")),
            value = item.optString("value"),
            action = TrafficAction.fromId(item.optString("action")),
        )

        fun create(kind: TrafficRuleKind, value: String, action: TrafficAction): TrafficRule =
            TrafficRule(
                id = UUID.randomUUID().toString(),
                kind = kind,
                value = value.trim(),
                action = action,
            )
    }
}

/// Должен совпадать с `protogrid_mobile::RULESET_PROXY_PORT`: локальный SOCKS
/// ядра, через который приложение докачивает наборы правил (само приложение
/// исключено из своего VPN, поэтому другого пути в туннель нет).
const val RULESET_PROXY_PORT = 2081

/**
 * Android-only settings that sit next to the shared ProtoGrid-core config:
 * VpnService per-app lists and the traffic routing preset.
 */
class AndroidSettings(context: Context) {
    private val appContext = context.applicationContext
    private val prefs = appContext
        .getSharedPreferences(PREFS, Context.MODE_PRIVATE)

    var perAppMode: PerAppMode
        get() = PerAppMode.fromId(prefs.getString(KEY_PER_APP_MODE, null))
        set(value) {
            prefs.edit().putString(KEY_PER_APP_MODE, value.id).apply()
        }

    var perAppPackages: Set<String>
        get() = prefs.getStringSet(KEY_PER_APP_PACKAGES, emptySet())?.toSet().orEmpty()
        set(value) {
            prefs.edit().putStringSet(KEY_PER_APP_PACKAGES, value).apply()
        }

    var trafficPreset: TrafficPreset
        get() = TrafficPreset.fromId(prefs.getString(KEY_TRAFFIC_PRESET, null))
        set(value) {
            prefs.edit().putString(KEY_TRAFFIC_PRESET, value.id).apply()
        }

    var finalAction: TrafficAction
        get() = TrafficAction.fromId(prefs.getString(KEY_FINAL_ACTION, null))
        set(value) {
            prefs.edit().putString(KEY_FINAL_ACTION, value.id).apply()
        }

    /** Let the sing-box-like core keep the fastest node with urltest. */
    var autoSelect: Boolean
        get() = prefs.getBoolean(KEY_AUTO_SELECT, false)
        set(value) {
            prefs.edit().putBoolean(KEY_AUTO_SELECT, value).apply()
        }

    /**
     * Watchdog failover: probe the tunnel and switch to the next saved server
     * when the current one stops carrying traffic (see FailoverController).
     * On by default, like `auto_failover` on the desktop; `autoSelect` above is
     * a different thing — the core's own urltest inside one config.
     */
    var autoFailover: Boolean
        get() = prefs.getBoolean(KEY_AUTO_FAILOVER, true)
        set(value) {
            prefs.edit().putBoolean(KEY_AUTO_FAILOVER, value).apply()
        }

    var autoSelectIntervalSeconds: Long
        get() = prefs.getLong(KEY_AUTO_SELECT_INTERVAL, 180L).coerceIn(30L, 3600L)
        set(value) {
            prefs.edit().putLong(KEY_AUTO_SELECT_INTERVAL, value.coerceIn(30L, 3600L)).apply()
        }

    var autoSelectToleranceMs: Long
        get() = prefs.getLong(KEY_AUTO_SELECT_TOLERANCE, 50L).coerceIn(0L, 2000L)
        set(value) {
            prefs.edit().putLong(KEY_AUTO_SELECT_TOLERANCE, value.coerceIn(0L, 2000L)).apply()
        }

    var customRules: List<TrafficRule>
        get() {
            val raw = prefs.getString(KEY_RULES, null) ?: return emptyList()
            return runCatching {
                val array = JSONArray(raw)
                buildList {
                    for (index in 0 until array.length()) {
                        array.optJSONObject(index)?.let { add(TrafficRule.fromJson(it)) }
                    }
                }
            }.getOrDefault(emptyList())
        }
        set(value) {
            val array = JSONArray()
            value.forEach { array.put(it.toJson()) }
            prefs.edit().putString(KEY_RULES, array.toString()).apply()
        }

    var showSystemApps: Boolean
        get() = prefs.getBoolean(KEY_SHOW_SYSTEM, false)
        set(value) {
            prefs.edit().putBoolean(KEY_SHOW_SYSTEM, value).apply()
        }

    /** Low-importance VPN notification: no sound, no heads-up. */
    var silentNotification: Boolean
        get() = prefs.getBoolean(KEY_SILENT_NOTIFICATION, false)
        set(value) {
            prefs.edit().putBoolean(KEY_SILENT_NOTIFICATION, value).apply()
        }

    /** Replace the notification text with live upload/download rates. */
    var notificationSpeed: Boolean
        get() = prefs.getBoolean(KEY_NOTIFICATION_SPEED, false)
        set(value) {
            prefs.edit().putBoolean(KEY_NOTIFICATION_SPEED, value).apply()
        }

    /** Bring the tunnel back up after a reboot (see BootReceiver). */
    var autoStart: Boolean
        get() = prefs.getBoolean(KEY_AUTO_START, false)
        set(value) {
            prefs.edit().putBoolean(KEY_AUTO_START, value).apply()
        }

    /**
     * Battery-optimization exemption captured when the process started.
     *
     * HyperOS removes a running app from the DeviceIdle whitelist: for a few
     * seconds after launch `PowerManager.isIgnoringBatteryOptimizations()` is
     * true, then it flips to false while the process is alive and returns to
     * true only after the app is killed. Re-reading it on every resume would
     * therefore show "battery restricted" forever even when the user selected
     * "No restrictions" in the system UI. Keep the value observed at process
     * start and only upgrade it while running.
     */
    var batteryOptimizationIgnoredLastKnown: Boolean?
        get() = if (prefs.contains(KEY_BATTERY_IGNORED)) {
            prefs.getBoolean(KEY_BATTERY_IGNORED, false)
        } else {
            null
        }
        set(value) {
            val editor = prefs.edit()
            if (value == null) {
                editor.remove(KEY_BATTERY_IGNORED)
            } else {
                editor.putBoolean(KEY_BATTERY_IGNORED, value)
            }
            editor.apply()
        }

    /**
     * Subscription host -> IP resolved while the VPN was down.
     *
     * When the tunnel is up Android's system resolver uses the VPN's DNS
     * (172.19.0.2), which an app excluded from the VPN cannot reach. Caching
     * the provider address at process start lets the direct subscription
     * request keep working even if the active node is dead.
     */
    var subscriptionHostIps: Map<String, String>
        get() {
            val raw = prefs.getString(KEY_SUBSCRIPTION_HOST_IPS, null) ?: return emptyMap()
            val result = mutableMapOf<String, String>()
            try {
                val json = JSONObject(raw)
                for (host in json.keys()) {
                    val ip = json.optString(host)
                    if (ip.isNotBlank()) result[host] = ip
                }
            } catch (_: Exception) {
                return emptyMap()
            }
            return result
        }
        set(value) {
            val json = JSONObject()
            value.forEach { (host, ip) -> json.put(host, ip) }
            prefs.edit().putString(KEY_SUBSCRIPTION_HOST_IPS, json.toString()).apply()
        }

    /**
     * Last known "Always-on VPN" state.
     *
     * Android 12+ hides the always-on package from normal apps, so the only
     * exact source is `VpnService.isAlwaysOn()` while our service is running.
     * Outside the service we show this persisted value and mark it as the last
     * check instead of pretending the answer is fresh.
     */
    var alwaysOnLastKnown: Boolean?
        get() = if (prefs.contains(KEY_ALWAYS_ON_KNOWN)) {
            prefs.getBoolean(KEY_ALWAYS_ON_KNOWN, false)
        } else {
            null
        }
        private set(value) {
            val editor = prefs.edit()
            if (value == null) {
                editor.remove(KEY_ALWAYS_ON_KNOWN)
            } else {
                editor.putBoolean(KEY_ALWAYS_ON_KNOWN, value)
            }
            editor.apply()
        }

    var alwaysOnCheckedAt: Long?
        get() = prefs.getLong(KEY_ALWAYS_ON_CHECKED_AT, 0L).takeIf { it > 0 }
        private set(value) {
            val editor = prefs.edit()
            if (value == null) {
                editor.remove(KEY_ALWAYS_ON_CHECKED_AT)
            } else {
                editor.putLong(KEY_ALWAYS_ON_CHECKED_AT, value)
            }
            editor.apply()
        }

    fun recordAlwaysOnState(enabled: Boolean, atSeconds: Long = System.currentTimeMillis() / 1000) {
        alwaysOnLastKnown = enabled
        alwaysOnCheckedAt = atSeconds
    }

    val rulesetDir: File
        get() = File(appContext.filesDir, "rulesets")

    fun customRulesJson(): String = JSONArray().apply {
        customRules.forEach { put(it.toJson()) }
    }.toString()

    /// `localProxy` нужен только для докачки наборов правил: приложение исключено
    /// из своего VPN, поэтому единственный путь в туннель — локальный SOCKS ядра.
    fun routingJson(localProxy: String = ""): String = JSONObject().apply {
        put("preset", trafficPreset.id)
        put("final_action", finalAction.id)
        put("rule_set_dir", rulesetDir.absolutePath)
        put("rules", JSONArray().apply { customRules.forEach { put(it.toJson()) } })
        put("auto_select", autoSelect)
        put("auto_select_interval_secs", autoSelectIntervalSeconds)
        put("auto_select_tolerance_ms", autoSelectToleranceMs)
        // id подписки нужен, чтобы скачать наши наборы правил (без него — 404).
        put("local_proxy", localProxy)
        put("subscription_urls", JSONArray().apply {
            ProfileStore(appContext).subscriptions().forEach { subscription ->
                if (subscription.url.isNotBlank()) put(subscription.url)
            }
        })
    }.toString()

    fun perAppSummary(): String = when (perAppMode) {
        PerAppMode.All -> "Все приложения"
        PerAppMode.Include -> "Только ${perAppPackages.size} прил."
        PerAppMode.Exclude -> "Все, кроме ${perAppPackages.size}"
    }

    private companion object {
        const val PREFS = "protogrid_routing"
        const val KEY_PER_APP_MODE = "per_app_mode"
        const val KEY_PER_APP_PACKAGES = "per_app_packages"
        const val KEY_TRAFFIC_PRESET = "traffic_preset"
        const val KEY_FINAL_ACTION = "final_action"
        const val KEY_RULES = "custom_rules"
        const val KEY_SHOW_SYSTEM = "show_system_apps"
        const val KEY_SILENT_NOTIFICATION = "silent_notification"
        const val KEY_NOTIFICATION_SPEED = "notification_speed"
        const val KEY_AUTO_START = "auto_start"
        const val KEY_BATTERY_IGNORED = "battery_optimization_ignored"
        const val KEY_SUBSCRIPTION_HOST_IPS = "subscription_host_ips"
        const val KEY_ALWAYS_ON_KNOWN = "always_on_known"
        const val KEY_ALWAYS_ON_CHECKED_AT = "always_on_checked_at"
        const val KEY_AUTO_SELECT = "auto_select"
        const val KEY_AUTO_SELECT_INTERVAL = "auto_select_interval"
        const val KEY_AUTO_SELECT_TOLERANCE = "auto_select_tolerance"
        const val KEY_AUTO_FAILOVER = "auto_failover"
    }
}
