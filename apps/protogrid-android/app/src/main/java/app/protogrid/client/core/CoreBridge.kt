package app.protogrid.client.core

import android.util.Log
import app.protogrid.client.BuildConfig

/**
 * JNI bridge into `crates/protogrid-mobile`.
 *
 * Both functions return JSON. Errors are reported as `{ "error": "..." }`
 * instead of throwing across the JNI boundary.
 */
object CoreBridge {
    init {
        System.loadLibrary("protogrid_mobile")
        // Older bundled x86_64 libraries (used by the emulator) may not export
        // setLiteMode yet. Do not let a missing optional JNI symbol poison the
        // whole class: parseLinks/buildConfig are still available.
        runCatching { setLiteMode(BuildConfig.LITE_CORE) }
            .onFailure { Log.w(TAG, "setLiteMode is unavailable in the bundled core", it) }
    }

    private const val TAG = "ProtoGridCore"

    /**
     * Tells the shared Rust core whether this APK links the Lite libbox.
     * Lite only registers VLESS over TCP, so the config builder must reject
     * every other protocol and transport before the core tries to run them.
     */
    @JvmStatic
    external fun setLiteMode(enabled: Boolean)

    /** Returns `{ "servers": [...], "errors": [...] }`. */
    @JvmStatic
    external fun parseLinks(input: String): String

    /**
     * Downloads a subscription URL through ProtoGrid-core.
     *
     * `hwid` is the stable per-install device id: panels with HWID enforcement
     * (Remnawave and friends) answer `404` without it. Pass the same value on
     * every refresh so the provider does not count a new device each time.
     *
     * Returns `{ "servers": [...], "errors": [...], "userinfo": {...} | null,
     * "metadata": {...}, "display_url": "..." }` or `{ "error": "..." }`.
     * Blocks for up to 30 s, so call it from a background dispatcher.
     *
     * `proxy` is an empty string or an HTTP proxy such as
     * `http://127.0.0.1:2081`; the app passes the core's local mixed inbound
     * while the tunnel is up so the request does not leave through the carrier
     * directly. `hostIp` pins the subscription host to a cached address,
     * bypassing the VPN's DNS for the direct attempt.
     */
    @JvmStatic
    external fun fetchSubscription(
        url: String,
        hwid: String,
        proxy: String,
        hostIp: String,
    ): String

    /**
     * Resolves the flag country for every server with the same rules as the
     * desktop badge: an explicit route in the name (`RU → DE`) first, then the
     * stored GeoIP code, then name hints.
     *
     * `serversJson` is an array of `{ "id", "name", "address", "country" }`.
     * Returns `{ "countries": { "<id>": "DE" } }` or `{ "error": "..." }`.
     * Blocks while GeoIP lookups run, so call it from a background dispatcher.
     */
    @JvmStatic
    external fun resolveCountries(serversJson: String): String

    /**
     * Returns the effective rules of the selected preset as a JSON array.
     * Used by the Android routing screen to show the read-only rule list and
     * to copy it into a custom profile.
     */
    @JvmStatic
    external fun presetRules(routingJson: String): String

    /** Returns a ProtoGrid-core configuration or `{ "error": "..." }`. */
    @JvmStatic
    external fun buildConfig(
        serversJson: String,
        activeId: String,
        routingJson: String,
        apiSecret: String,
    ): String

    /**
     * Seeds bundled GeoIP/GeoSite `.srs` files, then downloads/refreshes stale
     * ones for the effective routing preset; returns a JSON status.
     */
    @JvmStatic
    external fun prepareRuleSets(routingJson: String, dir: String, maxAgeSeconds: Long): String
}
