use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

use protogrid_core::failover::{next_server, FAILOVER_COOLDOWN_MS};
use protogrid_core::link::{display_error_list, parse_links};
use protogrid_core::model::{
    routing_preset, AppConfig, CoreCapabilities, CoreKind, CustomProfile, Protocol, RoutingPreset,
    RoutingRule, RuleAction, RuleKind, Server, Settings, Subscription, Transport,
    DEFAULT_PROFILE_NAME,
};
use protogrid_core::util::clean_label;
use protogrid_core::{geo, ping, ruleset, singbox, subscription, sysproxy, xray};
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::net::TcpStream;
use tokio::process::Command;
use tokio::sync::Semaphore;

use crate::autostart;
use crate::installer::{self, CoreInfo};
use crate::updates::{self, CoreUpdate, UpdateState};

pub const MAX_LOG_LINES: usize = 2000;

/// Set when the app must really exit even if "close to tray" is enabled, such
/// as before an elevated restart or an update hand-off.
static EXIT_REQUESTED: AtomicBool = AtomicBool::new(false);

pub fn exit_requested() -> bool {
    EXIT_REQUESTED.load(Ordering::Acquire)
}

fn request_exit() {
    EXIT_REQUESTED.store(true, Ordering::Release);
}

/// Make the profile directory private. On Unix the default umask often leaves
/// it at 0755, which lets other local users walk into config.json and logs.
fn harden_dir(path: &Path) {
    #[cfg(not(unix))]
    let _ = path;
    #[cfg(unix)]
    {
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
    }
}

fn harden_file(path: &Path) {
    #[cfg(not(unix))]
    let _ = path;
    #[cfg(unix)]
    {
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
}

fn ensure_private_dir(path: &Path) -> io::Result<()> {
    std::fs::create_dir_all(path)?;
    harden_dir(path);
    Ok(())
}

/// Open a file with 0600 from the moment it is created. `std::fs::write`
/// creates 0666 (minus umask), which is how proxy credentials ended up
/// world-readable.
fn open_private_file(path: &Path, append: bool) -> io::Result<std::fs::File> {
    if path.exists() {
        // An older build may have created the file with 0644.
        harden_file(path);
    }
    let mut options = std::fs::OpenOptions::new();
    options.create(true);
    if append {
        options.append(true);
    } else {
        options.write(true).truncate(true);
    }
    #[cfg(unix)]
    {
        options.mode(0o600);
    }
    options.open(path)
}

fn write_private_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = open_private_file(path, false)?;
    file.write_all(bytes)?;
    file.flush()?;
    harden_file(path);
    Ok(())
}

const RUNTIME_CONFIGS: [&str; 4] = [
    "singbox.json",
    "xray.json",
    "protogrid.json",
    "protogrid-lite.json",
];

/// End-to-end tunnel probe after a core has opened its local port. The node
/// may accept the handshake yet drop TLS, so opening the port is not enough.
/// One shot, not the usual median: on a failing path three 9 s timeouts made a
/// server switch feel frozen at 27 s. The watchdog retries every few seconds.
const HEALTH_CHECK_TIMEOUT_MS: u64 = 6000;
/// How often the watchdog re-checks the tunnel while a core is running.
/// DPI blocks on the endpoint usually last 10–30 s, so a slow watchdog would
/// only notice the drop after the block is already over.
const HEALTH_WATCHDOG_INTERVAL: Duration = Duration::from_secs(6);
/// Per-probe timeout for the watchdog. Shorter than the post-connect check:
/// failing probes should classify the endpoint in well under half a minute.
const HEALTH_WATCHDOG_TIMEOUT_MS: u64 = 5000;
/// Consecutive failed probes before the watchdog switches away from a node
/// whose own TCP port does not answer. Two: a dead endpoint will not recover
/// by waiting, and the probe timeout already costs five seconds.
const HEALTH_FAILURES_BEFORE_FAILOVER: u32 = 2;
/// Direct TCP probe used to tell a dead endpoint from a degraded path. It is
/// deliberately short: a healthy node answers in RTT, and this check must not
/// double the watchdog's latency.
const NODE_REACH_TIMEOUT_MS: u64 = 3000;
/// Consecutive failed probes before switching away from a node that still
/// answers TCP but cannot carry the probe. A DPI wave makes every node look
/// like this at once, so rotation needs more patience than for a dead port:
/// cycling restarts the core and drops every live connection for nothing.
const HEALTH_DEGRADED_FAILURES_BEFORE_FAILOVER: u32 = 4;
/// How often the proven exit IP/country is re-checked while connected. Ten
/// minutes is enough to notice an `auto`/urltest switch without hammering the
/// IP-info endpoint from every connected client.
const EXIT_INFO_INTERVAL: Duration = Duration::from_secs(10 * 60);
const EXIT_INFO_TIMEOUT_MS: u64 = 7000;
/// Minimum gap between automatic switches when the endpoint itself is dead.
/// Rotation is cheap and a dead port will not recover by waiting; this only
/// stops a tight loop when every candidate is down.
const FAILOVER_NODE_DOWN_MIN_GAP: Duration = Duration::from_secs(15);
/// Minimum gap for a degraded path. A DPI wave makes every node look broken
/// at once, so the current one gets time to recover instead of restarting the
/// core through the whole list.
const FAILOVER_DEGRADED_MIN_GAP: Duration = Duration::from_secs(45);
/// How often a running app re-checks subscription freshness. The check itself
/// is local (12 h threshold, see `refresh_stale_subscriptions`), so a short
/// tick costs nothing and keeps a long-running window from holding links the
/// provider replaced yesterday. Before 30.11.2026 the only check was at
/// startup, which meant a window left open for a week never refreshed.
const SUBSCRIPTION_TICK: Duration = Duration::from_secs(15 * 60);
/// Minimum gap between two "refresh because nobody answers" attempts. A
/// provider-wide outage fails the watchdog every few seconds; without this
/// floor each round would re-download the subscription.
const FAILOVER_REFRESH_MIN_GAP: Duration = Duration::from_secs(5 * 60);

/// Generated runtime configs duplicate every credential. Keep only the file
/// for the core that is about to start; remove the rest (after disconnect or
/// crash) so deleted servers do not linger on disk.
fn clear_runtime_configs(runtime_dir: &Path, keep: Option<&str>) {
    for name in RUNTIME_CONFIGS {
        if Some(name) == keep {
            continue;
        }
        let _ = std::fs::remove_file(runtime_dir.join(name));
    }
}

/// Marker the core watches for a graceful shutdown. Only ProtoGrid-core
/// (full and Lite) understands it; stock sing-box and Xray ignore it and are
/// killed as before.
fn core_shutdown_marker(data_dir: &Path) -> PathBuf {
    data_dir.join("runtime").join("shutdown")
}

fn request_core_shutdown(
    core: Option<CoreKind>,
    version: Option<&str>,
    data_dir: &Path,
) -> Option<PathBuf> {
    if !matches!(core, Some(CoreKind::Protogrid | CoreKind::ProtogridLite))
        || !version.is_some_and(|version| {
            protogrid_core::util::version_at_least(version, "1.14.4-protogrid.4")
        })
    {
        return None;
    }
    let path = core_shutdown_marker(data_dir);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    std::fs::write(&path, b"shutdown").ok()?;
    Some(path)
}

fn harden_existing_logs(log_dir: &Path) {
    let Ok(entries) = std::fs::read_dir(log_dir) else {
        return;
    };
    for entry in entries.flatten() {
        if entry
            .file_type()
            .map(|kind| kind.is_file())
            .unwrap_or(false)
        {
            harden_file(&entry.path());
        }
    }
}

fn new_clash_secret() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

#[cfg(test)]
mod permissions_tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn private_files_and_dirs_get_restrictive_modes() {
        let dir = std::env::temp_dir().join(format!("protogrid-perm-{}", new_clash_secret()));
        ensure_private_dir(&dir).unwrap();
        let file = dir.join("config.json");
        write_private_file(&file, b"{\"password\":\"secret\"}").unwrap();

        let dir_mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        let file_mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(file_mode, 0o600);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bundled_rulesets_fill_empty_profile_once() {
        let root = std::env::temp_dir().join(format!("protogrid-seed-{}", new_clash_secret()));
        let source = root.join("package-rulesets");
        let data = root.join("profile");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(source.join("geoip-ru.srs"), b"bundled-geoip").unwrap();
        std::fs::write(source.join("geosite-category-ru.srs"), b"bundled-geosite").unwrap();
        std::fs::write(source.join("notes.txt"), b"ignored").unwrap();

        let seeded = seed_rulesets_from(&source, &data);
        assert!(seeded.iter().any(|name| name == "geoip-ru.srs"));
        assert!(seeded.iter().any(|name| name == "geosite-category-ru.srs"));
        assert_eq!(
            std::fs::read(data.join("rulesets").join("geoip-ru.srs")).unwrap(),
            b"bundled-geoip"
        );
        assert!(!data.join("rulesets").join("notes.txt").exists());

        // Existing cache files (possibly newer downloads) must be kept.
        let seeded = seed_rulesets_from(&source, &data);
        assert!(seeded.is_empty());

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn runtime_cleanup_keeps_only_target() {
        let dir = std::env::temp_dir().join(format!("protogrid-runtime-{}", new_clash_secret()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in RUNTIME_CONFIGS {
            std::fs::write(dir.join(name), b"{}").unwrap();
        }
        clear_runtime_configs(&dir, Some("protogrid.json"));
        assert!(dir.join("protogrid.json").exists());
        assert!(!dir.join("singbox.json").exists());
        assert!(!dir.join("xray.json").exists());
        clear_runtime_configs(&dir, None);
        assert!(!dir.join("protogrid.json").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConnStatus {
    #[default]
    Disconnected,
    Connecting,
    Connected,
    Error,
}

impl ConnStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Disconnected => "Отключено",
            Self::Connecting => "Подключение",
            Self::Connected => "Подключено",
            Self::Error => "Ошибка",
        }
    }
}

/// Result of a successful core start. `Degraded` means the process is running
/// and the local port is open, but traffic through the node failed the
/// post-connect probe: the status stays `Connected` with a warning.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ConnectOutcome {
    Healthy,
    Degraded(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Success,
    Warn,
    Error,
}

#[derive(Debug, Clone)]
pub struct ToastEvent {
    pub text: String,
    pub kind: ToastKind,
}

#[derive(Debug, Clone)]
pub struct LogEntry {
    pub ts: i64,
    pub source: String,
    pub level: String,
    pub line: String,
    pub channel: LogChannel,
}

/// What kind of event a log line describes: a routing decision, a DNS lookup,
/// a process match or a core/app lifecycle message. Shown in the "Канал"
/// column and used by the channel filter in the journal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogChannel {
    /// A connection that only entered through an HTTP/SOCKS inbound. The
    /// route is not known yet: it is decided later on the `outbound/...` line
    /// that shares the same connection id.
    Inbound,
    Tun,
    Proxy,
    Direct,
    Block,
    Dns,
    Process,
    System,
    App,
}

impl LogChannel {
    /// Order of the filter chips in the journal.
    pub const ALL: [LogChannel; 9] = [
        LogChannel::Inbound,
        LogChannel::Tun,
        LogChannel::Proxy,
        LogChannel::Direct,
        LogChannel::Block,
        LogChannel::Dns,
        LogChannel::Process,
        LogChannel::System,
        LogChannel::App,
    ];

    pub fn tag(self) -> &'static str {
        match self {
            LogChannel::Inbound => "IN",
            LogChannel::Tun => "TUN",
            LogChannel::Proxy => "PROXY",
            LogChannel::Direct => "DIRECT",
            LogChannel::Block => "BLOCK",
            LogChannel::Dns => "DNS",
            LogChannel::Process => "PROC",
            LogChannel::System => "SYS",
            LogChannel::App => "APP",
        }
    }

    /// Full explanation for the channel filter tooltip.
    pub fn description(self) -> &'static str {
        match self {
            LogChannel::Inbound => "IN — входящее через mixed/SOCKS; маршрут ещё не выбран",
            LogChannel::Tun => "TUN — входящее через TUN-интерфейс",
            LogChannel::Proxy => "PROXY — исходящее через прокси",
            LogChannel::Direct => "DIRECT — исходящее напрямую, мимо прокси",
            LogChannel::Block => "BLOCK — соединение заблокировано правилом",
            LogChannel::Dns => "DNS — резолв или кэш DNS",
            LogChannel::Process => "PROC — определение процесса и решение роутера",
            LogChannel::System => "SYS — старт, стоп, конфиг и служебные сообщения ядра",
            LogChannel::App => "APP — сообщения самого ProtoGrid",
        }
    }
}

/// Bounded journal with a lazily materialized, shared view for the UI.
///
/// The Logs page used to receive a deep copy of all 2000 entries on every
/// frame, and every new core line forced a full `Snapshot` clone. Keeping the
/// cache here makes both operations O(1) while the journal is unchanged.
#[derive(Default)]
struct Journal {
    entries: VecDeque<LogEntry>,
    cache: Option<Arc<Vec<LogEntry>>>,
}

impl Journal {
    fn push(&mut self, entry: LogEntry) {
        self.entries.push_back(entry);
        while self.entries.len() > MAX_LOG_LINES {
            self.entries.pop_front();
        }
        self.cache = None;
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.cache = None;
    }

    fn iter(&self) -> std::collections::vec_deque::Iter<'_, LogEntry> {
        self.entries.iter()
    }

    fn entries(&self) -> &VecDeque<LogEntry> {
        &self.entries
    }

    /// Release the materialized copy when the journal page is not visible.
    fn release(&mut self) {
        self.cache = None;
    }

    /// Shared view for rendering. `Arc::clone` is free while the journal is
    /// unchanged; the vector is rebuilt once after the next line arrives.
    fn shared(&mut self) -> Arc<Vec<LogEntry>> {
        if self.cache.is_none() {
            self.cache = Some(Arc::new(self.entries.iter().cloned().collect()));
        }
        self.cache
            .as_ref()
            .expect("journal cache was just populated")
            .clone()
    }
}

fn detect_log_channel(line: &str) -> LogChannel {
    let line = strip_conn_prefix(line).trim_start();
    if line.starts_with("dns:") {
        return LogChannel::Dns;
    }
    if line.starts_with("router:") {
        return LogChannel::Process;
    }
    if let Some((_, rest)) = line.split_once("outbound/") {
        let proto = rest.split(['[', ' ', ':']).next().unwrap_or_default();
        return match proto {
            "direct" => LogChannel::Direct,
            "block" => LogChannel::Block,
            "" => LogChannel::System,
            _ => LogChannel::Proxy,
        };
    }
    if let Some((_, rest)) = line.split_once("inbound/") {
        let proto = rest.split(['[', ' ', ':']).next().unwrap_or_default();
        if proto.is_empty() {
            return LogChannel::System;
        }
        // "started"/"listening" lines mention the inbound too, but they are
        // lifecycle messages, not connections.
        if line.contains("inbound connection") {
            return if proto == "tun" {
                LogChannel::Tun
            } else {
                LogChannel::Inbound
            };
        }
        return LogChannel::System;
    }
    LogChannel::System
}

/// Live traffic counters sampled once per second while a core is running.
#[derive(Debug, Clone, Copy, Default)]
pub struct TrafficStats {
    pub down_bps: u64,
    pub up_bps: u64,
    pub conns: u32,
    pub proxy_down_bps: u64,
    pub proxy_up_bps: u64,
    pub direct_down_bps: u64,
    pub direct_up_bps: u64,
    /// Exact byte counters reported by the core since it started. The four
    /// route totals below are cumulative byte counts derived from the same
    /// counters. Both are only meaningful when `totals_known` is set; cores
    /// without byte counters (Xray) leave it unset and the UI integrates the
    /// sampled rates instead.
    pub total_down: u64,
    pub total_up: u64,
    /// Cumulative bytes attributed to each route by diffing per-connection
    /// counters between samples. Their sum always equals `total_down + total_up`.
    pub proxy_down_total: u64,
    pub proxy_up_total: u64,
    pub direct_down_total: u64,
    pub direct_up_total: u64,
    pub totals_known: bool,
}

/// One chart sample. Kept in the engine so the history keeps filling while the
/// window is hidden in the tray (egui does not render `ui()` then).
#[derive(Clone, Copy, Default)]
pub struct TrafficPoint {
    pub down: f32,
    pub up: f32,
    pub conns: f32,
    pub proxy_down: f32,
    pub proxy_up: f32,
    pub direct_down: f32,
    pub direct_up: f32,
    pub ping: f32,
}

/// Session byte totals. When the core exposes exact counters these mirror them;
/// otherwise the traffic monitor integrates sampled rates with its own clock.
#[derive(Clone, Copy, Default)]
pub struct TrafficTotals {
    pub down: f64,
    pub up: f64,
    pub proxy_down: f64,
    pub proxy_up: f64,
    pub direct_down: f64,
    pub direct_up: f64,
}

pub struct Inner {
    pub config: AppConfig,
    pub status: ConnStatus,
    pub error: Option<String>,
    pub warning: Option<String>,
    logs: Journal,
    /// HTTP TTFB through the node (not RTT), measured via the local proxy or
    /// the Clash API.
    pub pings: HashMap<String, Option<u32>>,
    /// Direct TCP RTT to the configured endpoint, DNS excluded. Skipped while
    /// TUN is active because the local stack would answer instantly.
    pub rtts: HashMap<String, Option<u32>>,
    /// Why the last RTT probe produced no value. Kept next to the empty cell so
    /// the UI can explain TUN, UDP and DNS failures instead of a bare dash.
    pub rtt_errors: HashMap<String, String>,
    /// Why the last TTFB probe produced no value.
    pub ping_errors: HashMap<String, String>,
    pub loading_pings: HashSet<String>,
    /// Server ids with a country lookup in flight, so add + refresh + bootstrap
    /// never query the same address twice.
    pub country_lookups: HashSet<String>,
    pub busy: HashSet<String>,
    /// Last health-check failure per server id, used to keep a dead node out of
    /// failover rotation for [`FAILOVER_COOLDOWN_MS`]. Not persisted.
    pub failover_failures: HashMap<String, i64>,
    /// When the watchdog last switched servers. Kept across reconnects so a
    /// network-wide outage cannot rotate through every node in seconds.
    /// Not persisted.
    pub last_failover_at: Option<Instant>,
    /// When the subscription was last re-read because no saved server was
    /// left. Bounds that fallback: a provider-wide outage would otherwise
    /// download the subscription on every watchdog round. Not persisted.
    pub failover_refresh_at: Option<Instant>,
    /// Server the running core was actually started with. Unlike
    /// `config.active_server_id` (the row selected in the list), this is what
    /// the exit traffic really uses.
    pub connected_server_id: Option<String>,
    /// Post-connect traffic probe is in flight; the UI shows "Проверяю
    /// трафик…" instead of claiming the connection is healthy.
    pub checking: bool,
    pub child: Option<tokio::process::Child>,
    pub pid: Option<u32>,
    pub connected_at: Option<i64>,
    pub active_core: Option<CoreKind>,
    pub run_id: u64,
    pub proxy_set: bool,
    pub data_dir: PathBuf,
    pub config_path: PathBuf,
    pub log_dir: PathBuf,
    log_file: Option<(String, std::fs::File)>,
    pub core_singbox: Option<CoreInfo>,
    pub core_xray: Option<CoreInfo>,
    pub core_protogrid: Option<CoreInfo>,
    pub core_protogrid_lite: Option<CoreInfo>,
    /// Kill-on-close job holding the running core on Windows.
    #[cfg(target_os = "windows")]
    pub job: Option<CoreJob>,
    /// GitHub update state for the launcher, sing-box and Xray.
    pub update: UpdateState,
    pub core_updates: updates::CoreUpdates,
    pub autostart: bool,
    pub proxy_supported: bool,
    /// TUN is enabled in the saved settings, but this process cannot create the
    /// adapter (usually because it was started without administrator rights).
    /// The preference is kept so the next elevated launch restores TUN.
    pub tun_suspended: bool,
    /// The startup prompt about suspended TUN still has to be shown.
    pub tun_notice: bool,
    pub toasts: Vec<ToastEvent>,
    pub revision: u64,
    pub traffic: TrafficStats,
    pub traffic_totals: TrafficTotals,
    pub traffic_history: VecDeque<TrafficPoint>,
}

impl Inner {
    fn touch(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    /// Starts a fresh chart session. The leading zero points keep sparklines
    /// full-width from the first frame instead of growing from a single pixel.
    fn reset_traffic(&mut self) {
        self.traffic = TrafficStats::default();
        self.traffic_totals = TrafficTotals::default();
        self.traffic_history.clear();
        for _ in 0..120 {
            self.traffic_history.push_back(TrafficPoint::default());
        }
    }

    /// Whether TUN really runs in this session. The saved preference is kept
    /// in `settings.tun_enabled`, but a non-elevated process cannot use it.
    fn tun_active(&self) -> bool {
        self.config.settings.tun_active() && !self.tun_suspended
    }

    fn core_info(&self, kind: CoreKind) -> Option<&CoreInfo> {
        match kind {
            CoreKind::Singbox => self.core_singbox.as_ref(),
            CoreKind::Xray => self.core_xray.as_ref(),
            CoreKind::Protogrid => self.core_protogrid.as_ref(),
            CoreKind::ProtogridLite => self.core_protogrid_lite.as_ref(),
        }
    }

    fn persist(&self) -> Result<(), String> {
        let json = serde_json::to_string_pretty(&self.config)
            .map_err(|error| format!("не удалось сериализовать настройки: {error}"))?;
        if let Some(parent) = self.config_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("не удалось создать папку настроек: {error}"))?;
        }
        let tmp = self.config_path.with_extension("json.tmp");
        write_private_file(&tmp, json.as_bytes())
            .map_err(|error| format!("не удалось записать настройки: {error}"))?;
        #[cfg(windows)]
        {
            if self.config_path.exists() {
                let _ = std::fs::remove_file(&self.config_path);
            }
        }
        std::fs::rename(&tmp, &self.config_path)
            .map_err(|error| format!("не удалось сохранить настройки: {error}"))?;
        harden_file(&self.config_path);
        Ok(())
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            config: self.config.clone(),
            status: self.status,
            error: self.error.clone(),
            warning: self.warning.clone(),
            connected_server_id: self.connected_server_id.clone(),
            checking: self.checking,
            pings: self.pings.clone(),
            rtts: self.rtts.clone(),
            ping_errors: self.ping_errors.clone(),
            rtt_errors: self.rtt_errors.clone(),
            loading_pings: self.loading_pings.clone(),
            busy: self.busy.clone(),
            core_singbox: self.core_singbox.clone(),
            core_xray: self.core_xray.clone(),
            core_protogrid: self.core_protogrid.clone(),
            core_protogrid_lite: self.core_protogrid_lite.clone(),
            update: self.update.clone(),
            core_updates: self.core_updates.clone(),
            autostart: self.autostart,
            proxy_supported: self.proxy_supported,
            tun_suspended: self.tun_suspended,
            tun_notice: self.tun_notice,
            pid: self.pid,
            connected_at: self.connected_at,
            data_dir: self.data_dir.to_string_lossy().to_string(),
            config_path: self.config_path.to_string_lossy().to_string(),
            traffic: self.traffic,
            traffic_totals: self.traffic_totals,
            traffic_history: self.traffic_history.clone(),
        }
    }
}

/// Server the running core was started with; `None` when no core is running.
/// The UI must prefer this over `config.active_server_id`, which is only the
/// row selected in the list.
#[derive(Clone)]
pub struct Snapshot {
    pub config: AppConfig,
    pub status: ConnStatus,
    pub error: Option<String>,
    pub warning: Option<String>,
    pub connected_server_id: Option<String>,
    /// True while the post-connect traffic probe is in flight.
    pub checking: bool,
    /// HTTP TTFB through the node (not RTT).
    pub pings: HashMap<String, Option<u32>>,
    /// Direct TCP RTT to the configured endpoint.
    pub rtts: HashMap<String, Option<u32>>,
    /// Why the last RTT probe produced no value, if it failed.
    pub rtt_errors: HashMap<String, String>,
    /// Why the last TTFB probe produced no value, if it failed.
    pub ping_errors: HashMap<String, String>,
    pub loading_pings: HashSet<String>,
    pub busy: HashSet<String>,
    pub core_singbox: Option<CoreInfo>,
    pub core_xray: Option<CoreInfo>,
    pub core_protogrid: Option<CoreInfo>,
    pub core_protogrid_lite: Option<CoreInfo>,
    pub update: UpdateState,
    pub core_updates: updates::CoreUpdates,
    pub autostart: bool,
    pub proxy_supported: bool,
    /// TUN is saved as enabled but cannot run without elevation right now.
    pub tun_suspended: bool,
    /// The startup prompt about suspended TUN is still pending.
    pub tun_notice: bool,
    pub pid: Option<u32>,
    pub connected_at: Option<i64>,
    pub data_dir: String,
    pub config_path: String,
    pub traffic: TrafficStats,
    pub traffic_totals: TrafficTotals,
    pub traffic_history: VecDeque<TrafficPoint>,
}

impl Snapshot {
    /// The server the running core is on. When nothing is connected this is
    /// the selected row, which is what the title pill should show then.
    pub fn connected_server(&self) -> Option<&Server> {
        self.connected_server_id
            .as_deref()
            .and_then(|id| self.config.server(id))
            .or_else(|| self.active_server())
    }

    /// Title/status text: the connect probe must not pretend to be done.
    pub fn status_label(&self) -> &'static str {
        if self.checking && self.status == ConnStatus::Connected {
            "Проверяю трафик…"
        } else {
            self.status.label()
        }
    }

    /// Direct TCP RTT, if it has been measured.
    pub fn rtt(&self, id: &str) -> Option<u32> {
        self.rtts.get(id).copied().flatten()
    }

    /// HTTP TTFB through the node, if it has been measured.
    pub fn delay(&self, id: &str) -> Option<u32> {
        self.pings.get(id).copied().flatten()
    }

    /// Why RTT is unknown for this server, if the last probe failed.
    pub fn rtt_error(&self, id: &str) -> Option<&str> {
        self.rtt_errors.get(id).map(String::as_str)
    }

    /// Why TTFB is unknown for this server, if the last probe failed.
    pub fn delay_error(&self, id: &str) -> Option<&str> {
        self.ping_errors.get(id).map(String::as_str)
    }

    /// Last `range` chart samples, used by both the overview and charts pages.
    pub fn traffic_points(&self, range: u64) -> VecDeque<TrafficPoint> {
        let take = (range as usize).min(self.traffic_history.len());
        self.traffic_history
            .iter()
            .skip(self.traffic_history.len().saturating_sub(take))
            .copied()
            .collect()
    }

    pub fn last_traffic_point(&self) -> TrafficPoint {
        self.traffic_history.back().copied().unwrap_or_default()
    }

    pub fn core(&self, kind: CoreKind) -> Option<&CoreInfo> {
        match kind {
            CoreKind::Singbox => self.core_singbox.as_ref(),
            CoreKind::Xray => self.core_xray.as_ref(),
            CoreKind::Protogrid => self.core_protogrid.as_ref(),
            CoreKind::ProtogridLite => self.core_protogrid_lite.as_ref(),
        }
    }

    /// Latest GitHub release for a downloadable core. ProtoGrid-core is
    /// shipped with the launcher, so it follows the application update.
    pub fn core_update(&self, kind: CoreKind) -> Option<&CoreUpdate> {
        match kind {
            CoreKind::Singbox => Some(&self.core_updates.singbox),
            CoreKind::Xray => Some(&self.core_updates.xray),
            CoreKind::Protogrid | CoreKind::ProtogridLite => None,
        }
    }

    pub fn supports_xhttp(&self, kind: CoreKind) -> bool {
        self.core(kind)
            .is_some_and(installer::CoreInfo::supports_xhttp)
    }

    pub fn supports_kcp(&self, kind: CoreKind) -> bool {
        self.core(kind)
            .is_some_and(installer::CoreInfo::supports_kcp)
    }

    pub fn supports_xdrive(&self, kind: CoreKind) -> bool {
        self.core(kind)
            .is_some_and(installer::CoreInfo::supports_xdrive)
    }

    pub fn capabilities(&self, kind: CoreKind) -> CoreCapabilities {
        CoreCapabilities {
            xhttp: self.supports_xhttp(kind),
            kcp: self.supports_kcp(kind),
            xdrive: self.supports_xdrive(kind),
            mldsa65: self
                .core(kind)
                .is_some_and(installer::CoreInfo::supports_mldsa65),
            masque: self
                .core(kind)
                .is_some_and(installer::CoreInfo::supports_masque),
            noise: self
                .core(kind)
                .is_some_and(installer::CoreInfo::supports_noise),
            openvpn: self
                .core(kind)
                .is_some_and(installer::CoreInfo::supports_openvpn),
            vless_only: kind == CoreKind::ProtogridLite,
            hysteria2: self
                .core(kind)
                .is_some_and(installer::CoreInfo::supports_hysteria2),
            dns_fallback: self
                .core(kind)
                .is_some_and(installer::CoreInfo::supports_dns_fallback),
        }
    }

    pub fn is_connected(&self) -> bool {
        self.status == ConnStatus::Connected
    }

    pub fn is_connecting(&self) -> bool {
        self.status == ConnStatus::Connecting
    }

    pub fn active_server(&self) -> Option<&Server> {
        self.config.active_server()
    }

    pub fn server(&self, id: &str) -> Option<&Server> {
        self.config.server(id)
    }

    pub fn subscription(&self, id: &str) -> Option<&Subscription> {
        self.config.subscriptions.iter().find(|sub| sub.id == id)
    }

    pub fn busy(&self, key: &str) -> bool {
        self.busy.contains(key)
    }
}

pub struct Engine {
    inner: Arc<Mutex<Inner>>,
    runtime: tokio::runtime::Runtime,
    ctx: egui::Context,
}

/// Keeps the last `keep` daily log files.
fn cleanup_logs(dir: &Path, keep: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .map(|name| name.starts_with("protogrid-") && name.ends_with(".log"))
                .unwrap_or(false)
        })
        .collect();
    if files.len() <= keep {
        return;
    }
    files.sort();
    let remove = files.len() - keep;
    for path in files.into_iter().take(remove) {
        let _ = std::fs::remove_file(path);
    }
}

/// Portable builds keep their profile next to the executable when a
/// `portable.txt` marker is present.
pub fn is_portable() -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
        .map(|dir| dir.join("portable.txt").is_file())
        .unwrap_or(false)
}

pub fn profile_data_dir(data_root: &Path) -> PathBuf {
    if is_portable() {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                return dir.join("data");
            }
        }
    }
    data_root.join("app.protogrid.client")
}

/// Directory with the GeoIP/GeoSite files shipped next to the executable:
/// `rulesets/` on Windows/Linux, `Contents/Resources/rulesets` inside a
/// macOS app bundle, and the repository copy for `cargo run`.
fn bundled_ruleset_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    [
        dir.join("rulesets"),
        dir.join("../Resources/rulesets"),
        dir.join("../../assets/rulesets"),
    ]
    .into_iter()
    .find(|candidate| candidate.is_dir())
}

/// Copy the packaged GeoIP/GeoSite seed into the profile cache when the
/// profile has no usable copies yet. Later connects still refresh stale files.
fn seed_bundled_rulesets(data_dir: &Path) -> Vec<String> {
    let Some(source) = bundled_ruleset_dir() else {
        return Vec::new();
    };
    seed_rulesets_from(&source, data_dir)
}

fn seed_rulesets_from(source: &Path, data_dir: &Path) -> Vec<String> {
    let target = data_dir.join("rulesets");
    if ensure_private_dir(&target).is_err() {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(source) else {
        return Vec::new();
    };
    let mut seeded = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("srs") {
            continue;
        }
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let destination = target.join(name);
        if matches!(std::fs::metadata(&destination), Ok(metadata) if metadata.len() > 0) {
            continue;
        }
        if std::fs::copy(&path, &destination).is_ok() {
            harden_file(&destination);
            seeded.push(name.to_string());
        }
    }
    seeded
}

/// Whether this process can create a TUN interface: an elevated process on
/// Windows, root or `CAP_NET_ADMIN` on Linux. Cached for the process lifetime.
pub fn is_elevated() -> bool {
    static ELEVATED: OnceLock<bool> = OnceLock::new();
    *ELEVATED.get_or_init(detect_elevation)
}

#[cfg(target_os = "windows")]
fn detect_elevation() -> bool {
    #[link(name = "shell32")]
    extern "system" {
        fn IsUserAnAdmin() -> i32;
    }
    // SAFETY: plain Win32 query with no arguments and no aliasing.
    unsafe { IsUserAnAdmin() != 0 }
}

#[cfg(target_os = "linux")]
fn detect_elevation() -> bool {
    // Bit 12 of the effective capability set is CAP_NET_ADMIN, which is what
    // TUN needs; plain root has all capabilities set.
    let Ok(status) = std::fs::read_to_string("/proc/self/status") else {
        return false;
    };
    status
        .lines()
        .find_map(|line| line.strip_prefix("CapEff:"))
        .and_then(|hex| u64::from_str_radix(hex.trim(), 16).ok())
        .map(|mask| mask & (1 << 12) != 0)
        .unwrap_or(false)
}

#[cfg(all(unix, not(target_os = "linux")))]
fn detect_elevation() -> bool {
    extern "C" {
        fn geteuid() -> u32;
    }
    // SAFETY: geteuid has no preconditions.
    unsafe { geteuid() == 0 }
}

#[cfg(not(any(unix, target_os = "windows")))]
fn detect_elevation() -> bool {
    false
}

/// Start a detached helper that waits for this process to exit and relaunches
/// ProtoGrid with administrator rights. Waiting is essential: the elevated
/// copy must not hit the single-instance lock of the window it replaces.
fn spawn_elevated_restart() -> Result<(), String> {
    let exe = std::env::current_exe()
        .map_err(|error| format!("не удалось определить путь ProtoGrid: {error}"))?;
    #[cfg(target_os = "windows")]
    {
        let script =
            std::env::temp_dir().join(format!("protogrid-elevate-{}.ps1", std::process::id()));
        let quote = |value: &str| value.replace('\'', "''");
        let body = format!(
            "$ErrorActionPreference = 'Stop'\r\n\
             Wait-Process -Id {pid} -Timeout 60 -ErrorAction SilentlyContinue\r\n\
             Start-Sleep -Milliseconds 300\r\n\
             Start-Process -FilePath '{exe}' -Verb RunAs\r\n\
             Remove-Item -LiteralPath $MyInvocation.MyCommand.Path -Force\r\n",
            pid = std::process::id(),
            exe = quote(&exe.display().to_string()),
        );
        std::fs::write(&script, body)
            .map_err(|error| format!("не удалось создать сценарий перезапуска: {error}"))?;
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-WindowStyle",
                "Hidden",
                "-File",
            ])
            .arg(&script)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map(|_| ())
            .map_err(|error| format!("не удалось запросить права администратора: {error}"))
    }
    #[cfg(target_os = "macos")]
    {
        let _ = exe;
        Err(
            "Автоматический перезапуск с правами доступен в Windows и Linux. \
             На macOS закройте ProtoGrid и запустите его снова от имени администратора."
                .into(),
        )
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("pkexec")
            .arg(&exe)
            .spawn()
            .map(|_| ())
            .map_err(|error| {
                format!(
                    "Не удалось запустить pkexec: {error}. \
                     Запустите ProtoGrid от имени администратора вручную."
                )
            })
    }
    #[cfg(not(any(unix, target_os = "windows")))]
    {
        let _ = exe;
        Err("Перезапуск с правами администратора не поддерживается на этой платформе.".into())
    }
}

/// Creates the profile and the default config. Used by the installer
/// (`ProtoGrid.exe --init`) before the first launch. The core stays next to
/// the launcher and is not copied into the profile.
pub fn init_profile() -> Result<PathBuf, String> {
    let data_root = dirs::data_dir().unwrap_or_else(|| PathBuf::from("."));
    let data_dir = profile_data_dir(&data_root);
    ensure_private_dir(&data_dir)
        .map_err(|error| format!("не удалось создать {}: {error}", data_dir.display()))?;
    for sub in ["runtime", "cores", "rulesets", "logs"] {
        ensure_private_dir(&data_dir.join(sub))
            .map_err(|error| format!("не удалось создать {}: {error}", data_dir.display()))?;
    }
    let _ = seed_bundled_rulesets(&data_dir);
    let config_path = data_dir.join("config.json");
    if !config_path.exists() {
        let mut config = AppConfig::default();
        config.normalize();
        let text = serde_json::to_string_pretty(&config)
            .map_err(|error| format!("не удалось создать конфиг: {error}"))?;
        write_private_file(&config_path, text.as_bytes())
            .map_err(|error| format!("не удалось записать {}: {error}", config_path.display()))?;
    } else {
        harden_file(&config_path);
    }
    Ok(data_dir)
}

/// Copies the profile from the pre-rename data directory (`app.rast.client`)
/// the first time ProtoGrid starts, so subscriptions and cores are kept.
fn migrate_legacy_profile(data_root: &Path, data_dir: &Path) {
    let legacy = data_root.join("app.rast.client");
    if data_dir.join("config.json").exists() || !legacy.exists() {
        return;
    }
    let _ = copy_dir_all(&legacy, data_dir);
}

fn copy_dir_all(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        let target = to.join(entry.file_name());
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => {
                let _ = copy_dir_all(&path, &target);
            }
            Ok(_) => {
                let _ = std::fs::copy(&path, &target);
            }
            Err(_) => {}
        }
    }
    Ok(())
}

impl Engine {
    pub fn new(ctx: egui::Context) -> Self {
        let data_root = dirs::data_dir().unwrap_or_else(|| PathBuf::from("."));
        let data_dir = profile_data_dir(&data_root);
        if !is_portable() {
            migrate_legacy_profile(&data_root, &data_dir);
        }
        let _ = ensure_private_dir(&data_dir);
        for sub in ["runtime", "cores", "rulesets", "logs"] {
            let _ = ensure_private_dir(&data_dir.join(sub));
        }
        let _ = seed_bundled_rulesets(&data_dir);
        let runtime_dir = data_dir.join("runtime");
        // A previous run may have crashed before removing them.
        clear_runtime_configs(&runtime_dir, None);
        let log_dir = data_dir.join("logs");
        cleanup_logs(&log_dir, 14);
        harden_existing_logs(&log_dir);
        let config_path = data_dir.join("config.json");
        if config_path.exists() {
            harden_file(&config_path);
        }

        let mut config = if config_path.exists() {
            std::fs::read_to_string(&config_path)
                .ok()
                .and_then(|text| serde_json::from_str::<AppConfig>(&text).ok())
                .unwrap_or_default()
        } else {
            AppConfig::default()
        };
        // TUN cannot start without the matching privileges. Keep the saved
        // preference, but suspend it for this session and explain it in a
        // startup prompt instead of silently overwriting the setting.
        let tun_suspended = config.settings.tun_enabled && !is_elevated();
        // The Clash API password is ephemeral: config.json never stores it.
        config.settings.clash_api_secret = new_clash_secret();
        config.normalize();

        let inner = Arc::new(Mutex::new(Inner {
            config,
            status: ConnStatus::Disconnected,
            error: None,
            warning: None,
            logs: Journal::default(),
            pings: HashMap::new(),
            rtts: HashMap::new(),
            ping_errors: HashMap::new(),
            rtt_errors: HashMap::new(),
            loading_pings: HashSet::new(),
            country_lookups: HashSet::new(),
            busy: HashSet::new(),
            failover_failures: HashMap::new(),
            last_failover_at: None,
            failover_refresh_at: None,
            connected_server_id: None,
            checking: false,
            child: None,
            pid: None,
            connected_at: None,
            active_core: None,
            run_id: 0,
            proxy_set: false,
            data_dir,
            config_path,
            log_dir,
            log_file: None,
            core_singbox: None,
            core_xray: None,
            core_protogrid: None,
            core_protogrid_lite: None,
            #[cfg(target_os = "windows")]
            job: None,
            update: UpdateState::default(),
            core_updates: updates::CoreUpdates::default(),
            autostart: autostart::is_enabled(),
            proxy_supported: sysproxy::is_supported(),
            tun_suspended,
            tun_notice: tun_suspended,
            toasts: Vec::new(),
            revision: 0,
            traffic: TrafficStats::default(),
            traffic_totals: TrafficTotals::default(),
            traffic_history: VecDeque::new(),
        }));
        {
            let guard = inner.lock().unwrap_or_else(|e| e.into_inner());
            let _ = guard.persist();
        }

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("protogrid-async")
            .build()
            .expect("не удалось создать async runtime");

        let engine = Self {
            inner,
            runtime,
            ctx,
        };
        engine.bootstrap();
        engine
    }

    pub fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn snapshot_if_changed(&self, last_revision: &mut u64) -> Option<Snapshot> {
        let guard = self.lock();
        if guard.revision == *last_revision {
            return None;
        }
        *last_revision = guard.revision;
        Some(guard.snapshot())
    }

    /// Journal for the Logs page, shared by reference so scrolling and
    /// repainting re-use one allocation. The vector is materialized only when
    /// the journal changed, and is dropped as soon as a new line invalidates
    /// it, so it never adds steady-state memory while the page is closed.
    pub fn logs(&self) -> Arc<Vec<LogEntry>> {
        self.lock().logs.shared()
    }

    /// Free the materialized journal copy while the Logs page is closed.
    pub fn release_logs(&self) {
        self.lock().logs.release();
    }

    pub fn drain_toasts(&self) -> Vec<ToastEvent> {
        let mut guard = self.lock();
        if guard.toasts.is_empty() {
            return Vec::new();
        }
        let toasts = std::mem::take(&mut guard.toasts);
        guard.touch();
        self.ctx.request_repaint();
        toasts
    }

    fn spawn<F>(&self, future: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        self.runtime.spawn(future);
    }

    pub fn set_busy(&self, key: &str, busy: bool) {
        let mut guard = self.lock();
        if busy {
            guard.busy.insert(key.to_string());
        } else {
            guard.busy.remove(key);
        }
        guard.touch();
        drop(guard);
        self.ctx.request_repaint();
    }

    pub fn bootstrap(&self) {
        let inner = self.inner.clone();
        let ctx = self.ctx.clone();
        self.spawn(async move {
            push_log(
                &inner,
                &ctx,
                "app",
                Some("info"),
                format!(
                    "ProtoGrid {} · нативный egui · {}",
                    env!("CARGO_PKG_VERSION"),
                    std::env::consts::OS
                ),
            );
            detect_both(&inner, &ctx).await;
            log_core_versions(&inner, &ctx);
            // Check GitHub in parallel with the rest of the startup work. A
            // failed check is not fatal: the app keeps working offline.
            {
                let update_inner = inner.clone();
                let update_ctx = ctx.clone();
                tokio::spawn(async move {
                    check_updates_task(&update_inner, &update_ctx, true).await;
                });
            }
            let (auto_connect, has_active, tun_suspended) = {
                let guard = inner.lock().unwrap_or_else(|e| e.into_inner());
                (
                    guard.config.settings.auto_connect,
                    guard.config.active_server_id.is_some(),
                    guard.tun_suspended,
                )
            };
            // With suspended TUN the startup prompt must be answered first:
            // restarting elevated or explicitly continuing without TUN.
            if auto_connect && has_active && !tun_suspended {
                tokio::time::sleep(Duration::from_millis(400)).await;
                match connect_core(&inner, &ctx).await {
                    Ok(ConnectOutcome::Healthy) => {}
                    Ok(ConnectOutcome::Degraded(message)) => {
                        push_toast(&inner, &ctx, message, ToastKind::Warn);
                    }
                    Err(error) => push_log(&inner, &ctx, "app", Some("warn"), error),
                }
            }
            refresh_stale_subscriptions(&inner, &ctx).await;
            // Keep checking while the window stays open: `refresh_stale`
            // decides by `last_updated`, so the tick only costs a lock and a
            // comparison unless a subscription is actually 12 h old.
            {
                let tick_inner = inner.clone();
                let tick_ctx = ctx.clone();
                tokio::spawn(async move {
                    loop {
                        tokio::time::sleep(SUBSCRIPTION_TICK).await;
                        refresh_stale_subscriptions(&tick_inner, &tick_ctx).await;
                    }
                });
            }
            // Fill in flags for servers saved before country detection existed.
            let pending: Vec<String> = {
                let guard = inner.lock().unwrap_or_else(|e| e.into_inner());
                guard
                    .config
                    .servers
                    .iter()
                    .filter(|server| server.country.trim().is_empty())
                    .map(|server| server.id.clone())
                    .collect()
            };
            resolve_countries(inner.clone(), ctx.clone(), pending);
        });
    }

    pub fn refresh_cores(&self) {
        if self.lock().busy.contains("cores") {
            return;
        }
        self.set_busy("cores", true);
        let inner = self.inner.clone();
        let ctx = self.ctx.clone();
        self.spawn(async move {
            detect_both(&inner, &ctx).await;
            log_core_versions(&inner, &ctx);
            clear_busy(&inner, &ctx, "cores");
        });
    }

    pub fn install_core(&self, kind: CoreKind) {
        let key = format!("install-{kind:?}");
        if self.lock().busy.contains(&key) {
            return;
        }
        self.set_busy(&key, true);
        let inner = self.inner.clone();
        let ctx = self.ctx.clone();
        self.spawn(async move {
            match installer::install(kind, &inner, &ctx).await {
                Ok(info) => {
                    let installed = info.version.clone().unwrap_or_default();
                    {
                        let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
                        match kind {
                            CoreKind::Singbox => {
                                if let Some(path) = &info.path {
                                    guard.config.settings.singbox_path = path.clone();
                                }
                                guard.core_singbox = Some(info.clone());
                                if let Some(latest) = guard.core_updates.singbox.latest.clone() {
                                    guard.core_updates.singbox.available =
                                        updates::is_newer(&latest, &installed);
                                }
                            }
                            CoreKind::Xray => {
                                if let Some(path) = &info.path {
                                    guard.config.settings.xray_path = path.clone();
                                }
                                guard.core_xray = Some(info.clone());
                                if let Some(latest) = guard.core_updates.xray.latest.clone() {
                                    guard.core_updates.xray.available =
                                        updates::is_newer(&latest, &installed);
                                }
                            }
                            CoreKind::Protogrid => {
                                if let Some(path) = &info.path {
                                    guard.config.settings.protogrid_path = path.clone();
                                }
                                guard.core_protogrid = Some(info.clone());
                            }
                            CoreKind::ProtogridLite => {
                                if let Some(path) = &info.path {
                                    guard.config.settings.protogrid_lite_path = path.clone();
                                }
                                guard.core_protogrid_lite = Some(info.clone());
                            }
                        }
                        let _ = guard.persist();
                        guard.touch();
                    }
                    push_log(
                        &inner,
                        &ctx,
                        "app",
                        Some("info"),
                        format!(
                            "{} {} установлен",
                            kind.name(),
                            info.version.unwrap_or_default()
                        ),
                    );
                    push_toast(
                        &inner,
                        &ctx,
                        format!("{} установлен", kind.name()),
                        ToastKind::Success,
                    );
                }
                Err(error) => {
                    push_log(&inner, &ctx, "app", Some("error"), error.clone());
                    push_toast(&inner, &ctx, error, ToastKind::Error);
                }
            }
            clear_busy(&inner, &ctx, &key);
        });
    }

    /// Ask GitHub for the newest launcher, sing-box and Xray releases.
    pub fn check_updates(&self) {
        if self.lock().update.checking {
            return;
        }
        let inner = self.inner.clone();
        let ctx = self.ctx.clone();
        self.spawn(async move {
            check_updates_task(&inner, &ctx, false).await;
        });
    }

    pub fn download_update(&self) {
        let (update, dir) = {
            let guard = self.lock();
            (
                guard.update.available.clone(),
                guard.data_dir.join("updates"),
            )
        };
        let Some(update) = update else {
            push_toast(
                &self.inner,
                &self.ctx,
                "Новая версия не найдена",
                ToastKind::Info,
            );
            return;
        };
        if update.asset_url.is_empty() || update.asset_name.is_empty() {
            push_toast(
                &self.inner,
                &self.ctx,
                "Для этой платформы нет готового файла — откройте страницу релиза",
                ToastKind::Warn,
            );
            return;
        }
        {
            let mut guard = self.lock();
            if guard.update.downloading {
                return;
            }
            guard.update.downloading = true;
            guard.update.downloaded = None;
            guard.update.error = None;
            guard.touch();
        }
        self.ctx.request_repaint();
        let inner = self.inner.clone();
        let ctx = self.ctx.clone();
        self.spawn(async move {
            push_log(
                &inner,
                &ctx,
                "app",
                Some("info"),
                format!("Скачивание ProtoGrid {}…", update.version),
            );
            let result = updates::download(
                &update.asset_url,
                &update.asset_name,
                update.asset_digest.as_deref(),
                update.asset_size,
                &dir,
            )
            .await;
            let (message, kind) = match result {
                Ok(path) => {
                    {
                        let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
                        guard.update.downloading = false;
                        guard.update.downloaded = Some(path.clone());
                        guard.update.error = None;
                        guard.touch();
                    }
                    (
                        format!("ProtoGrid {} скачан: {}", update.version, path.display()),
                        ToastKind::Success,
                    )
                }
                Err(error) => {
                    {
                        let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
                        guard.update.downloading = false;
                        guard.update.error = Some(error.clone());
                        guard.touch();
                    }
                    (error, ToastKind::Error)
                }
            };
            push_log(&inner, &ctx, "app", Some("info"), message.clone());
            push_toast(&inner, &ctx, message, kind);
            ctx.request_repaint();
        });
    }

    /// Open a provider link (support page, account page) in the system browser.
    pub fn open_url(&self, url: String) {
        let url = url.trim();
        if url.is_empty() {
            return;
        }
        if let Err(error) = updates::open_url(url) {
            push_toast(&self.inner, &self.ctx, error, ToastKind::Error);
        }
    }

    pub fn open_release_page(&self) {
        let url = self
            .lock()
            .update
            .available
            .as_ref()
            .map(|update| update.page_url.clone());
        let Some(url) = url.filter(|url| !url.trim().is_empty()) else {
            push_toast(
                &self.inner,
                &self.ctx,
                "Ссылка на релиз недоступна",
                ToastKind::Warn,
            );
            return;
        };
        if let Err(error) = updates::open_url(&url) {
            push_toast(&self.inner, &self.ctx, error, ToastKind::Error);
        }
    }

    pub fn open_downloaded_update(&self) {
        let path = self.lock().update.downloaded.clone();
        let Some(path) = path else {
            return;
        };
        if let Err(error) = updates::reveal_path(&path) {
            push_toast(&self.inner, &self.ctx, error, ToastKind::Error);
        }
    }

    /// Applies a downloaded update and restarts the application.
    ///
    /// The installer itself runs in a detached helper after this process exits:
    /// Windows keeps the running `.exe` locked, and the tunnel must be stopped
    /// before the core binaries are replaced. `on_exit` performs the graceful
    /// shutdown as usual.
    pub fn install_update(&self) {
        let path = self.lock().update.downloaded.clone();
        let Some(path) = path else {
            push_toast(
                &self.inner,
                &self.ctx,
                "Сначала скачайте обновление",
                ToastKind::Warn,
            );
            return;
        };
        match updates::install_downloaded(&path, is_portable()) {
            Ok(()) => {
                push_log(
                    &self.inner,
                    &self.ctx,
                    "app",
                    Some("info"),
                    "Обновление передано установщику; перезапуск…".to_string(),
                );
                request_exit();
                self.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Err(error) => push_toast(&self.inner, &self.ctx, error, ToastKind::Error),
        }
    }

    pub fn connect(&self) {
        self.connect_mode(false);
    }

    /// Reconnect while only the selected server changed. When a compatible
    /// core is already running this flips the Clash selector in place instead
    /// of stopping the core, so the local port and TUN adapter never drop.
    fn connect_hot(&self) {
        self.connect_mode(true);
    }

    fn connect_mode(&self, allow_hot: bool) {
        if self.lock().busy.contains("connection") {
            return;
        }
        self.set_busy("connection", true);
        {
            let mut guard = self.lock();
            if !allow_hot {
                guard.status = ConnStatus::Connecting;
            }
            guard.error = None;
            guard.warning = None;
            guard.touch();
        }
        self.ctx.request_repaint();
        let inner = self.inner.clone();
        let ctx = self.ctx.clone();
        self.spawn(async move {
            // Reassigned by the Windows TUN recovery below; on other targets
            // the binding stays immutable.
            #[allow(unused_mut)]
            let mut result = if allow_hot {
                switch_or_connect(&inner, &ctx).await
            } else {
                connect_core(&inner, &ctx).await
            };
            #[cfg(target_os = "windows")]
            {
                let tun_enabled = {
                    let guard = inner.lock().unwrap_or_else(|e| e.into_inner());
                    guard.tun_active()
                };
                if tun_enabled
                    && result.as_ref().err().is_some_and(|error| {
                        error.contains("не смогло запуститься") || error.contains("TUN-адаптер")
                    })
                {
                    push_log(
                        &inner,
                        &ctx,
                        "app",
                        Some("warn"),
                        "Ядро не запустилось — очищаю TUN-адаптер и пробую ещё раз",
                    );
                    let _ = reset_wintun_devices(singbox::TUN_INTERFACE_NAME);
                    tokio::time::sleep(Duration::from_millis(700)).await;
                    result = connect_core(&inner, &ctx).await;
                }
            }
            match result {
                Ok(ConnectOutcome::Healthy) => {
                    push_toast(&inner, &ctx, "Соединение установлено", ToastKind::Success)
                }
                Ok(ConnectOutcome::Degraded(message)) => {
                    push_toast(&inner, &ctx, message, ToastKind::Warn)
                }
                Err(error) => push_toast(&inner, &ctx, error, ToastKind::Error),
            }
            clear_busy(&inner, &ctx, "connection");
        });
    }

    pub fn disconnect(&self) {
        if self.lock().busy.contains("connection") {
            return;
        }
        self.set_busy("connection", true);
        let inner = self.inner.clone();
        let ctx = self.ctx.clone();
        self.spawn(async move {
            stop_core(&inner, &ctx, false).await;
            push_toast(&inner, &ctx, "Соединение отключено", ToastKind::Info);
            clear_busy(&inner, &ctx, "connection");
        });
    }

    /// Close the startup TUN notice without changing any settings. TUN stays
    /// suspended for this run; the saved preference is kept for the next
    /// elevated launch.
    pub fn dismiss_tun_notice(&self) {
        let mut guard = self.lock();
        if !guard.tun_notice {
            return;
        }
        guard.tun_notice = false;
        guard.touch();
        drop(guard);
        self.ctx.request_repaint();
    }

    /// "Continue without TUN" in the startup prompt: hide the prompt, keep the
    /// saved preference, and explain what is disabled for this run.
    pub fn continue_without_tun(&self) {
        let auto_connect = {
            let mut guard = self.lock();
            guard.tun_notice = false;
            let auto_connect =
                guard.config.settings.auto_connect && guard.config.active_server_id.is_some();
            guard.touch();
            auto_connect
        };
        push_log(
            &self.inner,
            &self.ctx,
            "app",
            Some("warn"),
            "TUN временно выключен: нет прав администратора, правила по процессам отключены",
        );
        push_toast(
            &self.inner,
            &self.ctx,
            "TUN временно выключен: работают системный прокси и локальные порты",
            ToastKind::Warn,
        );
        if auto_connect {
            self.connect();
        }
    }

    /// Relaunch ProtoGrid elevated so TUN can create its adapter. The helper
    /// waits for this process to exit, otherwise the single-instance lock would
    /// hand the request back to the non-elevated window.
    pub fn restart_as_admin(&self) -> Result<(), String> {
        spawn_elevated_restart()?;
        request_exit();
        self.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        Ok(())
    }

    pub fn save_settings(&self, settings: Settings) {
        let mut settings = settings;
        settings.sanitize();
        let (was_connected, old_settings) = {
            let mut guard = self.lock();
            let old = guard.config.settings.clone();
            let connected = matches!(guard.status, ConnStatus::Connected | ConnStatus::Connecting);
            guard.config.settings = settings.clone();
            let was_suspended = guard.tun_suspended;
            guard.tun_suspended = guard.config.settings.tun_enabled && !is_elevated();
            if guard.tun_suspended && !was_suspended {
                guard.tun_notice = true;
            } else if !guard.tun_suspended {
                guard.tun_notice = false;
            }
            guard.config.enforce_tun_process_rules();
            guard.config.sync_custom_profile();
            match guard.persist() {
                Ok(()) => {}
                Err(error) => {
                    push_toast(&self.inner, &self.ctx, error, ToastKind::Error);
                    return;
                }
            }
            guard.touch();
            (connected, old)
        };
        self.ctx.request_repaint();
        self.after_settings_change(old_settings, settings, was_connected, false);
    }

    fn after_settings_change(
        &self,
        old_settings: Settings,
        new_settings: Settings,
        was_connected: bool,
        force_restart: bool,
    ) {
        if was_connected {
            if !force_restart && old_settings.network_eq(&new_settings) {
                if old_settings.system_proxy != new_settings.system_proxy {
                    self.apply_proxy(new_settings.system_proxy);
                }
                push_toast(
                    &self.inner,
                    &self.ctx,
                    "Настройки сохранены",
                    ToastKind::Success,
                );
            } else {
                self.connect();
                push_toast(
                    &self.inner,
                    &self.ctx,
                    "Настройки сохранены, соединение перезапускается",
                    ToastKind::Success,
                );
            }
        } else {
            push_toast(
                &self.inner,
                &self.ctx,
                "Настройки сохранены",
                ToastKind::Success,
            );
        }
    }

    /// Write a credential-free settings snapshot (settings, routing rules and
    /// custom profiles) to the chosen path. The file itself is created 0600.
    pub fn export_settings_to(&self, path: &Path) {
        let text = {
            let guard = self.lock();
            guard.config.export_settings_json()
        };
        let result = match text {
            Ok(text) => write_private_file(path, text.as_bytes())
                .map_err(|error| format!("не удалось записать настройки: {error}")),
            Err(error) => Err(error),
        };
        match result {
            Ok(()) => push_toast(
                &self.inner,
                &self.ctx,
                "Настройки экспортированы",
                ToastKind::Success,
            ),
            Err(error) => push_toast(&self.inner, &self.ctx, error, ToastKind::Error),
        }
    }

    /// Import settings and routing profiles. Saved servers and subscriptions
    /// are deliberately left untouched, and the file cannot set runtime
    /// secrets such as the Clash API password.
    pub fn import_settings_from(&self, path: &Path) -> bool {
        let result = (|| {
            let metadata = std::fs::metadata(path)
                .map_err(|error| format!("не удалось открыть файл: {error}"))?;
            if metadata.len() > 4 * 1024 * 1024 {
                return Err("файл настроек слишком большой (больше 4 МБ)".to_string());
            }
            let text = std::fs::read_to_string(path)
                .map_err(|error| format!("не удалось прочитать файл: {error}"))?;
            let backup = AppConfig::parse_settings_backup(&text)?;
            let (was_connected, old_settings, new_settings) = {
                let mut guard = self.lock();
                let old = guard.config.settings.clone();
                let connected =
                    matches!(guard.status, ConnStatus::Connected | ConnStatus::Connecting);
                guard.config.apply_settings_backup(backup);
                // Imported settings may ask for TUN while the current process
                // cannot create the adapter. Keep the preference, suspend it
                // for this run and show the same prompt as at startup.
                guard.tun_suspended = guard.config.settings.tun_enabled && !is_elevated();
                guard.tun_notice = guard.tun_suspended;
                guard.config.enforce_tun_process_rules();
                guard.config.sync_custom_profile();
                guard
                    .persist()
                    .map_err(|error| format!("не удалось сохранить настройки: {error}"))?;
                guard.touch();
                let new = guard.config.settings.clone();
                (connected, old, new)
            };
            self.ctx.request_repaint();
            self.after_settings_change(old_settings, new_settings, was_connected, true);
            Ok(())
        })();
        match result {
            Ok(()) => true,
            Err(error) => {
                push_toast(&self.inner, &self.ctx, error, ToastKind::Error);
                false
            }
        }
    }

    pub fn apply_proxy(&self, enabled: bool) {
        let settings = self.lock().config.settings.clone();
        let inner = self.inner.clone();
        let ctx = self.ctx.clone();
        self.spawn(async move {
            let mut warning = None;
            let mut proxy_set = false;
            if enabled {
                match sysproxy::enable(
                    settings.effective_http_port(),
                    settings.effective_socks_port(),
                ) {
                    Ok(()) => proxy_set = true,
                    Err(error) => warning = Some(format!("Системный прокси: {error}")),
                }
            } else if let Err(error) = sysproxy::disable() {
                warning = Some(format!("Системный прокси: {error}"));
            }
            {
                let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
                guard.proxy_set = proxy_set;
                guard.warning = warning;
                guard.touch();
            }
            ctx.request_repaint();
        });
    }

    pub fn save_server(&self, server: Server) {
        let mut server = server;
        if server.id.trim().is_empty() {
            server.id = uuid::Uuid::new_v4().to_string();
        }
        if server.name.trim().is_empty() {
            server.name = server.target();
        }
        {
            let guard = self.lock();
            if let Some(existing) = guard.config.servers.iter().find(|s| s.id == server.id) {
                // A different endpoint may be in another country.
                if existing.address != server.address || existing.port != server.port {
                    server.country.clear();
                    server.exit_country.clear();
                    server.exit_ip.clear();
                }
            }
        }
        let needs_country = server.country.trim().is_empty();
        let country_id = server.id.clone();
        let (was_active, was_connected) = {
            let mut guard = self.lock();
            let was_active = guard.config.active_server_id.as_deref() == Some(server.id.as_str());
            let was_connected =
                matches!(guard.status, ConnStatus::Connected | ConnStatus::Connecting);
            if let Some(existing) = guard.config.servers.iter_mut().find(|s| s.id == server.id) {
                *existing = server.clone();
            } else {
                guard.config.servers.push(server.clone());
            }
            if guard.config.active_server_id.is_none() {
                guard.config.active_server_id = Some(server.id.clone());
            }
            let error = guard.persist().err();
            guard.touch();
            drop(guard);
            if let Some(error) = error {
                push_toast(&self.inner, &self.ctx, error, ToastKind::Error);
                return;
            }
            (was_active, was_connected)
        };
        self.ctx.request_repaint();
        if was_active && was_connected {
            self.connect();
        }
        if needs_country {
            self.lookup_countries(vec![country_id]);
        }
        push_toast(
            &self.inner,
            &self.ctx,
            "Сервер сохранён",
            ToastKind::Success,
        );
    }

    /// Starts background country detection for the given servers.
    fn lookup_countries(&self, ids: Vec<String>) {
        if ids.is_empty() {
            return;
        }
        let inner = self.inner.clone();
        let ctx = self.ctx.clone();
        // Enter our runtime: this is called from the UI thread.
        self.spawn(async move {
            resolve_countries(inner, ctx, ids);
        });
    }

    pub fn delete_server(&self, id: &str) {
        let (was_active, was_connected) = {
            let mut guard = self.lock();
            let was_active = guard.config.active_server_id.as_deref() == Some(id);
            guard.config.servers.retain(|server| server.id != id);
            if was_active {
                guard.config.active_server_id =
                    guard.config.servers.first().map(|server| server.id.clone());
            }
            guard.config.normalize();
            let error = guard.persist().err();
            guard.touch();
            drop(guard);
            if let Some(error) = error {
                push_toast(&self.inner, &self.ctx, error, ToastKind::Error);
                return;
            }
            let connected = matches!(
                self.lock().status,
                ConnStatus::Connected | ConnStatus::Connecting
            );
            (was_active, connected)
        };
        self.ctx.request_repaint();
        if was_active && was_connected {
            self.restart_or_stop();
        }
        push_toast(&self.inner, &self.ctx, "Сервер удалён", ToastKind::Success);
    }

    pub fn set_active_server(&self, id: &str) {
        let (connected, connecting) = {
            let mut guard = self.lock();
            if !guard.config.servers.iter().any(|server| server.id == id) {
                return;
            }
            guard.config.active_server_id = Some(id.to_string());
            let error = guard.persist().err();
            guard.touch();
            drop(guard);
            if let Some(error) = error {
                push_toast(&self.inner, &self.ctx, error, ToastKind::Error);
                return;
            }
            let guard = self.lock();
            (
                guard.status == ConnStatus::Connected,
                guard.status == ConnStatus::Connecting,
            )
        };
        self.ctx.request_repaint();
        if connected {
            self.connect_hot();
        } else if connecting {
            // A full start is already building the core config; let it finish
            // with the new selection instead of racing another restart.
            self.connect();
        }
    }

    pub fn import_links(&self, text: &str) -> Result<usize, String> {
        let outcome = parse_links(text);
        if outcome.servers.is_empty() {
            let message = if outcome.errors.is_empty() {
                "не найдено ни одной ссылки".to_string()
            } else {
                display_error_list(&outcome.errors)
            };
            return Err(message);
        }
        let added = outcome.servers.len();
        let country_ids: Vec<String> = outcome
            .servers
            .iter()
            .filter(|server| server.country.trim().is_empty())
            .map(|server| server.id.clone())
            .collect();
        let was_connected = self.lock().status == ConnStatus::Connected;
        {
            let mut guard = self.lock();
            guard.config.servers.extend(outcome.servers);
            if guard.config.active_server_id.is_none() {
                guard.config.active_server_id =
                    guard.config.servers.first().map(|server| server.id.clone());
            }
            guard.persist()?;
            guard.touch();
        }
        self.ctx.request_repaint();
        self.lookup_countries(country_ids);
        if was_connected {
            self.connect();
        }
        Ok(added)
    }

    pub fn add_subscription(&self, name: String, url: String) {
        // Accept the deep links other clients share (Happ, Hiddify, v2rayN,
        // Clash, sing-box). Encrypted `happ://crypt…` links are left alone.
        let (link_name, url) =
            protogrid_core::link::unwrap_client_link(&url).unwrap_or_else(|| (String::new(), url));
        let name = if name.trim().is_empty() {
            link_name
        } else {
            name
        };
        if self.lock().busy.contains("sub-add") {
            return;
        }
        self.set_busy("sub-add", true);
        let inner = self.inner.clone();
        let ctx = self.ctx.clone();
        let (hwid, proxy) = {
            let guard = self.lock();
            (
                guard.config.device_id.clone(),
                ruleset_proxy_url(&guard.config.settings),
            )
        };
        self.spawn(async move {
            match fetch_subscription_with_fallback(&url, &hwid, proxy).await {
                Ok(fetched) => {
                    let id = uuid::Uuid::new_v4().to_string();
                    let count = fetched.servers.len();
                    let country_ids: Vec<String> = fetched
                        .servers
                        .iter()
                        .filter(|server| server.country.trim().is_empty())
                        .map(|server| server.id.clone())
                        .collect();
                    {
                        let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
                        guard.config.subscriptions.push(Subscription {
                            id: id.clone(),
                            name: if name.trim().is_empty() {
                                if fetched.metadata.title.trim().is_empty() {
                                    url.trim()
                                        .trim_start_matches("https://")
                                        .trim_start_matches("http://")
                                        .split('/')
                                        .next()
                                        .unwrap_or("Подписка")
                                        .to_string()
                                } else {
                                    fetched.metadata.title.trim().to_string()
                                }
                            } else {
                                name.trim().to_string()
                            },
                            url,
                            auto_update: true,
                            last_updated: Some(now_secs()),
                            userinfo: fetched.userinfo,
                            last_error: None,
                            metadata: fetched.metadata,
                        });
                        for mut server in fetched.servers {
                            server.subscription_id = Some(id.clone());
                            guard.config.servers.push(server);
                        }
                        if guard.config.active_server_id.is_none() {
                            guard.config.active_server_id =
                                guard.config.servers.first().map(|s| s.id.clone());
                        }
                        let _ = guard.persist();
                        guard.touch();
                    }
                    push_log(
                        &inner,
                        &ctx,
                        "app",
                        Some("info"),
                        format!("Подписка добавлена: {count} серверов"),
                    );
                    push_toast(
                        &inner,
                        &ctx,
                        format!("Подписка добавлена: {count} серверов"),
                        ToastKind::Success,
                    );
                    resolve_countries(inner.clone(), ctx.clone(), country_ids);
                }
                Err(error) => {
                    push_log(&inner, &ctx, "app", Some("warn"), error.clone());
                    push_toast(&inner, &ctx, error, ToastKind::Error);
                }
            }
            clear_busy(&inner, &ctx, "sub-add");
        });
    }

    pub fn update_subscription(&self, id: String, name: String, url: String) {
        {
            let mut guard = self.lock();
            if let Some(sub) = guard
                .config
                .subscriptions
                .iter_mut()
                .find(|sub| sub.id == id)
            {
                if !name.trim().is_empty() {
                    sub.name = name.trim().to_string();
                }
                sub.url = url.trim().to_string();
                sub.last_error = None;
            }
            let _ = guard.persist();
            guard.touch();
        }
        self.ctx.request_repaint();
        self.refresh_subscription(id);
    }

    pub fn refresh_subscription(&self, id: String) {
        let key = format!("sub-{id}");
        if self.lock().busy.contains(&key) {
            return;
        }
        self.set_busy(&key, true);
        let inner = self.inner.clone();
        let ctx = self.ctx.clone();
        self.spawn(async move {
            match refresh_subscription_inner(&inner, &ctx, &id).await {
                Ok(()) => push_toast(&inner, &ctx, "Подписка обновлена", ToastKind::Success),
                Err(error) => {
                    push_toast(&inner, &ctx, error, ToastKind::Error);
                }
            }
            clear_busy(&inner, &ctx, &key);
        });
    }

    pub fn set_subscription_auto_update(&self, id: &str, enabled: bool) {
        let mut guard = self.lock();
        if let Some(sub) = guard
            .config
            .subscriptions
            .iter_mut()
            .find(|sub| sub.id == id)
        {
            sub.auto_update = enabled;
            let _ = guard.persist();
            guard.touch();
            drop(guard);
            self.ctx.request_repaint();
        }
    }

    pub fn delete_subscription(&self, id: &str) {
        let (active_changed, was_connected) = {
            let mut guard = self.lock();
            let active_before = guard.config.active_server_id.clone();
            guard.config.subscriptions.retain(|sub| sub.id != id);
            guard
                .config
                .servers
                .retain(|server| server.subscription_id.as_deref() != Some(id));
            guard.config.normalize();
            let changed = guard.config.active_server_id != active_before;
            let error = guard.persist().err();
            guard.touch();
            drop(guard);
            if let Some(error) = error {
                push_toast(&self.inner, &self.ctx, error, ToastKind::Error);
                return;
            }
            let connected = matches!(
                self.lock().status,
                ConnStatus::Connected | ConnStatus::Connecting
            );
            (changed, connected)
        };
        self.ctx.request_repaint();
        if was_connected && active_changed {
            self.restart_or_stop();
        }
        push_toast(
            &self.inner,
            &self.ctx,
            "Подписка удалена",
            ToastKind::Success,
        );
    }

    /// Write the in-memory journal to a separate file in the logs folder.
    pub fn save_logs(&self) -> Result<String, String> {
        let guard = self.lock();
        let text = guard
            .logs
            .iter()
            .map(|entry| {
                let stamp = chrono::DateTime::from_timestamp_millis(entry.ts)
                    .map(|dt| dt.with_timezone(&chrono::Local))
                    .map(|dt| dt.format("%Y-%m-%d %H:%M:%S").to_string())
                    .unwrap_or_default();
                format!(
                    "{} [{}] {}: {}",
                    stamp,
                    entry.level.to_uppercase(),
                    entry.source,
                    entry.line
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        let name = chrono::Local::now().format("export-%Y%m%d-%H%M%S.log");
        let path = guard.log_dir.join(name.to_string());
        write_private_file(&path, text.as_bytes())
            .map_err(|error| format!("не удалось сохранить логи: {error}"))?;
        Ok(path.to_string_lossy().to_string())
    }

    pub fn apply_routing_preset(&self, preset: &str) {
        let Some((rules, final_action)) = routing_preset(preset) else {
            push_toast(
                &self.inner,
                &self.ctx,
                "Неизвестный пресет",
                ToastKind::Error,
            );
            return;
        };
        let was_connected = self.lock().status == ConnStatus::Connected;
        {
            let mut guard = self.lock();
            // Keep the active custom profile up to date before switching away.
            guard.config.sync_custom_profile();
            guard.config.rules = rules;
            guard.config.settings.final_action = final_action;
            guard.config.settings.routing_preset = RoutingPreset::from_id(preset);
            guard.config.settings.custom_profile_id = None;
            guard.config.enforce_tun_process_rules();
            let _ = guard.persist();
            guard.touch();
        }
        self.ctx.request_repaint();
        if was_connected {
            self.connect();
        }
        push_toast(
            &self.inner,
            &self.ctx,
            "Сценарий маршрутизации применён",
            ToastKind::Success,
        );
    }

    /// Switches to one of the stored custom profiles.
    pub fn activate_custom_profile(&self, id: &str) {
        let was_connected = self.lock().status == ConnStatus::Connected;
        {
            let mut guard = self.lock();
            guard.config.sync_custom_profile();
            if !guard.config.activate_custom_profile(id) {
                push_toast(
                    &self.inner,
                    &self.ctx,
                    "Профиль не найден",
                    ToastKind::Error,
                );
                return;
            }
            let _ = guard.persist();
            guard.touch();
        }
        self.ctx.request_repaint();
        if was_connected {
            self.connect();
        }
        push_toast(
            &self.inner,
            &self.ctx,
            "Профиль маршрутизации применён",
            ToastKind::Success,
        );
    }

    /// Creates a custom profile. With `copy_rules` it starts from the rules
    /// active right now; otherwise it starts empty and keeps only the current
    /// "если не совпало" action.
    pub fn create_custom_profile(&self, copy_rules: bool) {
        let was_connected = self.lock().status == ConnStatus::Connected;
        let name;
        {
            let mut guard = self.lock();
            // Persist whatever the active custom profile currently shows before
            // switching away, so creating another profile cannot lose edits.
            guard.config.sync_custom_profile();
            let mut index = guard.config.custom_profiles.len() + 1;
            let mut candidate = format!("{DEFAULT_PROFILE_NAME} {index}");
            while guard
                .config
                .custom_profiles
                .iter()
                .any(|profile| profile.name == candidate)
            {
                index += 1;
                candidate = format!("{DEFAULT_PROFILE_NAME} {index}");
            }
            name = candidate;
            let mut profile = CustomProfile::new(name.clone());
            if copy_rules {
                profile.rules = guard.config.rules.clone();
            }
            profile.final_action = guard.config.settings.final_action;
            let id = profile.id.clone();
            guard.config.custom_profiles.push(profile);
            guard.config.activate_custom_profile(&id);
            let _ = guard.persist();
            guard.touch();
        }
        self.ctx.request_repaint();
        if was_connected {
            self.connect();
        }
        push_toast(
            &self.inner,
            &self.ctx,
            &format!(
                "Создан профиль «{name}»{}",
                if copy_rules {
                    ""
                } else {
                    " без правил"
                }
            ),
            ToastKind::Success,
        );
    }

    pub fn rename_custom_profile(&self, id: &str, name: &str) {
        let name = name.trim();
        if name.is_empty() {
            push_toast(
                &self.inner,
                &self.ctx,
                "Название не может быть пустым",
                ToastKind::Warn,
            );
            return;
        }
        {
            let mut guard = self.lock();
            let Some(profile) = guard
                .config
                .custom_profiles
                .iter_mut()
                .find(|profile| profile.id == id)
            else {
                return;
            };
            profile.name = name.to_string();
            let _ = guard.persist();
            guard.touch();
        }
        self.ctx.request_repaint();
        push_toast(
            &self.inner,
            &self.ctx,
            "Профиль переименован",
            ToastKind::Success,
        );
    }

    pub fn delete_custom_profile(&self, id: &str) {
        let was_connected = self.lock().status == ConnStatus::Connected;
        {
            let mut guard = self.lock();
            guard.config.sync_custom_profile();
            let active = guard.config.settings.routing_preset == Some(RoutingPreset::Custom)
                && guard.config.settings.custom_profile_id.as_deref() == Some(id);
            guard
                .config
                .custom_profiles
                .retain(|profile| profile.id != id);
            if active {
                guard.config.settings.custom_profile_id = None;
                if let Some((rules, action)) = routing_preset(RoutingPreset::Bypass.id()) {
                    guard.config.rules = rules;
                    guard.config.settings.final_action = action;
                    guard.config.settings.routing_preset = Some(RoutingPreset::Bypass);
                }
            }
            guard.config.enforce_tun_process_rules();
            let _ = guard.persist();
            guard.touch();
        }
        self.ctx.request_repaint();
        if was_connected {
            self.connect();
        }
        push_toast(&self.inner, &self.ctx, "Профиль удалён", ToastKind::Success);
    }

    pub fn save_rule(&self, mut rule: RoutingRule) {
        rule.value = rule.value.trim().to_string();
        let tun_active = {
            let guard = self.lock();
            guard.tun_active()
        };
        if rule.kind == RuleKind::ProcessName && !tun_active {
            // The rule is still saved so it can be filled in and enabled once
            // TUN is on, but it must not pretend to work without TUN.
            rule.enabled = false;
            if rule.name.trim().is_empty() {
                rule.name = format!("{} (нужен TUN)", rule.kind.label());
            }
        } else if rule.value.is_empty() {
            push_toast(
                &self.inner,
                &self.ctx,
                "Укажите значение правила",
                ToastKind::Warn,
            );
            return;
        }
        if rule.name.trim().is_empty() {
            rule.name = rule.kind.label().to_string();
        }
        if rule.id.trim().is_empty() {
            rule.id = uuid::Uuid::new_v4().to_string();
        }
        let was_connected = self.lock().status == ConnStatus::Connected;
        {
            let mut guard = self.lock();
            if let Some(existing) = guard.config.rules.iter_mut().find(|r| r.id == rule.id) {
                *existing = rule;
            } else {
                guard.config.rules.push(rule);
            }
            guard.config.settings.routing_preset = Some(RoutingPreset::Custom);
            guard.config.sync_custom_profile();
            let _ = guard.persist();
            guard.touch();
        }
        self.ctx.request_repaint();
        if was_connected {
            self.connect();
        }
        push_toast(
            &self.inner,
            &self.ctx,
            "Правило сохранено",
            ToastKind::Success,
        );
    }

    pub fn delete_rule(&self, id: &str) {
        let was_connected = self.lock().status == ConnStatus::Connected;
        {
            let mut guard = self.lock();
            guard.config.rules.retain(|rule| rule.id != id);
            guard.config.settings.routing_preset = Some(RoutingPreset::Custom);
            guard.config.sync_custom_profile();
            let _ = guard.persist();
            guard.touch();
        }
        self.ctx.request_repaint();
        if was_connected {
            self.connect();
        }
        push_toast(
            &self.inner,
            &self.ctx,
            "Правило удалено",
            ToastKind::Success,
        );
    }

    pub fn move_rule(&self, id: &str, direction: &str) {
        let was_connected = self.lock().status == ConnStatus::Connected;
        {
            let mut guard = self.lock();
            let Some(index) = guard.config.rules.iter().position(|rule| rule.id == id) else {
                return;
            };
            let target = match direction {
                "up" if index > 0 => index - 1,
                "down" if index + 1 < guard.config.rules.len() => index + 1,
                _ => index,
            };
            if target != index {
                guard.config.rules.swap(index, target);
                guard.config.settings.routing_preset = Some(RoutingPreset::Custom);
                guard.config.sync_custom_profile();
                let _ = guard.persist();
                guard.touch();
            }
        }
        self.ctx.request_repaint();
        if was_connected {
            self.connect();
        }
    }

    pub fn set_final_action(&self, action: RuleAction) {
        let mut settings = self.lock().config.settings.clone();
        settings.final_action = action;
        // Picking a fallback by hand means the preset no longer describes the setup.
        settings.routing_preset = Some(RoutingPreset::Custom);
        self.save_settings(settings);
    }

    pub fn ping_all(&self) {
        if self.lock().busy.contains("ping-all") {
            return;
        }
        let (servers, settings, active_id, connected, tun_active) = {
            let guard = self.lock();
            (
                guard.config.servers.clone(),
                guard.config.settings.clone(),
                guard.config.active_server_id.clone(),
                guard.status == ConnStatus::Connected,
                guard.tun_active(),
            )
        };
        {
            let mut guard = self.lock();
            for server in &servers {
                guard.loading_pings.insert(server.id.clone());
            }
            guard.busy.insert("ping-all".into());
            guard.touch();
        }
        self.ctx.request_repaint();
        let inner = self.inner.clone();
        let ctx = self.ctx.clone();
        self.spawn(async move {
            let semaphore = Arc::new(Semaphore::new(8));
            let mut handles = Vec::new();
            for server in servers {
                let permit = semaphore.clone();
                let settings = settings.clone();
                let active_id = active_id.clone();
                handles.push(tokio::spawn(async move {
                    let _permit = permit.acquire_owned().await.ok();
                    ping_one(
                        server,
                        &settings,
                        active_id.as_deref(),
                        connected,
                        tun_active,
                    )
                    .await
                }));
            }
            for handle in handles {
                if let Ok(sample) = handle.await {
                    let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
                    apply_ping_sample(&mut guard, sample);
                }
            }
            {
                let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
                guard.busy.remove("ping-all");
                guard.touch();
            }
            ctx.request_repaint();
            push_toast(
                &inner,
                &ctx,
                "Проверка серверов завершена",
                ToastKind::Success,
            );
        });
    }

    pub fn ping_server(&self, id: &str) {
        let (server, settings, active_id, connected, tun_active) = {
            let guard = self.lock();
            let Some(server) = guard.config.server(id).cloned() else {
                return;
            };
            (
                server,
                guard.config.settings.clone(),
                guard.config.active_server_id.clone(),
                guard.status == ConnStatus::Connected,
                guard.tun_active(),
            )
        };
        {
            let mut guard = self.lock();
            guard.loading_pings.insert(id.to_string());
            guard.touch();
        }
        self.ctx.request_repaint();
        let inner = self.inner.clone();
        let ctx = self.ctx.clone();
        self.spawn(async move {
            let sample = ping_one(
                server,
                &settings,
                active_id.as_deref(),
                connected,
                tun_active,
            )
            .await;
            let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
            apply_ping_sample(&mut guard, sample);
            drop(guard);
            ctx.request_repaint();
        });
    }

    pub fn url_test(&self) {
        let (settings, connected) = {
            let guard = self.lock();
            (
                guard.config.settings.clone(),
                guard.status == ConnStatus::Connected,
            )
        };
        if !connected {
            push_toast(
                &self.inner,
                &self.ctx,
                "Сначала подключитесь",
                ToastKind::Warn,
            );
            return;
        }
        let inner = self.inner.clone();
        let ctx = self.ctx.clone();
        self.spawn(async move {
            match ping::http_proxy_ttfb(settings.effective_http_port(), &settings.test_url, 9000)
                .await
            {
                Ok(latency) => {
                    let active_id = inner
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .config
                        .active_server_id
                        .clone();
                    if let Some(id) = active_id {
                        let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
                        guard.pings.insert(id.clone(), Some(latency));
                        guard.ping_errors.remove(&id);
                        guard.touch();
                    }
                    push_toast(
                        &inner,
                        &ctx,
                        format!("HTTP TTFB через узел: {latency} мс"),
                        ToastKind::Success,
                    );
                }
                Err(error) => {
                    let active_id = inner
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .config
                        .active_server_id
                        .clone();
                    if let Some(id) = active_id {
                        let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
                        guard
                            .ping_errors
                            .insert(id, format!("локальный прокси: {error}"));
                        guard.touch();
                    }
                    push_toast(&inner, &ctx, error, ToastKind::Error);
                }
            }
        });
    }

    pub fn clear_logs(&self) {
        let mut guard = self.lock();
        guard.logs.clear();
        drop(guard);
        self.ctx.request_repaint();
    }

    pub fn set_autostart(&self, enabled: bool) {
        match autostart::set_enabled(enabled) {
            Ok(value) => {
                {
                    let mut guard = self.lock();
                    guard.autostart = value;
                    guard.touch();
                }
                self.ctx.request_repaint();
                push_toast(
                    &self.inner,
                    &self.ctx,
                    if value {
                        "Автозапуск включён"
                    } else {
                        "Автозапуск отключён"
                    },
                    ToastKind::Success,
                );
            }
            Err(error) => push_toast(&self.inner, &self.ctx, error, ToastKind::Error),
        }
    }

    pub fn open_data_dir(&self) {
        let dir = self.lock().data_dir.clone();
        #[cfg(target_os = "windows")]
        let program = "explorer";
        #[cfg(target_os = "macos")]
        let program = "open";
        #[cfg(all(unix, not(target_os = "macos")))]
        let program = "xdg-open";
        if let Err(error) = std::process::Command::new(program).arg(&dir).spawn() {
            push_toast(
                &self.inner,
                &self.ctx,
                format!("Не удалось открыть папку: {error}"),
                ToastKind::Error,
            );
        }
    }

    pub fn restart_or_stop(&self) {
        if self.lock().config.active_server_id.is_some() {
            self.connect();
        } else {
            self.disconnect();
        }
    }

    pub fn shutdown_blocking(&self) {
        let (child, proxy_set, active_core, active_version, data_dir) = {
            let mut guard = self.lock();
            guard.run_id = guard.run_id.wrapping_add(1);
            let child = guard.child.take();
            let proxy_set = guard.proxy_set;
            let active_core = guard.active_core;
            let active_version = active_core
                .and_then(|kind| guard.core_info(kind))
                .and_then(|info| info.version.clone());
            let data_dir = guard.data_dir.clone();
            guard.proxy_set = false;
            guard.status = ConnStatus::Disconnected;
            (child, proxy_set, active_core, active_version, data_dir)
        };
        if let Some(mut child) = child {
            if let Some(marker) =
                request_core_shutdown(active_core, active_version.as_deref(), &data_dir)
            {
                let deadline = Instant::now() + Duration::from_secs(10);
                loop {
                    match child.try_wait() {
                        Ok(Some(_)) | Err(_) => break,
                        Ok(None) if Instant::now() < deadline => {
                            std::thread::sleep(Duration::from_millis(100));
                        }
                        Ok(None) => {
                            let _ = child.start_kill();
                            break;
                        }
                    }
                }
                let _ = std::fs::remove_file(marker);
            } else {
                let _ = child.start_kill();
            }
        }
        if proxy_set {
            let _ = sysproxy::disable();
        }
    }
}

/* -------------------------------------------------------------------------- */
/* Helpers                                                                    */
/* -------------------------------------------------------------------------- */

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn now_secs() -> i64 {
    now_ms() / 1000
}

fn strip_ansi(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(character) = chars.next() {
        if character == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for code in chars.by_ref() {
                    if code.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        output.push(character);
    }
    output
}

/// Removes the timestamp and level that the core adds to every line, because
/// the journal already prints its own time/level/source columns.
fn strip_core_prefix(line: &str) -> &str {
    let mut rest = line.trim_start();
    let mut consumed_tz = false;
    if let Some(len) = take_timezone(rest) {
        rest = &rest[len..];
        consumed_tz = true;
    }
    match take_datetime(rest) {
        Some(len) => rest = &rest[len..],
        None if consumed_tz => return line,
        None => return line,
    }
    if let Some(len) = take_level(rest) {
        rest = &rest[len..];
    }
    rest.trim_start()
}

/// Hides the per-connection prefix sing-box puts in front of every line:
/// `[3441978519 0ms]` (older builds wrote `[3441978519_0ms]`). The first value
/// is a random connection id, the second is the time since that connection was
/// created. The journal drops it at render time because the time column
/// already covers the timestamp and the id is only useful when tracing one
/// connection in the saved log file, which keeps the full line.
pub(crate) fn strip_conn_prefix(line: &str) -> &str {
    fn inner(line: &str) -> Option<&str> {
        let close = line.find(']')?;
        // Guard against swallowing a long bracket that is part of the message.
        if close > 32 {
            return None;
        }
        let inner = line.strip_prefix('[')?.get(..close - 1)?;
        let (id, duration) = inner.split_once(' ').or_else(|| inner.split_once('_'))?;
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        if !duration.starts_with(|c: char| c.is_ascii_digit())
            || !duration.ends_with(|c: char| c.is_ascii_alphabetic())
            || !duration
                .chars()
                .all(|c| c.is_ascii_digit() || c == '.' || c.is_ascii_alphabetic())
        {
            return None;
        }
        let rest = &line[close + 1..];
        Some(rest.strip_prefix(' ').unwrap_or(rest))
    }
    inner(line).unwrap_or(line)
}

fn take_timezone(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    if bytes.len() < 5 || (bytes[0] != b'+' && bytes[0] != b'-') {
        return None;
    }
    let mut digits = 0;
    while digits + 1 < bytes.len() && bytes[digits + 1].is_ascii_digit() {
        digits += 1;
    }
    if digits != 4 && !(digits == 2 && bytes.get(3) == Some(&b':')) {
        return None;
    }
    let mut end = 1 + digits;
    if bytes.get(end) == Some(&b':') {
        end += 1;
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
    }
    if bytes.get(end) == Some(&b' ') {
        end += 1;
    }
    Some(end)
}

fn take_datetime(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    if bytes.len() < 19 {
        return None;
    }
    let digit = |index: usize| bytes.get(index).is_some_and(u8::is_ascii_digit);
    let separator = bytes[4] == b'-' || bytes[4] == b'/';
    if !(digit(0)
        && digit(1)
        && digit(2)
        && digit(3)
        && separator
        && digit(5)
        && digit(6)
        && (bytes[7] == b'-' || bytes[7] == b'/')
        && digit(8)
        && digit(9)
        && bytes[10] == b' '
        && digit(11)
        && digit(12)
        && bytes[13] == b':'
        && digit(14)
        && digit(15)
        && bytes[16] == b':'
        && digit(17)
        && digit(18))
    {
        return None;
    }
    let mut end = 19;
    if bytes.get(end) == Some(&b'.') {
        end += 1;
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
    }
    if bytes.get(end) == Some(&b' ') {
        end += 1;
    }
    Some(end)
}

fn take_level(s: &str) -> Option<usize> {
    const LEVELS: [&str; 7] = [
        "TRACE", "DEBUG", "INFO", "WARN", "WARNING", "ERROR", "FATAL",
    ];
    let bytes = s.as_bytes();
    if bytes.first() == Some(&b'[') {
        let end = s.find(']')?;
        let token = &s[1..end];
        if LEVELS.iter().any(|level| token.eq_ignore_ascii_case(level)) {
            let mut next = end + 1;
            if bytes.get(next) == Some(&b' ') {
                next += 1;
            }
            return Some(next);
        }
        return None;
    }
    let end = s.find(' ')?;
    let token = &s[..end];
    if LEVELS.iter().any(|level| token.eq_ignore_ascii_case(level)) {
        Some(end + 1)
    } else {
        None
    }
}

fn level_from_line(line: &str) -> String {
    let upper = line.to_ascii_uppercase();
    if upper.contains("FATAL") || upper.contains("ERROR") || upper.contains("PANIC") {
        "error".into()
    } else if upper.contains("WARN") {
        "warn".into()
    } else if upper.contains("DEBUG") || upper.contains("TRACE") {
        "debug".into()
    } else {
        "info".into()
    }
}

fn write_log_file(guard: &mut Inner, ts: i64, level: &str, source: &str, line: &str) {
    let stamp =
        chrono::DateTime::from_timestamp_millis(ts).map(|dt| dt.with_timezone(&chrono::Local));
    let (date, time) = match stamp {
        Some(dt) => (
            dt.format("%Y-%m-%d").to_string(),
            dt.format("%Y-%m-%d %H:%M:%S").to_string(),
        ),
        None => ("unknown".into(), String::new()),
    };
    let rotate = guard
        .log_file
        .as_ref()
        .map(|(current, _)| current != &date)
        .unwrap_or(true);
    if rotate {
        let path = guard.log_dir.join(format!("protogrid-{date}.log"));
        if let Ok(file) = open_private_file(&path, true) {
            guard.log_file = Some((date, file));
        }
    }
    if let Some((_, file)) = guard.log_file.as_mut() {
        let _ = writeln!(file, "{time} [{}] {source}: {line}", level.to_uppercase());
        let _ = file.flush();
    }
}

pub fn push_log(
    inner: &Arc<Mutex<Inner>>,
    ctx: &egui::Context,
    source: &str,
    level: Option<&str>,
    line: impl Into<String>,
) {
    let raw = strip_ansi(&line.into());
    if raw.trim().is_empty() {
        return;
    }
    let level = level
        .map(str::to_string)
        .unwrap_or_else(|| level_from_line(&raw));
    let line = if source == "core" {
        strip_core_prefix(&raw).to_string()
    } else {
        raw
    };
    if line.trim().is_empty() {
        return;
    }
    let channel = if source == "core" {
        detect_log_channel(&line)
    } else {
        LogChannel::App
    };
    {
        let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
        let ts = now_ms();
        write_log_file(&mut guard, ts, &level, source, &line);
        // Do not bump `revision`: a log line only affects the journal page,
        // which pulls the journal through `logs()`. Touching here made every
        // line clone the whole `Snapshot` (config, pings, and all 2000
        // entries) just to throw the previous copy away.
        guard.logs.push(LogEntry {
            ts,
            source: source.to_string(),
            level,
            line,
            channel,
        });
    }
    ctx.request_repaint();
}

pub fn push_toast(
    inner: &Arc<Mutex<Inner>>,
    ctx: &egui::Context,
    text: impl Into<String>,
    kind: ToastKind,
) {
    let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
    guard.toasts.push(ToastEvent {
        text: text.into(),
        kind,
    });
    if guard.toasts.len() > 5 {
        guard.toasts.remove(0);
    }
    guard.touch();
    drop(guard);
    ctx.request_repaint();
}

fn clear_busy(inner: &Arc<Mutex<Inner>>, ctx: &egui::Context, key: &str) {
    let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
    guard.busy.remove(key);
    guard.touch();
    drop(guard);
    ctx.request_repaint();
}

fn excerpt(text: &str, limit: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let mut value: String = text.chars().take(limit.saturating_sub(1)).collect();
    value.push('…');
    value
}

fn core_update_from(
    result: Result<Vec<updates::Release>, String>,
    installed: Option<String>,
) -> CoreUpdate {
    match result {
        Ok(releases) => match updates::pick_core_release(&releases) {
            Some(release) => {
                let latest = updates::version_of(&release.tag);
                let available = installed
                    .as_deref()
                    .is_some_and(|installed| updates::is_newer(&latest, installed));
                CoreUpdate {
                    latest: Some(latest),
                    available,
                    error: None,
                }
            }
            None => CoreUpdate {
                latest: None,
                available: false,
                error: Some("в релизах GitHub нет подходящей версии".into()),
            },
        },
        Err(error) => CoreUpdate {
            latest: None,
            available: false,
            error: Some(error),
        },
    }
}

async fn check_updates_task(inner: &Arc<Mutex<Inner>>, ctx: &egui::Context, notify: bool) {
    {
        let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.update.checking || guard.update.downloading {
            return;
        }
        guard.update.checking = true;
        guard.update.error = None;
        guard.touch();
    }
    ctx.request_repaint();

    let (installed_singbox, installed_xray) = {
        let guard = inner.lock().unwrap_or_else(|e| e.into_inner());
        (
            guard
                .core_singbox
                .as_ref()
                .filter(|info| info.found)
                .and_then(|info| info.version.clone()),
            guard
                .core_xray
                .as_ref()
                .filter(|info| info.found)
                .and_then(|info| info.version.clone()),
        )
    };

    let (app, singbox, xray) = tokio::join!(
        updates::fetch_releases(updates::PROTOGRID_REPO),
        updates::fetch_releases(updates::SINGBOX_REPO),
        updates::fetch_releases(updates::XRAY_REPO)
    );

    let mut error = None;
    let available = match app {
        Ok(releases) => updates::pick_app_release(&releases).and_then(|release| {
            let version = updates::version_of(&release.tag);
            if !updates::is_newer_app(&version, env!("CARGO_PKG_VERSION")) {
                return None;
            }
            let portable = is_portable();
            let asset = updates::app_asset(release, portable);
            let page_url = if release.page_url.trim().is_empty() {
                format!(
                    "https://github.com/{}/releases/tag/{}",
                    updates::PROTOGRID_REPO,
                    release.tag
                )
            } else {
                release.page_url.clone()
            };
            Some(updates::AppUpdate {
                version,
                notes: excerpt(&release.notes, 4000),
                page_url,
                published: release.published_date().map(str::to_string),
                prerelease: release.prerelease,
                asset_name: asset.map(|asset| asset.name.clone()).unwrap_or_default(),
                asset_url: asset.map(|asset| asset.url.clone()).unwrap_or_default(),
                asset_size: asset.map(|asset| asset.size).unwrap_or(0),
                asset_digest: asset.and_then(|asset| asset.digest.clone()),
            })
        }),
        Err(failure) => {
            error = Some(failure);
            None
        }
    };
    let singbox_update = core_update_from(singbox, installed_singbox);
    let xray_update = core_update_from(xray, installed_xray);
    let notification = available
        .as_ref()
        .map(|update| format!("Доступна новая версия ProtoGrid {}", update.version));

    {
        let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
        let previous = guard
            .update
            .available
            .as_ref()
            .map(|update| update.version.clone());
        let next = available.as_ref().map(|update| update.version.clone());
        if previous != next {
            // A different release is on offer: an already downloaded archive
            // belongs to the previous version and must not be installed.
            guard.update.downloaded = None;
        }
        guard.update.checking = false;
        guard.update.checked = true;
        guard.update.error = error;
        guard.update.available = available;
        guard.update.last_checked = Some(now_secs());
        guard.core_updates.singbox = singbox_update;
        guard.core_updates.xray = xray_update;
        guard.touch();
    }
    if let Some(message) = notification {
        push_log(inner, ctx, "app", Some("info"), message.clone());
        if notify {
            push_toast(inner, ctx, message, ToastKind::Info);
        }
    }
    ctx.request_repaint();
}

async fn detect_both(inner: &Arc<Mutex<Inner>>, ctx: &egui::Context) {
    let (settings, data_dir) = {
        let guard = inner.lock().unwrap_or_else(|e| e.into_inner());
        (guard.config.settings.clone(), guard.data_dir.clone())
    };
    let (singbox, xray, protogrid, protogrid_lite) = tokio::join!(
        installer::detect(CoreKind::Singbox, &settings, &data_dir),
        installer::detect(CoreKind::Xray, &settings, &data_dir),
        installer::detect(CoreKind::Protogrid, &settings, &data_dir),
        installer::detect(CoreKind::ProtogridLite, &settings, &data_dir)
    );
    {
        let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
        // The shipped core always has a concrete default path. Keep it in the
        // settings so the UI shows where the active binary lives, even in the
        // portable build where nothing was configured manually.
        if let Some(path) = protogrid.path.as_ref().filter(|_| protogrid.found).cloned() {
            if guard.config.settings.protogrid_path != path {
                guard.config.settings.protogrid_path = path;
                let _ = guard.persist();
            }
        }
        if let Some(path) = protogrid_lite
            .path
            .as_ref()
            .filter(|_| protogrid_lite.found)
            .cloned()
        {
            if guard.config.settings.protogrid_lite_path != path {
                guard.config.settings.protogrid_lite_path = path;
                let _ = guard.persist();
            }
        }
        guard.core_singbox = Some(singbox);
        guard.core_xray = Some(xray);
        guard.core_protogrid = Some(protogrid);
        guard.core_protogrid_lite = Some(protogrid_lite);
        guard.touch();
    }
    ctx.request_repaint();
}

fn log_core_versions(inner: &Arc<Mutex<Inner>>, ctx: &egui::Context) {
    let (singbox, xray, protogrid, protogrid_lite) = {
        let guard = inner.lock().unwrap_or_else(|e| e.into_inner());
        let singbox = guard
            .core_singbox
            .as_ref()
            .map(|info| {
                if info.found {
                    format!("sing-box {}", info.version.clone().unwrap_or_default())
                } else {
                    "sing-box не найден".into()
                }
            })
            .unwrap_or_default();
        let xray = guard
            .core_xray
            .as_ref()
            .map(|info| {
                if info.found {
                    format!("Xray {}", info.version.clone().unwrap_or_default())
                } else {
                    "Xray не найден".into()
                }
            })
            .unwrap_or_default();
        let protogrid = guard
            .core_protogrid
            .as_ref()
            .map(|info| {
                if info.found {
                    format!("ProtoGrid {}", info.version.clone().unwrap_or_default())
                } else {
                    "ProtoGrid не найден".into()
                }
            })
            .unwrap_or_default();
        let protogrid_lite = guard
            .core_protogrid_lite
            .as_ref()
            .map(|info| {
                if info.found {
                    format!(
                        "ProtoGrid Lite {}",
                        info.version.clone().unwrap_or_default()
                    )
                } else {
                    "ProtoGrid Lite не найден".into()
                }
            })
            .unwrap_or_default();
        (singbox, xray, protogrid, protogrid_lite)
    };
    push_log(
        inner,
        ctx,
        "app",
        Some("info"),
        format!("Ядра: {singbox} · {xray} · {protogrid} · {protogrid_lite}"),
    );
}

async fn refresh_stale_subscriptions(inner: &Arc<Mutex<Inner>>, ctx: &egui::Context) {
    let stale = {
        let guard = inner.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.config.settings.auto_update_subscriptions {
            Vec::new()
        } else {
            guard
                .config
                .subscriptions
                .iter()
                .filter(|sub| sub.auto_update)
                .filter(|sub| {
                    // The provider can ask for its own refresh interval
                    // (`profile-update-interval`, hours). Fall back to 12 h.
                    let hours = match sub.metadata.update_interval_hours {
                        0 => 12,
                        hours => hours.clamp(1, 24 * 7),
                    };
                    sub.last_updated
                        .map(|time| now_secs() - time > (hours * 3600) as i64)
                        .unwrap_or(false)
                })
                .map(|sub| sub.id.clone())
                .collect::<Vec<_>>()
        }
    };
    for id in stale {
        if let Err(error) = refresh_subscription_inner(inner, ctx, &id).await {
            push_log(inner, ctx, "app", Some("warn"), error);
        }
    }
}

async fn refresh_subscription_inner(
    inner: &Arc<Mutex<Inner>>,
    ctx: &egui::Context,
    id: &str,
) -> Result<(), String> {
    let (url, name, hwid, proxy) = {
        let guard = inner.lock().unwrap_or_else(|e| e.into_inner());
        let sub = guard
            .config
            .subscriptions
            .iter()
            .find(|sub| sub.id == id)
            .ok_or_else(|| "подписка не найдена".to_string())?;
        (
            sub.url.clone(),
            sub.name.clone(),
            guard.config.device_id.clone(),
            ruleset_proxy_url(&guard.config.settings),
        )
    };
    let fetched = match fetch_subscription_with_fallback(&url, &hwid, proxy).await {
        Ok(fetched) => fetched,
        Err(error) => {
            {
                let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(sub) = guard.config.subscriptions.iter_mut().find(|s| s.id == id) {
                    sub.last_error = Some(error.clone());
                }
                let _ = guard.persist();
                guard.touch();
            }
            ctx.request_repaint();
            return Err(error);
        }
    };

    let (was_connected, active_before, servers_before) = {
        let guard = inner.lock().unwrap_or_else(|e| e.into_inner());
        (
            guard.status == ConnStatus::Connected,
            guard.config.active_server_id.clone(),
            guard.config.servers.clone(),
        )
    };
    let mut country_ids = Vec::new();
    {
        let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
        let index = guard
            .config
            .subscriptions
            .iter()
            .position(|sub| sub.id == id)
            .ok_or_else(|| "подписка не найдена".to_string())?;
        guard.config.subscriptions[index].last_updated = Some(now_secs());
        guard.config.subscriptions[index].userinfo = fetched.userinfo;
        guard.config.subscriptions[index].metadata = fetched.metadata;
        guard.config.subscriptions[index].last_error = None;

        let old_servers: Vec<Server> = guard
            .config
            .servers
            .iter()
            .filter(|server| server.subscription_id.as_deref() == Some(id))
            .cloned()
            .collect();
        let mut old_by_key: HashMap<String, String> = old_servers
            .iter()
            .map(|server| (server_key(server), server.id.clone()))
            .collect();
        let old_country: HashMap<String, String> = old_servers
            .iter()
            .filter(|server| !server.country.trim().is_empty())
            .map(|server| (server.id.clone(), server.country.clone()))
            .collect();
        let old_exit: HashMap<String, (String, String)> = old_servers
            .iter()
            .filter(|server| !server.exit_country.trim().is_empty())
            .map(|server| {
                (
                    server.id.clone(),
                    (server.exit_country.clone(), server.exit_ip.clone()),
                )
            })
            .collect();
        let mut new_servers = Vec::new();
        for mut server in fetched.servers {
            server.subscription_id = Some(id.to_string());
            if let Some(old_id) = old_by_key.remove(&server_key(&server)) {
                server.id = old_id;
                // The provider rarely ships a country; keep the one we already
                // resolved instead of looking the same address up again.
                if server.country.trim().is_empty() {
                    if let Some(country) = old_country.get(&server.id) {
                        server.country = country.clone();
                    }
                }
                // Keep the measured exit across refreshes as well: it is the
                // flag the user actually trusts.
                if server.exit_country.trim().is_empty() {
                    if let Some((country, ip)) = old_exit.get(&server.id) {
                        server.exit_country = country.clone();
                        server.exit_ip = ip.clone();
                    }
                }
            }
            if server.country.trim().is_empty() {
                country_ids.push(server.id.clone());
            }
            new_servers.push(server);
        }
        guard
            .config
            .servers
            .retain(|server| server.subscription_id.as_deref() != Some(id));
        guard.config.servers.extend(new_servers);
        if let Some(active) = guard.config.active_server_id.clone() {
            if !guard
                .config
                .servers
                .iter()
                .any(|server| server.id == active)
            {
                guard.config.active_server_id = guard
                    .config
                    .servers
                    .iter()
                    .find(|server| server.subscription_id.as_deref() == Some(id))
                    .map(|server| server.id.clone())
                    .or_else(|| guard.config.servers.first().map(|server| server.id.clone()));
            }
        }
        guard.config.normalize();
        let _ = guard.persist();
        guard.touch();
    }
    ctx.request_repaint();
    resolve_countries(inner.clone(), ctx.clone(), country_ids);
    push_log(
        inner,
        ctx,
        "app",
        Some("info"),
        format!("Подписка «{name}» обновлена"),
    );
    let (active_after, servers_changed, active_changed) = {
        let guard = inner.lock().unwrap_or_else(|e| e.into_inner());
        let active_after = guard.config.active_server_id.clone();
        let active_changed = match (&active_before, &active_after) {
            (Some(before), Some(after)) if before == after => {
                let before = servers_before.iter().find(|server| &server.id == before);
                let after = guard.config.server(after);
                match (before, after) {
                    (Some(before), Some(after)) => server_connection_changed(before, after),
                    _ => true,
                }
            }
            (None, None) => false,
            _ => true,
        };
        (
            active_after,
            core_config_changed(&servers_before, &guard.config.servers),
            active_changed,
        )
    };
    // Restarting drops every live connection. A refresh that only adds or
    // changes other nodes can wait: the current tunnel keeps running, and a
    // later switch to a new node falls back to a full restart because its tag
    // is not in the running core yet.
    if was_connected && active_changed {
        if active_after.is_some() {
            let _ = connect_core(inner, ctx).await;
        } else {
            stop_core(inner, ctx, false).await;
        }
    } else if was_connected && servers_changed {
        push_log(
            inner,
            ctx,
            "app",
            Some("info"),
            "Список серверов обновлён; текущее подключение не перезапускаю".to_string(),
        );
    }
    Ok(())
}

/// Resolves and persists missing country codes. Runs at most four lookups at a
/// time and returns immediately, so callers never wait for the network.
fn resolve_countries(inner: Arc<Mutex<Inner>>, ctx: egui::Context, ids: Vec<String>) {
    let mut seen = HashSet::new();
    let semaphore = Arc::new(Semaphore::new(4));
    for id in ids {
        if !seen.insert(id.clone()) {
            continue;
        }
        // Claim the server under the lock: the same id can arrive from the
        // add flow, a subscription refresh and the startup backfill at once.
        let claimed = {
            let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
            let (needs_country, address) = match guard.config.server(&id) {
                Some(server) => (server.country.trim().is_empty(), server.address.clone()),
                None => (false, String::new()),
            };
            needs_country
                && !geo_failure_is_fresh(&guard.config.geo_failures, &address, now_secs())
                && guard.country_lookups.insert(id.clone())
        };
        if !claimed {
            continue;
        }
        let task_inner = inner.clone();
        let task_ctx = ctx.clone();
        let semaphore = semaphore.clone();
        let task_id = id.clone();
        tokio::spawn(async move {
            let permit = semaphore.acquire_owned().await.ok();
            let changed = lookup_country(&task_inner, &task_id).await;
            drop(permit);
            {
                let mut guard = task_inner.lock().unwrap_or_else(|e| e.into_inner());
                guard.country_lookups.remove(&task_id);
            }
            if changed {
                task_ctx.request_repaint();
            }
        });
    }
}

/// Whether this address failed a country lookup recently enough to skip the
/// network round trip.
fn geo_failure_is_fresh(failures: &HashMap<String, i64>, address: &str, now: i64) -> bool {
    failures
        .get(&geo::cache_key(address))
        .is_some_and(|at| now.saturating_sub(*at) < geo::NEGATIVE_TTL_SECS)
}

async fn lookup_country(inner: &Arc<Mutex<Inner>>, id: &str) -> bool {
    let (address, cached_failure) = {
        let guard = inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(server) = guard.config.server(id) else {
            return false;
        };
        if !server.country.trim().is_empty() {
            return false;
        }
        let failed = geo_failure_is_fresh(&guard.config.geo_failures, &server.address, now_secs());
        (server.address.clone(), failed)
    };
    if address.trim().is_empty() || cached_failure {
        return false;
    }
    let country = geo::lookup_country(&address).await;
    let key = geo::cache_key(&address);
    let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
    match country {
        Some(country) => {
            let applied = {
                let Some(server) = guard
                    .config
                    .servers
                    .iter_mut()
                    .find(|server| server.id == id)
                else {
                    return false;
                };
                // The user may have edited the endpoint while the lookup was
                // in flight.
                if server.address != address {
                    false
                } else {
                    if server.country.trim().is_empty() {
                        server.country = country;
                    }
                    true
                }
            };
            if !applied {
                return false;
            }
            guard.config.geo_failures.remove(&key);
            let _ = guard.persist();
            guard.touch();
            true
        }
        None => {
            // Remember the failure so the next launch or subscription refresh
            // does not repeat the same blocked/rate-limited request burst.
            let now = now_secs();
            guard.config.geo_failures.insert(key, now);
            guard
                .config
                .geo_failures
                .retain(|_, at| now.saturating_sub(*at) < geo::NEGATIVE_TTL_SECS);
            let _ = guard.persist();
            false
        }
    }
}

fn server_key(server: &Server) -> String {
    format!(
        "{:?}|{}|{}|{}|{}",
        server.protocol,
        server.address.trim().to_lowercase(),
        server.port,
        server.uuid,
        server.password
    )
}

fn set_error(inner: &Arc<Mutex<Inner>>, ctx: &egui::Context, message: String) -> String {
    {
        let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.status = ConnStatus::Error;
        guard.error = Some(message.clone());
        guard.pid = None;
        guard.connected_at = None;
        guard.connected_server_id = None;
        guard.checking = false;
        guard.active_core = None;
        guard.warning = None;
        guard.reset_traffic();
        guard.touch();
    }
    push_log(inner, ctx, "app", Some("error"), message.clone());
    ctx.request_repaint();
    message
}

#[cfg(target_os = "windows")]
pub(crate) struct CoreJob(isize);

#[cfg(target_os = "windows")]
unsafe impl Send for CoreJob {}

#[cfg(target_os = "windows")]
impl Drop for CoreJob {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        unsafe {
            CloseHandle(self.0 as *mut _);
        }
    }
}

/// Keep every core in a job object that kills its members when ProtoGrid exits.
/// Without it a crash or `TerminateProcess` of the launcher leaves an orphan
/// `protogrid-core.exe` holding the Wintun adapter, and the next start cannot
/// create TUN.
#[cfg(target_os = "windows")]
fn create_core_job() -> Option<CoreJob> {
    use std::mem::{size_of, zeroed};
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::JobObjects::{
        CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            return None;
        }
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let configured = SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const core::ffi::c_void,
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        if configured == 0 {
            CloseHandle(job);
            return None;
        }
        Some(CoreJob(job as isize))
    }
}

#[cfg(target_os = "windows")]
fn assign_core_to_job(job: &CoreJob, process: *mut core::ffi::c_void) -> bool {
    use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;

    unsafe { AssignProcessToJobObject(job.0 as *mut _, process) != 0 }
}

#[cfg(target_os = "windows")]
async fn wait_for_tun_adapter_gone_for(name: &str, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if !tun_adapter_exists(name) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

/// Removes stale Wintun PnP devices. Wintun keeps a persistent device node
/// after an unclean core exit, so the next start fails with
/// `create adapter: Cannot create a file when that file already exists` even
/// though no adapter is visible in the network list. Removing our named
/// adapter (and any other phantom Wintun nodes) lets the core create a clean
/// one.
#[cfg(target_os = "windows")]
fn reset_wintun_devices(name: &str) -> bool {
    use std::os::windows::process::CommandExt;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let script = r#"
$ErrorActionPreference = 'SilentlyContinue'
$netClass = '{4d36e972-e325-11ce-bfc1-08002be10318}'
function Get-TunAlias($id) {
  $guid = ($id -split '\\')[-1]
  $key = 'HKLM:\SYSTEM\CurrentControlSet\Control\Network\' + $netClass + '\' + $guid + '\Connection'
  $props = Get-ItemProperty -LiteralPath $key -ErrorAction SilentlyContinue
  if ($props -and $props.PSObject.Properties['Name']) { return [string]$props.Name }
  return $null
}
Get-PnpDevice -Class Net -ErrorAction SilentlyContinue |
  Where-Object { $_.InstanceId -like 'SWD\WINTUN*' } |
  ForEach-Object {
    $alias = Get-TunAlias $_.InstanceId
    if ($alias -eq $env:PROTOGRID_TUN -or -not $_.Present) {
      & pnputil.exe /remove-device $_.InstanceId | Out-Null
    }
  }
"#;
    std::process::Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            script,
        ])
        .env("PROTOGRID_TUN", name)
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

#[cfg(target_os = "windows")]
fn tun_adapter_exists(name: &str) -> bool {
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_INCLUDE_ALL_INTERFACES, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows_sys::Win32::Networking::WinSock::AF_UNSPEC;

    const ERROR_BUFFER_OVERFLOW: u32 = 111;
    let mut size = 16 * 1024u32;
    loop {
        let mut buffer = vec![0u8; size as usize];
        let result = unsafe {
            GetAdaptersAddresses(
                AF_UNSPEC as u32,
                GAA_FLAG_INCLUDE_ALL_INTERFACES,
                std::ptr::null(),
                buffer.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH,
                &mut size,
            )
        };
        if result == 0 {
            let mut current = buffer.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH;
            while !current.is_null() {
                let adapter = unsafe { &*current };
                if wide_name_eq(adapter.FriendlyName, name) {
                    return true;
                }
                current = adapter.Next;
            }
            return false;
        }
        if result != ERROR_BUFFER_OVERFLOW {
            return false;
        }
    }
}

#[cfg(target_os = "windows")]
fn wide_name_eq(ptr: *const u16, expected: &str) -> bool {
    if ptr.is_null() {
        return false;
    }
    let mut len = 0usize;
    unsafe {
        while *ptr.add(len) != 0 {
            len += 1;
            if len > 128 {
                return false;
            }
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
            .eq_ignore_ascii_case(expected)
    }
}

async fn stop_core(inner: &Arc<Mutex<Inner>>, ctx: &egui::Context, silent: bool) {
    let (child, proxy_set, was_active, tun_on, active_core, active_version, data_dir) = {
        let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
        let child = guard.child.take();
        let proxy_set = guard.proxy_set;
        let was_active = matches!(guard.status, ConnStatus::Connected | ConnStatus::Connecting);
        let tun_on = guard.tun_active();
        let active_core = guard.active_core;
        let active_version = active_core
            .and_then(|kind| guard.core_info(kind))
            .and_then(|info| info.version.clone());
        let data_dir = guard.data_dir.clone();
        guard.proxy_set = false;
        guard.touch();
        (
            child,
            proxy_set,
            was_active,
            tun_on,
            active_core,
            active_version,
            data_dir,
        )
    };
    if let Some(mut child) = child {
        if let Some(marker) =
            request_core_shutdown(active_core, active_version.as_deref(), &data_dir)
        {
            // Give ProtoGrid-core time to close TUN itself. A killed process
            // leaves the Wintun device in a deleting state, which is what
            // makes the next start wait tens of seconds for the name.
            push_log(
                inner,
                ctx,
                "app",
                Some("info"),
                format!(
                    "Останавливаю {} штатно",
                    active_core.map(CoreKind::name).unwrap_or("ядро")
                ),
            );
            if tokio::time::timeout(Duration::from_secs(10), child.wait())
                .await
                .is_err()
            {
                push_log(
                    inner,
                    ctx,
                    "app",
                    Some("warn"),
                    format!(
                        "{} не завершилось штатно за 10 с — завершаю принудительно",
                        active_core.map(CoreKind::name).unwrap_or("Ядро")
                    ),
                );
                let _ = child.start_kill();
                let _ = tokio::time::timeout(Duration::from_secs(3), child.wait()).await;
            }
            let _ = std::fs::remove_file(marker);
        } else {
            if active_core.is_some() {
                push_log(
                    inner,
                    ctx,
                    "app",
                    Some("warn"),
                    format!(
                        "{} не поддерживает штатную остановку — завершаю принудительно",
                        active_core.map(CoreKind::name).unwrap_or("Ядро")
                    ),
                );
            }
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(3), child.wait()).await;
        }
    }
    // The core has read its config; do not leave a second copy of UUIDs and
    // passwords on disk while the app is disconnected.
    let runtime_dir = data_dir.join("runtime");
    clear_runtime_configs(&runtime_dir, None);
    #[cfg(target_os = "windows")]
    if tun_on
        && !wait_for_tun_adapter_gone_for(singbox::TUN_INTERFACE_NAME, Duration::from_secs(3)).await
    {
        // The core is gone but its Wintun device may still hold the name.
        // Remove it now so the next connect does not have to recover.
        let _ = reset_wintun_devices(singbox::TUN_INTERFACE_NAME);
        if !wait_for_tun_adapter_gone_for(singbox::TUN_INTERFACE_NAME, Duration::from_secs(3)).await
        {
            push_log(
                inner,
                ctx,
                "app",
                Some("info"),
                format!(
                    "TUN-адаптер {} пока виден — очищу его перед следующим запуском.",
                    singbox::TUN_INTERFACE_NAME
                ),
            );
        }
    }
    #[cfg(not(target_os = "windows"))]
    let _ = tun_on;
    if proxy_set {
        let _ = sysproxy::disable();
    }
    {
        let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.run_id = guard.run_id.wrapping_add(1);
        guard.status = ConnStatus::Disconnected;
        guard.pid = None;
        guard.connected_at = None;
        guard.connected_server_id = None;
        guard.checking = false;
        guard.active_core = None;
        guard.error = None;
        guard.warning = None;
        guard.reset_traffic();
        guard.touch();
    }
    if !silent {
        if was_active {
            push_log(inner, ctx, "app", Some("info"), "Отключено");
        }
        ctx.request_repaint();
    }
}

fn spawn_log_reader<R>(inner: Arc<Mutex<Inner>>, ctx: egui::Context, run_id: u64, reader: R)
where
    R: AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut lines = BufReader::new(reader).lines();
        loop {
            match lines.next_line().await {
                Ok(Some(line)) => {
                    if inner.lock().unwrap_or_else(|e| e.into_inner()).run_id != run_id {
                        break;
                    }
                    push_log(&inner, &ctx, "core", None, line);
                }
                Ok(None) => break,
                Err(_) => break,
            }
        }
    });
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClashTraffic {
    download_total: u64,
    upload_total: u64,
    #[serde(default)]
    connections: Vec<ClashConnection>,
}

#[derive(Debug, serde::Deserialize)]
struct ClashConnection {
    #[serde(default)]
    id: String,
    #[serde(default)]
    download: u64,
    #[serde(default)]
    upload: u64,
    #[serde(default)]
    chains: Vec<String>,
}

struct SystemMeter {
    networks: Option<sysinfo::Networks>,
    rx: u64,
    tx: u64,
    at: Instant,
}

impl SystemMeter {
    fn new() -> Self {
        let networks = sysinfo::Networks::new_with_refreshed_list().ok();
        let (rx, tx) = networks.as_ref().map(system_totals).unwrap_or((0, 0));
        Self {
            networks,
            rx,
            tx,
            at: Instant::now(),
        }
    }

    fn sample(&mut self) -> (u64, u64) {
        let Some(networks) = self.networks.as_mut() else {
            return (0, 0);
        };
        networks.refresh(true);
        let (rx, tx) = system_totals(networks);
        let elapsed = self.at.elapsed().as_secs_f64().max(0.2);
        let down = rx.saturating_sub(self.rx);
        let up = tx.saturating_sub(self.tx);
        self.rx = rx;
        self.tx = tx;
        self.at = Instant::now();
        ((down as f64 / elapsed) as u64, (up as f64 / elapsed) as u64)
    }
}

fn system_totals(networks: &sysinfo::Networks) -> (u64, u64) {
    let mut rx = 0_u64;
    let mut tx = 0_u64;
    for (name, data) in networks {
        let name = name.to_string_lossy().to_ascii_lowercase();
        // Loopback is irrelevant, and the TUN adapter sees the very same packets
        // as the physical link, so counting both doubles every proxied byte.
        if name == "lo"
            || name.starts_with("loopback")
            || name.contains("pseudo-interface")
            || name.contains("protogrid_tun")
            || name.starts_with("tun")
            || name.starts_with("utun")
        {
            continue;
        }
        rx = rx.saturating_add(data.total_received());
        tx = tx.saturating_add(data.total_transmitted());
    }
    (rx, tx)
}

async fn clash_traffic(
    client: &reqwest::Client,
    port: u16,
    secret: &str,
) -> Result<ClashTraffic, String> {
    let endpoint = format!("http://127.0.0.1:{port}/connections");
    let mut request = client.get(endpoint);
    if !secret.is_empty() {
        request = request.bearer_auth(secret);
    }
    let response = request.send().await.map_err(|error| error.to_string())?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status()));
    }
    response
        .json::<ClashTraffic>()
        .await
        .map_err(|error| error.to_string())
}

/// Splits a byte delta between the proxy and direct routes using the ratio seen
/// in live connections. The four returned values always add up to the input
/// delta, so route totals can never drift away from the core's byte counters.
fn split_route_bytes(
    delta_down: u64,
    delta_up: u64,
    proxy_down: u64,
    proxy_up: u64,
    direct_down: u64,
    direct_up: u64,
    fallback: f64,
) -> (u64, u64, u64, u64) {
    let down_accounted = proxy_down.saturating_add(direct_down);
    let up_accounted = proxy_up.saturating_add(direct_up);
    let share_down = if down_accounted > 0 {
        proxy_down as f64 / down_accounted as f64
    } else {
        fallback
    };
    let share_up = if up_accounted > 0 {
        proxy_up as f64 / up_accounted as f64
    } else {
        fallback
    };
    let split_down = (delta_down as f64 * share_down.clamp(0.0, 1.0)) as u64;
    let split_up = (delta_up as f64 * share_up.clamp(0.0, 1.0)) as u64;
    (
        split_down,
        split_up,
        delta_down - split_down,
        delta_up - split_up,
    )
}

/// Наши наборы правил обновляются только через туннель: прямой запрос с
/// домашнего адреса виден провайдеру (SNI, размер, регулярность).
const RULESET_REFRESH_SECS: u64 = 6 * 3600;
const RULESET_FIRST_REFRESH_SECS: u64 = 20;

/// Локальный прокси поднятого ядра — единственный маршрут для обновления наборов.
fn ruleset_proxy_url(settings: &Settings) -> Option<String> {
    (settings.mixed_port > 0).then(|| format!("http://127.0.0.1:{}", settings.mixed_port))
}

/// Сначала пробуем скачать подписку напрямую (быстрее и не зависит от ядра),
/// и только если прямой запрос не прошёл — повторяем через локальный mixed-вход
/// запущенного ядра, то есть через туннель.
async fn fetch_subscription_with_fallback(
    url: &str,
    hwid: &str,
    proxy: Option<String>,
) -> Result<subscription::FetchedSubscription, String> {
    match subscription::fetch_subscription_with_hwid(url, Some(hwid), None, None).await {
        Ok(fetched) => Ok(fetched),
        Err(direct) => match proxy {
            Some(proxy) => {
                subscription::fetch_subscription_with_hwid(url, Some(hwid), Some(&proxy), None)
                    .await
                    .map_err(|_| direct)
            }
            None => Err(direct),
        },
    }
}

fn spawn_traffic_monitor(inner: Arc<Mutex<Inner>>, ctx: egui::Context, run_id: u64) {
    tokio::spawn(async move {
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_millis(1500))
            .build()
            .ok();
        let mut system = SystemMeter::new();
        let monitor_started = Instant::now();
        let mut prev_clash: Option<(u64, u64, Instant)> = None;
        let mut last_stats: Option<TrafficStats> = None;
        let mut clash_misses = 0_u32;
        // Per-connection counters from the previous sample, keyed by the
        // connection id, so bursts that close between two polls are still
        // attributed to the route they actually took.
        let mut conn_seen: HashMap<String, (u64, u64)> = HashMap::new();
        let mut proxy_share: Option<f64> = None;
        let (mut proxy_down_total, mut proxy_up_total) = (0_u64, 0_u64);
        let (mut direct_down_total, mut direct_up_total) = (0_u64, 0_u64);
        // Totals and chart samples belong to the engine, not to the rendered
        // frame: a window hidden in the tray must not freeze the history.
        let mut totals = TrafficTotals::default();
        let mut last_totals_at: Option<Instant> = None;
        let mut next_ruleset_refresh =
            Instant::now() + Duration::from_secs(RULESET_FIRST_REFRESH_SECS);
        loop {
            tokio::time::sleep(Duration::from_millis(1000)).await;
            if Instant::now() >= next_ruleset_refresh {
                next_ruleset_refresh = Instant::now() + Duration::from_secs(RULESET_REFRESH_SECS);
                let target = {
                    let guard = inner.lock().unwrap_or_else(|e| e.into_inner());
                    if guard.run_id != run_id || guard.status != ConnStatus::Connected {
                        None
                    } else {
                        ruleset_proxy_url(&guard.config.settings).map(|proxy| {
                            let sub_id = guard
                                .config
                                .subscriptions
                                .iter()
                                .find_map(|sub| ruleset::sub_id_from_url(&sub.url));
                            (
                                guard.data_dir.join("rulesets"),
                                guard.config.rules.clone(),
                                proxy,
                                sub_id,
                            )
                        })
                    }
                };
                if let Some((dir, rules, proxy, sub_id)) = target {
                    let inner = inner.clone();
                    let ctx = ctx.clone();
                    tokio::spawn(async move {
                        let sources = ruleset::sources(&rules);
                        if sources.is_empty() {
                            return;
                        }
                        let prepared = ruleset::prepare(
                            &sources,
                            &dir,
                            Duration::from_secs(7 * 24 * 3600),
                            sub_id.as_deref(),
                            Some(&proxy),
                        )
                        .await;
                        for error in &prepared.errors {
                            push_log(
                                &inner,
                                &ctx,
                                "app",
                                Some("warn"),
                                format!("Набор правил: {error}"),
                            );
                        }
                        if prepared.downloaded > 0 {
                            push_log(
                                &inner,
                                &ctx,
                                "app",
                                Some("info"),
                                "Набор правил обновлён через туннель (применится при перезапуске)"
                                    .to_string(),
                            );
                        }
                    });
                }
            }
            let snapshot = {
                let guard = inner.lock().unwrap_or_else(|e| e.into_inner());
                if guard.run_id != run_id || guard.status != ConnStatus::Connected {
                    if guard.traffic.conns != 0
                        || guard.traffic.down_bps != 0
                        || guard.traffic.up_bps != 0
                    {
                        drop(guard);
                        let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
                        guard.reset_traffic();
                        guard.touch();
                        ctx.request_repaint();
                    }
                    return;
                }
                let ping = guard
                    .config
                    .active_server()
                    .and_then(|server| {
                        guard
                            .rtts
                            .get(&server.id)
                            .copied()
                            .flatten()
                            .or_else(|| guard.pings.get(&server.id).copied().flatten())
                    })
                    .unwrap_or(0) as f32;
                (
                    guard.config.settings.core,
                    guard.config.settings.clash_api_port,
                    guard.config.settings.clash_api_secret.clone(),
                    ping,
                )
            };
            let (core, port, secret, ping) = snapshot;
            let (sys_down, sys_up) = system.sample();
            let mut stats = TrafficStats::default();
            let mut have_stats = false;
            if core.is_singbox_like() {
                if let Some(client) = client.as_ref() {
                    if let Ok(data) = clash_traffic(client, port, &secret).await {
                        let now = Instant::now();
                        let (delta_down, delta_up, secs) = match prev_clash {
                            Some((prev_down, prev_up, at)) => {
                                // The request takes time and can fail, so the gap
                                // between two samples is not exactly one second.
                                // Dividing by the real gap keeps bursts honest.
                                (
                                    data.download_total.saturating_sub(prev_down),
                                    data.upload_total.saturating_sub(prev_up),
                                    now.duration_since(at).as_secs_f64().max(0.2),
                                )
                            }
                            // The core starts its counters at zero, so the first
                            // reading covers everything since the monitor started.
                            // Averaging over that whole span avoids a fake spike
                            // when the API took a few seconds to come up.
                            None => (
                                data.download_total,
                                data.upload_total,
                                now.duration_since(monitor_started).as_secs_f64().max(1.0),
                            ),
                        };
                        prev_clash = Some((data.download_total, data.upload_total, now));

                        let mut active = HashSet::new();
                        let (mut p_down, mut p_up, mut d_down, mut d_up) =
                            (0_u64, 0_u64, 0_u64, 0_u64);
                        for conn in &data.connections {
                            // Without an id the cumulative counter cannot be
                            // diffed; its bytes fall into the ratio fallback.
                            if conn.id.is_empty() {
                                continue;
                            }
                            let direct = conn.chains.iter().any(|chain| chain == "direct");
                            let (seen_down, seen_up) =
                                conn_seen.get(&conn.id).copied().unwrap_or((0, 0));
                            let conn_down = conn.download.saturating_sub(seen_down);
                            let conn_up = conn.upload.saturating_sub(seen_up);
                            if direct {
                                d_down = d_down.saturating_add(conn_down);
                                d_up = d_up.saturating_add(conn_up);
                            } else {
                                p_down = p_down.saturating_add(conn_down);
                                p_up = p_up.saturating_add(conn_up);
                            }
                            conn_seen.insert(conn.id.clone(), (conn.download, conn.upload));
                            active.insert(conn.id.clone());
                        }
                        // Forget closed connections so the map cannot grow forever.
                        conn_seen.retain(|id, _| active.contains(id));

                        // Scale the route ratio to the real byte delta: this keeps
                        // "proxy + direct" equal to "received + sent" even when a
                        // connection closed before we could read its last bytes.
                        let down_accounted = p_down.saturating_add(d_down);
                        let up_accounted = p_up.saturating_add(d_up);
                        let accounted = down_accounted.saturating_add(up_accounted);
                        let combined_share = if accounted > 0 {
                            let share = (p_down.saturating_add(p_up)) as f64 / accounted as f64;
                            proxy_share = Some(share);
                            Some(share)
                        } else {
                            proxy_share
                        };
                        let (proxy_down, proxy_up, direct_down, direct_up) = split_route_bytes(
                            delta_down,
                            delta_up,
                            p_down,
                            p_up,
                            d_down,
                            d_up,
                            combined_share.unwrap_or(1.0),
                        );

                        proxy_down_total = proxy_down_total.saturating_add(proxy_down);
                        proxy_up_total = proxy_up_total.saturating_add(proxy_up);
                        direct_down_total = direct_down_total.saturating_add(direct_down);
                        direct_up_total = direct_up_total.saturating_add(direct_up);

                        stats.conns = data.connections.len().min(u32::MAX as usize) as u32;
                        stats.down_bps = (delta_down as f64 / secs) as u64;
                        stats.up_bps = (delta_up as f64 / secs) as u64;
                        stats.proxy_down_bps = (proxy_down as f64 / secs) as u64;
                        stats.proxy_up_bps = (proxy_up as f64 / secs) as u64;
                        stats.direct_down_bps = (direct_down as f64 / secs) as u64;
                        stats.direct_up_bps = (direct_up as f64 / secs) as u64;
                        stats.total_down = data.download_total;
                        stats.total_up = data.upload_total;
                        stats.proxy_down_total = proxy_down_total;
                        stats.proxy_up_total = proxy_up_total;
                        stats.direct_down_total = direct_down_total;
                        stats.direct_up_total = direct_up_total;
                        stats.totals_known = true;
                        have_stats = true;
                    }
                }
            }
            if !have_stats {
                clash_misses = clash_misses.saturating_add(1);
                // Cores without a Clash API (Xray) expose nothing but the OS
                // interface counters, and a short API hiccup should not punch a
                // hole in the chart. Reuse the last real sample for a moment,
                // then degrade to interface counters — never faking a split.
                if clash_misses < 3 {
                    if let Some(previous) = last_stats {
                        stats = previous;
                    } else {
                        stats.down_bps = sys_down;
                        stats.up_bps = sys_up;
                    }
                } else {
                    stats.down_bps = sys_down;
                    stats.up_bps = sys_up;
                }
            } else {
                clash_misses = 0;
            }
            last_stats = Some(stats);
            let now = Instant::now();
            let elapsed = last_totals_at
                .map(|at| now.duration_since(at).as_secs_f64())
                .unwrap_or(1.0)
                .clamp(0.0, 5.0);
            last_totals_at = Some(now);
            if stats.totals_known {
                totals.down = stats.total_down as f64;
                totals.up = stats.total_up as f64;
                totals.proxy_down = stats.proxy_down_total as f64;
                totals.proxy_up = stats.proxy_up_total as f64;
                totals.direct_down = stats.direct_down_total as f64;
                totals.direct_up = stats.direct_up_total as f64;
            } else {
                totals.down += stats.down_bps as f64 * elapsed;
                totals.up += stats.up_bps as f64 * elapsed;
                totals.proxy_down += stats.proxy_down_bps as f64 * elapsed;
                totals.proxy_up += stats.proxy_up_bps as f64 * elapsed;
                totals.direct_down += stats.direct_down_bps as f64 * elapsed;
                totals.direct_up += stats.direct_up_bps as f64 * elapsed;
            }
            {
                let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
                if guard.run_id != run_id {
                    return;
                }
                guard.traffic = stats;
                guard.traffic_totals = totals;
                guard.traffic_history.push_back(TrafficPoint {
                    down: stats.down_bps as f32,
                    up: stats.up_bps as f32,
                    conns: stats.conns as f32,
                    proxy_down: stats.proxy_down_bps as f32,
                    proxy_up: stats.proxy_up_bps as f32,
                    direct_down: stats.direct_down_bps as f32,
                    direct_up: stats.direct_up_bps as f32,
                    ping,
                });
                while guard.traffic_history.len() > 900 {
                    guard.traffic_history.pop_front();
                }
                guard.touch();
            }
            ctx.request_repaint();
        }
    });
}

fn is_health_warning(message: &str) -> bool {
    message.starts_with("Узел «")
        && (message.contains("не пропускает трафик")
            || message.contains("трафик через него не идёт")
            || message.contains("не отвечает"))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum HealthVerdict {
    /// The endpoint did not answer a direct TCP connect.
    NodeDown,
    /// The endpoint answered, but traffic through it did not flow.
    PathDegraded,
    /// Reachability could not be measured (TUN intercepts direct connects,
    /// UDP protocols have no TCP port), so only the end-to-end probe failed.
    PathUnknown,
}

/// Probes the node directly, bypassing the tunnel. `None` means the answer
/// would be meaningless: UDP protocols have no TCP port to probe, and with TUN
/// up the local stack answers a plain connect itself.
async fn node_reachability(server: &Server, tun_active: bool) -> Option<bool> {
    if tun_active
        || matches!(
            server.protocol,
            Protocol::Hysteria2 | Protocol::Tuic | Protocol::Masque
        )
        || server.transport == Transport::Kcp
    {
        return None;
    }
    Some(ping::tcp_rtt(server, NODE_REACH_TIMEOUT_MS).await.is_ok())
}

fn health_verdict(reachable: Option<bool>) -> HealthVerdict {
    match reachable {
        Some(false) => HealthVerdict::NodeDown,
        Some(true) => HealthVerdict::PathDegraded,
        None => HealthVerdict::PathUnknown,
    }
}

fn health_failures_needed(verdict: HealthVerdict) -> u32 {
    match verdict {
        HealthVerdict::NodeDown => HEALTH_FAILURES_BEFORE_FAILOVER,
        HealthVerdict::PathDegraded | HealthVerdict::PathUnknown => {
            HEALTH_DEGRADED_FAILURES_BEFORE_FAILOVER
        }
    }
}

fn failover_min_gap(verdict: HealthVerdict) -> Duration {
    match verdict {
        HealthVerdict::NodeDown => FAILOVER_NODE_DOWN_MIN_GAP,
        HealthVerdict::PathDegraded | HealthVerdict::PathUnknown => FAILOVER_DEGRADED_MIN_GAP,
    }
}

fn health_warning(verdict: HealthVerdict, endpoint: &str, error: &str) -> String {
    match verdict {
        HealthVerdict::NodeDown => format!("Узел «{endpoint}» не отвечает: {error}"),
        HealthVerdict::PathDegraded => {
            format!("Узел «{endpoint}» доступен, но трафик через него не идёт: {error}")
        }
        HealthVerdict::PathUnknown => {
            format!("Узел «{endpoint}» не пропускает трафик: {error}")
        }
    }
}

/// «US · VLESS (us1.dlspeed.ru:2053)» — the display names alone cannot tell
/// the 443 entry from the alternate-port one, and the failover log must show
/// which endpoint it left and which one it picked.
fn endpoint_label(server: &Server) -> String {
    format!(
        "{} ({}:{})",
        clean_label(&server.display_name()),
        server.address,
        server.port
    )
}

/// Asks an IP-info endpoint through the local proxy where traffic really
/// leaves, and stores the country on the server. This is the only source that
/// is correct for chained configs (`RU → DE`) and `auto` entries: GeoIP of the
/// entry address reports the RU gateway, not the exit node.
async fn refresh_exit_info(inner: &Arc<Mutex<Inner>>, ctx: &egui::Context, server_id: &str) {
    let (port, endpoint) = {
        let guard = inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.status != ConnStatus::Connected
            || guard.connected_server_id.as_deref() != Some(server_id)
        {
            return;
        }
        // Hiddify's `ipinfo-url` lets the provider choose the exit-IP service.
        let endpoint = guard
            .config
            .server(server_id)
            .and_then(|server| server.subscription_id.as_deref())
            .and_then(|id| guard.config.subscriptions.iter().find(|sub| sub.id == id))
            .map(|sub| sub.metadata.ipinfo_url.trim().to_string())
            .filter(|url| !url.is_empty());
        (guard.config.settings.effective_http_port(), endpoint)
    };
    let Ok((country, ip)) = ping::exit_info(port, endpoint.as_deref(), EXIT_INFO_TIMEOUT_MS).await
    else {
        return;
    };
    let mut changed = false;
    {
        let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.status != ConnStatus::Connected
            || guard.connected_server_id.as_deref() != Some(server_id)
        {
            return;
        }
        if let Some(server) = guard
            .config
            .servers
            .iter_mut()
            .find(|server| server.id == server_id)
        {
            if server.exit_country != country || server.exit_ip != ip {
                server.exit_country = country.clone();
                server.exit_ip = ip.clone();
                changed = true;
            }
        }
        if changed {
            let _ = guard.persist();
            guard.touch();
        }
    }
    if changed {
        let detail = if ip.is_empty() {
            country
        } else {
            format!("{country} · {ip}")
        };
        push_log(inner, ctx, "app", Some("info"), format!("Выход: {detail}"));
        ctx.request_repaint();
    }
}

/// Re-checks the proven exit while a connection stays up, so `auto`/urltest
/// switches and provider-side re-routing update the flag without a reconnect.
fn spawn_exit_info_monitor(inner: Arc<Mutex<Inner>>, ctx: egui::Context, run_id: u64) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(EXIT_INFO_INTERVAL).await;
            let server_id = {
                let guard = inner.lock().unwrap_or_else(|e| e.into_inner());
                if guard.run_id != run_id || guard.status != ConnStatus::Connected {
                    return;
                }
                guard.connected_server_id.clone()
            };
            if let Some(id) = server_id {
                refresh_exit_info(&inner, &ctx, &id).await;
            }
        }
    });
}

/// Periodically probes the tunnel through the local HTTP port. Before
/// failing over it checks whether the endpoint itself answers TCP, so a
/// DPI-degraded path is reported as such and does not rotate the whole list
/// in seconds. The task is bound to `run_id`, so a manual disconnect or a new
/// connection stops it naturally.
fn spawn_health_watchdog(
    inner: Arc<Mutex<Inner>>,
    ctx: egui::Context,
    run_id: u64,
    initial_failures: u32,
) {
    tokio::spawn(async move {
        let mut down_failures = 0u32;
        let mut degraded_failures = u32::from(initial_failures > 0);
        let mut degraded_logged = false;
        let mut no_candidates_logged = false;
        loop {
            tokio::time::sleep(HEALTH_WATCHDOG_INTERVAL).await;
            let (port, test_url, endpoint, server, tun_active) = {
                let guard = inner.lock().unwrap_or_else(|e| e.into_inner());
                if guard.run_id != run_id || guard.status != ConnStatus::Connected {
                    return;
                }
                // A manual connect/disconnect owns the connection right now,
                // and a disabled watchdog must pick up the setting without a
                // core restart.
                if guard.busy.contains("connection") || !guard.config.settings.auto_failover {
                    continue;
                }
                let Some(server) = guard.config.active_server().cloned() else {
                    continue;
                };
                (
                    guard.config.settings.effective_http_port(),
                    guard.config.settings.test_url.clone(),
                    endpoint_label(&server),
                    server,
                    guard.config.settings.tun_active() && !guard.tun_suspended,
                )
            };
            // One request per tick: the watchdog retries every 6 s anyway, and
            // a three-sample median would triple the traffic to the test URL.
            let result = ping::http_proxy_probe(port, &test_url, HEALTH_WATCHDOG_TIMEOUT_MS).await;
            let error = {
                let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
                if guard.run_id != run_id || guard.status != ConnStatus::Connected {
                    return;
                }
                match result {
                    Ok(_) => {
                        down_failures = 0;
                        degraded_failures = 0;
                        degraded_logged = false;
                        if guard.warning.as_deref().is_some_and(is_health_warning) {
                            guard.warning = None;
                            guard.touch();
                        }
                        continue;
                    }
                    Err(error) => {
                        // The active server may have changed while the probe
                        // was in flight (a manual switch, for example).
                        if guard.config.active_server_id.as_deref() != Some(server.id.as_str()) {
                            continue;
                        }
                        error
                    }
                }
            };

            // The end-to-end probe failed. Separately check the endpoint:
            // a dead port and a blocked path need different reactions.
            let verdict = health_verdict(node_reachability(&server, tun_active).await);
            let needed = health_failures_needed(verdict);
            let (failures, threshold_reached) = {
                let guard = inner.lock().unwrap_or_else(|e| e.into_inner());
                if guard.run_id != run_id || guard.status != ConnStatus::Connected {
                    return;
                }
                if guard.config.active_server_id.as_deref() != Some(server.id.as_str()) {
                    continue;
                }
                match verdict {
                    HealthVerdict::NodeDown => {
                        down_failures = down_failures.saturating_add(1);
                        degraded_failures = 0;
                        (down_failures, down_failures >= needed)
                    }
                    HealthVerdict::PathDegraded | HealthVerdict::PathUnknown => {
                        degraded_failures = degraded_failures.saturating_add(1);
                        down_failures = 0;
                        (degraded_failures, degraded_failures >= needed)
                    }
                }
            };
            if !threshold_reached {
                // Show a degraded path right away, but keep checking: DPI
                // waves usually clear without a reconnect.
                if matches!(
                    verdict,
                    HealthVerdict::PathDegraded | HealthVerdict::PathUnknown
                ) && !degraded_logged
                {
                    degraded_logged = true;
                    let message = health_warning(verdict, &endpoint, &error);
                    {
                        let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
                        if guard.run_id == run_id && guard.status == ConnStatus::Connected {
                            guard.warning = Some(message.clone());
                            guard.touch();
                        }
                    }
                    push_log(
                        &inner,
                        &ctx,
                        "app",
                        Some("warn"),
                        format!("{message} (попытка {failures} из {needed})"),
                    );
                    ctx.request_repaint();
                }
                continue;
            }
            down_failures = 0;
            degraded_failures = 0;
            degraded_logged = false;
            if failover_to_next(
                &inner,
                &ctx,
                run_id,
                &error,
                &mut no_candidates_logged,
                verdict,
            )
            .await
            {
                return;
            }
        }
    });
}

/// One failover attempt without side channels: the wrapper below decides
/// whether "no candidates" is final or just means the subscription is stale.
enum FailoverStep {
    /// The core is switching (hot switch or restart); the watchdog stops here.
    Switched,
    /// Nothing to switch to within the saved servers.
    NoCandidate { current: String, why: &'static str },
    /// Stale run, busy core, disabled failover or a cooldown window.
    Idle,
}

/// Rotates to the next saved server, and — before reporting "no candidates" —
/// re-reads the subscription once. Providers move endpoints: without that
/// refresh the client keeps dialling a link we replaced on the server, calls
/// every node dead and gives up although the subscription already carries
/// working ones (exactly what happened after the `gtw-*` rename).
async fn failover_to_next(
    inner: &Arc<Mutex<Inner>>,
    ctx: &egui::Context,
    run_id: u64,
    probe_error: &str,
    no_candidates_logged: &mut bool,
    verdict: HealthVerdict,
) -> bool {
    let mut refreshed = false;
    // All saved servers are cooling down: the rotation below would only cycle
    // through links we already know are dead, so re-read the subscription
    // first. `refresh_before_giving_up` is rate-limited on its own.
    if all_candidates_cooling(inner, run_id) && refresh_before_giving_up(inner, ctx, run_id).await {
        refreshed = true;
    }
    loop {
        match failover_step(inner, ctx, run_id, probe_error, verdict).await {
            FailoverStep::Switched => return true,
            FailoverStep::Idle => return false,
            FailoverStep::NoCandidate { current, why } => {
                if !refreshed && refresh_before_giving_up(inner, ctx, run_id).await {
                    refreshed = true;
                    continue;
                }
                if !*no_candidates_logged {
                    *no_candidates_logged = true;
                    push_log(
                        inner,
                        ctx,
                        "app",
                        Some("warn"),
                        format!("Узел «{current}» {why}, но запасных узлов нет"),
                    );
                }
                return false;
            }
        }
    }
}

/// True when every saved server except the active one has failed within the
/// cooldown window, i.e. rotation has nothing healthy left to offer.
fn all_candidates_cooling(inner: &Arc<Mutex<Inner>>, run_id: u64) -> bool {
    let guard = inner.lock().unwrap_or_else(|e| e.into_inner());
    if guard.run_id != run_id || guard.status != ConnStatus::Connected {
        return false;
    }
    let now = now_ms();
    let current = guard.config.active_server_id.clone();
    let mut others = guard
        .config
        .servers
        .iter()
        .filter(|server| Some(&server.id) != current.as_ref());
    let mut any = false;
    for server in others.by_ref() {
        any = true;
        let cooling = guard
            .failover_failures
            .get(&server.id)
            .is_some_and(|at| now.saturating_sub(*at) < FAILOVER_COOLDOWN_MS);
        if !cooling {
            return false;
        }
    }
    any
}

/// Re-reads the subscription that owns the active server, so a renamed or
/// moved endpoint can still be found. Returns `true` when the caller should
/// retry the rotation — that includes the second pass over servers the refresh
/// brought or changed: their failure marks (and with them the cooldown) are
/// dropped, otherwise the rotation would keep skipping links that have just
/// been replaced.
async fn refresh_before_giving_up(
    inner: &Arc<Mutex<Inner>>,
    ctx: &egui::Context,
    run_id: u64,
) -> bool {
    let (sub_id, before) = {
        let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.run_id != run_id || guard.status != ConnStatus::Connected {
            return false;
        }
        if !guard.config.settings.auto_update_subscriptions {
            return false;
        }
        if guard
            .failover_refresh_at
            .is_some_and(|at| at.elapsed() < FAILOVER_REFRESH_MIN_GAP)
        {
            return false;
        }
        let sub_id = guard
            .config
            .active_server_id
            .as_deref()
            .and_then(|id| guard.config.server(id))
            .and_then(|server| server.subscription_id.clone());
        let sub_id = match sub_id {
            Some(id)
                if guard
                    .config
                    .subscriptions
                    .iter()
                    .any(|sub| sub.id == id && sub.auto_update) =>
            {
                id
            }
            _ => return false,
        };
        let before: HashMap<String, String> = guard
            .config
            .servers
            .iter()
            .filter(|server| server.subscription_id.as_deref() == Some(sub_id.as_str()))
            .map(|server| (server.id.clone(), server_key(server)))
            .collect();
        // Claim the attempt before the network call: the watchdog may fire
        // again while the fetch is in flight, and a second download helps
        // nobody.
        guard.failover_refresh_at = Some(Instant::now());
        (sub_id, before)
    };
    push_log(
        inner,
        ctx,
        "app",
        Some("info"),
        "Запасных узлов нет — перечитываю подписку".to_string(),
    );
    ctx.request_repaint();
    if let Err(error) = refresh_subscription_inner(inner, ctx, &sub_id).await {
        push_log(
            inner,
            ctx,
            "app",
            Some("warn"),
            format!("Подписка не обновилась: {error}"),
        );
        return false;
    }
    // Second pass: everything the provider added or changed becomes eligible
    // again. Servers that came back byte-identical keep their cooldown — a
    // provider-wide DPI block must not turn into a rotate-every-refresh loop.
    let revived = {
        let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
        let changed = changed_servers(&before, &guard.config.servers, &sub_id);
        let mut revived = Vec::new();
        for (id, label) in changed {
            if guard.failover_failures.remove(&id).is_some() {
                revived.push(label);
            }
        }
        guard.touch();
        revived
    };
    if !revived.is_empty() {
        push_log(
            inner,
            ctx,
            "app",
            Some("info"),
            format!(
                "Подписка обновилась — пробую заново: {}",
                revived.join(", ")
            ),
        );
    }
    ctx.request_repaint();
    true
}

/// Servers of `sub_id` that are new or whose endpoint changed since `before`
/// (id → endpoint key). A refreshed link deserves another probe round even if
/// the same id failed a minute ago; an identical one must keep its cooldown.
fn changed_servers(
    before: &HashMap<String, String>,
    servers: &[Server],
    sub_id: &str,
) -> Vec<(String, String)> {
    servers
        .iter()
        .filter(|server| server.subscription_id.as_deref() == Some(sub_id))
        .filter(|server| {
            before
                .get(&server.id)
                .is_none_or(|key| key != &server_key(server))
        })
        .map(|server| (server.id.clone(), endpoint_label(server)))
        .collect()
}

async fn failover_step(
    inner: &Arc<Mutex<Inner>>,
    ctx: &egui::Context,
    run_id: u64,
    probe_error: &str,
    verdict: HealthVerdict,
) -> FailoverStep {
    let message = {
        let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.run_id != run_id || guard.status != ConnStatus::Connected {
            return FailoverStep::Idle;
        }
        if guard.busy.contains("connection") || !guard.config.settings.auto_failover {
            return FailoverStep::Idle;
        }
        // One switch per run is not enough, but switching every few seconds
        // during a provider-wide outage only restarts the core in a loop.
        if guard
            .last_failover_at
            .is_some_and(|at| at.elapsed() < failover_min_gap(verdict))
        {
            return FailoverStep::Idle;
        }
        let Some(current_id) = guard.config.active_server_id.clone() else {
            return FailoverStep::Idle;
        };
        let current = guard
            .config
            .server(&current_id)
            .map(endpoint_label)
            .unwrap_or_else(|| current_id.clone());
        let now = now_ms();
        guard.failover_failures.insert(current_id.clone(), now);
        let next = next_server(
            &guard.config.servers,
            &current_id,
            &guard.failover_failures,
            now,
            FAILOVER_COOLDOWN_MS,
        )
        .map(|server| (server.id.clone(), endpoint_label(server)));
        let Some((next_id, next_name)) = next else {
            drop(guard);
            return FailoverStep::NoCandidate {
                current,
                why: match verdict {
                    HealthVerdict::NodeDown => "не отвечает",
                    HealthVerdict::PathDegraded => "доступен, но трафик не идёт",
                    HealthVerdict::PathUnknown => "не пропускает трафик",
                },
            };
        };
        guard.config.active_server_id = Some(next_id);
        if let Err(error) = guard.persist() {
            guard.config.active_server_id = Some(current_id);
            drop(guard);
            push_log(inner, ctx, "app", Some("error"), error.clone());
            push_toast(inner, ctx, error, ToastKind::Error);
            return FailoverStep::Idle;
        }
        guard.status = ConnStatus::Connecting;
        guard.error = None;
        guard.warning = None;
        guard.last_failover_at = Some(Instant::now());
        guard.busy.insert("connection".to_string());
        guard.touch();
        match verdict {
            HealthVerdict::NodeDown => {
                format!("Узел «{current}» не отвечает — переключаюсь на «{next_name}»")
            }
            HealthVerdict::PathDegraded => format!(
                "Узел «{current}» доступен, но трафик через него не идёт — переключаюсь на «{next_name}»"
            ),
            HealthVerdict::PathUnknown => format!(
                "Узел «{current}» не пропускает трафик — переключаюсь на «{next_name}»"
            ),
        }
    };
    ctx.request_repaint();
    push_log(
        inner,
        ctx,
        "app",
        Some("warn"),
        format!("{message} ({probe_error})"),
    );
    push_toast(inner, ctx, &message, ToastKind::Warn);
    // Prefer flipping the selector in the running core: no local port drop,
    // no TUN re-create, and the current watchdog can keep running.
    if let Some(result) = try_hot_switch(inner, ctx).await {
        match result {
            Ok(ConnectOutcome::Healthy) => {}
            Ok(ConnectOutcome::Degraded(message)) => {
                push_toast(inner, ctx, message, ToastKind::Warn);
            }
            Err(error) => {
                push_log(inner, ctx, "app", Some("error"), error.clone());
                push_toast(inner, ctx, error, ToastKind::Error);
            }
        }
        clear_busy(inner, ctx, "connection");
        return FailoverStep::Switched;
    }
    match connect_core(inner, ctx).await {
        Ok(ConnectOutcome::Healthy) => {}
        Ok(ConnectOutcome::Degraded(message)) => {
            push_toast(inner, ctx, message, ToastKind::Warn);
        }
        Err(error) => {
            push_log(inner, ctx, "app", Some("error"), error.clone());
            push_toast(inner, ctx, error, ToastKind::Error);
        }
    }
    clear_busy(inner, ctx, "connection");
    FailoverStep::Switched
}

fn recent_tun_conflict(logs: &VecDeque<LogEntry>) -> bool {
    logs.iter().rev().take(16).any(|entry| {
        entry.source == "core"
            && (entry.line.contains("configure tun interface")
                || entry.line.contains("create adapter"))
    })
}

fn unexpected_exit_message(code: &str, logs: &VecDeque<LogEntry>) -> String {
    if recent_tun_conflict(logs) {
        format!(
            "Ядро завершилось с кодом {code}: не удалось создать TUN-адаптер. \
             Чаще всего это не другая VPN-программа, а зависшее Wintun-устройство \
             от прошлого запуска. Приложение пытается очистить его; если ошибка \
             повторяется — запустите reset-tun.bat или перезагрузите компьютер."
        )
    } else {
        format!("Ядро неожиданно завершилось (код {code}). Проверьте логи.")
    }
}

fn spawn_monitor(inner: Arc<Mutex<Inner>>, ctx: egui::Context, run_id: u64) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(400)).await;
            let result = {
                let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
                if guard.run_id != run_id {
                    return;
                }
                let Some(child) = guard.child.as_mut() else {
                    return;
                };
                child.try_wait()
            };
            match result {
                Ok(Some(status)) => {
                    let code = status
                        .code()
                        .map(|code| code.to_string())
                        .unwrap_or_else(|| "неизвестен".into());
                    let (proxy_set, message, runtime_dir) = {
                        let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
                        guard.child = None;
                        guard.pid = None;
                        guard.connected_at = None;
                        guard.connected_server_id = None;
                        guard.checking = false;
                        guard.active_core = None;
                        guard.status = ConnStatus::Error;
                        let message = unexpected_exit_message(&code, guard.logs.entries());
                        guard.error = Some(message.clone());
                        guard.warning = None;
                        let proxy = guard.proxy_set;
                        guard.proxy_set = false;
                        guard.touch();
                        (proxy, message, guard.data_dir.join("runtime"))
                    };
                    clear_runtime_configs(&runtime_dir, None);
                    if proxy_set {
                        let _ = sysproxy::disable();
                    }
                    push_log(&inner, &ctx, "app", Some("error"), message);
                    ctx.request_repaint();
                    return;
                }
                Ok(None) => {}
                Err(error) => {
                    push_log(
                        &inner,
                        &ctx,
                        "app",
                        Some("warn"),
                        format!("Не удалось проверить состояние ядра: {error}"),
                    );
                }
            }
        }
    });
}

fn write_runtime_config(
    guard: &Inner,
    core: CoreKind,
    value: &serde_json::Value,
) -> Result<PathBuf, String> {
    let runtime_dir = guard.data_dir.join("runtime");
    ensure_private_dir(&runtime_dir)
        .map_err(|error| format!("не удалось создать {}: {error}", runtime_dir.display()))?;
    let name = match core {
        CoreKind::Singbox => "singbox.json",
        CoreKind::Xray => "xray.json",
        CoreKind::Protogrid => "protogrid.json",
        CoreKind::ProtogridLite => "protogrid-lite.json",
    };
    // Runtime configs mirror every credential. Old cores must not keep a copy
    // of a server the user has since deleted.
    clear_runtime_configs(&runtime_dir, Some(name));
    let file = runtime_dir.join(name);
    let text = serde_json::to_string_pretty(value)
        .map_err(|error| format!("не удалось сериализовать конфиг: {error}"))?;
    write_private_file(&file, text.as_bytes())
        .map_err(|error| format!("не удалось записать {}: {error}", file.display()))?;
    Ok(file)
}

/// Switch to the selected server inside the already running core. Returns
/// `None` when a hot switch is impossible, in which case the caller must do a
/// full stop/start.
async fn try_hot_switch(
    inner: &Arc<Mutex<Inner>>,
    ctx: &egui::Context,
) -> Option<Result<ConnectOutcome, String>> {
    let (target_id, target_name, http_port, api_port, secret, test_url) = {
        let guard = inner.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.config.settings.core.is_singbox_like()
            || guard.config.settings.auto_select
            || guard.pid.is_none()
        {
            return None;
        }
        let target_id = guard.config.active_server_id.clone()?;
        if guard.connected_server_id.as_deref() == Some(target_id.as_str()) {
            return None;
        }
        let server = guard.config.server(&target_id)?;
        (
            target_id,
            endpoint_label(server),
            guard.config.settings.effective_http_port(),
            guard.config.settings.clash_api_port,
            guard.config.settings.clash_api_secret.clone(),
            guard.config.settings.test_url.clone(),
        )
    };
    {
        let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.checking = true;
        guard.error = None;
        guard.warning = None;
        guard.touch();
    }
    ctx.request_repaint();
    push_log(
        inner,
        ctx,
        "app",
        Some("info"),
        format!("Переключаю выход на «{target_name}»"),
    );

    if let Err(error) = ping::clash_select(api_port, &secret, &target_id).await {
        {
            let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.checking = false;
            guard.touch();
        }
        push_log(
            inner,
            ctx,
            "app",
            Some("warn"),
            format!("Быстрое переключение недоступно ({error}) — перезапускаю ядро"),
        );
        return None;
    }
    // The old sockets keep the old exit IP until they are closed.
    let _ = ping::clash_close_connections(api_port, &secret).await;
    {
        let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.connected_server_id = Some(target_id.clone());
        guard.status = ConnStatus::Connected;
        guard.touch();
    }
    ctx.request_repaint();

    let health = ping::http_proxy_probe(http_port, &test_url, HEALTH_CHECK_TIMEOUT_MS).await;
    let degraded = {
        let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.checking = false;
        let degraded = match health {
            Ok(_) => {
                guard.warning = None;
                guard.failover_failures.remove(&target_id);
                None
            }
            Err(error) => {
                let message = health_warning(HealthVerdict::PathUnknown, &target_name, &error);
                guard.warning = Some(message.clone());
                Some(message)
            }
        };
        guard.touch();
        degraded
    };
    match degraded {
        Some(message) => {
            push_log(inner, ctx, "app", Some("warn"), message.clone());
            ctx.request_repaint();
            Some(Ok(ConnectOutcome::Degraded(message)))
        }
        None => {
            push_log(
                inner,
                ctx,
                "app",
                Some("info"),
                format!("Переключено: {target_name}"),
            );
            let info_inner = inner.clone();
            let info_ctx = ctx.clone();
            let info_id = target_id.clone();
            tokio::spawn(async move {
                refresh_exit_info(&info_inner, &info_ctx, &info_id).await;
            });
            ctx.request_repaint();
            Some(Ok(ConnectOutcome::Healthy))
        }
    }
}

/// Preferred connect path: hot switch when the core is already running, full
/// restart otherwise.
async fn switch_or_connect(
    inner: &Arc<Mutex<Inner>>,
    ctx: &egui::Context,
) -> Result<ConnectOutcome, String> {
    if let Some(result) = try_hot_switch(inner, ctx).await {
        return result;
    }
    {
        let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.status = ConnStatus::Connecting;
        guard.checking = false;
        guard.error = None;
        guard.warning = None;
        guard.touch();
    }
    connect_core(inner, ctx).await
}

async fn connect_core(
    inner: &Arc<Mutex<Inner>>,
    ctx: &egui::Context,
) -> Result<ConnectOutcome, String> {
    stop_core(inner, ctx, true).await;
    let (mut config, data_dir, tun_suspended) = {
        let guard = inner.lock().unwrap_or_else(|e| e.into_inner());
        (
            guard.config.clone(),
            guard.data_dir.clone(),
            guard.tun_suspended,
        )
    };
    if tun_suspended && config.settings.tun_enabled {
        // This run has no elevation: start with the system proxy/local ports
        // and disable process rules, exactly as if TUN were switched off.
        config.settings.tun_enabled = false;
        config.enforce_tun_process_rules();
        push_log(
            inner,
            ctx,
            "app",
            Some("warn"),
            "TUN временно выключен: нет прав администратора, правила по процессам не применяются",
        );
    }
    let settings = config.settings.clone();
    let active_id = match config.active_server_id.clone() {
        Some(id) => id,
        None => return Err(set_error(inner, ctx, "Сначала выберите сервер".into())),
    };
    if settings.tun_enabled && !settings.core.is_singbox_like() {
        return Err(set_error(
            inner,
            ctx,
            "TUN-режим поддерживается только ядром sing-box".into(),
        ));
    }
    if settings.tun_enabled && !is_elevated() {
        return Err(set_error(
            inner,
            ctx,
            "TUN-режим требует прав администратора — запустите ProtoGrid от имени администратора"
                .into(),
        ));
    }
    // Wintun keeps a device node after an unclean core exit. It may not show
    // up in the adapter list at all, but it still blocks `create adapter` with
    // "Cannot create a file when that file already exists". Remove our stale
    // device before every TUN start. Do not refuse to start just because the
    // old interface is still listed: Windows can keep a dead entry for a long
    // time, while the core is often able to open it.
    #[cfg(target_os = "windows")]
    if settings.tun_enabled {
        if tun_adapter_exists(singbox::TUN_INTERFACE_NAME) {
            push_log(
                inner,
                ctx,
                "app",
                Some("warn"),
                format!(
                    "Старый TUN-адаптер {} ещё виден — очищаю перед запуском",
                    singbox::TUN_INTERFACE_NAME
                ),
            );
        }
        let _ = reset_wintun_devices(singbox::TUN_INTERFACE_NAME);
        // Best effort only: a stale interface entry is not a reason to abort.
        let _ = wait_for_tun_adapter_gone_for(singbox::TUN_INTERFACE_NAME, Duration::from_secs(2))
            .await;
    }
    let cached = {
        let guard = inner.lock().unwrap_or_else(|e| e.into_inner());
        match settings.core {
            CoreKind::Singbox => guard.core_singbox.clone(),
            CoreKind::Xray => guard.core_xray.clone(),
            CoreKind::Protogrid => guard.core_protogrid.clone(),
            CoreKind::ProtogridLite => guard.core_protogrid_lite.clone(),
        }
    };
    let info = match cached {
        Some(info) if info.found && info.compatible => info,
        _ => installer::detect(settings.core, &settings, &data_dir).await,
    };
    if !info.found {
        return Err(set_error(
            inner,
            ctx,
            info.error
                .clone()
                .unwrap_or_else(|| "ядро не найдено".into()),
        ));
    }
    if !info.compatible {
        return Err(set_error(
            inner,
            ctx,
            info.error
                .clone()
                .unwrap_or_else(|| "версия ядра не поддерживается".into()),
        ));
    }
    let core_path = info
        .path
        .clone()
        .ok_or_else(|| "нет пути к ядру".to_string())?;

    let ruleset_dir = data_dir.join("rulesets");
    let seeded = seed_bundled_rulesets(&data_dir);
    if !seeded.is_empty() {
        push_log(
            inner,
            ctx,
            "app",
            Some("info"),
            format!("Зашито базовых GeoIP/GeoSite: {}", seeded.len()),
        );
    }
    if settings.core.is_singbox_like() {
        let sources = ruleset::sources(&config.rules);
        if !sources.is_empty() {
            // Наши наборы отдаются только по id подписки (иначе 404).
            let sub_id = config
                .subscriptions
                .iter()
                .find_map(|sub| ruleset::sub_id_from_url(&sub.url));
            // Наши наборы качаются только через туннель, а на старте его ещё
            // нет: работает вшитая копия, свежую докачает монитор после подключения.
            let prepared = ruleset::prepare(
                &sources,
                &ruleset_dir,
                Duration::from_secs(7 * 24 * 3600),
                sub_id.as_deref(),
                None,
            )
            .await;
            for error in &prepared.errors {
                push_log(
                    inner,
                    ctx,
                    "app",
                    Some("warn"),
                    format!("База правил: {error}"),
                );
            }
            if prepared.downloaded > 0 {
                push_log(
                    inner,
                    ctx,
                    "app",
                    Some("info"),
                    format!("Обновлено баз GeoIP/GeoSite: {}", prepared.downloaded),
                );
            }
        }
    }

    let value = match settings.core {
        CoreKind::Singbox | CoreKind::Protogrid | CoreKind::ProtogridLite => {
            singbox::build_config_with_capabilities(
                &config.servers,
                &active_id,
                &settings,
                &config.rules,
                info.version.as_deref(),
                Some(ruleset_dir.as_path()),
                CoreCapabilities {
                    xhttp: info.supports_xhttp(),
                    kcp: info.supports_kcp(),
                    xdrive: info.supports_xdrive(),
                    mldsa65: info.supports_mldsa65(),
                    masque: info.supports_masque(),
                    noise: info.supports_noise(),
                    openvpn: info.supports_openvpn(),
                    vless_only: settings.core == CoreKind::ProtogridLite,
                    hysteria2: info.supports_hysteria2(),
                    dns_fallback: info.supports_dns_fallback(),
                },
            )
        }
        CoreKind::Xray => xray::build_config(&config.servers, &active_id, &settings, &config.rules),
    }
    .map_err(|error| set_error(inner, ctx, error))?;

    let config_file = {
        let guard = inner.lock().unwrap_or_else(|e| e.into_inner());
        write_runtime_config(&guard, settings.core, &value)
    }
    .map_err(|error| set_error(inner, ctx, error))?;

    let run_id = {
        let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.run_id = guard.run_id.wrapping_add(1);
        guard.status = ConnStatus::Connecting;
        guard.error = None;
        guard.warning = None;
        guard.active_core = Some(settings.core);
        guard.pid = None;
        guard.connected_at = None;
        guard.reset_traffic();
        guard.touch();
        guard.run_id
    };
    ctx.request_repaint();
    let active_name = config
        .server(&active_id)
        .map(endpoint_label)
        .unwrap_or_default();
    push_log(
        inner,
        ctx,
        "app",
        Some("info"),
        format!(
            "Запуск {} {} · {}",
            settings.core.name(),
            info.version.clone().unwrap_or_default(),
            active_name
        ),
    );

    let mut command = Command::new(&core_path);
    command
        .arg("run")
        .arg("-c")
        .arg(&config_file)
        .current_dir(config_file.parent().unwrap_or(Path::new(".")))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    // Remove a marker left by a crash; otherwise the new core would exit as
    // soon as it starts.
    let shutdown_marker = config_file
        .parent()
        .unwrap_or(Path::new("."))
        .join("shutdown");
    let _ = std::fs::remove_file(&shutdown_marker);
    if matches!(settings.core, CoreKind::Protogrid | CoreKind::ProtogridLite) {
        command.env("PROTOGRID_SHUTDOWN_FILE", &shutdown_marker);
    }
    if settings.core == CoreKind::Xray {
        if let Some(parent) = Path::new(&core_path).parent() {
            command.env("XRAY_LOCATION_ASSET", parent);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.as_std_mut().creation_flags(0x08000000);
    }

    let mut child = command.spawn().map_err(|error| {
        let runtime_dir = inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .data_dir
            .join("runtime");
        clear_runtime_configs(&runtime_dir, None);
        set_error(inner, ctx, format!("Не удалось запустить ядро: {error}"))
    })?;
    let pid = child.id();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    {
        let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(target_os = "windows")]
        {
            if guard.job.is_none() {
                guard.job = create_core_job();
            }
            if let (Some(job), Some(handle)) = (guard.job.as_ref(), child.raw_handle()) {
                let _ = assign_core_to_job(job, handle);
            }
        }
        guard.child = Some(child);
        guard.pid = pid;
        guard.touch();
    }
    if let Some(stdout) = stdout {
        spawn_log_reader(inner.clone(), ctx.clone(), run_id, stdout);
    }
    if let Some(stderr) = stderr {
        spawn_log_reader(inner.clone(), ctx.clone(), run_id, stderr);
    }
    spawn_monitor(inner.clone(), ctx.clone(), run_id);

    let port = settings.effective_http_port();
    let deadline = Instant::now() + Duration::from_secs(12);
    let mut ready = false;
    while Instant::now() < deadline {
        let exited = {
            let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
            match guard.child.as_mut() {
                Some(child) => matches!(child.try_wait(), Ok(Some(_))),
                None => true,
            }
        };
        if exited {
            tokio::time::sleep(Duration::from_millis(180)).await;
            stop_core(inner, ctx, true).await;
            let tun_conflict = {
                let guard = inner.lock().unwrap_or_else(|e| e.into_inner());
                recent_tun_conflict(guard.logs.entries())
            };
            if tun_conflict {
                return Err(set_error(
                    inner,
                    ctx,
                    "Не удалось создать TUN-адаптер. Обычно это не другая VPN-программа, \
                     а зависшее Wintun-устройство от прошлого запуска. Приложение уже \
                     очищает его; если ошибка повторяется — запустите reset-tun.bat \
                     или перезагрузите компьютер."
                        .into(),
                ));
            }
            return Err(set_error(
                inner,
                ctx,
                format!(
                    "Ядро {} не смогло запуститься. Подробности — в логах.",
                    settings.core.name()
                ),
            ));
        }
        if TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
    if !ready {
        stop_core(inner, ctx, true).await;
        return Err(set_error(
            inner,
            ctx,
            format!("Не удалось дождаться запуска ядра на порту {port}. Порт занят?"),
        ));
    }

    let mut warning = None;
    let mut proxy_set = false;
    if settings.system_proxy {
        match sysproxy::enable(
            settings.effective_http_port(),
            settings.effective_socks_port(),
        ) {
            Ok(()) => proxy_set = true,
            Err(error) => warning = Some(format!("Не удалось включить системный прокси: {error}")),
        }
    }
    {
        let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.status = ConnStatus::Connected;
        guard.connected_at = Some(now_ms());
        guard.connected_server_id = Some(active_id.clone());
        guard.checking = true;
        guard.pid = pid;
        guard.error = None;
        guard.warning = warning;
        guard.proxy_set = proxy_set;
        guard.reset_traffic();
        guard.touch();
    }

    // A listening local port only proves that the core started. The provider
    // can accept the TCP handshake and then drop TLS, so verify real traffic
    // through the node before reporting a healthy connection.
    let health = ping::http_proxy_probe(
        settings.effective_http_port(),
        &settings.test_url,
        HEALTH_CHECK_TIMEOUT_MS,
    )
    .await;
    let health_error = health.err();
    // The probe cannot tell a dead endpoint from a blocked path. Check the
    // endpoint directly so the journal and the UI name the real state.
    let verdict = match (&health_error, config.server(&active_id)) {
        (Some(_), Some(server)) => Some(health_verdict(
            node_reachability(server, settings.tun_active()).await,
        )),
        (Some(_), None) => Some(HealthVerdict::PathUnknown),
        (None, _) => None,
    };
    let degraded = {
        let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
        // The core can exit, or a newer run can replace this one, while the
        // probe is in flight. In that case the result says nothing about the
        // current state and must not be attached to it.
        if guard.run_id != run_id {
            return Ok(ConnectOutcome::Healthy);
        }
        if guard.status != ConnStatus::Connected {
            return Err(guard
                .error
                .clone()
                .unwrap_or_else(|| "Соединение прервано".to_string()));
        }
        guard.checking = false;
        match (&health_error, verdict) {
            (Some(error), Some(verdict)) => {
                let message = health_warning(verdict, &active_name, error);
                guard.warning = Some(message.clone());
                guard.touch();
                Some((message, verdict))
            }
            _ => {
                guard.failover_failures.remove(&active_id);
                None
            }
        }
    };
    match &degraded {
        Some((message, verdict)) => {
            let suffix = match verdict {
                HealthVerdict::NodeDown => "",
                HealthVerdict::PathDegraded | HealthVerdict::PathUnknown => {
                    ". Статус: подключено, но трафик не идёт"
                }
            };
            push_log(
                inner,
                ctx,
                "app",
                Some("warn"),
                format!("{message}{suffix}"),
            )
        }
        None => push_log(
            inner,
            ctx,
            "app",
            Some("info"),
            format!("Подключено: {active_name}"),
        ),
    }
    spawn_traffic_monitor(inner.clone(), ctx.clone(), run_id);
    spawn_health_watchdog(
        inner.clone(),
        ctx.clone(),
        run_id,
        u32::from(degraded.is_some()),
    );
    {
        let info_inner = inner.clone();
        let info_ctx = ctx.clone();
        let info_id = active_id.clone();
        tokio::spawn(async move {
            refresh_exit_info(&info_inner, &info_ctx, &info_id).await;
        });
        spawn_exit_info_monitor(inner.clone(), ctx.clone(), run_id);
    }
    ctx.request_repaint();
    match degraded {
        Some((message, _)) => Ok(ConnectOutcome::Degraded(message)),
        None => Ok(ConnectOutcome::Healthy),
    }
}

struct PingSample {
    id: String,
    /// Direct TCP RTT, DNS excluded.
    rtt: Option<u32>,
    /// Why the RTT probe returned nothing.
    rtt_error: Option<String>,
    /// HTTP TTFB through the node (proxy or Clash API).
    delay: Option<u32>,
    /// Why the TTFB probe returned nothing.
    delay_error: Option<String>,
}

/// Stores both metrics and their failure reasons for one server. Keeping the
/// reason next to the value is what lets the empty "—" cell explain itself.
fn apply_ping_sample(guard: &mut Inner, sample: PingSample) {
    let id = sample.id;
    match sample.rtt {
        Some(value) => {
            guard.rtts.insert(id.clone(), Some(value));
            guard.rtt_errors.remove(&id);
        }
        None => {
            guard.rtts.insert(id.clone(), None);
            match sample.rtt_error {
                Some(error) => {
                    guard.rtt_errors.insert(id.clone(), error);
                }
                None => {
                    guard.rtt_errors.remove(&id);
                }
            }
        }
    }
    match sample.delay {
        Some(value) => {
            guard.pings.insert(id.clone(), Some(value));
            guard.ping_errors.remove(&id);
        }
        None => {
            guard.pings.insert(id.clone(), None);
            match sample.delay_error {
                Some(error) => {
                    guard.ping_errors.insert(id.clone(), error);
                }
                None => {
                    guard.ping_errors.remove(&id);
                }
            }
        }
    }
    guard.loading_pings.remove(&id);
    guard.touch();
}

async fn ping_one(
    server: Server,
    settings: &Settings,
    active_id: Option<&str>,
    connected: bool,
    tun_active: bool,
) -> PingSample {
    let id = server.id.clone();
    let is_active = active_id == Some(id.as_str());
    // With TUN up, a plain connect() is answered by the local sing-box stack
    // before the remote dial even starts, so it would report ~0-1 ms for every
    // server. Better no value than a fake one.
    let rtt_allowed = !(connected && tun_active);
    let rtt = async {
        if !rtt_allowed {
            return Err(
                "TUN включён: прямой connect() перехватывает локальный стек ядра, \
                 поэтому RTT не измеряется. Смотрите TTFB через узел."
                    .to_string(),
            );
        }
        ping::tcp_rtt(&server, 3000).await
    };
    let delay = async {
        if !connected {
            return Err("Нужно подключение: TTFB измеряется через узел.".to_string());
        }
        let mut value = None;
        let mut last_error = None;
        if is_active {
            match ping::http_proxy_ttfb(settings.effective_http_port(), &settings.test_url, 7000)
                .await
            {
                Ok(delay) => value = Some(delay),
                Err(error) => last_error = Some(format!("локальный прокси: {error}")),
            }
        }
        if value.is_none() && settings.core.is_singbox_like() {
            match ping::clash_delay(
                settings.clash_api_port,
                &settings.clash_api_secret,
                &id,
                &settings.test_url,
                5000,
            )
            .await
            {
                Ok(delay) => value = Some(delay),
                Err(error) => last_error = Some(format!("Clash API: {error}")),
            }
        }
        match value {
            Some(value) => Ok(value),
            None => Err(last_error.unwrap_or_else(|| {
                if is_active {
                    "TTFB не измерился: локальный прокси и Clash API не ответили.".to_string()
                } else {
                    "TTFB для неактивного узла доступен только через Clash API \
                     (sing-box/ProtoGrid)."
                        .to_string()
                }
            })),
        }
    };
    let (rtt, delay) = tokio::join!(rtt, delay);
    let (rtt, rtt_error) = match rtt {
        Ok(value) => (Some(value), None),
        Err(error) => (None, Some(error)),
    };
    let (delay, delay_error) = match delay {
        Ok(value) => (Some(value), None),
        Err(error) => (None, Some(error)),
    };
    PingSample {
        id,
        rtt,
        rtt_error,
        delay,
        delay_error,
    }
}

/// Subscription refreshes also touch display-only fields (traffic counters in
/// the name, resolved country). Only a change of the actual connection
/// parameters requires regenerating the running core config.
fn without_display_fields(mut server: Server) -> Server {
    server.name.clear();
    server.country.clear();
    server.exit_country.clear();
    server.exit_ip.clear();
    server
}

/// True when the connection parameters of one server changed. Name, country
/// and the measured exit are display-only and must not drop a live tunnel.
fn server_connection_changed(before: &Server, after: &Server) -> bool {
    without_display_fields(before.clone()) != without_display_fields(after.clone())
}

fn core_config_changed(before: &[Server], after: &[Server]) -> bool {
    fn relevant(servers: &[Server]) -> Vec<Server> {
        let mut list: Vec<Server> = servers
            .iter()
            .cloned()
            .map(without_display_fields)
            .collect();
        list.sort_by(|a, b| a.id.cmp(&b.id));
        list
    }
    relevant(before) != relevant(after)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_revives_only_new_or_changed_servers() {
        // Before the refresh: two saved links, both already marked as failed.
        let mut same = Server {
            id: "same".into(),
            subscription_id: Some("sub".into()),
            ..Default::default()
        };
        same.address = "83.141.85.207".into();
        let mut moved = Server {
            id: "moved".into(),
            subscription_id: Some("sub".into()),
            ..Default::default()
        };
        moved.address = "89.108.79.5".into();
        let mut before = HashMap::new();
        before.insert(same.id.clone(), server_key(&same));
        before.insert(moved.id.clone(), server_key(&moved));

        // The provider moved "moved" to another host and added "fresh".
        let mut moved_after = moved.clone();
        moved_after.address = "2.56.122.100".into();
        let fresh = Server {
            id: "fresh".into(),
            subscription_id: Some("sub".into()),
            address: "45.89.111.143".into(),
            ..Default::default()
        };
        // A server of another subscription must never be revived here.
        let foreign = Server {
            id: "foreign".into(),
            subscription_id: Some("other".into()),
            ..Default::default()
        };

        let servers = vec![same, moved_after, fresh, foreign];
        let revived: Vec<String> = changed_servers(&before, &servers, "sub")
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(revived, vec!["moved".to_string(), "fresh".to_string()]);
        // The unchanged link keeps its failure mark, so a provider-wide block
        // does not become a rotate-every-refresh loop.
        assert!(!revived.contains(&"same".to_string()));
    }

    #[test]
    fn route_split_always_matches_the_real_delta() {
        let cases = [
            (0, 0, 0, 0, 0, 0, 1.0),
            (1000, 500, 100, 50, 100, 50, 1.0),
            (12_345, 67_890, 111, 222, 333, 444, 0.0),
            (7, 3, 0, 0, 1, 0, 0.37),
        ];
        for (delta_down, delta_up, proxy_down, proxy_up, direct_down, direct_up, fallback) in cases
        {
            let (p_down, p_up, d_down, d_up) = split_route_bytes(
                delta_down,
                delta_up,
                proxy_down,
                proxy_up,
                direct_down,
                direct_up,
                fallback,
            );
            assert_eq!(p_down + d_down, delta_down);
            assert_eq!(p_up + d_up, delta_up);
        }
    }

    #[test]
    fn route_split_uses_connection_ratio() {
        assert_eq!(
            split_route_bytes(1000, 500, 100, 50, 100, 50, 0.0),
            (500, 250, 500, 250)
        );
    }

    #[test]
    fn server_connection_change_ignores_display_fields() {
        let before = Server {
            id: "one".into(),
            name: "vless 13.71GB".into(),
            country: "DE".into(),
            exit_country: "DE".into(),
            exit_ip: "203.0.113.1".into(),
            ..Server::default()
        };
        let after = Server {
            name: "vless 14.02GB".into(),
            country: "NL".into(),
            exit_country: "SE".into(),
            exit_ip: "203.0.113.2".into(),
            ..before.clone()
        };
        assert!(!server_connection_changed(&before, &after));
        let moved = Server {
            port: before.port + 1,
            ..after
        };
        assert!(server_connection_changed(&before, &moved));
    }

    #[test]
    fn core_config_change_ignores_display_only_fields() {
        let before = Server {
            id: "one".into(),
            name: "vless 13.71GB".into(),
            country: "DE".into(),
            ..Server::default()
        };
        let after = Server {
            name: "vless 14.02GB".into(),
            country: "NL".into(),
            ..before.clone()
        };
        assert!(!core_config_changed(&[before], &[after]));
    }

    #[test]
    fn core_config_change_detects_connection_parameters() {
        let before = Server::default();
        let other_port = Server {
            port: before.port + 1,
            ..before.clone()
        };
        assert!(core_config_changed(&[before.clone()], &[other_port]));
        let other_address = Server {
            address: "203.0.113.10".into(),
            ..before.clone()
        };
        assert!(core_config_changed(&[before], &[other_address]));
    }

    #[test]
    fn strips_singbox_prefix() {
        assert_eq!(
            strip_core_prefix("+0300 2026-11-26 02:49:22 INFO inbound/mixed: started"),
            "inbound/mixed: started"
        );
        assert_eq!(
            strip_core_prefix("2026-11-26 02:49:22 WARN something"),
            "something"
        );
    }

    #[test]
    fn strips_xray_prefix() {
        assert_eq!(
            strip_core_prefix("2026/11/25 21:53:24.109739 [Info] infra/conf: reading"),
            "infra/conf: reading"
        );
    }

    #[test]
    fn keeps_plain_core_lines() {
        assert_eq!(strip_core_prefix("FATAL boom"), "FATAL boom");
        assert_eq!(strip_core_prefix("hello"), "hello");
    }

    #[test]
    fn explains_tun_adapter_conflict() {
        let mut logs = VecDeque::new();
        logs.push_back(LogEntry {
            ts: 0,
            source: "core".into(),
            level: "error".into(),
            line: "FATAL start inbound/tun[tun-in]: configure tun interface: create adapter: \
                   Cannot create a file when that file already exists"
                .into(),
            channel: LogChannel::System,
        });
        assert!(unexpected_exit_message("1", &logs).contains("TUN-адаптер"));
        assert_eq!(
            unexpected_exit_message("2", &VecDeque::new()),
            "Ядро неожиданно завершилось (код 2). Проверьте логи."
        );
    }

    #[test]
    fn detects_log_channels() {
        assert_eq!(
            detect_log_channel("[1 0ms] outbound/vless[abc]: outbound connection to x:443"),
            LogChannel::Proxy
        );
        assert_eq!(
            detect_log_channel("[2 1ms] outbound/direct[direct]: outbound connection to x:443"),
            LogChannel::Direct
        );
        assert_eq!(
            detect_log_channel("[3 0ms] outbound/block[block]: outbound connection to x:443"),
            LogChannel::Block
        );
        assert_eq!(
            detect_log_channel("inbound/tun[tun-in]: inbound connection to x:443"),
            LogChannel::Tun
        );
        assert_eq!(
            detect_log_channel("inbound/mixed[mixed-in]: inbound connection to x:443"),
            LogChannel::Inbound
        );
        assert_eq!(
            detect_log_channel("inbound/mixed[mixed-in]: started"),
            LogChannel::System
        );
        assert_eq!(
            detect_log_channel("dns: cached A example.com"),
            LogChannel::Dns
        );
        assert_eq!(
            detect_log_channel("[7 0ms] dns: lookup succeeded for example.com"),
            LogChannel::Dns
        );
        assert_eq!(
            detect_log_channel("router: found process path: C:\\chrome.exe"),
            LogChannel::Process
        );
        assert_eq!(detect_log_channel("sing-box started"), LogChannel::System);
    }

    #[test]
    fn geo_failure_cache_expires() {
        let now = 1_000_000;
        let mut failures = HashMap::new();
        failures.insert(geo::cache_key("Example.COM"), now - 60);
        assert!(geo_failure_is_fresh(&failures, "example.com", now));
        assert!(!geo_failure_is_fresh(
            &failures,
            "example.com",
            now + geo::NEGATIVE_TTL_SECS
        ));
        assert!(!geo_failure_is_fresh(&failures, "other.example", now));
    }

    #[test]
    fn strips_connection_prefix() {
        assert_eq!(
            strip_conn_prefix(
                "[3441978519 0ms] inbound/mixed[mixed-in]: inbound connection to x:443"
            ),
            "inbound/mixed[mixed-in]: inbound connection to x:443"
        );
        assert_eq!(
            strip_conn_prefix("[1082773346_94ms] outbound/vless[abc]: connected"),
            "outbound/vless[abc]: connected"
        );
        assert_eq!(
            strip_conn_prefix("[1 1.23s] outbound/direct[direct]: connected"),
            "outbound/direct[direct]: connected"
        );
        // A core tag or a plain bracket is not a connection prefix.
        assert_eq!(
            strip_conn_prefix("[mixed-in]: inbound connection"),
            "[mixed-in]: inbound connection"
        );
        assert_eq!(strip_conn_prefix("[1082773346 0ms]no-space"), "no-space");
        assert_eq!(
            strip_conn_prefix("router: found process path"),
            "router: found process path"
        );
    }

    #[test]
    fn journal_shares_until_next_line() {
        let mut journal = Journal::default();
        for i in 0..MAX_LOG_LINES {
            journal.push(LogEntry {
                ts: i as i64,
                source: "core".into(),
                level: "info".into(),
                line: format!("line-{i}"),
                channel: LogChannel::System,
            });
        }

        // Repainting the page re-uses the same vector, no deep copy.
        let first = journal.shared();
        let second = journal.shared();
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(first.len(), MAX_LOG_LINES);

        // A new line replaces the cache and keeps the ring bounded.
        journal.push(LogEntry {
            ts: 0,
            source: "core".into(),
            level: "info".into(),
            line: "newest".into(),
            channel: LogChannel::System,
        });
        let third = journal.shared();
        assert!(!Arc::ptr_eq(&second, &third));
        assert_eq!(third.len(), MAX_LOG_LINES);
        assert_eq!(third.first().unwrap().line, "line-1");
        assert_eq!(third.last().unwrap().line, "newest");

        journal.clear();
        assert!(journal.shared().is_empty());
    }
}

#[cfg(test)]
mod health_tests {
    use super::*;

    #[test]
    fn dead_endpoint_rotates_sooner_than_a_degraded_path() {
        assert_eq!(health_verdict(Some(false)), HealthVerdict::NodeDown);
        assert_eq!(
            health_failures_needed(HealthVerdict::NodeDown),
            HEALTH_FAILURES_BEFORE_FAILOVER
        );

        // A reachable endpoint that cannot carry the probe, and UDP protocols
        // where a TCP probe proves nothing, are both "path", not "down".
        assert_eq!(health_verdict(Some(true)), HealthVerdict::PathDegraded);
        assert_eq!(health_verdict(None), HealthVerdict::PathUnknown);
        assert!(
            health_failures_needed(HealthVerdict::PathDegraded)
                > health_failures_needed(HealthVerdict::NodeDown)
        );
        assert_eq!(
            health_failures_needed(HealthVerdict::PathUnknown),
            health_failures_needed(HealthVerdict::PathDegraded)
        );
        assert!(
            failover_min_gap(HealthVerdict::PathDegraded)
                > failover_min_gap(HealthVerdict::NodeDown)
        );
    }

    #[test]
    fn warnings_name_the_real_failure() {
        let down = health_warning(HealthVerdict::NodeDown, "DE", "таймаут");
        let degraded = health_warning(HealthVerdict::PathDegraded, "DE", "EOF");
        let unknown = health_warning(HealthVerdict::PathUnknown, "DE", "EOF");
        assert!(down.contains("не отвечает"), "{down}");
        assert!(degraded.contains("доступен"), "{degraded}");
        assert!(degraded.contains("трафик"), "{degraded}");
        assert!(unknown.contains("не пропускает"), "{unknown}");
        assert!(is_health_warning(&down));
        assert!(is_health_warning(&degraded));
        assert!(is_health_warning(&unknown));
        assert!(!is_health_warning(
            "Не удалось включить системный прокси: отказ"
        ));
    }
}
