package app.protogrid.client.data

import android.content.Context
import app.protogrid.client.BuildConfig
import app.protogrid.client.core.CoreBridge
import app.protogrid.client.vpn.VpnState
import app.protogrid.client.vpn.VpnStatus
import org.json.JSONArray
import org.json.JSONObject
import java.util.UUID

data class ProfileSummary(
    val id: String,
    val name: String,
    val protocol: String,
    val address: String,
    val port: Int,
    /**
     * Country shown on the badge: the measured exit when available, otherwise
     * the resolver result (label, route or GeoIP).
     */
    val country: String = "",
    /**
     * Country measured through the tunnel after connecting. Empty until the
     * first check, and the only trustworthy code for chained and `auto`
     * entries — GeoIP sees the RU gateway, not the exit.
     */
    val exitCountry: String = "",
) {
    val endpoint: String
        get() = if (address.contains(':')) "[$address]:$port" else "$address:$port"
}

data class ImportResult(
    val added: Int,
    val errors: List<String>,
)

/** A subscription saved on the device, with the provider's traffic counters. */
data class SubscriptionInfo(
    val id: String,
    val name: String,
    val title: String,
    val description: String,
    val announce: String,
    val supportUrl: String,
    val webPageUrl: String,
    val url: String,
    val displayUrl: String,
    val autoUpdate: Boolean,
    val updateIntervalHours: Long,
    val notifyUpdates: Boolean,
    val updateOnOpen: Boolean,
    val connectOnOpen: Boolean,
    val lastUpdated: Long?,
    val upload: Long,
    val download: Long,
    val total: Long,
    val expire: Long,
    val lastError: String?,
    val serverCount: Int,
) {
    val used: Long
        get() = upload + download
}

class ProfileStore(context: Context) {
    private val appContext = context.applicationContext
    private val prefs = context.applicationContext.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
    private val secure = SecureStore(context)

    fun serversJson(): String = secure.read(KEY_SERVERS) ?: "[]"

    private fun storedServers(): JSONArray =
        runCatching { JSONArray(serversJson()) }.getOrDefault(JSONArray())

    fun profiles(): List<ProfileSummary> = runCatching {
        val array = storedServers()
        buildList {
            for (index in 0 until array.length()) {
                val item = array.optJSONObject(index) ?: continue
                if (!supportedByCore(item)) continue
                val id = item.optString("id")
                if (id.isBlank()) continue
                // A measured exit beats every label/GeoIP guess on the badge.
                val exit = normalizeCountry(item.optString("exit_country"))
                add(
                    ProfileSummary(
                        id = id,
                        name = item.optString("name").ifBlank { item.optString("address") },
                        protocol = item.optString("protocol"),
                        address = item.optString("address"),
                        port = item.optInt("port"),
                        country = exit ?: normalizeCountry(item.optString("country")).orEmpty(),
                        exitCountry = exit.orEmpty(),
                    ),
                )
            }
        }
    }.getOrDefault(emptyList())

    fun activeId(): String? = prefs.getString(KEY_ACTIVE, null)?.takeIf { it.isNotBlank() }

    fun setActive(id: String) {
        prefs.edit().putString(KEY_ACTIVE, id).apply()
    }

    fun delete(id: String) {
        val array = storedServers()
        val remaining = JSONArray()
        for (index in 0 until array.length()) {
            val item = array.optJSONObject(index) ?: continue
            if (item.optString("id") != id) {
                remaining.put(item)
            }
        }
        secure.write(KEY_SERVERS, remaining.toString())
        if (activeId() == id) {
            val next = remaining.optJSONObject(0)?.optString("id").orEmpty()
            val editor = prefs.edit()
            if (next.isNotBlank()) editor.putString(KEY_ACTIVE, next) else editor.remove(KEY_ACTIVE)
            editor.apply()
        }
    }

    fun importText(text: String): ImportResult {
        val parsed = runCatching { JSONObject(CoreBridge.parseLinks(text)) }.getOrElse {
            return ImportResult(0, listOf(it.message ?: "не удалось разобрать ссылки"))
        }
        parsed.optString("error").takeIf { it.isNotBlank() }?.let {
            return ImportResult(0, listOf(it))
        }

        val incoming = parsed.optJSONArray("servers") ?: JSONArray()
        val errors = buildList {
            parsed.optJSONArray("errors")?.let { array ->
                for (index in 0 until array.length()) {
                    array.optString(index).takeIf { it.isNotBlank() }?.let(::add)
                }
            }
        }.toMutableList()

        val existing = storedServers()
        val known = mutableSetOf<String>()
        for (index in 0 until existing.length()) {
            existing.optJSONObject(index)?.let { known += keyOf(it) }
        }

        var added = 0
        var skipped = 0
        for (index in 0 until incoming.length()) {
            val item = incoming.optJSONObject(index) ?: continue
            if (!supportedByCore(item)) {
                skipped++
                continue
            }
            if (known.add(keyOf(item))) {
                existing.put(item)
                added++
            }
        }
        if (skipped > 0) {
            errors += "Пропущено серверов: $skipped — Lite поддерживает VLESS/Reality по TCP и Hysteria2"
        }

        if (added > 0) {
            secure.write(KEY_SERVERS, existing.toString())
            if (activeId() == null) {
                existing.optJSONObject(0)?.optString("id")?.takeIf { it.isNotBlank() }?.let {
                    prefs.edit().putString(KEY_ACTIVE, it).apply()
                }
            }
        }
        return ImportResult(added, errors)
    }

    // --- Subscriptions -------------------------------------------------------

    fun subscriptions(): List<SubscriptionInfo> = runCatching {
        val array = storedSubscriptions()
        val counts = serverCountsBySubscription()
        buildList {
            for (index in 0 until array.length()) {
                val item = array.optJSONObject(index) ?: continue
                val id = item.optString("id")
                if (id.isBlank()) continue
                val userinfo = item.optJSONObject("userinfo")
                val metadata = item.optJSONObject("metadata")
                add(
                    SubscriptionInfo(
                        id = id,
                        name = item.optString("name").ifBlank {
                            item.optString("display_url").ifBlank { "Подписка" }
                        },
                        title = metadata?.optString("title").orEmpty(),
                        description = metadata?.optString("description").orEmpty(),
                        announce = metadata?.optString("announce").orEmpty(),
                        supportUrl = metadata?.optString("support_url").orEmpty(),
                        webPageUrl = metadata?.optString("web_page_url").orEmpty(),
                        url = item.optString("url"),
                        displayUrl = item.optString("display_url").ifBlank {
                            displayUrl(item.optString("url"))
                        },
                        autoUpdate = item.optBoolean("auto_update", true),
                        updateIntervalHours = item
                            .optLong("update_interval_hours", DEFAULT_UPDATE_INTERVAL_HOURS)
                            .coerceIn(MIN_UPDATE_INTERVAL_HOURS, MAX_UPDATE_INTERVAL_HOURS),
                        notifyUpdates = item.optBoolean("notify_updates", true),
                        updateOnOpen = item.optBoolean("update_on_open", true),
                        connectOnOpen = item.optBoolean("connect_on_open", false),
                        lastUpdated = item.optLong("last_updated", 0).takeIf { it > 0 },
                        upload = userinfo?.optLong("upload", 0) ?: 0,
                        download = userinfo?.optLong("download", 0) ?: 0,
                        total = userinfo?.optLong("total", 0) ?: 0,
                        expire = userinfo?.optLong("expire", 0) ?: 0,
                        lastError = item.optString("last_error").takeIf { it.isNotBlank() },
                        serverCount = counts[id] ?: 0,
                    ),
                )
            }
        }
    }.getOrDefault(emptyList())

    /**
     * Resolves the flag country for every server with the same rules as the
     * desktop badge: measured exit, route in the name, provider label, GeoIP.
     * Only servers with none of those hit the network.
     * Stores the result back into the server list and returns true when
     * anything changed.
     *
     * Blocks on network, so call it from a background dispatcher.
     */
    fun resolveCountries(): Boolean {
        val request = synchronized(SUBSCRIPTION_LOCK) {
            val servers = storedServers()
            if (servers.length() == 0) return false
            val request = JSONArray()
            for (index in 0 until servers.length()) {
                val item = servers.optJSONObject(index) ?: continue
                val id = item.optString("id")
                if (id.isBlank()) continue
                request.put(
                    JSONObject().apply {
                        put("id", id)
                        put("name", item.optString("name"))
                        put("address", item.optString("address"))
                        put("country", item.optString("country"))
                        put("exit_country", item.optString("exit_country"))
                    },
                )
            }
            request
        }
        if (request.length() == 0) return false
        // An older bundled .so may not export resolveCountries yet: keep the
        // list working without GeoIP flags instead of failing the screen.
        val raw = runCatching {
            CoreBridge.resolveCountries(request.toString())
        }.getOrElse { return false }
        val countries = runCatching {
            JSONObject(raw).optJSONObject("countries")
        }.getOrNull() ?: return false
        if (countries.length() == 0) return false
        // The network part runs outside the subscription lock so an import or
        // refresh is never blocked by a slow GeoIP endpoint.
        return synchronized(SUBSCRIPTION_LOCK) {
            val servers = storedServers()
            var changed = false
            for (index in 0 until servers.length()) {
                val item = servers.optJSONObject(index) ?: continue
                val id = item.optString("id")
                val code = countries.optString(id).trim().uppercase()
                if (code.length == 2 && item.optString("country") != code) {
                    item.put("country", code)
                    changed = true
                }
            }
            if (changed) secure.write(KEY_SERVERS, servers.toString())
            changed
        }
    }

    /**
     * Measures the real exit IP/country for the active server through the
     * core's loopback inbound and stores it on the server. This is what other
     * clients (v2rayN, Hiddify) show: unlike entry GeoIP it stays correct for
     * chained configs and `auto` entries.
     *
     * Blocks on network, so call it from a background dispatcher.
     */
    fun refreshExitInfo(serverId: String): Boolean {
        val endpoint = synchronized(SUBSCRIPTION_LOCK) {
            if (VpnState.status.value != VpnStatus.Connected) return false
            val servers = storedServers()
            var target: JSONObject? = null
            for (index in 0 until servers.length()) {
                val item = servers.optJSONObject(index) ?: continue
                if (item.optString("id") == serverId) {
                    target = item
                    break
                }
            }
            ipinfoEndpoint(target?.optString("subscription_id").orEmpty())
        }
        val (country, ip) = fetchExitInfo(endpoint) ?: return false
        // The request runs outside the lock; re-read before writing so a
        // concurrent subscription refresh is not overwritten.
        return synchronized(SUBSCRIPTION_LOCK) {
            val servers = storedServers()
            var changed = false
            for (index in 0 until servers.length()) {
                val item = servers.optJSONObject(index) ?: continue
                if (item.optString("id") != serverId) continue
                if (item.optString("exit_country") != country || item.optString("exit_ip") != ip) {
                    item.put("exit_country", country)
                    if (ip.isNotEmpty()) item.put("exit_ip", ip)
                    changed = true
                }
                break
            }
            if (changed) secure.write(KEY_SERVERS, servers.toString())
            changed
        }
    }

    /** Hiddify's `ipinfo-url` for the subscription, when the provider sent one. */
    private fun ipinfoEndpoint(subscriptionId: String): String {
        if (subscriptionId.isBlank()) return ""
        return runCatching {
            val subscriptions = storedSubscriptions()
            for (index in 0 until subscriptions.length()) {
                val item = subscriptions.optJSONObject(index) ?: continue
                if (item.optString("id") != subscriptionId) continue
                return item.optJSONObject("metadata")?.optString("ipinfo_url").orEmpty()
            }
            ""
        }.getOrDefault("")
    }

    /** Fetches the exit IP/country through the local `ruleset-in` HTTP proxy. */
    private fun fetchExitInfo(endpoint: String): Pair<String, String>? {
        val candidates = if (endpoint.startsWith("https://") || endpoint.startsWith("http://")) {
            listOf(endpoint)
        } else {
            listOf(
                "https://ipwho.is/?fields=success,country_code,ip",
                "https://api.country.is/",
            )
        }
        val proxy = java.net.Proxy(
            java.net.Proxy.Type.HTTP,
            java.net.InetSocketAddress("127.0.0.1", RULESET_PROXY_PORT),
        )
        for (candidate in candidates) {
            val parsed = runCatching {
                val connection = java.net.URL(candidate).openConnection(proxy)
                    as java.net.HttpURLConnection
                connection.connectTimeout = 7000
                connection.readTimeout = 7000
                connection.setRequestProperty("Cache-Control", "no-store")
                try {
                    if (connection.responseCode !in 200..299) return@runCatching null
                    JSONObject(connection.inputStream.bufferedReader().use { it.readText() })
                } finally {
                    connection.disconnect()
                }
            }.getOrNull() ?: continue
            val country = listOf("country_code", "countryCode", "country")
                .firstNotNullOfOrNull { key -> normalizeCountry(parsed.optString(key)) }
                ?: normalizeCountry(parsed.optJSONObject("location")?.optString("country_code"))
                ?: continue
            val ip = listOf("ip", "query", "clientIp", "ip_addr")
                .firstNotNullOfOrNull { key ->
                    parsed.optString(key).takeIf { it.isNotBlank() }
                }
                .orEmpty()
            return country to ip
        }
        return null
    }

    /** Creates a subscription and adds its servers in one pass. */
    fun addSubscription(rawUrl: String, name: String): ImportResult =
        synchronized(SUBSCRIPTION_LOCK) { addSubscriptionLocked(rawUrl, name) }

    private fun addSubscriptionLocked(rawUrl: String, name: String): ImportResult {
        val unwrapped = unwrapClientLink(rawUrl)
        val url = unwrapped?.second ?: rawUrl.trim()
        val linkName = unwrapped?.first.orEmpty()
        if (url.isBlank()) return ImportResult(0, listOf("пустой адрес подписки"))
        val fetched = fetchSubscription(url)
            ?: return ImportResult(0, listOf(lastFetchError ?: "не удалось загрузить подписку"))
        if (fetched.servers.length() == 0) {
            val reason = fetched.errors.firstOrNull() ?: "в подписке не найдено серверов"
            return ImportResult(0, listOf(reason))
        }

        val id = UUID.randomUUID().toString()
        val added = insertSubscriptionServers(fetched.servers, id, previous = null)
        val display = fetched.displayUrl.ifBlank { displayUrl(url) }
        val providerTitle = fetched.metadata?.optString("title")?.trim().orEmpty()
        // Panels that send `profile-update-interval` get their requested
        // refresh cadence; the user can still override it in the card settings.
        val providerInterval = fetched.metadata
            ?.optLong("update_interval_hours", 0L)
            ?.takeIf { it > 0L }
            ?.coerceIn(MIN_UPDATE_INTERVAL_HOURS, MAX_UPDATE_INTERVAL_HOURS)
            ?: DEFAULT_UPDATE_INTERVAL_HOURS
        val subscriptions = storedSubscriptions()
        subscriptions.put(
            JSONObject().apply {
                put("id", id)
                put("name", name.trim().ifBlank { linkName }
                    .ifBlank { providerTitle.ifBlank { defaultName(display) } })
                put("url", url)
                put("display_url", display)
                put("auto_update", true)
                put("update_interval_hours", providerInterval)
                put("notify_updates", true)
                put("update_on_open", true)
                put("connect_on_open", false)
                put("last_updated", nowSeconds())
                fetched.userinfo?.let { put("userinfo", it) }
                fetched.metadata?.let { put("metadata", it) }
            },
        )
        saveSubscriptions(subscriptions)
        ensureActive()
        return ImportResult(added, fetched.errors)
    }

    /** Re-downloads a subscription and replaces its servers in place. */
    fun refreshSubscription(id: String): ImportResult =
        synchronized(SUBSCRIPTION_LOCK) { refreshSubscriptionLocked(id) }

    private fun refreshSubscriptionLocked(id: String): ImportResult {
        val subscriptions = storedSubscriptions()
        val index = indexOfSubscription(subscriptions, id)
        if (index < 0) return ImportResult(0, listOf("подписка не найдена"))
        val record = subscriptions.optJSONObject(index) ?: return ImportResult(0, emptyList())
        val url = record.optString("url")

        val fetched = fetchSubscription(url)
        if (fetched == null) {
            val error = lastFetchError ?: "не удалось загрузить подписку"
            record.put("last_error", error)
            subscriptions.put(index, record)
            saveSubscriptions(subscriptions)
            return ImportResult(0, listOf(error))
        }

        val previous = storedServers()
        val previousIds = mutableMapOf<String, String>()
        for (i in 0 until previous.length()) {
            val item = previous.optJSONObject(i) ?: continue
            if (item.optString("subscription_id") == id) {
                previousIds[keyOf(item)] = item.optString("id")
            }
        }
        val added = insertSubscriptionServers(fetched.servers, id, previousIds)
        record.put("last_updated", nowSeconds())
        record.remove("last_error")
        if (fetched.userinfo != null) record.put("userinfo", fetched.userinfo)
        if (fetched.metadata != null) {
            record.put("metadata", fetched.metadata)
        } else {
            record.remove("metadata")
        }
        subscriptions.put(index, record)
        saveSubscriptions(subscriptions)
        ensureActive()
        return ImportResult(added, fetched.errors)
    }

    fun deleteSubscription(id: String) =
        synchronized(SUBSCRIPTION_LOCK) { deleteSubscriptionLocked(id) }

    private fun deleteSubscriptionLocked(id: String) {
        val subscriptions = storedSubscriptions()
        val remainingSubscriptions = JSONArray()
        for (index in 0 until subscriptions.length()) {
            val item = subscriptions.optJSONObject(index) ?: continue
            if (item.optString("id") != id) remainingSubscriptions.put(item)
        }
        saveSubscriptions(remainingSubscriptions)

        val servers = storedServers()
        val remaining = JSONArray()
        for (index in 0 until servers.length()) {
            val item = servers.optJSONObject(index) ?: continue
            if (item.optString("subscription_id") != id) remaining.put(item)
        }
        secure.write(KEY_SERVERS, remaining.toString())
        ensureActive()
    }

    fun setSubscriptionAutoUpdate(id: String, enabled: Boolean) {
        updateSubscription(id) { it.put("auto_update", enabled) }
    }

    fun setSubscriptionInterval(id: String, hours: Long) {
        val clamped = hours.coerceIn(MIN_UPDATE_INTERVAL_HOURS, MAX_UPDATE_INTERVAL_HOURS)
        updateSubscription(id) { it.put("update_interval_hours", clamped) }
    }

    fun setSubscriptionNotify(id: String, enabled: Boolean) {
        updateSubscription(id) { it.put("notify_updates", enabled) }
    }

    fun setSubscriptionUpdateOnOpen(id: String, enabled: Boolean) {
        updateSubscription(id) { it.put("update_on_open", enabled) }
    }

    fun setSubscriptionConnectOnOpen(id: String, enabled: Boolean) {
        updateSubscription(id) { it.put("connect_on_open", enabled) }
    }

    /**
     * Subscriptions whose next automatic refresh is due. With [onOpen] the
     * per-subscription "update on open" switch is honoured; the periodic
     * worker ignores it and always refreshes what is due.
     */
    fun dueSubscriptionIds(onOpen: Boolean = false): List<String> {
        val now = nowSeconds()
        return subscriptions()
            .filter { sub ->
                sub.autoUpdate &&
                    (!onOpen || sub.updateOnOpen) &&
                    (sub.lastUpdated == null ||
                        now - sub.lastUpdated >= sub.updateIntervalHours * 3600)
            }
            .map { it.id }
    }

    /** Kept for callers that only need "the app was opened" semantics. */
    fun staleSubscriptionIds(): List<String> = dueSubscriptionIds(onOpen = true)

    /** Subscription that owns the active server, if any. */
    fun activeSubscriptionId(): String? {
        val active = activeId() ?: return null
        val array = storedServers()
        for (index in 0 until array.length()) {
            val item = array.optJSONObject(index) ?: continue
            if (item.optString("id") == active) {
                return subscriptionIdOf(item).takeIf { it.isNotBlank() }
            }
        }
        return null
    }

    private inline fun updateSubscription(id: String, edit: (JSONObject) -> Unit) {
        synchronized(SUBSCRIPTION_LOCK) {
            val subscriptions = storedSubscriptions()
            val index = indexOfSubscription(subscriptions, id)
            if (index < 0) return
            val record = subscriptions.optJSONObject(index) ?: return
            edit(record)
            subscriptions.put(index, record)
            saveSubscriptions(subscriptions)
        }
    }

    // --- Internals -----------------------------------------------------------

    private data class Fetched(
        val servers: JSONArray,
        val errors: List<String>,
        val userinfo: JSONObject?,
        val metadata: JSONObject?,
        val displayUrl: String,
    )

    private var lastFetchError: String? = null

    /**
     * Android excludes ProtoGrid from its own VPN, so a direct subscription
     * request goes through the carrier. Try that direct path first — it is
     * faster and works on most networks. Only if it fails, retry through the
     * core's local mixed inbound while the tunnel is up.
     */
    private fun subscriptionProxy(): String {
        val status = VpnState.status.value
        return if (status == VpnStatus.Connected || status == VpnStatus.Connecting) {
            "http://127.0.0.1:$RULESET_PROXY_PORT"
        } else {
            ""
        }
    }

    private fun cachedHostIp(url: String): String {
        val host = runCatching { java.net.URI(url).host }.getOrNull() ?: return ""
        return AndroidSettings(appContext).subscriptionHostIps[host].orEmpty()
    }

    private fun fetchSubscriptionRaw(url: String): JSONObject? {
        val proxy = subscriptionProxy()
        // Прямой запрос первым: VPN — только запасной путь, если оператор
        // блокирует домен подписки.
        val attempts = if (proxy.isNotEmpty()) listOf("", proxy) else listOf("")
        var lastError: String? = null
        for (candidate in attempts) {
            // Для прямого запроса подставляем IP, разрешённый до поднятия VPN:
            // системный DNS внутри VPN указывает на 172.19.0.2 и приложению
            // с исключением из VPN недоступен.
            val hostIp = if (candidate.isEmpty()) cachedHostIp(url) else ""
            val raw = runCatching { CoreBridge.fetchSubscription(url, hwid(), candidate, hostIp) }
                .getOrElse {
                    lastError = it.message ?: "не удалось загрузить подписку"
                    android.util.Log.d(
                        "ProtoGridSub",
                        "attempt proxy=[$candidate] hostIp=[$hostIp] error=[$lastError]",
                    )
                    continue
                }
            val parsed = runCatching { JSONObject(raw) }.getOrElse {
                lastError = it.message ?: "некорректный ответ подписки"
                android.util.Log.d(
                    "ProtoGridSub",
                    "attempt proxy=[$candidate] parse error=[$lastError]",
                )
                continue
            }
            parsed.optString("error").takeIf { it.isNotBlank() }?.let {
                lastError = it
                android.util.Log.d(
                    "ProtoGridSub",
                    "attempt proxy=[$candidate] hostIp=[$hostIp] error=[$lastError]",
                )
                continue
            }
            android.util.Log.d(
                "ProtoGridSub",
                "attempt proxy=[$candidate] hostIp=[$hostIp] ok",
            )
            return parsed
        }
        lastFetchError = lastError
        return null
    }

    private fun fetchSubscription(url: String): Fetched? {
        lastFetchError = null
        val parsed = fetchSubscriptionRaw(url) ?: return null
        val rawServers = parsed.optJSONArray("servers") ?: JSONArray()
        val errors = buildList {
            parsed.optJSONArray("errors")?.let { array ->
                for (index in 0 until array.length()) {
                    array.optString(index).takeIf { it.isNotBlank() }?.let(::add)
                }
            }
        }.toMutableList()
        val servers = JSONArray()
        var skipped = 0
        for (index in 0 until rawServers.length()) {
            val item = rawServers.optJSONObject(index) ?: continue
            if (!supportedByCore(item)) {
                skipped++
                continue
            }
            servers.put(item)
        }
        if (skipped > 0) {
            errors += "Пропущено серверов: $skipped — Lite поддерживает VLESS/Reality по TCP и Hysteria2"
        }
        return Fetched(
            servers = servers,
            errors = errors,
            userinfo = parsed.optJSONObject("userinfo"),
            metadata = parsed.optJSONObject("metadata"),
            displayUrl = parsed.optString("display_url"),
        )
    }

    /** Lite libbox registers VLESS over plain TCP and Hysteria2. */
    private fun supportedByCore(item: JSONObject): Boolean {
        if (!BuildConfig.LITE_CORE) return true
        val protocol = item.optString("protocol").lowercase()
        if (protocol == "hysteria2") return true
        val transport = item.optString("transport").ifBlank { "tcp" }.lowercase()
        return protocol == "vless" && transport == "tcp"
    }

    /**
     * Appends `incoming` servers, tagging them with `subscriptionId`. Servers
     * that belonged to the same subscription before keep their old id so the
     * active choice survives a refresh.
     */
    private fun insertSubscriptionServers(
        incoming: JSONArray,
        subscriptionId: String,
        previous: Map<String, String>?,
    ): Int {
        val existing = storedServers()
        val kept = JSONArray()
        val indexByKey = mutableMapOf<String, Int>()
        // Keep resolved flags across a refresh: providers send names and
        // addresses, not countries, so a re-import would otherwise drop them.
        val oldCountries = mutableMapOf<String, String>()
        val oldExits = mutableMapOf<String, Pair<String, String>>()
        for (index in 0 until existing.length()) {
            val item = existing.optJSONObject(index) ?: continue
            if (subscriptionIdOf(item) == subscriptionId) {
                val code = item.optString("country").trim()
                if (code.length == 2) oldCountries[keyOf(item)] = code
                val exit = item.optString("exit_country").trim()
                if (exit.length == 2) {
                    oldExits[keyOf(item)] = exit to item.optString("exit_ip")
                }
                continue
            }
            indexByKey[keyOf(item)] = kept.length()
            kept.put(item)
        }

        val reused = previous?.toMutableMap() ?: mutableMapOf()
        var added = 0
        for (index in 0 until incoming.length()) {
            val item = incoming.optJSONObject(index)?.let { JSONObject(it.toString()) } ?: continue
            item.put("subscription_id", subscriptionId)
            val key = keyOf(item)
            if (item.optString("country").trim().isEmpty()) {
                oldCountries[key]?.let { item.put("country", it) }
            }
            if (item.optString("exit_country").trim().isEmpty()) {
                oldExits[key]?.let { (country, ip) ->
                    item.put("exit_country", country)
                    if (ip.isNotEmpty()) item.put("exit_ip", ip)
                }
            }
            val oldId = reused.remove(key)
            if (oldId != null) {
                item.put("id", oldId)
                kept.put(item)
                added++
                continue
            }
            val existingIndex = indexByKey[key]
            if (existingIndex != null) {
                // The same server was added by hand before: link it to the
                // subscription instead of creating a duplicate.
                val existingItem = kept.optJSONObject(existingIndex)
                if (existingItem != null && subscriptionIdOf(existingItem).isBlank()) {
                    existingItem.put("subscription_id", subscriptionId)
                }
                continue
            }
            indexByKey[key] = kept.length()
            kept.put(item)
            added++
        }
        secure.write(KEY_SERVERS, kept.toString())
        return added
    }

    private fun ensureActive() {
        val servers = storedServers()
        val ids = mutableSetOf<String>()
        for (index in 0 until servers.length()) {
            servers.optJSONObject(index)?.optString("id")?.takeIf { it.isNotBlank() }?.let(ids::add)
        }
        val current = activeId()
        if (current != null && current in ids) return
        val editor = prefs.edit()
        val next = servers.optJSONObject(0)?.optString("id").orEmpty()
        if (next.isNotBlank()) editor.putString(KEY_ACTIVE, next) else editor.remove(KEY_ACTIVE)
        editor.apply()
    }

    private fun storedSubscriptions(): JSONArray =
        runCatching { JSONArray(secure.read(KEY_SUBSCRIPTIONS) ?: "[]") }
            .getOrDefault(JSONArray())

    private fun saveSubscriptions(array: JSONArray) {
        secure.write(KEY_SUBSCRIPTIONS, array.toString())
    }

    private fun indexOfSubscription(array: JSONArray, id: String): Int {
        for (index in 0 until array.length()) {
            if (array.optJSONObject(index)?.optString("id") == id) return index
        }
        return -1
    }

    private fun serverCountsBySubscription(): Map<String, Int> {
        val counts = mutableMapOf<String, Int>()
        val servers = storedServers()
        for (index in 0 until servers.length()) {
            val item = servers.optJSONObject(index) ?: continue
            if (!supportedByCore(item)) continue
            val id = subscriptionIdOf(item)
            if (id.isNotBlank()) counts[id] = (counts[id] ?: 0) + 1
        }
        return counts
    }

    /**
     * `subscription_id` is serialized as `null` by the Rust core and Android's
     * `optString` turns that into the literal `"null"`, so both spellings are
     * treated as "not linked".
     */
    private fun subscriptionIdOf(item: JSONObject): String =
        item.optString("subscription_id").takeUnless { it.isBlank() || it == "null" }.orEmpty()

    private fun keyOf(item: JSONObject): String = listOf(
        "protocol",
        "address",
        "port",
        "uuid",
        "password",
        "method",
        "service_name",
    ).joinToString("|") { item.optString(it) }

    private fun nowSeconds(): Long = System.currentTimeMillis() / 1000

    private fun defaultName(displayUrl: String): String =
        displayUrl.substringAfter("://").substringBefore('/').ifBlank { "Подписка" }

    /** Same idea as `subscription::display_url`: never show the token in the UI. */
    private fun displayUrl(raw: String): String {
        val trimmed = raw.trim()
        return trimmed.substringBefore('?').substringBefore('#')
    }

    /**
     * Stable per-install id for panels with HWID enforcement: without an
     * `x-hwid` header they answer 404 even for a valid subscription, and a new
     * id on every refresh would burn the provider's device limit.
     */
    private fun hwid(): String {
        prefs.getString(KEY_HWID, null)?.takeIf { it.isNotBlank() }?.let { return it }
        val id = UUID.randomUUID().toString().replace("-", "")
        prefs.edit().putString(KEY_HWID, id).commit()
        return id
    }

    private companion object {
        /** Serializes background workers and the manual refresh button. */
        val SUBSCRIPTION_LOCK = Any()
        const val PREFS = "protogrid"
        const val KEY_SERVERS = "servers"
        const val KEY_ACTIVE = "active"
        const val KEY_HWID = "hwid"
        const val KEY_SUBSCRIPTIONS = "subscriptions"
        const val DEFAULT_UPDATE_INTERVAL_HOURS = 12L
        const val MIN_UPDATE_INTERVAL_HOURS = 1L
        const val MAX_UPDATE_INTERVAL_HOURS = 730L
    }
}

/**
 * Unwraps plain deep links shared by Happ (`happ://add/…`), Hiddify
 * (`hiddify://import/…`), v2rayN/v2rayNG, Clash and sing-box.
 *
 * Returns `(name, url)`, or null when the text is not a client deep link.
 * Happ's encrypted `happ://crypt…` links are provider-protected and are not
 * decrypted here.
 */
internal fun unwrapClientLink(raw: String): Pair<String, String>? {
    val text = raw.trim()
    if (text.isEmpty()) return null
    val lower = text.lowercase()
    val passthrough = listOf(
        "happ://add/",
        "hiddify://import/",
        "hiddify://add/",
        "hiddify://install-config/",
        "hiddify://install-sub/",
        "hiddify://install-proxy/",
    )
    for (prefix in passthrough) {
        if (!lower.startsWith(prefix)) continue
        val rest = text.substring(prefix.length).trim()
        if (rest.isEmpty()) return null
        return splitLinkName(rest)
    }
    val query = listOf(
        "v2ray://install-config?",
        "v2rayn://install-config?",
        "v2rayng://install-config?",
        "clash://install-config?",
        "clashmeta://install-config?",
        "sing-box://import-remote-profile?",
    )
    for (prefix in query) {
        if (!lower.startsWith(prefix)) continue
        var url = ""
        var name = ""
        for (part in text.substring(prefix.length).split('&')) {
            val index = part.indexOf('=')
            if (index <= 0) continue
            val value = java.net.URLDecoder.decode(part.substring(index + 1), "UTF-8")
            when (part.substring(0, index)) {
                "url" -> url = value
                "name" -> name = value
            }
        }
        if (url.isBlank()) return null
        val (fragment, plainUrl) = splitLinkName(url)
        return (name.ifBlank { fragment }) to plainUrl
    }
    return null
}

private fun splitLinkName(text: String): Pair<String, String> {
    val index = text.indexOf('#')
    if (index < 0) return "" to text.trim()
    val name = java.net.URLDecoder.decode(text.substring(index + 1), "UTF-8").trim()
    return name to text.substring(0, index).trim()
}

/** ISO 3166-1 alpha-2 code, or null when the text is not a code. */
private fun normalizeCountry(raw: String?): String? {
    val code = raw?.trim()?.uppercase().orEmpty()
    return code.takeIf { it.length == 2 && it.all { c -> c in 'A'..'Z' } }
}
