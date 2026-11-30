package app.protogrid.client.vpn

import app.protogrid.client.data.ProfileSummary
import app.protogrid.client.data.RULESET_PROXY_PORT
import java.net.HttpURLConnection
import java.net.InetSocketAddress
import java.net.Proxy
import java.net.Socket
import java.net.URL

/**
 * Health probe and rotation rules for the Android client.
 *
 * The desktop build has had a watchdog for a long time (`engine.rs`): it probes
 * the tunnel, counts consecutive failures, rotates to the next saved server and,
 * before giving up, re-reads the subscription. Android had none of that: a
 * blocked node left the user with a dead tunnel until they picked another server
 * by hand. The numbers below are copied from the desktop so both clients behave
 * the same on the same outage.
 *
 * The probe goes through the core's loopback `mixed` inbound (`ruleset-in`): the
 * app itself is excluded from its own VPN, so that port is the only way to send
 * traffic *into* the tunnel. A plain HTTP request to a real host therefore tests
 * the whole path — endpoint, handshake and exit node — not just a local port.
 */
object FailoverController {
    /** What a blocked DPI path answers: 204 without a body, small and cacheable. */
    private const val PROBE_URL = "https://www.gstatic.com/generate_204"

    /** A DPI drop usually lasts 10–30 s, so a slow watchdog is useless. */
    const val PROBE_INTERVAL_MS = 6_000L
    const val PROBE_TIMEOUT_MS = 5_000
    /** Direct TCP check used to tell a dead endpoint from a degraded path. */
    const val ENDPOINT_TIMEOUT_MS = 3_000

    /** A dead port will not recover by waiting; a degraded path gets patience. */
    const val DEAD_FAILURES = 2
    const val DEGRADED_FAILURES = 4

    /** Failed servers stay out of rotation for this long. */
    const val COOLDOWN_MS = 5 * 60_000L
    const val DEAD_MIN_GAP_MS = 15_000L
    const val DEGRADED_MIN_GAP_MS = 45_000L
    /** Floor between two "refresh because nobody answers" attempts. */
    const val REFRESH_MIN_GAP_MS = 5 * 60_000L

    /** True when the core carried a real request end to end. */
    fun probeTunnel(port: Int = RULESET_PROXY_PORT): Boolean {
        val proxy = Proxy(Proxy.Type.HTTP, InetSocketAddress("127.0.0.1", port))
        return try {
            val connection = URL(PROBE_URL).openConnection(proxy) as HttpURLConnection
            connection.connectTimeout = PROBE_TIMEOUT_MS
            connection.readTimeout = PROBE_TIMEOUT_MS
            connection.instanceFollowRedirects = false
            connection.requestMethod = "GET"
            connection.setRequestProperty("User-Agent", "ProtoGrid-health")
            try {
                connection.responseCode in 200..399
            } finally {
                connection.disconnect()
            }
        } catch (_: Exception) {
            false
        }
    }

    /** Direct TCP connect to the endpoint, outside the tunnel. */
    fun endpointAlive(profile: ProfileSummary): Boolean = try {
        Socket().use { socket ->
            socket.connect(InetSocketAddress(profile.address, profile.port), ENDPOINT_TIMEOUT_MS)
        }
        true
    } catch (_: Exception) {
        false
    }

    /**
     * Next server after [currentId] in list order, wrapping around, skipping the
     * current one and everything still cooling down. When every other server is
     * cooling down the least recently failed one is returned: waiting out the
     * whole cooldown on a dead endpoint looks like a hang.
     */
    fun nextProfile(
        profiles: List<ProfileSummary>,
        currentId: String?,
        failedAt: Map<String, Long>,
        now: Long,
    ): ProfileSummary? {
        if (profiles.size < 2) return null
        fun coolingDown(id: String): Boolean =
            failedAt[id]?.let { now - it < COOLDOWN_MS } == true

        val start = profiles.indexOfFirst { it.id == currentId }
        if (start >= 0) {
            for (step in 1 until profiles.size) {
                val candidate = profiles[(start + step) % profiles.size]
                if (candidate.id == currentId || coolingDown(candidate.id)) continue
                return candidate
            }
        } else {
            profiles.firstOrNull { !coolingDown(it.id) }?.let { return it }
        }
        // Everything is cooling down (or the active id is gone): take the one
        // whose failure is oldest, never the current one.
        return profiles
            .filter { it.id != currentId }
            .minByOrNull { failedAt[it.id] ?: Long.MIN_VALUE }
            ?: profiles.firstOrNull()
    }

    /**
     * Profiles that are new or whose endpoint changed since [before] (id →
     * address:port). Their failure marks are cleared after a refresh, so links
     * the provider just replaced get another try; identical ones keep the
     * cooldown, or a provider-wide block would rotate on every refresh.
     */
    fun changedProfiles(
        before: Map<String, String>,
        after: List<ProfileSummary>,
    ): List<String> = after
        .filter { before[it.id] != it.endpoint }
        .map { it.id }
}
