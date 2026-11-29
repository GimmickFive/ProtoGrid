//! Choosing the next server after a health check failure.
//!
//! Kept free of clocks and I/O so the rotation rules can be tested directly:
//! the caller passes the current time and the last failure time of each server.

use std::collections::HashMap;

use crate::model::Server;

/// How long a server that failed a health check is skipped. Five minutes is
/// long enough for a blocked TLS endpoint to stay out of rotation, yet short
/// enough that a transient outage does not sideline a node forever.
pub const FAILOVER_COOLDOWN_MS: i64 = 5 * 60 * 1000;

/// Returns the next server after `current` in the configured order, wrapping
/// around, while skipping the current server and any server whose last failure
/// is newer than `cooldown_ms`.
///
/// A single saved server never yields a candidate: there is nothing to switch
/// to. When every other server is still cooling down, the least recently
/// failed one is returned instead of `None` — waiting out the whole cooldown on
/// a dead endpoint looks like a hang, so the rotation keeps going.
pub fn next_server<'a>(
    servers: &'a [Server],
    current: &str,
    failed_at: &HashMap<String, i64>,
    now_ms: i64,
    cooldown_ms: i64,
) -> Option<&'a Server> {
    if servers.len() < 2 {
        return None;
    }

    let cooling_down = |server: &Server| {
        failed_at
            .get(&server.id)
            .is_some_and(|at| now_ms.saturating_sub(*at) < cooldown_ms)
    };

    if let Some(start) = servers.iter().position(|server| server.id == current) {
        for step in 1..servers.len() {
            let server = &servers[(start + step) % servers.len()];
            if server.id == current || cooling_down(server) {
                continue;
            }
            return Some(server);
        }
        return least_recently_failed(servers, Some(current), failed_at);
    }

    // The active id may point at a server that was removed. Start from the
    // beginning instead of refusing to switch at all.
    servers
        .iter()
        .find(|server| !cooling_down(server))
        .or_else(|| least_recently_failed(servers, Some(current), failed_at))
}

/// The server whose last failure is the oldest, i.e. the first to leave the
/// cooldown. Falls back to the first server that is not `exclude`.
fn least_recently_failed<'a>(
    servers: &'a [Server],
    exclude: Option<&str>,
    failed_at: &HashMap<String, i64>,
) -> Option<&'a Server> {
    servers
        .iter()
        .filter(|server| Some(server.id.as_str()) != exclude)
        .min_by_key(|server| failed_at.get(&server.id).copied().unwrap_or(i64::MIN))
        .or_else(|| servers.first())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Protocol;

    const NOW: i64 = 10_000_000;
    const COOLDOWN: i64 = FAILOVER_COOLDOWN_MS;

    fn server(id: &str) -> Server {
        let mut server = Server::new(Protocol::Vless);
        server.id = id.into();
        server.name = id.into();
        server
    }

    fn failures(pairs: &[(&str, i64)]) -> HashMap<String, i64> {
        pairs
            .iter()
            .map(|(id, at)| ((*id).to_string(), *at))
            .collect()
    }

    fn ids(servers: &[Server]) -> Vec<String> {
        servers.iter().map(|server| server.id.clone()).collect()
    }

    #[test]
    fn rotates_to_the_next_server_in_order() {
        let servers = [server("a"), server("b"), server("c")];
        let next = next_server(&servers, "a", &HashMap::new(), NOW, COOLDOWN);
        assert_eq!(next.map(|server| server.id.as_str()), Some("b"));
    }

    #[test]
    fn rotation_wraps_around_the_end() {
        let servers = [server("a"), server("b"), server("c")];
        let next = next_server(&servers, "c", &HashMap::new(), NOW, COOLDOWN);
        assert_eq!(next.map(|server| server.id.as_str()), Some("a"));
    }

    #[test]
    fn skips_servers_that_failed_recently() {
        let servers = [server("a"), server("b"), server("c")];
        let failed = failures(&[("b", NOW - 60_000)]);
        let next = next_server(&servers, "a", &failed, NOW, COOLDOWN);
        assert_eq!(next.map(|server| server.id.as_str()), Some("c"));
    }

    #[test]
    fn failed_server_returns_after_the_cooldown() {
        let servers = [server("a"), server("b")];
        let failed = failures(&[("b", NOW - COOLDOWN)]);
        let next = next_server(&servers, "a", &failed, NOW, COOLDOWN);
        assert_eq!(next.map(|server| server.id.as_str()), Some("b"));
    }

    #[test]
    fn single_server_never_switches() {
        let servers = [server("a")];
        assert!(next_server(&servers, "a", &HashMap::new(), NOW, COOLDOWN).is_none());
    }

    #[test]
    fn all_cooling_down_returns_the_oldest_failure() {
        let servers = [server("a"), server("b"), server("c")];
        let failed = failures(&[("b", NOW - 1_000), ("c", NOW - 2_000)]);
        let next = next_server(&servers, "a", &failed, NOW, COOLDOWN);
        assert_eq!(next.map(|server| server.id.as_str()), Some("c"));
    }

    #[test]
    fn all_cooling_down_never_falls_back_to_the_current_server() {
        let servers = [server("a"), server("b")];
        let failed = failures(&[("a", NOW - 500), ("b", NOW - 1_000)]);
        let next = next_server(&servers, "a", &failed, NOW, COOLDOWN);
        assert_eq!(next.map(|server| server.id.as_str()), Some("b"));
    }

    #[test]
    fn missing_current_id_starts_from_the_first_eligible_server() {
        let servers = [server("a"), server("b")];
        let failed = failures(&[("a", NOW - 1_000)]);
        let next = next_server(&servers, "removed", &failed, NOW, COOLDOWN);
        assert_eq!(next.map(|server| server.id.as_str()), Some("b"));
    }

    #[test]
    fn rotation_never_returns_the_current_server() {
        let servers = [server("a"), server("b")];
        let failed = failures(&[("b", NOW - 1_000)]);
        let next = next_server(&servers, "a", &failed, NOW, COOLDOWN);
        assert_eq!(next.map(|server| server.id.as_str()), Some("b"));
        assert_ne!(next.map(|server| server.id.as_str()), Some("a"));
        assert_eq!(ids(&servers), vec!["a", "b"]);
    }
}
