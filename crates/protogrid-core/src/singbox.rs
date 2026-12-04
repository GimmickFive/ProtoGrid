use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};
use url::Url;

use crate::model::{
    CoreCapabilities, CoreKind, Protocol, RoutingRule, RuleAction, RuleKind, Security, Server,
    Settings, Transport,
};
use crate::ruleset::{self, sanitize_code};
use crate::util::{split_list, version_at_least};

/// TUN adapter name used on Windows. Other sing-box clients default to
/// `singbox_tun`, so a distinct name lets both run without fighting over the
/// adapter.
pub const TUN_INTERFACE_NAME: &str = "protogrid_tun";

/// Build a complete sing-box configuration (targets sing-box 1.12+).
///
/// All valid servers are included as outbounds, so the Clash API can measure
/// latency for every node without restarting the core. `core_version` lets us
/// emit only options understood by the installed version (the HTTP client and
/// TUN stack options changed in 1.14/1.15).
pub fn build_config(
    servers: &[Server],
    active_id: &str,
    settings: &Settings,
    rules: &[RoutingRule],
    core_version: Option<&str>,
    rule_set_dir: Option<&Path>,
) -> Result<Value, String> {
    build_config_with_capabilities(
        servers,
        active_id,
        settings,
        rules,
        core_version,
        rule_set_dir,
        CoreCapabilities::default(),
    )
}

/// Build a sing-box configuration with explicit core capabilities.
///
/// `capabilities` is used to decide whether transports missing from stock
/// sing-box (currently XHTTP) may be emitted.
#[allow(clippy::too_many_arguments)]
pub fn build_config_with_capabilities(
    servers: &[Server],
    active_id: &str,
    settings: &Settings,
    rules: &[RoutingRule],
    core_version: Option<&str>,
    rule_set_dir: Option<&Path>,
    capabilities: CoreCapabilities,
) -> Result<Value, String> {
    let modern_http_client = core_version
        .map(|version| version_at_least(version, "1.14.0"))
        .unwrap_or(true);
    let modern_tun = core_version
        .map(|version| version_at_least(version, "1.15.0"))
        .unwrap_or(false);
    if settings.mixed_port == 0 {
        return Err("не задан порт mixed inbound".into());
    }
    if settings.clash_api_port == 0 {
        return Err("не задан порт Clash API".into());
    }

    let active = servers
        .iter()
        .find(|server| server.id == active_id)
        .ok_or_else(|| "активный сервер не найден".to_string())?;
    active
        .validate_with(CoreKind::Singbox, capabilities)
        .map_err(|e| format!("Сервер «{}»: {e}", active.display_name()))?;

    let mut valid: Vec<&Server> = Vec::new();
    for server in servers {
        match server.validate_with(CoreKind::Singbox, capabilities) {
            Ok(()) => valid.push(server),
            Err(error) => {
                if server.id == active_id {
                    return Err(format!("Сервер «{}»: {error}", server.display_name()));
                }
            }
        }
    }
    if valid.is_empty() {
        return Err("нет ни одного корректного сервера".into());
    }

    let inbounds = build_inbounds(settings, modern_tun);
    let rule_sets = collect_rule_sets(rules, rule_set_dir);
    let use_http_client = modern_http_client && rule_set_dir.is_none() && !rule_sets.is_empty();
    let mut outbounds = Vec::new();
    let mut endpoints = Vec::new();
    let ids: Vec<String> = valid.iter().map(|s| s.id.clone()).collect();
    if settings.auto_select {
        // sing-box has only urltest: random/round-robin strategies are an
        // Xray-only concept, while the probe interval and tolerance apply to
        // both cores.
        //
        // urltest has no measurements until its first probe finishes, and
        // `URLTestGroup.Select` falls back to the first tag in this list. That
        // window is real: a reconnect on a flaky mobile path sent fresh
        // connections through the first (untested) node and they hung for the
        // whole dial timeout, even though a working node was selected manually.
        // Put the manual choice first so the pre-probe fallback stays on it.
        let mut urltest_ids = ids.clone();
        if let Some(index) = urltest_ids.iter().position(|id| id == active_id) {
            let active = urltest_ids.remove(index);
            urltest_ids.insert(0, active);
        }
        outbounds.push(json!({
            "type": "urltest",
            "tag": "proxy",
            "outbounds": urltest_ids,
            "url": settings.test_url,
            "interval": format!("{}s", settings.auto_select_interval_secs.max(30)),
            "tolerance": settings.auto_select_tolerance_ms,
        }));
    } else {
        outbounds.push(json!({
            "type": "selector",
            "tag": "proxy",
            "outbounds": ids,
            "default": active_id,
        }));
    }
    for server in &valid {
        if server.protocol == Protocol::OpenVpn {
            endpoints.push(crate::openvpn::endpoint(server)?);
        } else {
            outbounds.push(outbound(server, capabilities)?);
        }
    }
    outbounds.push(json!({"type": "direct", "tag": "direct"}));
    if use_http_client {
        // A detour for the rule-set HTTP client must not be an "empty" direct
        // outbound, so give it an explicit domain resolver.
        outbounds.push(json!({
            "type": "direct",
            "tag": "direct-http-out",
            "domain_resolver": "dns-local",
        }));
    }
    outbounds.push(json!({"type": "block", "tag": "block"}));

    let mut route_rules = vec![
        json!({"action": "sniff"}),
        json!({"protocol": "dns", "action": "hijack-dns"}),
        // Соединения из mixed/socks приходят с именем домена, а IP-правила
        // (например, Cloudflare → proxy) требуют адрес: резолвим домен до
        // маршрутизации. Для TUN (там уже IP) это no-op.
        json!({"action": "resolve"}),
        json!({"ip_is_private": true, "outbound": "direct"}),
    ];
    for rule in rules.iter().filter(|rule| rule.enabled) {
        if let Some(value) = route_rule(rule, &rule_sets) {
            route_rules.push(value);
        }
    }
    // QUIC (UDP/443) режем только для того трафика, который иначе ушёл бы в
    // прокси: с vision сервер отклоняет UDP/443, и клиент рискует выпустить
    // поток напрямую (реальный IP). Пользовательские direct-правила стоят
    // выше, поэтому их QUIC продолжает работать.
    if settings.block_quic && settings.final_action == RuleAction::Proxy {
        route_rules.push(json!({
            "network": ["udp"],
            "port": [443],
            "action": "reject",
        }));
    }

    let final_tag = match settings.final_action {
        RuleAction::Proxy => "proxy",
        RuleAction::Direct => "direct",
        RuleAction::Block => "block",
    };

    let mut route = json!({
        "rules": route_rules,
        "final": final_tag,
        "auto_detect_interface": true,
        "default_domain_resolver": "dns-local",
    });
    if use_http_client {
        route["default_http_client"] = json!("direct-http");
    }
    if !rule_sets.is_empty() {
        route["rule_set"] = Value::Array(
            rule_sets
                .values()
                .map(|rs| {
                    if let Some(path) = &rs.path {
                        json!({
                            "tag": rs.tag,
                            "type": "local",
                            "format": "binary",
                            "path": path,
                        })
                    } else if modern_http_client {
                        json!({
                            "tag": rs.tag,
                            "type": "remote",
                            "format": "binary",
                            "url": rs.url,
                            "update_interval": "7d",
                        })
                    } else {
                        json!({
                            "tag": rs.tag,
                            "type": "remote",
                            "format": "binary",
                            "url": rs.url,
                            "download_detour": "direct",
                            "update_interval": "7d",
                        })
                    }
                })
                .collect(),
        );
    }

    let strategy = if settings.ipv6 {
        "prefer_ipv4"
    } else {
        "ipv4_only"
    };

    let mut config = json!({
        "log": {
            "level": settings.log_level,
            "timestamp": true,
        },
        "dns": {
            "servers": [
                {"type": "local", "tag": "dns-local"},
                remote_dns(settings, capabilities),
            ],
            "rules": [
                {"domain_suffix": [".local", "localhost"], "server": "dns-local"},
            ],
            "final": "dns-remote",
            "strategy": strategy,
            // Зависший DoH-сервер не должен съедать весь бюджет запроса:
            // одна попытка ограничена, а просроченный ответ отдаётся сразу,
            // пока кэш обновляется в фоне.
            "timeout": "8s",
            "optimistic": {"enabled": true, "timeout": "1h"},
        },
        "inbounds": inbounds,
        "outbounds": outbounds,
        "route": route,
        "experimental": {
            "clash_api": {
                "external_controller": format!("127.0.0.1:{}", settings.clash_api_port),
            },
        },
    });
    if !endpoints.is_empty() {
        config["endpoints"] = Value::Array(endpoints);
    }
    if settings.fake_dns {
        if let Some(servers) = config["dns"]["servers"].as_array_mut() {
            servers.push(json!({
                "type": "fakeip",
                "tag": "dns-fake",
                "inet4_range": "198.18.0.0/15",
                "inet6_range": "fc00::/18",
            }));
        }
        if let Some(rules) = config["dns"]["rules"].as_array_mut() {
            rules.push(json!({
                "query_type": ["A", "AAAA"],
                "server": "dns-fake",
            }));
        }
    }
    if !settings.clash_api_secret.is_empty() {
        config["experimental"]["clash_api"]["secret"] = json!(settings.clash_api_secret);
    }
    if use_http_client {
        config["http_clients"] = json!([
            {"tag": "direct-http", "detour": "direct-http-out"}
        ]);
    }
    Ok(config)
}

fn build_inbounds(settings: &Settings, modern_tun: bool) -> Vec<Value> {
    let listen = if settings.allow_lan {
        "0.0.0.0"
    } else {
        "127.0.0.1"
    };
    let mut inbounds = vec![json!({
        "type": "mixed",
        "tag": "mixed-in",
        "listen": listen,
        "listen_port": settings.mixed_port,
    })];

    if settings.tun_enabled {
        let mut addresses = vec!["172.19.0.1/30"];
        if settings.ipv6 {
            addresses.push("fdfe:dcba:9876::1/126");
        }
        let mut tun = json!({
            "type": "tun",
            "tag": "tun-in",
            "address": addresses,
            "mtu": 9000,
            "auto_route": true,
            "strict_route": true,
        });
        if cfg!(target_os = "windows") {
            // Other sing-box based clients default to "singbox_tun" too, so keep
            // our own name: two TUN adapters with one name fail to start with
            // "Cannot create a file when that file already exists".
            tun["interface_name"] = json!(TUN_INTERFACE_NAME);
        }
        if !modern_tun {
            tun["stack"] = json!("mixed");
        }
        inbounds.push(tun);
    }
    inbounds
}

fn remote_dns(settings: &Settings, capabilities: CoreCapabilities) -> Value {
    let spec = settings.dns_remote.trim();
    if let Ok(url) = Url::parse(spec) {
        let scheme = url.scheme().to_ascii_lowercase();
        let kind = match scheme.as_str() {
            "https" => "https",
            "tls" => "tls",
            // QUIC DNS transports are not registered in the Lite build; fall
            // back to DoH so the config still starts instead of failing at
            // "unknown dns transport".
            "quic" | "h3" if capabilities.vless_only => "https",
            "quic" => "quic",
            "h3" => "h3",
            "tcp" => "tcp",
            "udp" => "udp",
            _ => "https",
        };
        let server = url.host_str().unwrap_or("1.1.1.1");
        let mut object = Map::new();
        object.insert("type".into(), json!(kind));
        object.insert("tag".into(), json!("dns-remote"));
        object.insert("server".into(), json!(server));
        object.insert("detour".into(), json!("proxy"));
        // Висящий TCP-коннект к резолверу обрывается сам, а не держит запрос.
        object.insert("connect_timeout".into(), json!("3s"));
        if let Some(port) = url.port() {
            object.insert("server_port".into(), json!(port));
        }
        if kind == "https" {
            let path = url.path();
            if !path.is_empty() && path != "/" {
                object.insert("path".into(), json!(path));
            }
            if capabilities.dns_fallback {
                if let Some(fallback) = fallback_dns_server(server) {
                    object.insert("fallback_server".into(), json!(fallback));
                }
            }
        }
        return Value::Object(object);
    }

    json!({
        "type": "udp",
        "tag": "dns-remote",
        "server": if spec.is_empty() { "1.1.1.1" } else { spec },
        "detour": "proxy",
    })
}

/// Второй резолвер для DoH: другой публичный провайдер, чтобы один залипший
/// апстрим не вешал все имена. Для произвольных (в том числе своих) серверов
/// фолбэк не подставляем — иначе запросы утекали бы к чужому провайдеру.
fn fallback_dns_server(server: &str) -> Option<&'static str> {
    let host = server.trim().trim_end_matches('.').to_ascii_lowercase();
    let is_cloudflare = matches!(
        host.as_str(),
        "1.1.1.1" | "1.0.0.1" | "cloudflare-dns.com" | "one.one.one.one"
    );
    let is_google = matches!(host.as_str(), "8.8.8.8" | "8.8.4.4" | "dns.google");
    if is_cloudflare {
        Some("8.8.8.8")
    } else if is_google {
        Some("1.1.1.1")
    } else {
        None
    }
}

fn tls_object(server: &Server, capabilities: CoreCapabilities) -> Option<Value> {
    let forced = matches!(server.protocol, Protocol::Hysteria2 | Protocol::Tuic);
    if server.security == Security::None && !forced {
        return None;
    }

    let mut tls = Map::new();
    tls.insert("enabled".into(), json!(true));

    let sni = server.effective_sni();
    if !sni.is_empty() && sni.parse::<IpAddr>().is_err() {
        tls.insert("server_name".into(), json!(sni));
    }
    if server.allow_insecure {
        tls.insert("insecure".into(), json!(true));
    }
    if !server.alpn.is_empty() {
        tls.insert("alpn".into(), json!(server.alpn));
    }
    if server.fragment_enabled {
        tls.insert("fragment".into(), json!(true));
        tls.insert("record_fragment".into(), json!(true));
    }

    let fingerprint = if server.fingerprint.trim().is_empty() {
        if server.security == Security::Reality {
            "chrome"
        } else {
            ""
        }
    } else {
        server.fingerprint.trim()
    };
    if !fingerprint.is_empty() {
        tls.insert(
            "utls".into(),
            json!({"enabled": true, "fingerprint": fingerprint}),
        );
    }

    if server.security == Security::Reality {
        let mut reality = Map::new();
        reality.insert("enabled".into(), json!(true));
        reality.insert("public_key".into(), json!(server.reality_public_key.trim()));
        if !server.reality_short_id.trim().is_empty() {
            reality.insert("short_id".into(), json!(server.reality_short_id.trim()));
        }
        if capabilities.mldsa65 && !server.reality_mldsa65_verify.trim().is_empty() {
            reality.insert(
                "mldsa65_verify".into(),
                json!(server.reality_mldsa65_verify.trim()),
            );
        }
        tls.insert("reality".into(), Value::Object(reality));
    }

    Some(Value::Object(tls))
}

fn transport_object(
    server: &Server,
    capabilities: CoreCapabilities,
) -> Result<Option<Value>, String> {
    if matches!(server.protocol, Protocol::Hysteria2 | Protocol::Tuic) {
        return Ok(None);
    }
    let path = if server.path.trim().is_empty() {
        "/"
    } else {
        server.path.trim()
    };
    let object = match server.transport {
        Transport::Tcp => return Ok(None),
        Transport::Ws => {
            let mut value = json!({"type": "ws", "path": path});
            if !server.host.trim().is_empty() {
                value["headers"] = json!({"Host": server.host.trim()});
            }
            value
        }
        Transport::Grpc => {
            json!({"type": "grpc", "service_name": server.service_name.trim()})
        }
        Transport::Http => {
            let mut value = json!({"type": "http", "path": path});
            if !server.host.trim().is_empty() {
                value["host"] = json!([server.host.trim()]);
            }
            value
        }
        Transport::HttpUpgrade => {
            let mut value = json!({"type": "httpupgrade", "path": path});
            if !server.host.trim().is_empty() {
                value["host"] = json!(server.host.trim());
            }
            value
        }
        Transport::Xhttp => {
            if !capabilities.xhttp {
                return Err(
                    "sing-box без поддержки XHTTP. Установите форк ProtoGrid или выберите Xray."
                        .into(),
                );
            }
            let mut value = json!({
                "type": "xhttp",
                "path": path,
                "mode": server.effective_xhttp_mode(),
            });
            if !server.host.trim().is_empty() {
                value["host"] = json!(server.host.trim());
            }
            value
        }
        Transport::Kcp => {
            if !capabilities.kcp {
                return Err(
                    "sing-box без поддержки mKCP. Установите форк ProtoGrid или выберите Xray."
                        .into(),
                );
            }
            json!({
                "type": "kcp",
                "mtu": server.kcp_mtu.max(21),
                "tti": server.kcp_tti.clamp(10, 1000),
                "uplink_capacity": server.kcp_uplink.max(1),
                "downlink_capacity": server.kcp_downlink.max(1),
                "congestion": server.kcp_congestion,
            })
        }
        Transport::XDrive => {
            if !capabilities.xdrive {
                return Err("sing-box без поддержки XDRIVE. Установите форк ProtoGrid.".into());
            }
            let mut value = json!({
                "type": "xdrive",
                "service": if server.xdrive_service.trim().is_empty() {
                    "local"
                } else {
                    server.xdrive_service.trim()
                },
            });
            if !server.xdrive_remote_folder.trim().is_empty() {
                value["remote_folder"] = json!(server.xdrive_remote_folder.trim());
            }
            let secrets: Vec<&str> = server
                .xdrive_secrets
                .split(',')
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .collect();
            if !secrets.is_empty() {
                value["secrets"] = json!(secrets);
            }
            if !server.xdrive_s3_endpoint.trim().is_empty() {
                value["s3"] = json!({
                    "endpoint": server.xdrive_s3_endpoint.trim(),
                    "region": server.xdrive_s3_region.trim(),
                    "bucket": server.xdrive_s3_bucket.trim(),
                    "path_style": server.xdrive_s3_path_style,
                });
            }
            value
        }
    };
    Ok(Some(object))
}

fn outbound(server: &Server, capabilities: CoreCapabilities) -> Result<Value, String> {
    let tag = &server.id;
    let address = server.address.trim();
    let port = server.port;
    let tls = tls_object(server, capabilities);
    let transport = transport_object(server, capabilities)?;

    let mut object = match server.protocol {
        Protocol::OpenVpn => return Err("OpenVPN собирается как endpoint, а не outbound".into()),
        Protocol::Vless => {
            let mut value = json!({
                "type": "vless",
                "tag": tag,
                "server": address,
                "server_port": port,
                "uuid": server.uuid.trim(),
            });
            if !server.encryption.trim().is_empty() {
                value["encryption"] = json!(server.encryption.trim());
            }
            value
        }
        Protocol::Vmess => json!({
            "type": "vmess",
            "tag": tag,
            "server": address,
            "server_port": port,
            "uuid": server.uuid.trim(),
            "security": if server.vmess_security.is_empty() { "auto" } else { server.vmess_security.as_str() },
            "alter_id": server.vmess_alter_id,
        }),
        Protocol::Trojan => json!({
            "type": "trojan",
            "tag": tag,
            "server": address,
            "server_port": port,
            "password": server.password,
        }),
        Protocol::Shadowsocks => {
            let mut value = json!({
                "type": "shadowsocks",
                "tag": tag,
                "server": address,
                "server_port": port,
                "method": server.method.trim(),
                "password": server.password,
            });
            if !server.ss_plugin.trim().is_empty() {
                value["plugin"] = json!(server.ss_plugin.trim());
                value["plugin_opts"] = json!(server.ss_plugin_opts);
            }
            value
        }
        Protocol::Hysteria2 => {
            let mut value = json!({
                "type": "hysteria2",
                "tag": tag,
                "server": address,
                "server_port": port,
                "password": server.password,
            });
            if !server.obfs.trim().is_empty() {
                value["obfs"] = json!({
                    "type": server.obfs.trim(),
                    "password": server.obfs_password,
                });
            }
            if server.up_mbps > 0 {
                value["up_mbps"] = json!(server.up_mbps);
            }
            if server.down_mbps > 0 {
                value["down_mbps"] = json!(server.down_mbps);
            }
            value
        }
        Protocol::Tuic => json!({
            "type": "tuic",
            "tag": tag,
            "server": address,
            "server_port": port,
            "uuid": server.uuid.trim(),
            "password": server.password,
            "congestion_control": if server.congestion_control.is_empty() { "bbr" } else { server.congestion_control.as_str() },
            "udp_relay_mode": if server.udp_relay_mode.is_empty() { "native" } else { server.udp_relay_mode.as_str() },
        }),
        Protocol::Masque => {
            let mut value = json!({
                "type": "masque",
                "tag": tag,
                "server": address,
                "server_port": port,
                "tls": {
                    "enabled": true,
                    "server_name": server.effective_sni(),
                },
            });
            if !server.host.trim().is_empty() {
                value["host"] = json!(server.host.trim());
            }
            if !server.path.trim().is_empty() {
                value["path"] = json!(server.path.trim());
            }
            if !server.masque_user.trim().is_empty() {
                value["user"] = json!(server.masque_user.trim());
                value["pass"] = json!(server.masque_pass);
            }
            if !server.pinned_peer_cert_sha256.trim().is_empty() {
                value["pinned_peer_cert_sha256"] = json!(server.pinned_peer_cert_sha256.trim());
            }
            let remote_dns: Vec<&str> = server
                .masque_remote_dns
                .split(',')
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .collect();
            if !remote_dns.is_empty() {
                value["remote_dns"] = json!(remote_dns);
            }
            value
        }
    };

    if server.protocol == Protocol::Vless && !server.flow.trim().is_empty() {
        object["flow"] = json!(server.flow.trim());
    }
    // The node address must not be resolved through the remote DoH server:
    // that DoH query itself is routed through this outbound, so it would wait
    // for a connection that cannot be established until the address is known.
    // `dns-local` is the system resolver, same as `route.default_domain_resolver`.
    if !address.is_empty() && address.parse::<IpAddr>().is_err() {
        object["domain_resolver"] = json!("dns-local");
    }
    if server.protocol == Protocol::Vless {
        object["packet_encoding"] = json!("xudp");
    }
    if server.tcp_fast_open {
        object["tcp_fast_open"] = json!(true);
    }
    if !server.bind_interface.trim().is_empty() {
        object["bind_interface"] = json!(server.bind_interface.trim());
    }
    if server.routing_mark > 0 {
        object["routing_mark"] = json!(server.routing_mark);
    }
    if let Some(tls) = tls {
        object["tls"] = tls;
    }
    if let Some(transport) = transport {
        object["transport"] = transport;
    }
    if server.noise_enabled {
        if !capabilities.noise {
            return Err(
                "sing-box без поддержки finalmask noise. Установите форк ProtoGrid или выберите Xray."
                    .into(),
            );
        }
        object["finalmask"] = noise_object(server);
    }
    Ok(object)
}

/// Xray-compatible UDP noise mask. Only the first datagram to each destination
/// is prefixed with decoy packets (Xray semantics with the default reset).
fn noise_object(server: &Server) -> Value {
    let noise_rand = if server.noise_packet.trim().is_empty() {
        server.noise_rand.trim()
    } else {
        "0-0"
    };
    json!({
        "udp": [{
            "type": "noise",
            "settings": {
                "noise": [{
                    "type": if server.noise_type.trim().is_empty() {
                        "str"
                    } else {
                        server.noise_type.trim()
                    },
                    "packet": server.noise_packet,
                    "rand": noise_rand,
                }]
            }
        }]
    })
}

#[derive(Debug, Clone)]
struct RuleSetDef {
    tag: String,
    url: String,
    path: Option<PathBuf>,
}

fn collect_rule_sets(rules: &[RoutingRule], dir: Option<&Path>) -> BTreeMap<String, RuleSetDef> {
    let mut sets = BTreeMap::new();
    for source in ruleset::sources(rules) {
        if let Some(dir) = dir {
            let path = ruleset::local_path(dir, &source.tag);
            if path.is_file() {
                sets.insert(
                    source.tag.clone(),
                    RuleSetDef {
                        tag: source.tag,
                        url: source.url,
                        path: Some(path),
                    },
                );
            }
        } else {
            sets.insert(
                source.tag.clone(),
                RuleSetDef {
                    tag: source.tag,
                    url: source.url,
                    path: None,
                },
            );
        }
    }
    sets
}

fn route_rule(rule: &RoutingRule, rule_sets: &BTreeMap<String, RuleSetDef>) -> Option<Value> {
    let values = split_list(&rule.value);
    if values.is_empty() {
        return None;
    }

    let mut object = Map::new();
    match rule.kind {
        RuleKind::Domain => {
            object.insert("domain".into(), json!(values));
        }
        RuleKind::DomainSuffix => {
            object.insert("domain_suffix".into(), json!(values));
        }
        RuleKind::DomainKeyword => {
            object.insert("domain_keyword".into(), json!(values));
        }
        RuleKind::IpCidr => {
            object.insert("ip_cidr".into(), json!(values));
        }
        RuleKind::ProcessName => {
            object.insert("process_name".into(), json!(values));
        }
        RuleKind::Geoip | RuleKind::Geosite => {
            let prefix = match rule.kind {
                RuleKind::Geoip => "geoip",
                _ => "geosite",
            };
            let tags: Vec<String> = values
                .iter()
                .map(|code| format!("{prefix}-{}", sanitize_code(code)))
                .filter(|tag| rule_sets.contains_key(tag))
                .collect();
            if tags.is_empty() {
                return None;
            }
            object.insert("rule_set".into(), json!(tags));
        }
    }

    match rule.action {
        RuleAction::Block => {
            object.insert("action".into(), json!("reject"));
        }
        RuleAction::Proxy => {
            object.insert("outbound".into(), json!("proxy"));
        }
        RuleAction::Direct => {
            object.insert("outbound".into(), json!("direct"));
        }
    }
    Some(Value::Object(object))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{default_rules, Protocol, Security};

    fn sample_server() -> Server {
        let mut server = Server::new(Protocol::Vless);
        server.id = "srv-1".into();
        server.name = "Test".into();
        server.address = "example.com".into();
        server.port = 443;
        server.uuid = "11111111-1111-1111-1111-111111111111".into();
        server.security = Security::Reality;
        server.reality_public_key = "jNXHt1yRo0vDuchQlIP6Z0ZvjT3KtzVI-T4E7RoLJS0".into();
        server.fingerprint = "chrome".into();
        server
    }

    #[test]
    fn mldsa65_requires_fork_capability() {
        let mut server = sample_server();
        server.reality_mldsa65_verify = "AUPv-test".into();
        let settings = Settings::default();

        let stock = build_config(
            &[server.clone()],
            "srv-1",
            &settings,
            &[],
            Some("1.14.4"),
            None,
        )
        .unwrap();
        let stock_out = stock["outbounds"]
            .as_array()
            .unwrap()
            .iter()
            .find(|outbound| outbound["tag"] == "srv-1")
            .unwrap();
        assert!(stock_out["tls"]["reality"].get("mldsa65_verify").is_none());

        let fork = build_config_with_capabilities(
            &[server],
            "srv-1",
            &settings,
            &[],
            Some("1.14.4-protogrid.1"),
            None,
            CoreCapabilities {
                xhttp: true,
                kcp: true,
                xdrive: true,
                mldsa65: true,
                masque: true,
                noise: true,
                openvpn: true,
                vless_only: false,
                dns_fallback: false,
                hysteria2: true,
            },
        )
        .unwrap();
        let fork_out = fork["outbounds"]
            .as_array()
            .unwrap()
            .iter()
            .find(|outbound| outbound["tag"] == "srv-1")
            .unwrap();
        assert_eq!(fork_out["tls"]["reality"]["mldsa65_verify"], "AUPv-test");
    }

    #[test]
    fn masque_requires_fork_capability() {
        let mut server = sample_server();
        server.protocol = Protocol::Masque;
        server.security = Security::Tls;
        server.reality_public_key.clear();
        let settings = Settings::default();

        let stock = build_config(
            &[server.clone()],
            "srv-1",
            &settings,
            &[],
            Some("1.14.4"),
            None,
        );
        assert!(stock.is_err());

        let fork = build_config_with_capabilities(
            &[server],
            "srv-1",
            &settings,
            &[],
            Some("1.14.4-protogrid.1"),
            None,
            CoreCapabilities {
                xhttp: true,
                kcp: true,
                xdrive: true,
                mldsa65: true,
                masque: true,
                noise: true,
                openvpn: true,
                vless_only: false,
                dns_fallback: false,
                hysteria2: true,
            },
        )
        .unwrap();
        let outbound = fork["outbounds"]
            .as_array()
            .unwrap()
            .iter()
            .find(|outbound| outbound["tag"] == "srv-1")
            .unwrap();
        assert_eq!(outbound["type"], "masque");
    }

    #[test]
    fn lite_core_accepts_vless_and_hysteria2() {
        let lite = CoreCapabilities {
            vless_only: true,
            hysteria2: true,
            ..Default::default()
        };
        let server = sample_server();
        assert!(server.validate_with(CoreKind::Singbox, lite).is_ok());

        let mut websocket = server.clone();
        websocket.transport = Transport::Ws;
        assert!(websocket.validate_with(CoreKind::Singbox, lite).is_err());

        let mut vmess = server.clone();
        vmess.protocol = Protocol::Vmess;
        assert!(vmess.validate_with(CoreKind::Singbox, lite).is_err());

        let mut hy = Server::new(Protocol::Hysteria2);
        hy.id = "srv-hy".into();
        hy.name = "HY".into();
        hy.address = "hy.example.com".into();
        hy.port = 443;
        hy.password = "secret".into();
        hy.security = Security::Tls;
        hy.sni = "hy.example.com".into();
        assert!(hy.validate_with(CoreKind::Singbox, lite).is_ok());

        // Older Lite cores (.6-lite.1) do not register Hysteria2.
        let old_lite = CoreCapabilities {
            vless_only: true,
            ..Default::default()
        };
        assert!(hy.validate_with(CoreKind::Singbox, old_lite).is_err());

        let config = build_config_with_capabilities(
            &[server, hy],
            "srv-1",
            &Settings::default(),
            &[],
            Some("1.14.4-protogrid.6-lite.2"),
            None,
            lite,
        )
        .unwrap();
        let outbounds = config["outbounds"].as_array().unwrap();
        assert!(outbounds
            .iter()
            .any(|outbound| outbound["type"] == "hysteria2"));
        assert!(outbounds.iter().any(|outbound| outbound["type"] == "vless"));
        assert!(outbounds.iter().all(|outbound| outbound["type"] != "vmess"));
    }

    #[test]
    fn builds_config() {
        let server = sample_server();
        let settings = Settings::default();
        let config = build_config(
            &[server],
            "srv-1",
            &settings,
            &default_rules(),
            Some("1.14.4"),
            None,
        )
        .unwrap();
        assert_eq!(config["inbounds"][0]["type"], "mixed");
        let route_rules = config["route"]["rules"].as_array().unwrap();
        assert!(
            route_rules.iter().any(|rule| rule["action"] == "resolve"),
            "домен из mixed/socks должен резолвиться до IP-правил (Cloudflare)"
        );
        let cf = route_rules
            .iter()
            .position(|rule| {
                rule["ip_cidr"]
                    .as_array()
                    .is_some_and(|cidrs| cidrs.iter().any(|c| c == "104.16.0.0/13"))
            })
            .expect("правило Cloudflare должно попасть в конфиг ядра");
        let geoip = route_rules
            .iter()
            .position(|rule| rule["rule_set"].as_array().is_some())
            .expect("geoip/geosite правила");
        assert!(
            cf < geoip,
            "Cloudflare должен проверяться раньше geoip/geosite"
        );
        assert!(config["http_clients"].is_array());
        assert_eq!(config["http_clients"][0]["detour"], "direct-http-out");
        assert!(config["route"]["default_http_client"].is_string());
        assert!(config["outbounds"]
            .as_array()
            .unwrap()
            .iter()
            .any(|outbound| outbound["tag"] == "direct-http-out"));
        assert_eq!(config["outbounds"][0]["tag"], "proxy");
        assert_eq!(config["route"]["final"], "proxy");
        assert_eq!(config["dns"]["servers"][0]["type"], "local");
        let json = serde_json::to_string_pretty(&config).unwrap();
        assert!(json.contains("dns-remote"));
    }

    #[test]
    fn domain_node_uses_local_dns_resolver() {
        let config = build_config(
            &[sample_server()],
            "srv-1",
            &Settings::default(),
            &[],
            Some("1.14.4"),
            None,
        )
        .unwrap();
        let outbound = config["outbounds"]
            .as_array()
            .unwrap()
            .iter()
            .find(|outbound| outbound["tag"] == "srv-1")
            .unwrap();
        assert_eq!(outbound["domain_resolver"], "dns-local");

        let mut ip_server = sample_server();
        ip_server.address = "203.0.113.10".into();
        let config = build_config(
            &[ip_server],
            "srv-1",
            &Settings::default(),
            &[],
            Some("1.14.4"),
            None,
        )
        .unwrap();
        let outbound = config["outbounds"]
            .as_array()
            .unwrap()
            .iter()
            .find(|outbound| outbound["tag"] == "srv-1")
            .unwrap();
        assert!(outbound.get("domain_resolver").is_none());
    }

    #[test]
    fn doh_uses_bounded_attempt_and_fallback_resolver() {
        let settings = Settings::default();
        assert!(
            settings.dns_remote.contains("1.1.1.1"),
            "по умолчанию ждём Cloudflare, иначе тест ниже проверяет не то: {}",
            settings.dns_remote
        );
        let capabilities = CoreCapabilities {
            dns_fallback: true,
            ..CoreCapabilities::default()
        };
        let config = build_config_with_capabilities(
            &[sample_server()],
            "srv-1",
            &settings,
            &[],
            None,
            None,
            capabilities,
        )
        .unwrap();
        assert_eq!(config["dns"]["timeout"], "8s");
        assert_eq!(config["dns"]["optimistic"]["enabled"], true);
        let remote = dns_remote_server(&config);
        assert_eq!(remote["connect_timeout"], "3s");
        assert_eq!(remote["fallback_server"], "8.8.8.8");
    }

    #[test]
    fn doh_fallback_is_skipped_for_old_cores_and_custom_resolvers() {
        // Ядро без поддержки поля: конфиг обязан остаться прежним, иначе
        // sing-box не запустится на "unknown field".
        let config = build_config(
            &[sample_server()],
            "srv-1",
            &Settings::default(),
            &[],
            None,
            None,
        )
        .unwrap();
        assert!(dns_remote_server(&config).get("fallback_server").is_none());

        // Свой резолвер не подменяем чужим провайдером.
        let capabilities = CoreCapabilities {
            dns_fallback: true,
            ..CoreCapabilities::default()
        };
        let mut settings = Settings {
            dns_remote: "https://77.88.8.8/dns-query".into(),
            ..Settings::default()
        };
        let config = build_config_with_capabilities(
            &[sample_server()],
            "srv-1",
            &settings,
            &[],
            None,
            None,
            capabilities,
        )
        .unwrap();
        assert!(dns_remote_server(&config).get("fallback_server").is_none());

        // А известному публичному — да, на второго провайдера.
        settings.dns_remote = "https://8.8.8.8/dns-query".into();
        let config = build_config_with_capabilities(
            &[sample_server()],
            "srv-1",
            &settings,
            &[],
            None,
            None,
            capabilities,
        )
        .unwrap();
        assert_eq!(dns_remote_server(&config)["fallback_server"], "1.1.1.1");

        settings.dns_remote = "https://cloudflare-dns.com/dns-query".into();
        let config = build_config_with_capabilities(
            &[sample_server()],
            "srv-1",
            &settings,
            &[],
            None,
            None,
            capabilities,
        )
        .unwrap();
        assert_eq!(dns_remote_server(&config)["fallback_server"], "8.8.8.8");
    }

    fn dns_remote_server(config: &Value) -> &Value {
        config["dns"]["servers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|server| server["tag"] == "dns-remote")
            .expect("сервер dns-remote в конфиге")
    }

    #[test]
    fn clash_api_uses_per_run_secret() {
        let settings = Settings {
            clash_api_secret: "local-secret".into(),
            ..Default::default()
        };
        let config = build_config(&[sample_server()], "srv-1", &settings, &[], None, None).unwrap();
        assert_eq!(
            config["experimental"]["clash_api"]["secret"],
            "local-secret"
        );

        let config = build_config(
            &[sample_server()],
            "srv-1",
            &Settings::default(),
            &[],
            None,
            None,
        )
        .unwrap();
        assert!(config["experimental"]["clash_api"]["secret"].is_null());
    }

    #[test]
    fn tun_inbound_added() {
        let server = sample_server();
        let settings = Settings {
            tun_enabled: true,
            ..Default::default()
        };
        let config =
            build_config(&[server], "srv-1", &settings, &[], Some("1.14.4"), None).unwrap();
        assert!(config["inbounds"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["type"] == "tun"));
    }

    #[test]
    fn older_singbox_uses_legacy_rule_set_detour() {
        let server = sample_server();
        let config = build_config(
            &[server],
            "srv-1",
            &Settings::default(),
            &default_rules(),
            Some("1.13.0"),
            None,
        )
        .unwrap();
        assert!(config.get("http_clients").is_none());
        assert_eq!(config["route"]["rule_set"][0]["download_detour"], "direct");
    }

    #[test]
    fn local_rule_sets_are_used_when_available() {
        let server = sample_server();
        let dir = std::env::temp_dir().join(format!("protogrid-rules-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("geoip-ru.srs"), b"not-a-real-srs").unwrap();
        let config = build_config(
            &[server],
            "srv-1",
            &Settings::default(),
            &default_rules(),
            Some("1.14.4"),
            Some(&dir),
        )
        .unwrap();
        assert!(config.get("http_clients").is_none());
        let sets = config["route"]["rule_set"].as_array().unwrap();
        assert_eq!(sets.len(), 1);
        assert_eq!(sets[0]["type"], "local");
        assert!(sets[0]["path"].as_str().unwrap().ends_with("geoip-ru.srs"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn rkn_rule_uses_our_rule_set_and_comes_before_ru_rules() {
        let server = sample_server();
        let dir = std::env::temp_dir().join(format!("protogrid-rkn-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in [
            "geosite-rkn-ru.srs",
            "geosite-category-ru.srs",
            "geoip-ru.srs",
            "geosite-category-ads-all.srs",
        ] {
            std::fs::write(dir.join(name), b"rule-set").unwrap();
        }
        let config = build_config(
            &[server],
            "srv-1",
            &Settings::default(),
            &default_rules(),
            Some("1.14.4"),
            Some(&dir),
        )
        .unwrap();
        let sets = config["route"]["rule_set"].as_array().unwrap();
        let rkn = sets
            .iter()
            .find(|set| set["tag"] == "geosite-rkn-ru")
            .expect("набор РКН должен попасть в route.rule_set");
        assert_eq!(rkn["type"], "local");
        assert_eq!(rkn["format"], "binary");
        assert!(rkn["path"]
            .as_str()
            .unwrap()
            .ends_with("geosite-rkn-ru.srs"));
        let rules = config["route"]["rules"].as_array().unwrap();
        let rkn_rule = rules
            .iter()
            .position(|rule| {
                rule["rule_set"]
                    .as_array()
                    .is_some_and(|tags| tags.iter().any(|tag| tag == "geosite-rkn-ru"))
            })
            .expect("правило РКН");
        let ru_rule = rules
            .iter()
            .position(|rule| {
                rule["rule_set"]
                    .as_array()
                    .is_some_and(|tags| tags.iter().any(|tag| tag == "geosite-category-ru"))
            })
            .expect("правило category-ru");
        assert!(
            rkn_rule < ru_rule,
            "РКН должен проверяться раньше RU-правил"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn xhttp_requires_core_capability() {
        let mut server = sample_server();
        server.transport = Transport::Xhttp;
        server.xhttp_mode = "packet-up".into();
        server.security = Security::Tls;
        server.reality_public_key.clear();
        let settings = Settings::default();

        let stock = build_config(
            &[server.clone()],
            "srv-1",
            &settings,
            &[],
            Some("1.14.4"),
            None,
        );
        assert!(stock.is_err());

        let fork = build_config_with_capabilities(
            &[server],
            "srv-1",
            &settings,
            &[],
            Some("1.14.4-protogrid.1"),
            None,
            CoreCapabilities {
                xhttp: true,
                kcp: true,
                xdrive: true,
                mldsa65: true,
                masque: true,
                noise: true,
                openvpn: true,
                vless_only: false,
                dns_fallback: false,
                hysteria2: true,
            },
        )
        .unwrap();
        let outbound = fork["outbounds"]
            .as_array()
            .unwrap()
            .iter()
            .find(|outbound| outbound["tag"] == "srv-1")
            .unwrap();
        assert_eq!(outbound["transport"]["type"], "xhttp");
        assert_eq!(outbound["transport"]["mode"], "packet-up");
    }

    #[test]
    fn block_quic_rejects_udp_443_only_before_proxy_final() {
        // по умолчанию включено: QUIC не должен утекать мимо туннеля
        let settings = Settings::default();
        assert!(settings.block_quic);
        let config = build_config(
            &[sample_server()],
            "srv-1",
            &settings,
            &default_rules(),
            Some("1.14.4"),
            None,
        )
        .unwrap();
        let rules = config["route"]["rules"].as_array().unwrap();
        let quic = rules
            .iter()
            .position(|rule| {
                rule["action"] == "reject"
                    && rule["network"]
                        .as_array()
                        .is_some_and(|n| n.iter().any(|v| v == "udp"))
                    && rule["port"]
                        .as_array()
                        .is_some_and(|p| p.iter().any(|v| v == 443))
            })
            .expect("правило reject на udp/443");
        let last_user_rule = rules
            .iter()
            .rposition(|rule| rule["rule_set"].is_array())
            .unwrap();
        assert!(
            quic > last_user_rule,
            "QUIC-правило должно идти после пользовательских правил, чтобы direct-домены не страдали"
        );
        assert_eq!(
            rules.last().unwrap()["action"],
            "reject",
            "правило должно стоять последним перед final"
        );

        // при final=direct весь остаток и так идёт напрямую — блокировать нечего
        let direct = Settings {
            final_action: RuleAction::Direct,
            ..Default::default()
        };
        let config = build_config(
            &[sample_server()],
            "srv-1",
            &direct,
            &[],
            Some("1.14.4"),
            None,
        )
        .unwrap();
        assert!(!config["route"]["rules"]
            .as_array()
            .unwrap()
            .iter()
            .any(|rule| rule["port"].is_array()));

        // выключено пользователем — правила нет
        let off = Settings {
            block_quic: false,
            ..Default::default()
        };
        let config =
            build_config(&[sample_server()], "srv-1", &off, &[], Some("1.14.4"), None).unwrap();
        assert!(!config["route"]["rules"]
            .as_array()
            .unwrap()
            .iter()
            .any(|rule| rule["port"].is_array()));
    }

    #[test]
    fn fake_dns_and_auto_select() {
        let server = sample_server();
        let settings = Settings {
            fake_dns: true,
            auto_select: true,
            ..Default::default()
        };
        let config =
            build_config(&[server], "srv-1", &settings, &[], Some("1.14.4"), None).unwrap();
        assert!(config["dns"]["servers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|server| server["type"] == "fakeip"));
        assert!(config["dns"]["rules"]
            .as_array()
            .unwrap()
            .iter()
            .any(|rule| rule["server"] == "dns-fake"));
        assert_eq!(config["outbounds"][0]["type"], "urltest");
        assert_eq!(config["outbounds"][0]["tag"], "proxy");
    }

    #[test]
    fn urltest_puts_the_active_server_first() {
        // urltest falls back to the first tag before its first probe finishes.
        // The manual choice must be that fallback, not an arbitrary entry.
        let mut first = sample_server();
        first.id = "srv-1".into();
        first.address = "first.example.com".into();
        let mut active = sample_server();
        active.id = "srv-2".into();
        active.name = "Active".into();
        active.address = "active.example.com".into();
        let mut third = sample_server();
        third.id = "srv-3".into();
        third.address = "third.example.com".into();
        let settings = Settings {
            auto_select: true,
            ..Default::default()
        };

        let config = build_config(
            &[first, active, third],
            "srv-2",
            &settings,
            &[],
            Some("1.14.4"),
            None,
        )
        .unwrap();

        let urltest = &config["outbounds"][0];
        assert_eq!(urltest["type"], "urltest");
        assert_eq!(urltest["outbounds"], json!(["srv-2", "srv-1", "srv-3"]));
    }

    #[test]
    fn selector_keeps_the_saved_order() {
        let mut first = sample_server();
        first.id = "srv-1".into();
        first.address = "first.example.com".into();
        let mut active = sample_server();
        active.id = "srv-2".into();
        active.address = "active.example.com".into();

        let config = build_config(
            &[first, active],
            "srv-2",
            &Settings::default(),
            &[],
            Some("1.14.4"),
            None,
        )
        .unwrap();

        let selector = &config["outbounds"][0];
        assert_eq!(selector["type"], "selector");
        assert_eq!(selector["default"], "srv-2");
        assert_eq!(selector["outbounds"], json!(["srv-1", "srv-2"]));
    }

    #[test]
    fn tls_fragment_emitted() {
        let mut server = sample_server();
        server.security = Security::Tls;
        server.reality_public_key.clear();
        server.fragment_enabled = true;
        let config =
            build_config(&[server], "srv-1", &Settings::default(), &[], None, None).unwrap();
        let outbound = config["outbounds"]
            .as_array()
            .unwrap()
            .iter()
            .find(|outbound| outbound["tag"] == "srv-1")
            .unwrap();
        assert_eq!(outbound["tls"]["fragment"], true);
        assert_eq!(outbound["tls"]["record_fragment"], true);
    }

    #[test]
    fn noise_finalmask_emitted() {
        let mut server = sample_server();
        server.security = Security::Tls;
        server.reality_public_key.clear();
        server.noise_enabled = true;
        server.noise_packet = "abcd".into();
        let capabilities = CoreCapabilities {
            noise: true,
            ..Default::default()
        };
        let config = build_config_with_capabilities(
            &[server.clone()],
            "srv-1",
            &Settings::default(),
            &[],
            Some("1.14.4-protogrid.1"),
            None,
            capabilities,
        )
        .unwrap();
        let outbound = config["outbounds"]
            .as_array()
            .unwrap()
            .iter()
            .find(|outbound| outbound["tag"] == "srv-1")
            .unwrap();
        assert_eq!(outbound["finalmask"]["udp"][0]["type"], "noise");
        assert_eq!(
            outbound["finalmask"]["udp"][0]["settings"]["noise"][0]["packet"],
            "abcd"
        );
        assert_eq!(
            outbound["finalmask"]["udp"][0]["settings"]["noise"][0]["rand"],
            "0-0"
        );

        assert!(build_config(
            &[server],
            "srv-1",
            &Settings::default(),
            &[],
            Some("1.14.4"),
            None
        )
        .is_err());
    }

    #[test]
    fn masque_singbox_outbound() {
        let mut server = sample_server();
        server.protocol = Protocol::Masque;
        server.security = Security::Tls;
        server.reality_public_key.clear();
        server.masque_user = "user".into();
        server.masque_pass = "pass".into();
        server.pinned_peer_cert_sha256 = "abcd".into();
        let config = build_config_with_capabilities(
            &[server],
            "srv-1",
            &Settings::default(),
            &[],
            Some("1.14.4-protogrid.1"),
            None,
            CoreCapabilities {
                xhttp: true,
                kcp: true,
                xdrive: true,
                mldsa65: true,
                masque: true,
                noise: true,
                openvpn: true,
                vless_only: false,
                dns_fallback: false,
                hysteria2: true,
            },
        )
        .unwrap();
        let outbound = config["outbounds"]
            .as_array()
            .unwrap()
            .iter()
            .find(|outbound| outbound["tag"] == "srv-1")
            .unwrap();
        assert_eq!(outbound["type"], "masque");
        assert_eq!(outbound["user"], "user");
        assert_eq!(outbound["pinned_peer_cert_sha256"], "abcd");
    }

    #[test]
    fn kcp_requires_core_capability() {
        let mut server = sample_server();
        server.transport = Transport::Kcp;
        server.security = Security::None;
        server.reality_public_key.clear();
        server.kcp_mtu = 1350;
        server.kcp_tti = 50;
        let settings = Settings::default();

        let stock = build_config(
            &[server.clone()],
            "srv-1",
            &settings,
            &[],
            Some("1.14.4"),
            None,
        );
        assert!(stock.is_err());

        let fork = build_config_with_capabilities(
            &[server],
            "srv-1",
            &settings,
            &[],
            Some("1.14.4-protogrid.1"),
            None,
            CoreCapabilities {
                xhttp: true,
                kcp: true,
                xdrive: true,
                mldsa65: true,
                masque: true,
                noise: true,
                openvpn: true,
                vless_only: false,
                dns_fallback: false,
                hysteria2: true,
            },
        )
        .unwrap();
        let outbound = fork["outbounds"]
            .as_array()
            .unwrap()
            .iter()
            .find(|outbound| outbound["tag"] == "srv-1")
            .unwrap();
        assert_eq!(outbound["transport"]["type"], "kcp");
        assert_eq!(outbound["transport"]["mtu"], 1350);
    }

    #[test]
    fn xdrive_requires_core_capability() {
        let mut server = sample_server();
        server.transport = Transport::XDrive;
        server.security = Security::None;
        server.reality_public_key.clear();
        server.xdrive_service = "local".into();
        server.xdrive_remote_folder = "/tmp/xdrive".into();
        let settings = Settings::default();

        let stock = build_config(
            &[server.clone()],
            "srv-1",
            &settings,
            &[],
            Some("1.14.4"),
            None,
        );
        assert!(stock.is_err());

        let fork = build_config_with_capabilities(
            &[server],
            "srv-1",
            &settings,
            &[],
            Some("1.14.4-protogrid.1"),
            None,
            CoreCapabilities {
                xhttp: true,
                kcp: true,
                xdrive: true,
                mldsa65: true,
                masque: true,
                noise: true,
                openvpn: true,
                vless_only: false,
                dns_fallback: false,
                hysteria2: true,
            },
        )
        .unwrap();
        let outbound = fork["outbounds"]
            .as_array()
            .unwrap()
            .iter()
            .find(|outbound| outbound["tag"] == "srv-1")
            .unwrap();
        assert_eq!(outbound["transport"]["type"], "xdrive");
        assert_eq!(outbound["transport"]["service"], "local");
    }

    #[test]
    fn xdrive_s3_config() {
        let mut server = sample_server();
        server.transport = Transport::XDrive;
        server.security = Security::None;
        server.reality_public_key.clear();
        server.xdrive_service = "s3".into();
        server.xdrive_remote_folder = "test".into();
        server.xdrive_secrets = "minioadmin,minioadmin".into();
        server.xdrive_s3_endpoint = "http://127.0.0.1:9000".into();
        server.xdrive_s3_region = "us-east-1".into();
        server.xdrive_s3_bucket = "xdrive".into();
        server.xdrive_s3_path_style = true;
        let config = build_config_with_capabilities(
            &[server],
            "srv-1",
            &Settings::default(),
            &[],
            Some("1.14.4-protogrid.1"),
            None,
            CoreCapabilities {
                xhttp: true,
                kcp: true,
                xdrive: true,
                mldsa65: true,
                masque: true,
                noise: true,
                openvpn: true,
                vless_only: false,
                dns_fallback: false,
                hysteria2: true,
            },
        )
        .unwrap();
        let outbound = config["outbounds"]
            .as_array()
            .unwrap()
            .iter()
            .find(|outbound| outbound["tag"] == "srv-1")
            .unwrap();
        assert_eq!(outbound["transport"]["service"], "s3");
        assert_eq!(outbound["transport"]["s3"]["bucket"], "xdrive");
        assert_eq!(outbound["transport"]["secrets"][0], "minioadmin");
    }

    #[test]
    fn skips_broken_inactive_server() {
        let server = sample_server();
        let mut broken = sample_server();
        broken.id = "broken".into();
        broken.uuid.clear();
        let config = build_config(
            &[server, broken],
            "srv-1",
            &Settings::default(),
            &[],
            Some("1.14.4"),
            None,
        )
        .unwrap();
        let tags: Vec<&str> = config["outbounds"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|o| o["tag"].as_str())
            .collect();
        assert!(tags.contains(&"srv-1"));
        assert!(!tags.contains(&"broken"));
    }
}
