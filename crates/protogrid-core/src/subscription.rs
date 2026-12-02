use std::time::Duration;

use reqwest::header::HeaderMap;
use serde::{Deserialize, Serialize};

use crate::link::{parse_links, ParseOutcome};
use crate::model::Server;
use crate::util::{b64_decode_string, decode_uri_component};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SubUserInfo {
    /// Bytes uploaded according to the subscription provider.
    pub upload: u64,
    /// Bytes downloaded according to the subscription provider.
    pub download: u64,
    /// Traffic limit in bytes. Zero means "not reported".
    pub total: u64,
    /// Unix timestamp (seconds) when the subscription expires. Zero means "not reported".
    pub expire: i64,
}

impl SubUserInfo {
    pub fn used(&self) -> u64 {
        self.upload.saturating_add(self.download)
    }
}

/// Provider-supplied subscription metadata. The names follow the de facto
/// subscription headers used by Remnawave, Marzban, Xboard and the clients they
/// target, so a provider only has to keep sending what it already sends.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SubscriptionMeta {
    /// Display name: `profile-title`, `subscription-name` or the
    /// `content-disposition` filename.
    pub title: String,
    /// Free-form description from `profile-description`. Some providers put it
    /// on the second line of a base64 `profile-title` instead.
    pub description: String,
    /// Short announcement from `announce`, usually shown as a banner.
    pub announce: String,
    /// Support page from `support-url`.
    pub support_url: String,
    /// Provider account/subscription page from `profile-web-page-url`.
    pub web_page_url: String,
    /// Refresh interval in hours requested by `profile-update-interval`.
    /// Zero means "not reported"; the client then uses its own default.
    pub update_interval_hours: u64,
    /// Endpoint for the exit-IP lookup from `ipinfo-url` (Hiddify extension).
    /// Empty means "use the client's built-in providers".
    pub ipinfo_url: String,
}

impl SubscriptionMeta {
    pub fn is_empty(&self) -> bool {
        self.title.is_empty()
            && self.description.is_empty()
            && self.announce.is_empty()
            && self.support_url.is_empty()
            && self.web_page_url.is_empty()
            && self.update_interval_hours == 0
            && self.ipinfo_url.is_empty()
    }
}

#[derive(Debug)]
pub struct FetchedSubscription {
    pub servers: Vec<Server>,
    pub errors: Vec<String>,
    pub userinfo: Option<SubUserInfo>,
    pub metadata: SubscriptionMeta,
}

/// Parse the `subscription-userinfo` header used by most providers.
pub fn parse_userinfo(header: &str) -> SubUserInfo {
    let mut info = SubUserInfo::default();
    for part in header.split(';') {
        let Some((key, value)) = part.split_once('=') else {
            continue;
        };
        let value = value.trim().parse::<i64>().unwrap_or(0);
        match key.trim().to_ascii_lowercase().as_str() {
            "upload" => info.upload = value.max(0) as u64,
            "download" => info.download = value.max(0) as u64,
            "total" => info.total = value.max(0) as u64,
            "expire" => info.expire = value,
            _ => {}
        }
    }
    info
}

pub fn parse_subscription_body(text: &str) -> ParseOutcome {
    parse_links(text)
}

/// Decode the `base64:` / `rwEncodeBase64:` prefixes used for non-Latin
/// titles and announcements. Invalid base64 falls back to the raw value so a
/// provider mistake does not hide the header completely.
fn decode_header_text(raw: &str) -> String {
    let raw = raw.trim();
    let lower = raw.to_ascii_lowercase();
    for prefix in ["base64:", "rwencodebase64:"] {
        if lower.starts_with(prefix) {
            if let Some(text) = b64_decode_string(&raw[prefix.len()..]) {
                return text.trim().to_string();
            }
            break;
        }
    }
    raw.to_string()
}

/// A `profile-title` may carry the name on the first line and a description on
/// the rest. Keep both instead of dropping everything after the newline.
fn split_title_description(title: &mut String, description: &mut String) {
    if !description.is_empty() {
        return;
    }
    let Some((first, rest)) = title.split_once('\n') else {
        return;
    };
    let rest = rest.trim();
    if rest.is_empty() {
        return;
    }
    *description = rest.to_string();
    *title = first.trim().to_string();
}

fn header_text(headers: &HeaderMap, name: &str) -> Option<String> {
    let value = headers.get(name)?.to_str().ok()?.trim();
    if value.is_empty() || value.eq_ignore_ascii_case("null") {
        return None;
    }
    Some(decode_header_text(value))
}

/// `profile-update-interval` is a number of hours. Providers occasionally send
/// a fractional value or a trailing `h`, so accept both and keep the result in
/// the sane 1 hour..7 days range.
fn parse_update_interval(raw: &str) -> Option<u64> {
    let raw = raw.trim().trim_end_matches(&['h', 'H'][..]).trim();
    let hours: f64 = raw.parse().ok()?;
    if !hours.is_finite() || hours <= 0.0 {
        return None;
    }
    Some((hours.round() as u64).clamp(1, 24 * 7))
}

fn header_url(headers: &HeaderMap, name: &str) -> Option<String> {
    let value = headers.get(name)?.to_str().ok()?.trim();
    if value.is_empty() {
        return None;
    }
    let lower = value.to_ascii_lowercase();
    if lower.starts_with("https://") || lower.starts_with("http://") {
        Some(value.to_string())
    } else {
        None
    }
}

fn filename_from_disposition(value: &str) -> Option<String> {
    for part in value.split(';').skip(1) {
        let Some((key, value)) = part.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim().trim_matches('"');
        if key.eq_ignore_ascii_case("filename*") {
            // RFC 5987: charset'language'percent-encoded-name
            let encoded = value.splitn(3, '\'').nth(2).unwrap_or(value);
            if !encoded.is_empty() {
                return Some(decode_uri_component(encoded));
            }
        } else if key.eq_ignore_ascii_case("filename") && !value.is_empty() {
            return Some(value.to_string());
        }
    }
    None
}

fn strip_subscription_extension(name: &str) -> String {
    let name = name.trim();
    let lower = name.to_ascii_lowercase();
    for extension in [".txt", ".yaml", ".yml", ".json"] {
        if lower.ends_with(extension) {
            return name[..name.len() - extension.len()].to_string();
        }
    }
    name.to_string()
}

fn metadata_from_headers(headers: &HeaderMap) -> SubscriptionMeta {
    let mut metadata = SubscriptionMeta::default();
    metadata.title = header_text(headers, "profile-title")
        .or_else(|| header_text(headers, "subscription-name"))
        .unwrap_or_default();
    metadata.description = header_text(headers, "profile-description").unwrap_or_default();
    metadata.announce = header_text(headers, "announce").unwrap_or_default();
    metadata.support_url = header_url(headers, "support-url").unwrap_or_default();
    metadata.web_page_url = header_url(headers, "profile-web-page-url").unwrap_or_default();
    metadata.ipinfo_url = header_url(headers, "ipinfo-url").unwrap_or_default();
    metadata.update_interval_hours = headers
        .get("profile-update-interval")
        .and_then(|value| value.to_str().ok())
        .and_then(parse_update_interval)
        .unwrap_or(0);
    if metadata.title.is_empty() {
        if let Some(name) = headers
            .get("content-disposition")
            .and_then(|value| value.to_str().ok())
            .and_then(filename_from_disposition)
        {
            metadata.title = strip_subscription_extension(&name);
        }
    }
    split_title_description(&mut metadata.title, &mut metadata.description);
    metadata
}

/// Some static hosts cannot set response headers, so clients accept the same
/// values as `#profile-title: ...` / `//announce: ...` comment lines. Return the
/// metadata and the body with those lines removed before link parsing.
fn split_inline_metadata(body: &str) -> (SubscriptionMeta, String) {
    let mut metadata = SubscriptionMeta::default();
    let mut kept = String::with_capacity(body.len());
    for line in body.lines() {
        let trimmed = line.trim_start();
        let comment = trimmed
            .strip_prefix('#')
            .or_else(|| trimmed.strip_prefix("//"))
            .map(str::trim_start);
        if let Some(comment) = comment {
            if let Some((key, value)) = comment.split_once(':') {
                let key = key.trim().to_ascii_lowercase();
                let value = value.trim();
                match key.as_str() {
                    "profile-title" | "subscription-name" => {
                        if metadata.title.is_empty() {
                            metadata.title = decode_header_text(value);
                        }
                    }
                    "profile-description" => {
                        if metadata.description.is_empty() {
                            metadata.description = decode_header_text(value);
                        }
                    }
                    "announce" => {
                        if metadata.announce.is_empty() {
                            metadata.announce = decode_header_text(value);
                        }
                    }
                    "support-url" => {
                        if metadata.support_url.is_empty() {
                            let lower = value.to_ascii_lowercase();
                            if lower.starts_with("https://") || lower.starts_with("http://") {
                                metadata.support_url = value.to_string();
                            }
                        }
                    }
                    "profile-web-page-url" => {
                        if metadata.web_page_url.is_empty() {
                            let lower = value.to_ascii_lowercase();
                            if lower.starts_with("https://") || lower.starts_with("http://") {
                                metadata.web_page_url = value.to_string();
                            }
                        }
                    }
                    "profile-update-interval" => {
                        if metadata.update_interval_hours == 0 {
                            metadata.update_interval_hours =
                                parse_update_interval(value).unwrap_or(0);
                        }
                    }
                    "ipinfo-url" => {
                        if metadata.ipinfo_url.is_empty() {
                            let lower = value.to_ascii_lowercase();
                            if lower.starts_with("https://") || lower.starts_with("http://") {
                                metadata.ipinfo_url = value.to_string();
                            }
                        }
                    }
                    _ => {}
                }
                if matches!(
                    key.as_str(),
                    "profile-title"
                        | "subscription-name"
                        | "profile-description"
                        | "announce"
                        | "support-url"
                        | "profile-web-page-url"
                        | "profile-update-interval"
                        | "ipinfo-url"
                ) {
                    continue;
                }
            }
        }
        kept.push_str(line);
        kept.push('\n');
    }
    split_title_description(&mut metadata.title, &mut metadata.description);
    (metadata, kept)
}

/// Headers win over inline values; fill only the gaps so a static host can add
/// the fields the CDN strips.
fn merge_metadata(target: &mut SubscriptionMeta, fallback: SubscriptionMeta) {
    if target.title.is_empty() {
        target.title = fallback.title;
    }
    if target.description.is_empty() {
        target.description = fallback.description;
    }
    if target.announce.is_empty() {
        target.announce = fallback.announce;
    }
    if target.support_url.is_empty() {
        target.support_url = fallback.support_url;
    }
    if target.web_page_url.is_empty() {
        target.web_page_url = fallback.web_page_url;
    }
    if target.update_interval_hours == 0 {
        target.update_interval_hours = fallback.update_interval_hours;
    }
    if target.ipinfo_url.is_empty() {
        target.ipinfo_url = fallback.ipinfo_url;
    }
    split_title_description(&mut target.title, &mut target.description);
}

/// Subscription URLs are credentials: they usually contain a token. Only
/// HTTPS is accepted so the token and the server list are never sent in clear
/// text. Redirects to plain HTTP are stopped for the same reason.
fn validate_subscription_url(raw: &str) -> Result<url::Url, String> {
    let url = url::Url::parse(raw.trim()).map_err(|_| "некорректный адрес подписки".to_string())?;
    if url.scheme() != "https" {
        return Err("адрес подписки должен начинаться с https://".into());
    }
    if url.host_str().unwrap_or_default().is_empty() {
        return Err("в адресе подписки нет хоста".into());
    }
    Ok(url)
}

/// URL for display in logs and UI: the query string is almost always the
/// subscription token, so it is replaced with an ellipsis.
pub fn display_url(raw: &str) -> String {
    let raw = raw.trim();
    let Ok(mut url) = url::Url::parse(raw) else {
        return raw.split(['?', '#']).next().unwrap_or(raw).to_string();
    };
    let _ = url.set_username("");
    let _ = url.set_password(None);
    if url.query().is_some() {
        url.set_query(None);
    }
    url.to_string()
}

/// A stable 32-hex device id in the format Remnawave-compatible panels expect
/// in the `x-hwid` header. It must survive restarts: the provider counts unique
/// ids as devices and refuses the subscription once its limit is reached.
pub fn new_hwid() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// Panels with HWID enforcement answer `404` for a valid subscription when the
/// request has no `x-hwid` header, so every download presents the same device
/// id. `None` keeps the old behavior for callers without a stored id.
pub async fn fetch_subscription(url: &str) -> Result<FetchedSubscription, String> {
    fetch_subscription_with_hwid(url, None, None, None).await
}

/// Download a subscription. `proxy` is an optional HTTP proxy (the Android
/// build passes the local `ruleset-in` mixed inbound so the request leaves
/// through the tunnel instead of the carrier's direct network). `host_ip`
/// pins the subscription host to a known address: on Android the system DNS
/// belongs to the VPN while it is up, so an excluded app cannot resolve the
/// provider directly; caching the IP before the tunnel starts keeps the direct
/// attempt working even when the active node is dead.
pub async fn fetch_subscription_with_hwid(
    url: &str,
    hwid: Option<&str>,
    proxy: Option<&str>,
    host_ip: Option<&str>,
) -> Result<FetchedSubscription, String> {
    let url = validate_subscription_url(url)?;

    let mut builder = reqwest::Client::builder()
        .user_agent(format!("ProtoGrid/{}", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.url().scheme() == "https" {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }));
    if let Some(host_ip) = host_ip.map(str::trim).filter(|value| !value.is_empty()) {
        if let Some(host) = url.host_str() {
            let ip: std::net::IpAddr = host_ip
                .parse()
                .map_err(|e| format!("некорректный IP подписки: {e}"))?;
            let port = url.port_or_known_default().unwrap_or(443);
            builder = builder.resolve(host, std::net::SocketAddr::new(ip, port));
        }
    }
    builder = match proxy.map(str::trim).filter(|value| !value.is_empty()) {
        Some(proxy) => {
            let proxy = reqwest::Proxy::all(proxy)
                .map_err(|e| format!("некорректный прокси подписки: {e}"))?;
            builder.proxy(proxy)
        }
        None => builder.no_proxy(),
    };
    let client = builder
        .build()
        .map_err(|e| format!("не удалось создать HTTP-клиент: {e}"))?;

    let mut request = client.get(url).header("Accept", "*/*");
    if let Some(hwid) = hwid.map(str::trim).filter(|value| !value.is_empty()) {
        request = request
            .header("x-hwid", hwid)
            .header("x-device-os", std::env::consts::OS);
    }
    let response = request
        .send()
        .await
        // `without_url` keeps the subscription token out of the message that
        // is stored in config.json and written to the journal.
        .map_err(|e| format!("не удалось загрузить подписку: {}", e.without_url()))?;

    if !response.status().is_success() {
        // Remnawave-style panels answer 404 when the account has no free HWID
        // slots; without this check the user only sees a bare "404".
        let hwid_limit = response
            .headers()
            .get("x-hwid-max-devices-reached")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.eq_ignore_ascii_case("true"));
        if hwid_limit {
            return Err(
                "лимит устройств подписки исчерпан: удалите старое устройство в кабинете провайдера"
                    .into(),
            );
        }
        return Err(format!("сервер подписки ответил {}", response.status()));
    }

    if let Some(length) = response.content_length() {
        if length > 16 * 1024 * 1024 {
            return Err("подписка слишком большая (больше 16 МБ)".into());
        }
    }

    let userinfo = response
        .headers()
        .get("subscription-userinfo")
        .and_then(|value| value.to_str().ok())
        .map(parse_userinfo);
    let header_metadata = metadata_from_headers(response.headers());

    let bytes = response
        .bytes()
        .await
        .map_err(|e| format!("не удалось прочитать ответ подписки: {}", e.without_url()))?;
    if bytes.len() > 16 * 1024 * 1024 {
        return Err("подписка слишком большая (больше 16 МБ)".into());
    }

    let mut text = String::from_utf8(bytes.to_vec())
        .map_err(|_| "ответ подписки не является текстом (UTF-8)".to_string())?;
    if let Some(stripped) = text.strip_prefix('\u{feff}') {
        text = stripped.to_string();
    }

    let (inline_metadata, body) = split_inline_metadata(&text);
    let outcome = parse_subscription_body(&body);
    if outcome.servers.is_empty() {
        let reason = if outcome.errors.is_empty() {
            "в подписке не найдено серверов".to_string()
        } else {
            crate::link::display_error_list(&outcome.errors)
        };
        return Err(reason);
    }

    let mut metadata = header_metadata;
    merge_metadata(&mut metadata, inline_metadata);

    Ok(FetchedSubscription {
        servers: outcome.servers,
        errors: outcome.errors,
        userinfo,
        metadata,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;
    use reqwest::header::HeaderValue;

    #[test]
    fn userinfo_header() {
        let info = parse_userinfo("upload=100; download=200; total=10000; expire=1700000000");
        assert_eq!(info.used(), 300);
        assert_eq!(info.total, 10000);
        assert_eq!(info.expire, 1_700_000_000);
    }

    #[test]
    fn reads_profile_metadata_headers() {
        let mut headers = HeaderMap::new();
        headers.insert("profile-title", HeaderValue::from_static("base64:TXkgVlBO"));
        headers.insert(
            "profile-description",
            HeaderValue::from_static("base64:RmFzdCBhbmQgc3RhYmxl"),
        );
        headers.insert(
            "announce",
            HeaderValue::from_static("base64:TWFpbnRlbmFuY2UgYXQgMzowMA=="),
        );
        headers.insert(
            "support-url",
            HeaderValue::from_static("https://t.me/support"),
        );
        headers.insert(
            "profile-web-page-url",
            HeaderValue::from_static("https://example.com/account"),
        );
        headers.insert("profile-update-interval", HeaderValue::from_static("24"));
        headers.insert(
            "ipinfo-url",
            HeaderValue::from_static("https://ip.example/geo"),
        );
        let metadata = metadata_from_headers(&headers);
        assert_eq!(metadata.title, "My VPN");
        assert_eq!(metadata.description, "Fast and stable");
        assert_eq!(metadata.announce, "Maintenance at 3:00");
        assert_eq!(metadata.support_url, "https://t.me/support");
        assert_eq!(metadata.web_page_url, "https://example.com/account");
        assert_eq!(metadata.update_interval_hours, 24);
        assert_eq!(metadata.ipinfo_url, "https://ip.example/geo");
    }

    #[test]
    fn update_interval_accepts_hours_and_clamps() {
        assert_eq!(parse_update_interval("12"), Some(12));
        assert_eq!(parse_update_interval(" 6h "), Some(6));
        assert_eq!(parse_update_interval("0.5"), Some(1));
        assert_eq!(parse_update_interval("0"), None);
        assert_eq!(parse_update_interval("-3"), None);
        assert_eq!(parse_update_interval("soon"), None);
        assert_eq!(parse_update_interval("1000"), Some(24 * 7));
    }

    #[test]
    fn content_disposition_is_a_title_fallback() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "content-disposition",
            HeaderValue::from_static("attachment; filename=\"my-vpn.yaml\""),
        );
        assert_eq!(metadata_from_headers(&headers).title, "my-vpn");
    }

    #[test]
    fn title_second_line_becomes_description() {
        let mut title = "My VPN\nFast and stable".to_string();
        let mut description = String::new();
        split_title_description(&mut title, &mut description);
        assert_eq!(title, "My VPN");
        assert_eq!(description, "Fast and stable");
    }

    #[test]
    fn inline_metadata_is_stripped_and_headers_win() {
        let body = "#profile-title: Inline VPN\n\
                    #profile-description: Inline description\n\
                    #support-url: https://t.me/inline\n\
                    #profile-update-interval: 6\n\
                    #ipinfo-url: https://ip.example/geo\n\
                    vless://11111111-1111-1111-1111-111111111111@a.example:443#A\n";
        let (inline, cleaned) = split_inline_metadata(body);
        assert_eq!(inline.title, "Inline VPN");
        assert_eq!(inline.description, "Inline description");
        assert_eq!(inline.support_url, "https://t.me/inline");
        assert_eq!(inline.update_interval_hours, 6);
        assert_eq!(inline.ipinfo_url, "https://ip.example/geo");
        assert!(!cleaned.contains("profile-title"));
        assert!(!cleaned.contains("profile-update-interval"));
        assert!(!cleaned.contains("ipinfo-url"));
        assert!(cleaned.contains("vless://"));

        let mut header = SubscriptionMeta {
            title: "Header VPN".into(),
            ..Default::default()
        };
        merge_metadata(&mut header, inline);
        assert_eq!(header.title, "Header VPN");
        assert_eq!(header.description, "Inline description");
    }

    #[test]
    fn base64_subscription() {
        let raw = "vless://11111111-1111-1111-1111-111111111111@a.example:443#A\nss://YWVzLTI1Ni1nY206cGFzcw==@b.example:8388#B";
        let encoded = base64::engine::general_purpose::STANDARD.encode(raw);
        let outcome = parse_subscription_body(&encoded);
        assert_eq!(outcome.servers.len(), 2, "{:?}", outcome.errors);
        assert_eq!(outcome.errors.len(), 0);
    }

    #[test]
    fn clash_yaml_body() {
        let yaml = r#"
proxies:
  - {name: A, type: ss, server: a.example, port: 8388, cipher: aes-256-gcm, password: pass}
"#;
        let outcome = parse_subscription_body(yaml);
        assert_eq!(outcome.servers.len(), 1);
    }

    #[test]
    fn display_url_hides_token_and_credentials() {
        let shown = display_url("https://user:pass@example.com/sub?token=secret#x");
        assert!(!shown.contains("secret"));
        assert!(!shown.contains("pass"));
        assert!(shown.starts_with("https://example.com/sub"));
    }

    #[test]
    fn subscription_url_requires_https() {
        assert!(validate_subscription_url("https://example.com/sub?token=x").is_ok());
        assert!(validate_subscription_url("http://example.com/sub?token=x").is_err());
        assert!(validate_subscription_url("ftp://example.com/sub").is_err());
        assert!(validate_subscription_url("https://").is_err());
    }

    #[test]
    fn hwid_is_a_stable_looking_hex_id() {
        let first = new_hwid();
        let second = new_hwid();
        assert_eq!(first.len(), 32);
        assert!(first.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_ne!(first, second);
    }
}
