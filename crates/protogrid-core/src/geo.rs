//! Automatic country detection for servers.
//!
//! The server list shows a flag next to every connection. The country comes
//! from a public IP geolocation service when the server is added and is stored
//! in [`Server::country`], so the lookup happens only once per address.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::OnceLock;
use std::time::Duration;

use serde_json::Value;

const LOOKUP_TIMEOUT: Duration = Duration::from_secs(4);

/// How long a failed country lookup is remembered. Without this a blocked or
/// rate-limited provider turns every launch and subscription refresh into the
/// same burst of requests, because a missing country looks like "never tried".
pub const NEGATIVE_TTL_SECS: i64 = 3 * 3600;

/// Normalized key for the negative cache. Host names are case-insensitive and
/// IPv6 literals may arrive in brackets.
pub fn cache_key(host: &str) -> String {
    host.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase()
}

/// Resolves the ISO 3166-1 alpha-2 country code for a server address.
///
/// Accepts an IP literal or a host name. Private and local addresses are
/// skipped because they cannot be geolocated. Errors are swallowed: a missing
/// country only means the badge falls back to the name initials.
pub async fn lookup_country(host: &str) -> Option<String> {
    let host = host.trim().trim_start_matches('[').trim_end_matches(']');
    if host.is_empty() {
        return None;
    }
    let ip = resolve(host).await?;
    if !is_public(ip) {
        return None;
    }
    let client = client()?;
    for url in endpoints(ip) {
        if let Some(code) = fetch(&url, client).await {
            return Some(code);
        }
    }
    None
}

fn client() -> Option<&'static reqwest::Client> {
    static CLIENT: OnceLock<Option<reqwest::Client>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                // Go straight to the provider: the system proxy often points at
                // our own core, which may be stopped while the UI is running.
                .no_proxy()
                .user_agent(concat!("ProtoGrid/", env!("CARGO_PKG_VERSION")))
                .connect_timeout(Duration::from_secs(3))
                .timeout(LOOKUP_TIMEOUT)
                .build()
                .ok()
        })
        .as_ref()
}

async fn resolve(host: &str) -> Option<IpAddr> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Some(ip);
    }
    let resolved = tokio::time::timeout(
        Duration::from_secs(4),
        tokio::net::lookup_host((host, 0_u16)),
    )
    .await
    .ok()?
    .ok()?;
    let mut fallback = None;
    for address in resolved {
        let ip = address.ip();
        if !is_public(ip) {
            continue;
        }
        if ip.is_ipv4() {
            return Some(ip);
        }
        fallback.get_or_insert(ip);
    }
    fallback
}

fn endpoints(ip: IpAddr) -> Vec<String> {
    vec![
        // ipwho.is follows the RIR registration more closely than the other
        // free services, which often geolocate hosting ranges to the wrong
        // country.
        format!("https://ipwho.is/{ip}?fields=success,country_code"),
        format!("https://api.country.is/{ip}"),
        format!("http://ip-api.com/json/{ip}?fields=status,countryCode"),
    ]
}

async fn fetch(url: &str, client: &reqwest::Client) -> Option<String> {
    let value: Value = client
        .get(url)
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?
        .json()
        .await
        .ok()?;
    // The providers use different field names for the same code.
    for field in ["country", "country_code", "countryCode"] {
        if let Some(code) = value.get(field).and_then(Value::as_str) {
            if let Some(code) = normalize_code(code) {
                return Some(code);
            }
        }
    }
    None
}

fn normalize_code(raw: &str) -> Option<String> {
    let code = raw.trim();
    if code.len() == 2 && code.bytes().all(|byte| byte.is_ascii_alphabetic()) {
        Some(code.to_ascii_uppercase())
    } else {
        None
    }
}

fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => is_public_v6(v6),
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(a == 0
        || a == 10
        || a == 127
        || (a == 100 && (64..=127).contains(&b))
        || (a == 169 && b == 254)
        || (a == 172 && (16..=31).contains(&b))
        || (a == 192 && b == 168)
        || (a == 192 && b == 0 && c == 0)
        || (a == 192 && b == 0 && c == 2)
        || (a == 198 && (b == 18 || b == 19))
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113)
        || a >= 224
        || ip == Ipv4Addr::BROADCAST)
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_public_v4(v4);
    }
    !(ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_multicast()
        || ip.is_unique_local()
        || ip.is_unicast_link_local())
}

/// ISO code from a subscription name when it spells the route out, e.g.
/// `RU→DE` or `🇷🇺 → 🇩🇪`. The entry endpoint often lives in another country
/// (a RU gateway in front of a DE node), and GeoIP only sees the entry
/// address, so the arrow suffix is the accurate hint for chained configs.
pub fn route_country(name: &str) -> Option<String> {
    const ARROWS: &[&str] = &["→", "⟶", "➜", "⇒", "»", "->", "=>"];
    let (index, width) = ARROWS
        .iter()
        .filter_map(|arrow| name.rfind(arrow).map(|index| (index, arrow.len())))
        .max_by_key(|(index, _)| *index)?;
    let suffix = name[index + width..].trim();
    if suffix.is_empty() {
        return None;
    }
    name_country(suffix)
}

/// ISO code from a flag emoji, a city/country word or a leading code such as
/// `DE-1` / `US Frankfurt`. Used when the name does not spell a route.
pub fn name_country(name: &str) -> Option<String> {
    if let Some(code) = emoji_country_code(name) {
        return Some(code);
    }
    let lower = name.to_lowercase();
    if let Some((_, code)) = PLACES.iter().find(|(needle, _)| lower.starts_with(needle)) {
        return Some((*code).to_string());
    }
    leading_country_code(name)
}

/// Country shown on the server badge. The measured exit IP is ground truth for
/// chained and `auto` configs. Without a measurement the provider's flag/city
/// label comes first — that is what Happ and other clients show. The route
/// suffix (`RU → DE`) is a ProtoGrid-specific hint and only fills the gap when
/// the label says nothing; GeoIP of the entry address is the last resort
/// because a gateway or CDN edge says nothing about the exit.
pub fn server_country(name: &str, stored: &str, exit: &str) -> Option<String> {
    if let Some(code) = stored_country(exit) {
        return Some(code);
    }
    if let Some(code) = name_country(name) {
        return Some(code);
    }
    if let Some(code) = route_country(name) {
        return Some(code);
    }
    stored_country(stored)
}

/// The stored GeoIP code, normalized, when it looks like ISO 3166-1 alpha-2.
pub fn stored_country(stored: &str) -> Option<String> {
    let stored = stored.trim();
    is_code(stored).then(|| stored.to_ascii_uppercase())
}

fn is_code(code: &str) -> bool {
    code.len() == 2 && code.bytes().all(|byte| byte.is_ascii_alphabetic())
}

/// Reads a country from the regional-indicator pair of a flag emoji, e.g.
/// `🇩🇪`. Many subscription names carry one even without a city name.
fn emoji_country_code(name: &str) -> Option<String> {
    fn regional(c: char) -> bool {
        ('\u{1F1E6}'..='\u{1F1FF}').contains(&c)
    }
    let mut previous = None;
    for current in name.chars() {
        if let Some(previous) = previous {
            if regional(previous) && regional(current) {
                let first = char::from_u32('A' as u32 + (previous as u32 - 0x1F1E6))?;
                let second = char::from_u32('A' as u32 + (current as u32 - 0x1F1E6))?;
                return Some(format!("{first}{second}"));
            }
        }
        previous = Some(current);
    }
    None
}

/// Words providers use for an automatic exit (`⚡ Автовыбор`, `Auto`, `Лучший`).
const DYNAMIC_WORDS: &[&str] = &[
    "автовыбор",
    "авто",
    "автоматически",
    "auto",
    "automatic",
    "лучший",
    "best",
];

/// True when the name marks a provider-side automatic entry instead of a
/// country: a leading non-flag emoji (`⚡`, `🌍`, `⭐`) or an "auto" word.
///
/// Such an entry has no country of its own — our chained entries all live in
/// RU while the traffic leaves from DE/US/SE — so the badge must show the
/// marker rather than the GeoIP flag of the entry point.
pub fn is_dynamic_name(name: &str) -> bool {
    fn regional(c: char) -> bool {
        ('\u{1F1E6}'..='\u{1F1FF}').contains(&c)
    }
    fn emoji(c: char) -> bool {
        ('\u{2190}'..='\u{2BFF}').contains(&c) || ('\u{1F000}'..='\u{1FAFF}').contains(&c)
    }
    let trimmed = name.trim();
    if let Some(first) = trimmed.chars().next() {
        if emoji(first) && !regional(first) {
            return true;
        }
    }
    let lower = trimmed.to_lowercase();
    DYNAMIC_WORDS.iter().any(|word| lower.starts_with(word))
}

/// Accepts names that start with an ISO code such as `DE-1` or `US Frankfurt`,
/// but not words that merely start with two letters (`Vless-…`).
fn leading_country_code(name: &str) -> Option<String> {
    let mut chars = name.trim_start().chars();
    let first = chars.next()?;
    let second = chars.next()?;
    if !first.is_ascii_alphabetic() || !second.is_ascii_alphabetic() {
        return None;
    }
    let third = chars.next();
    if third.is_some_and(char::is_alphabetic) {
        return None;
    }
    // "DE-1" and "de_2" are codes, "My server" is not.
    let separated = third.is_none()
        || third
            .is_some_and(|c| c.is_ascii_digit() || matches!(c, '-' | '_' | '·' | '|' | ':' | '.'));
    let uppercase = first.is_ascii_uppercase() && second.is_ascii_uppercase();
    if !separated && !uppercase {
        return None;
    }
    Some(format!(
        "{}{}",
        first.to_ascii_uppercase(),
        second.to_ascii_uppercase()
    ))
}

/// City and country words providers put in server names. Checked with
/// `starts_with`, so `Frankfurt-1` and `Germany #2` both match.
const PLACES: &[(&str, &str)] = &[
    ("нью-йорк", "US"),
    ("нью йорк", "US"),
    ("new york", "US"),
    ("лос-анджелес", "US"),
    ("los angeles", "US"),
    ("сан-франциско", "US"),
    ("san francisco", "US"),
    ("сан-паулу", "BR"),
    ("sao paulo", "BR"),
    ("são paulo", "BR"),
    ("буэнос-айрес", "AR"),
    ("buenos aires", "AR"),
    ("тель-авив", "IL"),
    ("tel aviv", "IL"),
    ("эр-рияд", "SA"),
    ("riyadh", "SA"),
    ("амстердам", "NL"),
    ("amsterdam", "NL"),
    ("франкфурт", "DE"),
    ("frankfurt", "DE"),
    ("хельсинки", "FI"),
    ("helsinki", "FI"),
    ("токио", "JP"),
    ("tokyo", "JP"),
    ("сингапур", "SG"),
    ("singapore", "SG"),
    ("лондон", "GB"),
    ("london", "GB"),
    ("париж", "FR"),
    ("paris", "FR"),
    ("берлин", "DE"),
    ("berlin", "DE"),
    ("варшава", "PL"),
    ("warsaw", "PL"),
    ("стамбул", "TR"),
    ("istanbul", "TR"),
    ("дубай", "AE"),
    ("dubai", "AE"),
    ("сеул", "KR"),
    ("seoul", "KR"),
    ("гонконг", "HK"),
    ("hong kong", "HK"),
    ("тайвань", "TW"),
    ("taiwan", "TW"),
    ("рига", "LV"),
    ("riga", "LV"),
    ("вильнюс", "LT"),
    ("vilnius", "LT"),
    ("таллин", "EE"),
    ("tallinn", "EE"),
    ("киев", "UA"),
    ("kyiv", "UA"),
    ("kiev", "UA"),
    ("москва", "RU"),
    ("moscow", "RU"),
    ("петербург", "RU"),
    ("saint petersburg", "RU"),
    ("алматы", "KZ"),
    ("almaty", "KZ"),
    ("ереван", "AM"),
    ("yerevan", "AM"),
    ("тбилиси", "GE"),
    ("tbilisi", "GE"),
    ("баку", "AZ"),
    ("baku", "AZ"),
    ("сидней", "AU"),
    ("sydney", "AU"),
    ("мельбурн", "AU"),
    ("melbourne", "AU"),
    ("торонто", "CA"),
    ("toronto", "CA"),
    ("монреаль", "CA"),
    ("montreal", "CA"),
    ("чикаго", "US"),
    ("chicago", "US"),
    ("майами", "US"),
    ("miami", "US"),
    ("даллас", "US"),
    ("dallas", "US"),
    ("сиэтл", "US"),
    ("seattle", "US"),
    ("ашберн", "US"),
    ("ashburn", "US"),
    ("финикс", "US"),
    ("phoenix", "US"),
    ("атланта", "US"),
    ("atlanta", "US"),
    ("денвер", "US"),
    ("denver", "US"),
    ("вашингтон", "US"),
    ("washington", "US"),
    ("хьюстон", "US"),
    ("houston", "US"),
    ("нью-джерси", "US"),
    ("new jersey", "US"),
    ("цюрих", "CH"),
    ("zurich", "CH"),
    ("вена", "AT"),
    ("vienna", "AT"),
    ("прага", "CZ"),
    ("prague", "CZ"),
    ("будапешт", "HU"),
    ("budapest", "HU"),
    ("бухарест", "RO"),
    ("bucharest", "RO"),
    ("софия", "BG"),
    ("sofia", "BG"),
    ("афины", "GR"),
    ("athens", "GR"),
    ("мадрид", "ES"),
    ("madrid", "ES"),
    ("лиссабон", "PT"),
    ("lisbon", "PT"),
    ("милан", "IT"),
    ("milan", "IT"),
    ("рим", "IT"),
    ("rome", "IT"),
    ("осло", "NO"),
    ("oslo", "NO"),
    ("стокгольм", "SE"),
    ("stockholm", "SE"),
    ("копенгаген", "DK"),
    ("copenhagen", "DK"),
    ("минск", "BY"),
    ("minsk", "BY"),
    ("кишинёв", "MD"),
    ("кишинев", "MD"),
    ("chisinau", "MD"),
    ("ташкент", "UZ"),
    ("tashkent", "UZ"),
    ("бишкек", "KG"),
    ("bishkek", "KG"),
    ("мумбаи", "IN"),
    ("mumbai", "IN"),
    ("дели", "IN"),
    ("delhi", "IN"),
    ("бангалор", "IN"),
    ("bangalore", "IN"),
    ("джакарта", "ID"),
    ("jakarta", "ID"),
    ("бангкок", "TH"),
    ("bangkok", "TH"),
    ("ханой", "VN"),
    ("hanoi", "VN"),
    ("манила", "PH"),
    ("manila", "PH"),
    ("каир", "EG"),
    ("cairo", "EG"),
    ("йоханнесбург", "ZA"),
    ("johannesburg", "ZA"),
    ("россия", "RU"),
    ("russia", "RU"),
    ("германия", "DE"),
    ("germany", "DE"),
    ("нидерланды", "NL"),
    ("netherlands", "NL"),
    ("финляндия", "FI"),
    ("finland", "FI"),
    ("япония", "JP"),
    ("japan", "JP"),
    ("сша", "US"),
    ("usa", "US"),
    ("united states", "US"),
    ("великобритания", "GB"),
    ("united kingdom", "GB"),
    ("england", "GB"),
    ("франция", "FR"),
    ("france", "FR"),
    ("швейцария", "CH"),
    ("switzerland", "CH"),
    ("швеция", "SE"),
    ("sweden", "SE"),
    ("польша", "PL"),
    ("poland", "PL"),
    ("турция", "TR"),
    ("turkey", "TR"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_key_normalizes_hosts() {
        assert_eq!(cache_key(" Example.COM "), "example.com");
        assert_eq!(cache_key("[2A00:1450::1]"), "2a00:1450::1");
    }

    #[test]
    fn normalizes_codes() {
        assert_eq!(normalize_code(" us "), Some("US".into()));
        assert_eq!(normalize_code("de"), Some("DE".into()));
        assert_eq!(normalize_code("USA"), None);
        assert_eq!(normalize_code("1a"), None);
        assert_eq!(normalize_code(""), None);
    }

    #[test]
    fn skips_local_addresses() {
        assert!(!is_public("127.0.0.1".parse().unwrap()));
        assert!(!is_public("192.168.1.10".parse().unwrap()));
        assert!(!is_public("10.2.3.4".parse().unwrap()));
        assert!(!is_public("100.64.0.1".parse().unwrap()));
        assert!(!is_public("::1".parse().unwrap()));
        assert!(!is_public("fd00::1".parse().unwrap()));
        assert!(is_public("8.8.8.8".parse().unwrap()));
        assert!(is_public("2a00:1450:4001:80f::200e".parse().unwrap()));
    }

    #[test]
    fn route_names_win_over_entry_geolocation() {
        assert_eq!(route_country("RU→DE").as_deref(), Some("DE"));
        assert_eq!(route_country("RU → US").as_deref(), Some("US"));
        assert_eq!(route_country("RU->NL").as_deref(), Some("NL"));
        assert_eq!(route_country("🇷🇺 → 🇩🇪 Frankfurt").as_deref(), Some("DE"));
        assert_eq!(route_country("RU → Germany").as_deref(), Some("DE"));
        assert_eq!(route_country("RU → New York").as_deref(), Some("US"));
        // "auto" is not a country, so the route yields nothing.
        assert_eq!(route_country("RU → auto · hy2"), None);
        assert_eq!(route_country("Frankfurt"), None);
    }

    #[test]
    fn server_country_order_is_exit_label_route_geoip() {
        // The provider puts the exit flag first: 🇩🇪 RU → DE means exit DE.
        assert_eq!(
            server_country("🇩🇪 RU → DE · vless", "RU", "").as_deref(),
            Some("DE")
        );
        // A measured exit still wins if it ever disagrees with the label.
        assert_eq!(
            server_country("🇩🇪 RU → DE · vless", "RU", "SE").as_deref(),
            Some("SE")
        );
        // If the first emoji is the entry flag, the label is the entry —
        // exactly what Happ would show.
        assert_eq!(
            server_country("🇷🇺 RU → DE · vless", "RU", "").as_deref(),
            Some("RU")
        );
        // Our route hint only fills the gap when the label has no country.
        assert_eq!(
            server_country("Node → Germany", "RU", "").as_deref(),
            Some("DE")
        );
        // GeoIP is the last resort.
        assert_eq!(server_country("Node 1", "RU", "").as_deref(), Some("RU"));
        // No GeoIP either: city hints stay inside the label step.
        assert_eq!(server_country("Frankfurt", "", "").as_deref(), Some("DE"));
        assert_eq!(server_country("🇩🇪", "", "").as_deref(), Some("DE"));
    }

    #[test]
    fn auto_entries_are_markers_not_countries() {
        // The names we ship for the "За границу" entry: a bolt, not a flag.
        assert!(is_dynamic_name("⚡ Автовыбор · Hysteria2"));
        assert!(is_dynamic_name("🌍 Автовыбор · VLESS"));
        assert!(is_dynamic_name("Автовыбор · VLESS"));
        assert!(is_dynamic_name("Auto · DE-US-SE"));
        // Country labels and route hints are unaffected.
        assert!(!is_dynamic_name("🇩🇪 Германия · VLESS"));
        assert!(!is_dynamic_name("RU → DE · vless"));
        assert!(!is_dynamic_name("Frankfurt"));
        assert!(!is_dynamic_name("🇺🇸 → интернет · xhttp"));
    }
}
