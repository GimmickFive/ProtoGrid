use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::model::{RoutingRule, RuleKind};
use crate::util::split_list;

/// Remote GeoIP/GeoSite rule-set used by sing-box.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleSetSource {
    pub tag: String,
    pub url: String,
}

/// Наши наборы: тег правила → файл. Лежат у нас, потому что `raw.githubusercontent.com`
/// из РФ недоступен (клиенты жили на копии из сборки), а списка РКН у апстрима нет.
/// Раздаются с «ассетного» хоста под видом статики теста скорости.
pub const CUSTOM_SOURCES: &[(&str, &str)] = &[
    (
        "geosite-rkn-ru",
        "https://payload.dlspeed.ru/assets/test/rkn.bin",
    ),
    (
        "geosite-category-ru",
        "https://payload.dlspeed.ru/assets/test/category-ru.bin",
    ),
    (
        "geosite-category-ads-all",
        "https://payload.dlspeed.ru/assets/test/category-ads-all.bin",
    ),
    (
        "geoip-ru",
        "https://payload.dlspeed.ru/assets/test/ru-geoip.bin",
    ),
    (
        "geoip-cf",
        "https://payload.dlspeed.ru/assets/test/cf-ip.bin",
    ),
];

/// Хост раздачи наборов. Клиент обязан гнать его через туннель: сервер пускает
/// только наши выходы, а по пресету `.dlspeed.ru` уходит напрямую (RU-домен).
pub const RULESET_HOST: &str = "payload.dlspeed.ru";

/// True for tags that come from [`CUSTOM_SOURCES`] rather than SagerNet.
pub fn is_custom_tag(tag: &str) -> bool {
    CUSTOM_SOURCES.iter().any(|(custom, _)| *custom == tag)
}

/// Id подписки — последний сегмент пути ссылки (`…/<subId>`). Он же служит
/// ключом доступа к нашим наборам: сервер отдаёт файл только по валидному id.
pub fn sub_id_from_url(url: &str) -> Option<String> {
    let without_query = url.split(['?', '#']).next().unwrap_or(url);
    let segment = without_query
        .trim_end_matches('/')
        .rsplit('/')
        .next()?
        .trim();
    if !(8..=64).contains(&segment.len()) || segment.contains('.') {
        return None;
    }
    if !segment
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return None;
    }
    Some(segment.to_string())
}

/// Добавляет ключ доступа к ссылке на наш набор. Чужие наборы (SagerNet) не трогаем.
pub fn authorized_url(url: &str, sub_id: Option<&str>) -> String {
    match sub_id {
        Some(token) if !token.is_empty() => {
            let separator = if url.contains('?') { '&' } else { '?' };
            format!("{url}{separator}sub={token}")
        }
        _ => url.to_string(),
    }
}

/// Теги, которых нет в стандартных `geosite.dat`/`geoip.dat`: наш список РКН и
/// IP-диапазоны Cloudflare. В Xray их нельзя выразить строкой `geosite:<tag>` /
/// `geoip:<tag>` — неизвестный тег ломает запуск, поэтому такие правила
/// пропускаются. Зеркалированные теги (`category-ru`, `category-ads-all`, `ru`)
/// в стандартных базах есть, их Xray получает как обычно.
pub const XRAY_UNSUPPORTED_TAGS: &[&str] = &["rkn-ru", "cf"];

pub fn is_xray_unsupported(code: &str) -> bool {
    let code = sanitize_code(code);
    XRAY_UNSUPPORTED_TAGS.iter().any(|tag| *tag == code)
}

#[derive(Debug, Default)]
pub struct PreparedRuleSets {
    pub available: Vec<String>,
    pub downloaded: usize,
    pub errors: Vec<String>,
}

pub fn sanitize_code(code: &str) -> String {
    code.trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches('-')
        .to_string()
}

/// Collect the sing-box rule-set sources referenced by enabled routing rules.
pub fn sources(rules: &[RoutingRule]) -> Vec<RuleSetSource> {
    let mut sources: Vec<RuleSetSource> = Vec::new();
    for rule in rules.iter().filter(|rule| rule.enabled) {
        let (kind, base) = match rule.kind {
            RuleKind::Geoip => ("geoip", "sing-geoip"),
            RuleKind::Geosite => ("geosite", "sing-geosite"),
            _ => continue,
        };
        for code in split_list(&rule.value) {
            let raw = code.trim().to_ascii_lowercase();
            let tag_code = sanitize_code(&raw);
            // SagerNet geosite names may contain '!' (geolocation-!cn), so keep
            // the characters that are valid in the repository file names.
            let url_code: String = raw
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '!'))
                .collect();
            if tag_code.is_empty() || url_code.is_empty() {
                continue;
            }
            let tag = format!("{kind}-{tag_code}");
            if sources.iter().any(|source| source.tag == tag) {
                continue;
            }
            let url = match CUSTOM_SOURCES
                .iter()
                .find(|(custom, _)| *custom == tag.as_str())
            {
                Some((_, url)) => (*url).to_string(),
                None => format!(
                    "https://raw.githubusercontent.com/SagerNet/{base}/rule-set/{kind}-{url_code}.srs"
                ),
            };
            sources.push(RuleSetSource { tag, url });
        }
    }
    sources
}

pub fn local_path(dir: &Path, tag: &str) -> PathBuf {
    dir.join(format!("{tag}.srs"))
}

/// Copies the supplied rule-set bytes into `dir` unless a non-empty file is
/// already there. Returns the names that were seeded.
///
/// Callers pass either bytes compiled into their binary (Android) or files
/// shipped next to the executable (desktop). The normal `prepare` refresh
/// still updates stale copies from the network and keeps the previous copy if
/// GitHub is unavailable.
pub fn seed_bytes(dir: &Path, files: &[(&str, &[u8])]) -> std::io::Result<Vec<String>> {
    std::fs::create_dir_all(dir)?;
    let mut seeded = Vec::new();
    for (name, bytes) in files {
        let path = dir.join(name);
        if matches!(std::fs::metadata(&path), Ok(metadata) if metadata.len() > 0) {
            continue;
        }
        std::fs::write(&path, bytes)?;
        seeded.push((*name).to_string());
    }
    Ok(seeded)
}

fn is_fresh(path: &Path, max_age: Duration) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if metadata.len() == 0 {
        return false;
    }
    let Ok(modified) = metadata.modified() else {
        return false;
    };
    match SystemTime::now().duration_since(modified) {
        Ok(age) => age < max_age,
        Err(_) => true,
    }
}

/// Download missing rule sets into `dir` and keep stale copies as a fallback.
///
/// The app uses the returned directory to build a sing-box config with local
/// rule sets, so a subsequent start does not depend on GitHub being reachable.
///
/// `local_proxy` — адрес локального прокси ядра (например `http://127.0.0.1:2080`).
/// Наши наборы (`CUSTOM_SOURCES`) качаются **только** через него: прямой запрос
/// с домашнего адреса виден провайдеру, поэтому без прокси они пропускаются —
/// в сборке лежит вшитая копия, так что правило продолжает работать.
pub async fn prepare(
    sources: &[RuleSetSource],
    dir: &Path,
    max_age: Duration,
    sub_id: Option<&str>,
    local_proxy: Option<&str>,
) -> PreparedRuleSets {
    let mut prepared = PreparedRuleSets::default();
    if sources.is_empty() {
        return prepared;
    }
    if let Err(error) = std::fs::create_dir_all(dir) {
        prepared
            .errors
            .push(format!("не удалось создать {}: {error}", dir.display()));
        return prepared;
    }

    let user_agent = format!("ProtoGrid/{}", env!("CARGO_PKG_VERSION"));
    // Наш список РКН весит ~12 МБ, на мобильном канале 15 секунд не хватает.
    let build = |proxy: Option<reqwest::Proxy>| {
        let builder = reqwest::Client::builder()
            .user_agent(&user_agent)
            .timeout(Duration::from_secs(60));
        match proxy {
            Some(proxy) => builder.proxy(proxy),
            None => builder.no_proxy(),
        }
        .build()
    };
    let direct = match build(None) {
        Ok(client) => client,
        Err(error) => {
            prepared.errors.push(format!("HTTP-клиент: {error}"));
            return prepared;
        }
    };
    let proxied = match local_proxy.map(str::trim).filter(|url| !url.is_empty()) {
        Some(url) => match reqwest::Proxy::all(url) {
            Ok(proxy) => build(Some(proxy)).ok(),
            Err(error) => {
                prepared.errors.push(format!("прокси {url}: {error}"));
                None
            }
        },
        None => None,
    };

    let mut jobs = Vec::new();
    for source in sources {
        let path = local_path(dir, &source.tag);
        if is_fresh(&path, max_age) {
            prepared.available.push(source.tag.clone());
        } else {
            if is_custom_tag(&source.tag) {
                // Наши наборы — только через туннель, и только с ключом подписки.
                // Без прокси не качаем вовсе (и не шумим: на старте ядра ещё
                // нет, вшитая копия на месте, свежую докачает монитор).
                let Some(client) = proxied.clone() else {
                    continue;
                };
                jobs.push((
                    source.clone(),
                    path,
                    authorized_url(&source.url, sub_id),
                    client,
                ));
            } else {
                jobs.push((source.clone(), path, source.url.clone(), direct.clone()));
            }
        }
    }

    let mut handles = Vec::new();
    for (source, path, url, client) in jobs {
        handles.push(tokio::spawn(async move {
            let result = async {
                let response = client
                    .get(&url)
                    .send()
                    .await
                    .map_err(|error| format!("{error}"))?;
                if !response.status().is_success() {
                    return Err(format!("HTTP {}", response.status()));
                }
                let bytes = response.bytes().await.map_err(|error| format!("{error}"))?;
                if bytes.len() < 16 {
                    return Err("пустой файл rule-set".to_string());
                }
                let temp = path.with_extension("srs.tmp");
                std::fs::write(&temp, &bytes)
                    .map_err(|error| format!("не удалось записать кэш: {error}"))?;
                std::fs::rename(&temp, &path)
                    .map_err(|error| format!("не удалось сохранить кэш: {error}"))?;
                Ok(())
            }
            .await;
            (source.tag, path, result)
        }));
    }

    for handle in handles {
        match handle.await {
            Ok((tag, _path, Ok(()))) => {
                prepared.downloaded += 1;
                prepared.available.push(tag);
            }
            Ok((tag, path, Err(error))) => {
                if path.is_file() {
                    prepared.available.push(tag.clone());
                    prepared
                        .errors
                        .push(format!("{tag}: {error}; используется сохранённая копия"));
                } else {
                    prepared
                        .errors
                        .push(format!("{tag}: {error}; правило пропущено"));
                }
            }
            Err(error) => prepared.errors.push(format!("загрузка rule-set: {error}")),
        }
    }

    prepared
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{RoutingRule, RuleAction};

    fn rule(kind: RuleKind, value: &str) -> RoutingRule {
        RoutingRule {
            kind,
            value: value.into(),
            action: RuleAction::Direct,
            ..Default::default()
        }
    }

    #[test]
    fn collects_deduplicated_sources() {
        let rules = vec![
            rule(RuleKind::Geosite, "category-ru, category-ads-all"),
            rule(RuleKind::Geoip, "ru"),
            rule(RuleKind::Geosite, "category-ru"),
        ];
        let sources = sources(&rules);
        assert_eq!(sources.len(), 3);
        assert!(sources.iter().any(|s| s.tag == "geosite-category-ru"));
        assert!(sources.iter().any(|s| s.tag == "geoip-ru"));
    }

    #[test]
    fn keeps_exclamation_mark_in_geosite_url() {
        let rules = vec![rule(RuleKind::Geosite, "geolocation-!cn")];
        let sources = sources(&rules);
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].tag, "geosite-geolocation--cn");
        assert!(sources[0].url.ends_with("geosite-geolocation-!cn.srs"));
    }

    #[test]
    fn custom_rkn_source_uses_our_host() {
        let rules = vec![rule(RuleKind::Geosite, "rkn-ru")];
        let sources = sources(&rules);
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].tag, "geosite-rkn-ru");
        assert!(
            sources[0]
                .url
                .starts_with("https://payload.dlspeed.ru/assets/test/"),
            "наш набор должен качаться с нашего хоста, а не с SagerNet: {}",
            sources[0].url
        );
        assert!(is_xray_unsupported("rkn-ru"));
        assert!(is_xray_unsupported("cf"));
        // Зеркалированные теги в Xray есть — их не выкидываем.
        assert!(!is_xray_unsupported("category-ru"));
        assert!(!is_xray_unsupported("ru"));
    }

    #[test]
    fn subscription_id_is_taken_from_url_tail() {
        assert_eq!(
            sub_id_from_url(
                "https://sub.dlspeed.ru/0hw90cubhhj4e2qe/2183ef18-b6b3-41bf-8f5f-819599d6dfc4"
            ),
            Some("2183ef18-b6b3-41bf-8f5f-819599d6dfc4".into())
        );
        assert_eq!(
            sub_id_from_url("https://sub.dlspeed.ru/0hw90cubhhj4e2qe/m7ly1ay4chloumwc/"),
            Some("m7ly1ay4chloumwc".into())
        );
        // Хвост-домен или слишком короткий сегмент — не id.
        assert_eq!(sub_id_from_url("https://example.com/sub"), None);
        assert_eq!(sub_id_from_url("https://example.com/sub.txt"), None);
        assert_eq!(sub_id_from_url("https://example.com/"), None);
    }

    #[test]
    fn mirror_tags_resolve_to_our_host() {
        for code in ["category-ru", "category-ads-all", "rkn-ru"] {
            let sources = sources(&[rule(RuleKind::Geosite, code)]);
            assert_eq!(sources.len(), 1);
            assert!(
                sources[0]
                    .url
                    .starts_with("https://payload.dlspeed.ru/assets/test/"),
                "{code} должен качаться с нашего хоста: {}",
                sources[0].url
            );
        }
        let geoip = sources(&[rule(RuleKind::Geoip, "ru, cf")]);
        assert_eq!(geoip.len(), 2);
        assert!(geoip.iter().all(|source| source
            .url
            .starts_with("https://payload.dlspeed.ru/assets/test/")));
        // Не наш тег по-прежнему идёт в SagerNet.
        let foreign = sources(&[rule(RuleKind::Geosite, "google")]);
        assert!(foreign[0].url.contains("githubusercontent.com"));
    }

    #[test]
    fn authorized_url_adds_token_only_when_known() {
        let url = "https://dlspeed.ru/rulesets/rkn-ru.srs";
        assert_eq!(authorized_url(url, None), url);
        assert_eq!(authorized_url(url, Some("")), url);
        assert_eq!(
            authorized_url(url, Some("abc12345")),
            "https://dlspeed.ru/rulesets/rkn-ru.srs?sub=abc12345"
        );
        assert_eq!(
            authorized_url("https://dlspeed.ru/x.srs?a=1", Some("abc12345")),
            "https://dlspeed.ru/x.srs?a=1&sub=abc12345"
        );
    }

    #[test]
    fn seed_bytes_fill_missing_files_only() {
        let dir = std::env::temp_dir().join(format!("protogrid-seed-{}", uuid::Uuid::new_v4()));
        let _ = std::fs::remove_dir_all(&dir);
        let files: &[(&str, &[u8])] = &[
            ("geoip-test.srs", b"bundled-geoip"),
            ("geosite-test.srs", b"bundled-geosite"),
        ];

        let seeded = seed_bytes(&dir, files).unwrap();
        assert!(seeded.iter().any(|name| name == "geoip-test.srs"));
        assert!(seeded.iter().any(|name| name == "geosite-test.srs"));
        let geoip = dir.join("geoip-test.srs");
        assert_eq!(std::fs::read(&geoip).unwrap(), b"bundled-geoip");

        // The cache may already contain a downloaded update: never overwrite it.
        std::fs::write(&geoip, b"downloaded-update").unwrap();
        let seeded = seed_bytes(&dir, files).unwrap();
        assert!(!seeded.iter().any(|name| name == "geoip-test.srs"));
        assert_eq!(std::fs::read(&geoip).unwrap(), b"downloaded-update");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn uses_stale_cache_when_download_fails() {
        let dir = std::env::temp_dir().join(format!("protogrid-rules-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("geosite-test.srs"), b"cached-rule-set").unwrap();
        let sources = vec![RuleSetSource {
            tag: "geosite-test".into(),
            url: "http://127.0.0.1:1/missing.srs".into(),
        }];
        // Zero max age forces a refresh attempt; the local copy must survive.
        let prepared = prepare(&sources, &dir, Duration::from_secs(0), None, None).await;
        assert_eq!(prepared.available, vec!["geosite-test".to_string()]);
        assert!(!prepared.errors.is_empty());
        assert!(dir.join("geosite-test.srs").is_file());
        let _ = std::fs::remove_dir_all(dir);
    }
}
