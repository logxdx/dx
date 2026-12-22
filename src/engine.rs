//! The Maglev engine: one tokio runtime (2 workers) and one librqbit `Session`.
//!
//! Every public method here is blocking and is meant to be called from a Kotlin `Dispatchers.IO` thread.
//! Torrent ids are lower case 40 character hex info hashes. Queue, seed-limit and governance decisions
//! come from the pure planner in `scheduler.rs`; this file only gathers facts and applies actions.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use futures::StreamExt;
use librqbit::api::{Api, TorrentIdOrHash};
use librqbit::dht::{DhtPersistenceConfig, Id20};
use librqbit::limits::LimitsConfig;
use librqbit::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, ConnectionOptions, DhtSessionConfig,
    ListenerMode, ListenerOptions, ManagedTorrent, PeerConnectionOptions, Session, SessionOptions,
    SessionPersistenceConfig, TorrentStats, TorrentStatsState,
};
use parking_lot::Mutex;
use serde::Serialize;
use tokio::runtime::{Handle, Runtime};
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;
use tracing::{info, warn};

use crate::activity::{ActivitySnapshot, ResolveRegistry};
use crate::config::{blocklist_status, count_plain_rules, BlocklistStatus, NativeConfig};
use crate::error::{classify_add_error, classify_runtime_error, EngineError, ErrorCode};
use crate::debrid::client::{Client as DebridClient, ReqwestTransport};
use crate::debrid::host::EngineHost;
use crate::debrid::jobs::{now_ms as debrid_now_ms, DebridJobs, NotCached, Settings as DebridSettings};
use crate::debrid::signin::SignIn;
use crate::http_dl::{AddedDownload, Downloads, ProbeResult};
use crate::file_health::{
    bitfield_complete, classify_files, end_download_waiver, folder_scannable, grow_missing, health_change,
    lost_while_closed, may_have_had_data, missing_count, refresh_missing, refresh_mtimes, release_for_download, rollup,
    scan_owns, settle_recheck,
    start_missing_recheck, snapshot_step, stat_path, FileProbe, FileStamp, FileState, HealthChange, HealthStore, OnDisk,
    SnapshotStep, StartFile,
};
use crate::meta::{write_atomic, MetaStore, PendingAdd, TorrentMeta};
use crate::priority::{
    include_set_changed, order_from_first, parse_priorities, plan_priorities, plan_removal,
    priority_of_file, PriorityPlan, PriorityStore, ReannounceLimiter, REANNOUNCE_MIN_INTERVAL,
};
use crate::scheduler::{
    accumulate_seed_ms, carry_resolving_since, derive_state, finished_is_real, is_health_tag, is_waiting_for_peers,
    no_peers_due, peer_timeout_ms, pending_view, plan, ratio_or_time_limit_reached, releases_seed_stop, resolving_secs, stall_step, stops_when_done, StallInputs, uploaded_total, Action, RqState, StateInputs, TorrentFacts, TorrentState, HEALTH_FILES_CHANGED, HEALTH_FILES_FOREIGN, HEALTH_FILES_MISMATCH, HEALTH_FILES_MISSING, HEALTH_NO_PEERS,
    HEALTH_STORAGE_FULL, HEALTH_STORAGE_UNAVAILABLE, PAUSED_BY_SEED_LIMIT, PAUSED_BY_USER,
};
use crate::readiness::{file_readiness, have_piece, torrent_bytes, FileBytes};
use crate::relocate::{
    check_destination, destination_folder, execute_moves, move_error, plan_moves, probe_writable,
    remove_empty_dirs, rollback, MoveProgress,
};
use crate::simd::{downsample_bitfield, MATRIX_SIZE};
use crate::source::{check_supported, parse_source, Source};
use crate::streaming::{mime_for_extension, stream_active, StreamServer};
use crate::timing::{gained, Timing};
use crate::torrent_limits::{parse_limits, LimitsStore, TorrentLimits};
use crate::trackers::{
    announce_urls_from_torrent, apply_edits, build_torrent_file, check_export_path, find_tracker, parse_url_list, plan_add,
    TrackerStore, validate_tracker_url,
};
use crate::types::{
    can_open_for_write, choose_torrent_dir, existing_in, file_is_blank, foreign_file_in, longer_file_in, subfolder_for, AddOptions, Detail, ErrorInfo,
    ExistingFiles, FileDetail, FileEntry, Metadata, PeerDetail, ReadyFiles, Snapshot, TrackerDetail,
};

mod snapshot;
mod add;
mod control;
mod trackers;
mod settings;
mod storage;
mod tick;
mod health;
mod gate;
mod takeover;

pub use takeover::{ProviderIo, TakeoverEnd};

type Handle20 = Arc<ManagedTorrent>;

const OP_TIMEOUT: Duration = Duration::from_secs(20);
const DELETE_TIMEOUT: Duration = Duration::from_secs(90);
/// How long Recheck waits for librqbit to check every piece before it hands the torrent back.
/// Shorter than `DELETE_TIMEOUT`, so a slow check on a big torrent never turns Recheck into an error.
const RECHECK_SETTLE: Duration = Duration::from_secs(45);
const SOFT_SAVE_INTERVAL: Duration = Duration::from_secs(30);
/// Meta entries with no torrent behind them are dropped after this long.
const ORPHAN_GRACE_SECS: i64 = 180;
/// The file health scan runs every this many one-second passes.
const FILE_SCAN_EVERY_PASSES: u64 = 30;

/// Clears the "a scan is running" flag when the scan ends, however it ends.
struct ScanReset<'a>(&'a AtomicBool);

impl Drop for ScanReset<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Held until Kotlin has run its first governance pass after `nativeInit`, so no restored
/// torrent or link download runs before the rules (VPN, Wi-Fi only, battery, schedule) have been judged. Kotlin
/// releases it with `nativeSetTransfersAllowed(true, "startup")`. It is in memory only: every new engine adds it.
pub const STARTUP_HOLD: &str = "startup";

/// The next session is built without DHT, the listening socket, local discovery and
/// trackers. librqbit cannot stop those on a live session, so Kotlin sets this and cycles the session (shutdown, then
/// `nativeInit`) when the VPN rule starts or stops blocking. Process-wide because `nativeInit` has no spare argument.
static NETWORK_OFF: AtomicBool = AtomicBool::new(false);

pub fn set_network_off(off: bool) {
    NETWORK_OFF.store(off, Ordering::SeqCst);
}

/// The governance reasons that pause torrents. The `offline` tag is for URL downloads only.
fn torrent_blocked(blocked: &[String]) -> Vec<String> {
    blocked.iter().filter(|r| r.as_str() != "offline").cloned().collect()
}

#[cfg(test)]
mod offline_filter_tests {
    use super::torrent_blocked;

    #[test]
    fn offline_never_pauses_torrents() {
        let b = vec!["offline".to_string(), "wifi_only".to_string()];
        assert_eq!(torrent_blocked(&b), vec!["wifi_only".to_string()]);
        assert!(torrent_blocked(&["offline".to_string()]).is_empty());
    }
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Sum of the lengths of the included, non-padding files.
fn included_bytes(h: &Handle20) -> u64 {
    let only: Option<HashSet<usize>> = h.only_files().map(|o| o.into_iter().collect());
    h.with_metadata(|md| {
        md.file_infos
            .iter()
            .enumerate()
            .filter(|(i, fi)| {
                !fi.attrs.padding && only.as_ref().map(|o| o.contains(i)).unwrap_or(true)
            })
            .map(|(_, fi)| fi.len)
            .sum::<u64>()
    })
    .unwrap_or(0)
}

/// True when the torrent has its file list and no real file is included (every file was skipped or removed).
/// `Some(vec![])` and "only padding files" both count; `None` means every file, so it never does.
pub(crate) fn nothing_selected(h: &Handle20) -> bool {
    let Some(only) = h.only_files() else { return false };
    h.with_metadata(|md| {
        // Walks the selection, not every file: this runs each second, and one real file is enough.
        !only.iter().any(|&i| md.file_infos.get(i).is_some_and(|fi| !fi.attrs.padding))
    })
    .unwrap_or(false)
}

/// The largest included, non-padding file's name, last path part only.
fn main_file(h: &Handle20) -> Option<String> {
    let only: Option<HashSet<usize>> = h.only_files().map(|o| o.into_iter().collect());
    h.with_metadata(|md| {
        largest_file_name(md.file_infos.iter().enumerate().filter_map(|(i, fi)| {
            let included = !fi.attrs.padding && only.as_ref().map(|o| o.contains(&i)).unwrap_or(true);
            included.then(|| (fi.relative_filename.as_path(), fi.len))
        }))
    })
    .ok()
    .flatten()
}

/// Pure: the name of the largest file; the first one wins a tie. None for no files.
fn largest_file_name<'a>(files: impl Iterator<Item = (&'a Path, u64)>) -> Option<String> {
    let mut best: Option<(&Path, u64)> = None;
    for (p, len) in files {
        if best.map(|(_, b)| len > b).unwrap_or(true) {
            best = Some((p, len));
        }
    }
    best.and_then(|(p, _)| p.file_name()).map(|n| n.to_string_lossy().into_owned())
}

#[cfg(test)]
mod main_file_tests {
    use super::largest_file_name;
    use std::path::Path;

    #[test]
    fn picks_the_largest_and_keeps_only_the_name() {
        let files = [
            (Path::new("Big Buck Bunny/Big Buck Bunny.en.srt"), 140u64),
            (Path::new("Big Buck Bunny/Big Buck Bunny.mp4"), 276_134_947),
            (Path::new("Big Buck Bunny/poster.jpg"), 310_380),
        ];
        assert_eq!(largest_file_name(files.into_iter()).as_deref(), Some("Big Buck Bunny.mp4"));
    }

    #[test]
    fn first_wins_a_tie_and_none_for_no_files() {
        let files = [(Path::new("a.mkv"), 5u64), (Path::new("b.txt"), 5)];
        assert_eq!(largest_file_name(files.into_iter()).as_deref(), Some("a.mkv"));
        assert_eq!(largest_file_name(std::iter::empty()), None);
    }
}

/// `stats` with `finished` cleared when it only means "librqbit could not read the chunk tracker"
/// (a live torrent with selected total 0 although files are included). See `finished_is_real`.
fn real_finished(h: &Handle20, stats: &TorrentStats) -> bool {
    // With every file skipped librqbit has nothing left to fetch and calls that finished. It is not: nothing was
    // downloaded, so there is no finish to announce, no seeding and no seed limit.
    if nothing_selected(h) {
        return false;
    }
    if stats.finished && stats.total_bytes == 0 {
        return finished_is_real(true, 0, included_bytes(h));
    }
    stats.finished
}

/// True when librqbit stopped the torrent because the disk is full.
fn is_disk_full_stop(stats: &TorrentStats) -> bool {
    rq_state(stats) == RqState::Error
        && stats
            .error
            .as_deref()
            .map(|e| classify_runtime_error(e).0 == ErrorCode::DiskFull)
            .unwrap_or(false)
}

fn nonzero_bps(v: u64) -> Option<NonZeroU32> {
    NonZeroU32::new(v.min(u32::MAX as u64) as u32)
}

/// Download and upload speed in bytes per second since the previous sample `(fetched, uploaded, taken_at)`.
/// `(0, 0)` without a sample or when it is under 200 ms old.
fn rates_since(previous: Option<&(u64, u64, Instant)>, now: Instant, fetched: u64, uploaded: u64) -> (u64, u64) {
    match previous {
        Some((pf, pu, at)) => {
            let dt = now.duration_since(*at).as_secs_f64();
            if dt >= 0.2 {
                (
                    (fetched.saturating_sub(*pf) as f64 / dt) as u64,
                    (uploaded.saturating_sub(*pu) as f64 / dt) as u64,
                )
            } else {
                (0, 0)
            }
        }
        None => (0, 0),
    }
}

/// The host (and port, if any) of a web seed URL, for the peers list. Falls back to the whole string.
fn web_seed_host(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    if host.is_empty() {
        url.to_string()
    } else {
        host.to_string()
    }
}

/// A stored per-torrent limit as librqbit's config. 0 becomes `None` (no limit).
fn limits_config(l: TorrentLimits) -> LimitsConfig {
    LimitsConfig {
        download_bps: nonzero_bps(l.down_bps),
        upload_bps: nonzero_bps(l.up_bps),
    }
}

/// What the snapshot builder needs to show a torrent while its files are moving.
struct MoveEntry {
    progress: Arc<MoveProgress>,
    name: String,
    total_bytes: u64,
    progress_bytes: u64,
    finished: bool,
    folder: String,
}

/// Everything the move task needs, gathered while the call is still synchronous.
struct MoveJob {
    id: String,
    hash: Id20,
    torrent_bytes: Bytes,
    only_files: Option<Vec<usize>>,
    old_folder: PathBuf,
    new_folder: PathBuf,
    own_folder: bool,
    rels: Vec<PathBuf>,
    moves: Vec<crate::relocate::FileMove>,
    progress: Arc<MoveProgress>,
}

/// Removes a torrent's "moving" marker when the move task ends, even if it panics.
struct MoveGuard {
    engine: Arc<MaglevEngine>,
    id: String,
}

impl Drop for MoveGuard {
    fn drop(&mut self) {
        self.engine.moves.lock().remove(&self.id);
    }
}

/// librqbit reads blocklists through URLs; a `file://` URL makes it read the local file.
pub fn file_url(path: &str) -> String {
    let mut out = String::from("file://");
    for c in path.chars() {
        match c {
            '%' => out.push_str("%25"),
            '#' => out.push_str("%23"),
            '?' => out.push_str("%3F"),
            ' ' => out.push_str("%20"),
            c => out.push(c),
        }
    }
    out
}

fn rq_state(stats: &TorrentStats) -> RqState {
    match stats.state {
        TorrentStatsState::Initializing { paused } => RqState::Initializing { paused },
        TorrentStatsState::Live => RqState::Live,
        TorrentStatsState::Paused => RqState::Paused,
        TorrentStatsState::Error => RqState::Error,
    }
}

fn is_running(rq: RqState) -> bool {
    matches!(
        rq,
        RqState::Live | RqState::Initializing { paused: false }
    )
}

/// True when the saved config says "Stop waiting for peers after: Never".
fn peer_timeout_is_never(cfg: &NativeConfig) -> bool {
    cfg.peer_timeout_secs == 0
}

fn default_meta(h: &Handle20, now: i64) -> TorrentMeta {
    TorrentMeta {
        added_at: now,
        // A torrent librqbit restored as paused, with no record of why, is treated as user-paused.
        paused_by: if h.is_paused() {
            Some(PAUSED_BY_USER.to_string())
        } else {
            None
        },
        timing: Timing::new(),
        ..Default::default()
    }
}

struct Resolved {
    info_hash: String,
    name: String,
    file_count: usize,
    total_bytes: u64,
    files: Vec<FileEntry>,
    torrent_bytes: Bytes,
    /// The `ws` web seeds of the magnet this came from; empty for a .torrent, which carries its own.
    web_seeds: Vec<String>,
}

/// What `add_resolved` did with a resolved torrent.
#[derive(Debug, PartialEq)]
enum AddOutcome {
    /// In the session. The type folder it was sorted into, and whether sorting fell back to the root.
    Added { sorted_into: Option<String>, sort_fallback: bool },
    /// Held for the user's folder choice (`hold_for_choice`): an earlier install's files are in its folder,
    /// and nothing was added to the session.
    Held,
}

#[derive(Serialize)]
pub struct AddResult {
    pub id: String,
    pub info_hash: String,
    /// `files_foreign` when the torrent's folder holds its files from an earlier install: it waits for the
    /// user's folder choice and nothing was added to the session. Missing otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needs_choice: Option<String>,
    /// With `needs_choice`: `longer` when the hold is for a file of the same name that is bigger than the torrent's
    /// file, rather than an earlier install's files. Missing otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hold_reason: Option<String>,
    /// With `needs_choice`: what the folder already holds, for the sheet that says how many files are there.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub existing: Option<ExistingFiles>,
}

/// Answer of `nativeAddTrackers`.
#[derive(Serialize)]
pub struct TrackersAdded {
    /// Addresses that were new to the torrent.
    pub added: usize,
    /// Addresses it already had.
    pub skipped: usize,
    /// True when the torrent was restarted so the new trackers are asked at once.
    pub announced: bool,
}

/// Answer of `nativeRemoveTracker`.
#[derive(Serialize)]
pub struct TrackerRemoved {
    pub announced: bool,
}

/// Answer of `nativeExportTorrent`.
#[derive(Serialize)]
pub struct TorrentExported {
    pub path: String,
    pub bytes: u64,
    pub trackers: usize,
}

/// One included file in the answer of `nativeFileHealth`.
#[derive(Serialize)]
pub struct FileHealthEntry {
    pub index: u32,
    pub state: FileState,
}

/// Answer of `nativeFileHealth`.
#[derive(Serialize)]
pub struct FileHealthReport {
    pub files: Vec<FileHealthEntry>,
}

/// Answer of `nativeScanFileHealth`.
#[derive(Serialize)]
pub struct ScanResult {
    /// Torrents whose health tag the scan set or cleared.
    pub changed: usize,
}

#[derive(Serialize)]
pub struct ApplyConfigResult {
    pub restart_required: bool,
}

#[derive(Serialize)]
pub struct EffectiveConfig {
    #[serde(flatten)]
    pub config: NativeConfig,
    /// The saved config differs from the running session in a restart-required field.
    pub restart_pending: bool,
    pub blocklist: BlocklistStatus,
}

#[derive(Serialize)]
pub struct InitResult {
    pub stream_port: u16,
    pub torrents: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_warning: Option<String>,
}

/// (path, file size, mtime, counted rules). See `MaglevEngine::blocklist_count_cache`.
type BlocklistCountEntry = (String, u64, Option<SystemTime>, Option<usize>);

pub struct MaglevEngine {
    runtime: Mutex<Option<Runtime>>,
    /// Where the session, the meta file and held `.torrent` files live.
    session_dir: PathBuf,
    handle: Handle,
    session: Arc<Session>,
    api: Api,
    meta: Mutex<MetaStore>,
    config: Mutex<NativeConfig>,
    /// The config this session was built with. `restart_pending` compares it with `config`.
    session_config: NativeConfig,
    blocked: Mutex<Vec<String>>,
    /// Rule count of a blocklist file the session did not load, keyed by (path, size, mtime) so a settings screen
    /// that polls `effective_config` does not decode a tens-of-MB list each time. Leaf lock: never held across I/O.
    blocklist_count_cache: Mutex<Option<BlocklistCountEntry>>,
    tick_lock: tokio::sync::Mutex<()>,
    last_save: Mutex<Instant>,
    stream: StreamServer,
    default_dir: PathBuf,
    peer_cache: Mutex<HashMap<String, (u64, u64, Instant)>>,
    pending_tasks: Mutex<HashMap<String, JoinHandle<()>>>,
    tick_task: Mutex<Option<JoinHandle<()>>>,
    /// Runs the next tick pass now instead of at the next second (an add starts its torrent at once).
    tick_wake: Arc<tokio::sync::Notify>,
    shutting_down: AtomicBool,
    config_warning: Mutex<Option<String>>,
    last_seed_tick: Mutex<Instant>,
    /// "Download first" choices, persisted in `maglev-priorities.json`.
    priorities: Mutex<PriorityStore>,
    reannounce_limiter: Mutex<ReannounceLimiter>,
    /// Per-torrent speed limits, persisted in `maglev-limits.json`.
    limits: Mutex<LimitsStore>,
    /// Trackers the user added or removed, persisted in `maglev-trackers.json`.
    trackers: Mutex<TrackerStore>,
    /// Torrents whose files are being moved right now (state `MOVING`).
    moves: Mutex<HashMap<String, Arc<MoveEntry>>>,
    /// Magnet resolves in progress: peers seen on the DHT and the cancel signal.
    resolves: Arc<ResolveRegistry>,
    /// File size and time snapshots taken when a torrent finishes, `maglev-filehealth.json`.
    filehealth: Mutex<HealthStore>,
    /// True while a file health scan runs, so scans never overlap.
    scanning: AtomicBool,
    /// Downloads from http(s) links, persisted in `maglev-downloads.json`.
    downloads: Arc<Downloads>,
    /// Torrents sent to a debrid service, persisted in `maglev-debrid.json`.
    pub(crate) debrid: Arc<DebridJobs>,
    pub(crate) debrid_signin: SignIn,
    debrid_task: Mutex<Option<JoinHandle<()>>>,
    /// The active network is metered (mobile data), as Kotlin last said. False when unknown.
    network_metered: AtomicBool,
    /// Last progress reading per torrent, to count downloaded bytes between passes. Not persisted: bytes already on
    /// disk at a restart are never counted.
    progress_seen: Mutex<HashMap<String, Option<u64>>>,
    /// Last reading of each torrent's piece bytes from peers on mobile data (Boost), and those not yet verified, to
    /// move them to the mobile side.
    boost_seen: Mutex<HashMap<String, (u64, u64)>>,
    /// When each torrent that cannot get data last wrote its reachability line to logcat.
    peer_diag: Mutex<crate::peer_diag::PeerDiagLog>,
    /// Take-overs of another app's files in progress, by torrent id: their Cancel and how far they have read.
    takeovers: Mutex<HashMap<String, Arc<takeover::TakeoverRun>>>,
}

fn debrid_settings(cfg: &NativeConfig) -> DebridSettings {
    DebridSettings {
        not_cached: NotCached::parse(&cfg.debrid_not_cached).unwrap_or(NotCached::Ask),
        remove_done: cfg.debrid_remove_done,
    }
}

/// Keeps a registry entry and its peer-counting task alive for one magnet resolve. Dropping it (any
/// outcome, including a panic) aborts the task and removes the entry.
struct ResolveGuard {
    registry: Arc<ResolveRegistry>,
    key: String,
    generation: u64,
    cancel: Arc<tokio::sync::Notify>,
    task: Option<JoinHandle<()>>,
}

impl Drop for ResolveGuard {
    fn drop(&mut self) {
        if let Some(t) = self.task.take() {
            t.abort();
        }
        self.registry.end(&self.key, self.generation);
    }
}

/// True when a session start error means the listening port is taken by another app.
fn is_addr_in_use(raw: &str) -> bool {
    raw.to_ascii_lowercase().contains("address already in use")
}

/// The error shown when the session can't start.
fn session_start_error(raw: &str) -> EngineError {
    if is_addr_in_use(raw) {
        EngineError::new(
            ErrorCode::EngineUnavailable,
            "The connection port is already in use. Pick another port in Settings.",
        )
    } else {
        EngineError::new(
            ErrorCode::EngineUnavailable,
            "The download engine couldn't start",
        )
    }
}

/// The saved config with `listen_port = 0` (the system picks a free port). Nothing else changes.
fn free_port_config(cfg: &NativeConfig) -> NativeConfig {
    let mut c = cfg.clone();
    c.listen_port = 0;
    c
}

/// Shown when the saved port is busy and the engine picked a free one (issue #76).
fn busy_port_warning(port: u16) -> String {
    format!(
        "Port {port} is used by another app, so Maglev picked a free port for now. Change it in Settings > Network > Incoming port if you need a fixed one."
    )
}

fn join_warnings(existing: Option<String>, new: String) -> String {
    match existing {
        Some(e) if !e.is_empty() => format!("{e} {new}"),
        _ => new,
    }
}

/// How long an outgoing peer connect may take before the slot goes to the next address. librqbit's default is 10 s
/// (the rqbit CLI uses 2 s). In a swarm where most addresses sit behind carrier NAT, a dead address holds a slot for the
/// whole timeout, so 10 s let 40 slots try about 4 addresses a second: 3,000 addresses took over 12 minutes. A real
/// peer answers a SYN in well under a second even on mobile data; 4 s still leaves room for one lost SYN (Linux resends
/// after 1 s) and for uTP, which starts 1 s after TCP.
pub const PEER_CONNECT_TIMEOUT: Duration = Duration::from_secs(4);

/// The listener: TCP and uTP on one port. Many home and mobile peers only answer uTP (UDP gets through NATs that drop
/// unsolicited TCP), and outgoing connects race TCP first, then uTP after 1 s or as soon as TCP fails. With a proxy,
/// TCP only: uTP would send peer traffic around the proxy.
fn listener_mode(cfg: &NativeConfig) -> ListenerMode {
    if cfg.proxy_url.as_deref().map(str::trim).unwrap_or("").is_empty() {
        ListenerMode::TcpAndUtp
    } else {
        ListenerMode::TcpOnly
    }
}

/// `ipv6` listens on `[::]` (dual stack: IPv4 peers arrive as mapped addresses), connects to IPv6 peers and runs the
/// IPv6 DHT next to the IPv4 one. On a network without IPv6 a v6 connect fails at once (no route), so it costs no time.
/// False is the old IPv4-only setup, kept for a device that cannot open IPv6 sockets at all.
fn build_options(cfg: &NativeConfig, session_dir: &Path, network_off: bool, ipv6: bool, hold: &HashSet<Id20>) -> SessionOptions {
    // Network off: no DHT, no listening socket, no UPnP, no local discovery, no trackers. The
    // torrents are all held by the VPN rule; the session only exists so the list, settings and files keep working.
    let dht = if cfg.enable_dht && !network_off {
        Some(DhtSessionConfig {
            bootstrap_addrs: None,
            port: (cfg.dht_listen_port != 0).then_some(cfg.dht_listen_port),
            // librqbit's default DHT file location needs a home directory, which Android lacks.
            persistence: Some(DhtPersistenceConfig {
                dump_interval: None,
                config_filename: Some(session_dir.join("dht.json")),
            }),
        })
    } else {
        None
    };

    // A blocklist that cannot be read would make the whole session fail to start; skip it instead.
    let blocklist_url = cfg.ip_filter_path.as_ref().and_then(|p| {
        match std::fs::metadata(p) {
            Ok(m) if m.is_file() && m.len() >= 2 => Some(file_url(p)),
            _ => {
                warn!("ip filter file is missing or empty, ignoring it");
                None
            }
        }
    });

    // Web seed URLs come from torrent files and magnet links, so their requests use a client that refuses local
    // addresses at the resolver and on redirects. If it can't be built, web seeds are off rather than unguarded.
    // With a proxy, the proxy resolves the seed's name itself, so the address can't be checked here: web seeds are
    // off then too.
    let (web_seed_client, disable_web_seeds) = if cfg.proxy_url.is_some() {
        (None, true)
    } else {
        match add::public_https_client(None, None) {
            Ok(c) => (Some(c), false),
            Err(e) => {
                warn!("web seed client unavailable, web seeds off: {e}");
                (None, true)
            }
        }
    };

    SessionOptions {
        dht,
        web_seed_client,
        web_seed_url_ok: Some(Arc::new(crate::source::is_fetchable_https)),
        disable_web_seeds,
        fastresume: true,
        persistence: Some(SessionPersistenceConfig::Json {
            folder: Some(session_dir.to_path_buf()),
        }),
        listen: if network_off {
            None
        } else {
            Some(ListenerOptions {
                mode: listener_mode(cfg),
                listen_addr: if ipv6 {
                    (Ipv6Addr::UNSPECIFIED, cfg.listen_port).into()
                } else {
                    (Ipv4Addr::UNSPECIFIED, cfg.listen_port).into()
                },
                enable_upnp_port_forwarding: cfg.enable_upnp,
                ipv4_only: !ipv6,
                ..Default::default()
            })
        },
        disable_trackers: network_off,
        connect: Some(ConnectionOptions {
            proxy_url: cfg.proxy_url.clone(),
            enable_tcp: true,
            peer_opts: Some(PeerConnectionOptions {
                connect_timeout: Some(PEER_CONNECT_TIMEOUT),
                ..Default::default()
            }),
            maglev_encryption: cfg.encryption.into(),
        }),
        ratelimits: LimitsConfig {
            upload_bps: nonzero_bps(cfg.upload_limit_bps),
            download_bps: nonzero_bps(cfg.download_limit_bps),
        },
        peer_limit: if cfg.max_connections_per_torrent > 0 {
            Some(cfg.max_connections_per_torrent as usize)
        } else {
            None
        },
        disable_local_service_discovery: !cfg.enable_lsd || network_off,
        ipv4_only: !ipv6,
        blocklist_url,
        hold_on_restore: hold.clone(),
        ..Default::default()
    }
}

/// Where a torrent held for the user's folder choice keeps its `.torrent` until it is added.
fn held_torrent_path(session_dir: &Path, id: &str) -> PathBuf {
    session_dir.join("held").join(format!("{id}.torrent"))
}

/// Deletes saved `.torrent` copies under `held/` that no record's pending add reads any more. A held
/// torrent that was added, removed, or lost its record in a crash between the two writes would
/// otherwise leave its copy behind for good.
fn sweep_held_torrents(session_dir: &Path, meta: &MetaStore) {
    let Ok(entries) = std::fs::read_dir(session_dir.join("held")) else { return };
    // Matched by file name, not full path: the same data folder can be spelled two ways on Android
    // (`/data/user/0/…` and `/data/data/…`), and a copy still in use must never be deleted.
    let used: HashSet<std::ffi::OsString> = meta
        .data
        .torrents
        .values()
        .filter_map(|m| m.pending.as_ref())
        .filter_map(|p| Path::new(&p.source).file_name().map(|n| n.to_os_string()))
        .collect();
    for e in entries.flatten() {
        let path = e.path();
        if path.extension().is_some_and(|x| x == "torrent") && !used.contains(&e.file_name()) {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// How many files the start-up check looks at one by one across all torrents before it switches to
/// one look per torrent. It runs before the session starts, so a big library must not stall the start.
const START_CHECK_STAT_BUDGET: usize = 2_000;

/// The persisted torrents whose files with verified pieces are gone from disk, with those file indices.
/// Read from librqbit's own files (`session.json`, `<hash>.torrent`, `<hash>.bitv`) before the session
/// starts, because starting it opens every included file and would make the deleted ones again, empty,
/// and the torrent would start over from zero. Only torrents with verified data are looked at, and a
/// folder that can't be read (an unmounted card) is skipped: "can't look" never reads as deleted.
///
/// Kept cheap because it runs before anything else: only included files that had verified data are
/// looked at; a deleted torrent folder settles the whole torrent with one look; and once
/// `START_CHECK_STAT_BUDGET` looks are spent, a torrent whose first such file is still there is taken
/// as fine (the running checks catch the rest later).
fn lost_while_closed_all(session_dir: &Path, meta: &MetaStore) -> Vec<(String, Id20, Vec<u32>)> {
    let Ok(raw) = std::fs::read(session_dir.join("session.json")) else { return Vec::new() };
    let Ok(db) = serde_json::from_slice::<serde_json::Value>(&raw) else { return Vec::new() };
    let Some(torrents) = db.get("torrents").and_then(|t| t.as_object()) else { return Vec::new() };
    let mut out = Vec::new();
    let mut stats_left = START_CHECK_STAT_BUDGET;
    for st in torrents.values() {
        let Some(id) = st.get("info_hash").and_then(|v| v.as_str()).map(str::to_ascii_lowercase) else { continue };
        let Ok(hash) = Id20::from_str(&id) else { continue };
        let Some(m) = meta.get(&id) else { continue };
        let known_missing = m.health.as_deref() == Some(HEALTH_FILES_MISSING);
        if m.max_progress_bytes == 0 && !known_missing {
            continue;
        }
        let Some(folder) = st.get("output_folder").and_then(|v| v.as_str()).map(PathBuf::from) else { continue };
        if !folder_scannable(&folder) {
            continue;
        }
        let only: Option<Vec<usize>> = st.get("only_files").and_then(|v| serde_json::from_value(v.clone()).ok());
        let Ok(bytes) = std::fs::read(session_dir.join(format!("{id}.torrent"))) else { continue };
        let bitfield = std::fs::read(session_dir.join(format!("{id}.bitv"))).unwrap_or_default();
        let Ok(t) = librqbit::torrent_from_bytes(&bytes) else { continue };
        let Ok(info) = t.info.data.validate() else { continue };
        let num_pieces = info.iter_file_details_ext().map(|fd| fd.pieces.end).max().unwrap_or(0);
        let bitfield_ok = bitfield_complete(&bitfield, num_pieces);
        // Included files that may have lost data, as (index, pieces, path). Files that never had a verified
        // piece are never looked at: their first write makes them, and nothing is lost.
        let candidates: Vec<(u32, std::ops::Range<u32>, PathBuf)> = info
            .iter_file_details_ext()
            .enumerate()
            .filter(|(i, fd)| {
                !fd.details.attrs().padding && fd.details.len > 0 && only.as_ref().is_none_or(|o| o.contains(i))
            })
            .filter(|(i, fd)| {
                may_have_had_data(&bitfield, bitfield_ok, fd.pieces.clone())
                    || (known_missing && m.lost_files.contains(&(*i as u32)))
            })
            .map(|(i, fd)| (i as u32, fd.pieces.clone(), folder.join(fd.details.filename.to_pathbuf())))
            .collect();
        if candidates.is_empty() {
            continue;
        }
        // The usual case after a delete in a file manager: the torrent's whole folder is gone.
        let folder_gone = matches!(std::fs::metadata(&folder), Err(e) if e.kind() == std::io::ErrorKind::NotFound);
        let mut files: Vec<StartFile> = Vec::with_capacity(candidates.len());
        for (n, (index, pieces, path)) in candidates.into_iter().enumerate() {
            let on_disk = if folder_gone {
                OnDisk::Absent
            } else if n > 0 && stats_left == 0 && files.first().is_some_and(|f| f.on_disk != OnDisk::Absent) {
                // Over budget and the first file is there: no more looks for this torrent.
                break;
            } else {
                stats_left = stats_left.saturating_sub(1);
                stat_path(&path)
            };
            files.push(StartFile { index, pieces, on_disk });
        }
        let mut lost = lost_while_closed(&files, &bitfield, bitfield_ok);
        // Files an earlier run already found gone had their pieces cleared by that run's check, so the
        // bitfield no longer shows them; they are still gone until the user chooses.
        if known_missing {
            for i in &m.lost_files {
                let absent = files.iter().any(|f| f.index == *i && f.on_disk == OnDisk::Absent);
                if absent && !lost.contains(i) {
                    lost.push(*i);
                }
            }
        }
        if !lost.is_empty() {
            lost.sort_unstable();
            out.push((id, hash, lost));
        }
    }
    out
}

/// The folder the user picked, as an absolute path.
fn picked_dir(dir: &str) -> Result<PathBuf, EngineError> {
    let d = dir.trim();
    let p = PathBuf::from(d);
    if d.is_empty() || !p.is_absolute() {
        return Err(EngineError::new(ErrorCode::InvalidArgument, "Pick a folder"));
    }
    Ok(p)
}

/// The answer when the folder the user picked holds the torrent's files from an earlier install.
fn foreign_folder_error() -> EngineError {
    EngineError::new(
        ErrorCode::Permission,
        "Files from an earlier install are in that folder. Maglev can't write to them.",
    )
}

/// `(name, file count, relative paths and lengths of the included non-padding files)` of a held torrent's
/// `.torrent`. "Included" is worked out as `add_resolved` does: per-file choices win over `only_files`, so files
/// the user skipped are never counted (they are never opened, so they can't make a folder unusable).
fn torrent_files(bytes: &[u8], pending: &PendingAdd) -> Result<(String, usize, Vec<(String, u64)>), EngineError> {
    let bad = || EngineError::internal("This torrent's info couldn't be read. Remove it and add it again.");
    let t = librqbit::torrent_from_bytes(bytes).map_err(|_| bad())?;
    let info = t.info.data.validate().map_err(|_| bad())?;
    let name = info.name().map(|n| n.into_owned()).unwrap_or_default();
    let all: Vec<(usize, bool, String, u64)> = info
        .iter_file_details()
        .enumerate()
        .map(|(i, d)| (i, d.attrs().padding, d.filename.to_string(), d.len))
        .collect();
    let count = all.len();
    let included: Option<HashSet<usize>> = match &pending.file_priorities {
        Some(entries) => {
            let valid: Vec<usize> = all.iter().filter(|(_, pad, _, _)| !pad).map(|(i, _, _, _)| *i).collect();
            Some(plan_priorities(entries, &valid, count)?.included)
        }
        None => pending.only_files.as_ref().map(|o| o.iter().map(|i| *i as usize).collect()),
    };
    let files = all
        .into_iter()
        .filter(|(i, pad, _, _)| !pad && included.as_ref().is_none_or(|inc| inc.contains(i)))
        .map(|(_, _, path, len)| (path, len))
        .collect();
    Ok((name, count, files))
}

/// `hold_reason` of a held torrent: a file of the same name in its folder is bigger than the torrent's file.
const HOLD_LONGER: &str = "longer";

/// Why a held torrent waits, while it is held. A reason left over from an earlier hold never shows.
fn hold_reason_of(m: &TorrentMeta) -> Option<String> {
    m.hold_reason.clone().filter(|_| m.health.as_deref() == Some(HEALTH_FILES_FOREIGN))
}

/// What a held torrent's folder holds, while it is held for another app's files.
fn existing_of(m: &TorrentMeta) -> Option<ExistingFiles> {
    m.existing.clone().filter(|_| m.health.as_deref() == Some(HEALTH_FILES_FOREIGN))
}

/// The files that were there and match nothing, while `files_mismatch` holds the torrent.
fn mismatch_of(m: &TorrentMeta) -> Vec<u32> {
    if m.health.as_deref() == Some(HEALTH_FILES_MISMATCH) { m.mismatch.clone() } else { Vec::new() }
}

/// How many files are gone while `files_missing` holds the torrent; 0 when none are known (the card then says
/// "Files missing" without a number).
fn missing_of(m: &TorrentMeta) -> u32 {
    missing_count(m)
}

/// A folder answer that would meet a file bigger than the torrent's file of the same name. Refused like an
/// earlier install's files, so the dialog comes back: adding there would cut that file short.
fn longer_folder_error() -> EngineError {
    EngineError::new(
        ErrorCode::Permission,
        "A file with the same name is in that folder and is bigger than this one. Pick another folder.",
    )
}

/// The old folder a "Pick a folder" answer left behind, while it is still there.
fn old_folder_of(m: &TorrentMeta) -> Option<String> {
    m.old_folder.clone().filter(|f| Path::new(f).is_dir())
}

impl MaglevEngine {
    pub fn new(
        config_json: &str,
        session_dir: &str,
        default_download_dir: &str,
    ) -> Result<Arc<Self>, EngineError> {
        let session_dir = PathBuf::from(session_dir);
        let default_dir = PathBuf::from(default_download_dir);
        std::fs::create_dir_all(&session_dir).map_err(|_| {
            EngineError::new(
                ErrorCode::EngineUnavailable,
                "Maglev can't use its data folder",
            )
        })?;
        // The default folder may be unavailable (permission not granted yet); torrents carry their own folder.
        let _ = std::fs::create_dir_all(&default_dir);

        // Half-written temp files of Maglev's own atomic writes that a kill left behind, once they are a day old.
        crate::meta::sweep_stale_tmp(&session_dir, std::time::Duration::from_secs(24 * 60 * 60));
        // A take-over of another app's files cut short by Android: a copy whose original is already deleted is renamed
        // into place before librqbit restores anything, and a half-written copy is deleted (its original is untouched).
        let recovered = crate::takeover::recover(&session_dir);
        // Boost's mobile data count lives next to the session; read before any download may spend from it.
        crate::boost::init(&session_dir);
        let mut meta = MetaStore::load(&session_dir);
        let priorities = PriorityStore::load(&session_dir);
        let limits = LimitsStore::load(&session_dir);
        let trackers = TrackerStore::load(&session_dir);
        let filehealth = HealthStore::load(&session_dir);
        let trimmed = config_json.trim();
        let mut config_warning: Option<String> = None;
        let cfg = if trimmed.is_empty() || trimmed == "null" {
            meta.data.config.clone().unwrap_or_default()
        } else {
            match NativeConfig::from_json(trimmed) {
                Ok(c) => c,
                Err(e) => {
                    // A bad config must never leave the engine unavailable.
                    config_warning = Some(format!(
                        "{}. Using your last saved settings instead.",
                        e.message.trim_end_matches('.')
                    ));
                    meta.data.config.clone().unwrap_or_default()
                }
            }
        };
        meta.data.config = Some(cfg.clone());
        sweep_held_torrents(&session_dir, &meta);
        for (id, name) in &recovered.aside {
            meta.update(id, |m| m.kept_aside.push(name.clone()));
        }
        // Files deleted while Maglev was closed: the torrent stops in Needs your choice, and librqbit is told
        // not to make the files again when it restores the session.
        let mut hold: HashSet<Id20> = HashSet::new();
        let lost = lost_while_closed_all(&session_dir, &meta);
        for (id, hash, files) in &lost {
            hold.insert(*hash);
            meta.update(id, |m| {
                m.health = Some(HEALTH_FILES_MISSING.to_string());
                m.lost_files = files.clone();
                grow_missing(m, files);
                if m.paused_by.is_none() {
                    m.paused_by = Some(HEALTH_FILES_MISSING.to_string());
                }
                m.queued = false;
            });
        }
        if !lost.is_empty() {
            if let Err(e) = meta.save() {
                warn!("could not save maglev meta: {e}");
            }
        }
        // Nothing runs until Kotlin's first governance pass has released this hold.
        let mut blocked = meta.data.blocked.clone();
        if !blocked.iter().any(|r| r == STARTUP_HOLD) {
            blocked.push(STARTUP_HOLD.to_string());
            blocked.sort();
        }
        let network_off = NETWORK_OFF.load(Ordering::SeqCst);

        // One worker per core, 2 to 8 (the phone app used 2 to spare the battery): hashing torrent pieces and many
        // connections at once keep more than two busy on a desktop.
        let workers = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2).clamp(2, 8);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(workers)
            .thread_name("maglev-rt")
            .enable_all()
            .build()
            .map_err(|_| {
                EngineError::new(
                    ErrorCode::EngineUnavailable,
                    "The download engine couldn't start",
                )
            })?;
        let handle = runtime.handle().clone();
        // librqbit may add extra peers over mobile data through Boost's relay while Boost holds it.
        crate::boost_torrent::install(handle.clone());

        let _ = librqbit::try_increase_nofile_limit();

        let start = |c: &NativeConfig, ipv6: bool| {
            runtime.block_on(Session::new_with_opts(
                default_dir.clone(),
                build_options(c, &session_dir, network_off, ipv6, &hold),
            ))
        };
        let mut ipv6 = true;
        let mut first = start(&cfg, true);
        if let Err(e) = &first {
            // A kernel without IPv6 sockets fails the `[::]` binds. Start the old IPv4-only way instead of not at all.
            // A busy port is not an IPv6 problem; the retry below handles it.
            if !is_addr_in_use(&format!("{e:#}")) {
                warn!("session start with IPv6 failed, starting IPv4 only: {e:#}");
                ipv6 = false;
                first = start(&cfg, false);
            }
        }
        let session = match first {
            Ok(s) => s,
            Err(e) => {
                warn!("session start failed: {e:#}");
                let raw = format!("{e:#}");
                if cfg.listen_port != 0 && is_addr_in_use(&raw) {
                    // Another app holds the port (issue #76). Retry once on a free port. The saved
                    // setting keeps the user's port; only this run uses a different one.
                    let retry_cfg = free_port_config(&cfg);
                    match start(&retry_cfg, ipv6) {
                        Ok(s) => {
                            warn!(
                                "port {} is busy, listening on {:?} instead",
                                cfg.listen_port,
                                s.listen_addr()
                            );
                            let w = busy_port_warning(cfg.listen_port);
                            config_warning = Some(join_warnings(config_warning.take(), w));
                            s
                        }
                        Err(e2) => {
                            warn!("session retry on a free port failed: {e2:#}");
                            return Err(session_start_error(&format!("{e2:#}")));
                        }
                    }
                } else {
                    return Err(session_start_error(&raw));
                }
            }
        };

        let stream = runtime
            .block_on(StreamServer::start(session.clone()))
            .map_err(|_| {
                EngineError::new(
                    ErrorCode::EngineUnavailable,
                    "The video streaming helper couldn't start",
                )
            })?;

        let downloads = Downloads::new(
            handle.clone(),
            session.clone(),
            &session_dir,
            &default_dir,
            cfg.proxy_url.clone(),
            blocked.clone(),
        );
        downloads.set_max_active(cfg.max_active_downloads);
        downloads.set_sort_config(cfg.sort_by_type.clone());

        let debrid_host = Arc::new(EngineHost::new(downloads.clone()));
        let debrid_client = Arc::new(DebridClient::new(Arc::new(ReqwestTransport::new().map_err(|_| {
            EngineError::new(ErrorCode::EngineUnavailable, "The download engine couldn't start")
        })?)));
        let debrid = DebridJobs::load(
            &session_dir,
            &default_dir,
            debrid_host.clone(),
            debrid_client.clone(),
            &crate::debrid::tokens::TOKENS,
            debrid_settings(&cfg),
            now_secs(),
        );

        let engine = Arc::new(MaglevEngine {
            runtime: Mutex::new(Some(runtime)),
            session_dir: session_dir.clone(),
            handle,
            api: Api::new(session.clone(), None),
            session,
            meta: Mutex::new(meta),
            session_config: cfg.clone(),
            config: Mutex::new(cfg),
            blocked: Mutex::new(blocked),
            blocklist_count_cache: Mutex::new(None),
            tick_lock: tokio::sync::Mutex::new(()),
            last_save: Mutex::new(Instant::now()),
            stream,
            default_dir,
            peer_cache: Mutex::new(HashMap::new()),
            pending_tasks: Mutex::new(HashMap::new()),
            tick_task: Mutex::new(None),
            tick_wake: Arc::new(tokio::sync::Notify::new()),
            shutting_down: AtomicBool::new(false),
            config_warning: Mutex::new(config_warning),
            last_seed_tick: Mutex::new(Instant::now()),
            priorities: Mutex::new(priorities),
            reannounce_limiter: Mutex::new(ReannounceLimiter::new(REANNOUNCE_MIN_INTERVAL)),
            limits: Mutex::new(limits),
            trackers: Mutex::new(trackers),
            moves: Mutex::new(HashMap::new()),
            resolves: Arc::new(ResolveRegistry::new()),
            filehealth: Mutex::new(filehealth),
            scanning: AtomicBool::new(false),
            downloads,
            debrid,
            debrid_signin: SignIn::new(debrid_client),
            debrid_task: Mutex::new(None),
            network_metered: AtomicBool::new(false),
            progress_seen: Mutex::new(HashMap::new()),
            boost_seen: Mutex::new(HashMap::new()),
            peer_diag: Mutex::new(Default::default()),
            takeovers: Mutex::new(HashMap::new()),
        });

        let _ = debrid_host.engine.set(Arc::downgrade(&engine));
        // A link download's resume admission counts the torrents that will write soon.
        let weak = Arc::downgrade(&engine);
        engine.downloads.set_torrent_writers(Box::new(move || {
            weak.upgrade().map(|e| e.torrent_writer_rows(None)).unwrap_or_default()
        }));
        engine.start_debrid_loop();
        engine.restore_priorities();
        engine.restore_limits();
        engine.restore_trackers();
        engine.resume_pending_adds();
        engine.start_tick_loop();
        // Apply queue and governance rules once before the first list call.
        let _ = engine.run(OP_TIMEOUT, engine.tick());
        Ok(engine)
    }

    pub fn init_result(&self) -> InitResult {
        InitResult {
            stream_port: self.stream.port,
            config_warning: self.config_warning.lock().clone(),
            torrents: self.handles().len(),
        }
    }

    // ---- plumbing -------------------------------------------------------------------------------

    pub(crate) fn run<T>(&self, limit: Duration, fut: impl Future<Output = T>) -> Result<T, EngineError> {
        if self.shutting_down.load(Ordering::SeqCst) {
            return Err(EngineError::not_initialized());
        }
        self.handle
            .block_on(async { tokio::time::timeout(limit, fut).await })
            .map_err(|_| EngineError::internal("That took too long. Try again."))
    }

    fn handles(&self) -> Vec<Handle20> {
        self.session
            .with_torrents(|it| it.map(|(_, h)| h.clone()).collect())
    }

    pub(crate) fn parse_id(id: &str) -> Result<(String, Id20), EngineError> {
        let id = id.trim().to_ascii_lowercase();
        if id.len() != 40 {
            return Err(EngineError::not_found());
        }
        let hash = Id20::from_str(&id).map_err(|_| EngineError::not_found())?;
        Ok((id, hash))
    }

    fn find(&self, hash: Id20) -> Option<Handle20> {
        self.session.get(TorrentIdOrHash::Hash(hash))
    }

    fn save_meta(&self) {
        let mut m = self.meta.lock();
        if let Err(e) = m.save() {
            warn!("could not save maglev meta: {e}");
        }
        *self.last_save.lock() = Instant::now();
    }

    // ---- shutdown -------------------------------------------------------------------------------

    pub fn shutdown(&self) -> Result<(), EngineError> {
        if self.shutting_down.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        if let Some(t) = self.tick_task.lock().take() {
            t.abort();
        }
        if let Some(t) = self.debrid_task.lock().take() {
            t.abort();
        }
        for (_, t) in self.pending_tasks.lock().drain() {
            t.abort();
        }
        self.stream.stop();
        self.downloads.shutdown();
        self.save_meta();
        let rt = self.runtime.lock().take();
        if let Some(rt) = rt {
            // Session::stop pauses every torrent, cancels all tasks and waits a second for them to end.
            let _ = rt.block_on(async {
                tokio::time::timeout(Duration::from_secs(8), self.session.stop()).await
            });
            rt.shutdown_timeout(Duration::from_secs(3));
        }
        Ok(())
    }

    // ---- URL downloads -------------------------------------------------------------

    /// `Range: bytes=0-0` probe of a link for the add sheet. Nothing is stored.
    pub fn probe_url(&self, url: &str, options_json: &str, timeout_ms: i64) -> Result<ProbeResult, EngineError> {
        let limit = Duration::from_millis(timeout_ms.clamp(1_000, 60_000) as u64);
        self.run(limit, self.downloads.probe_url(url, options_json))?
    }

    /// Reads an HLS or DASH link for the add sheet: qualities, audio tracks, estimates. Nothing is stored.
    pub fn probe_stream(
        &self,
        url: &str,
        options_json: &str,
        timeout_ms: i64,
    ) -> Result<crate::http_dl::stream::plan::StreamProbe, EngineError> {
        let limit = Duration::from_millis(timeout_ms.clamp(1_000, 60_000) as u64);
        self.run(limit, self.downloads.probe_stream(url, options_json))?
    }

    /// Records a live HLS stream into `<out_base>.live<N>.<ts|mp4>` (one file per track) until it ends, `deadline`
    /// or `stop` is set. Blocks; call it from a thread of its own.
    pub fn record_live(
        &self,
        url: &str,
        options_json: &str,
        out_base: &std::path::Path,
        stop: &std::sync::atomic::AtomicBool,
        deadline: Option<std::time::Instant>,
        bytes: &std::sync::atomic::AtomicU64,
    ) -> Result<crate::http_dl::stream::live::LiveOut, EngineError> {
        let s = crate::http_dl::stream::live::LiveStop { flag: stop, deadline };
        self.run(Duration::from_secs(30 * 24 * 3600), self.downloads.record_live(url, options_json, out_base, &s, bytes))?
    }

    /// The connection test of pull request builds: one request for a found file over each protocol of the downloader
    /// (`http_dl::driver::conn_test`). Nothing is stored. Kotlin calls it only when the build has debug hooks.
    pub fn test_connection(
        &self,
        url: &str,
        options_json: &str,
        timeout_ms: i64,
    ) -> Result<crate::http_dl::driver::ConnTest, EngineError> {
        let limit = Duration::from_millis(timeout_ms.clamp(1_000, 90_000) as u64);
        self.run(limit, self.downloads.test_connection(url, options_json))?
    }

    /// Kotlin joined (or failed to join) the video and audio parts of a stream download. An empty `message` is none.
    pub fn finish_mux(&self, id: &str, ok: bool, message: &str) -> Result<(), EngineError> {
        self.downloads.finish_mux(id, ok, if message.is_empty() { None } else { Some(message) })
    }

    /// Kotlin's progress of a sound conversion, in thousandths (negative = unknown).
    pub fn set_mux_progress(&self, id: &str, permille: i32) -> Result<(), EngineError> {
        self.downloads.set_mux_progress(id, permille)
    }

    pub fn add_download(&self, url: &str, options_json: &str) -> Result<AddedDownload, EngineError> {
        match self.downloads.add(url, options_json) {
            // The same link pasted again while that download waits for a new link (after a restart the saved link
            // has no signed query): nothing is added, and the caller gives that download the link (`refresh_download_url`).
            // The refresh reads the network for up to a minute, so it is not done here, inside the caller's add.
            Err(e) if e.code == ErrorCode::Duplicate && e.id.as_deref().is_some_and(|id| self.downloads.is_needs_link(id)) => {
                Ok(AddedDownload { id: e.id.clone().unwrap_or_default(), refresh_link: true })
            }
            other => other,
        }
    }

    /// The user allows the typed host of a download that failed with `LAN_ADDRESS`. The caller retries afterwards.
    pub fn allow_lan_host(&self, id: &str) -> Result<(), EngineError> {
        self.run(Duration::from_secs(15), self.downloads.allow_lan_host(id))?
    }

    pub fn pause_download(&self, id: &str) -> Result<(), EngineError> {
        self.downloads.pause(id)
    }

    pub fn resume_download(&self, id: &str) -> Result<control::Admitted, EngineError> {
        self.downloads.resume(id)
    }

    /// `nativeSetTargetFree`: the SAF target's free bytes in staging mode (-1 when not staging or when the target's
    /// free space can't be read), so the resume admission reads the same smaller free space as Kotlin's storage guard.
    pub fn set_target_free(&self, bytes: i64) {
        self.downloads.set_target_free(bytes);
    }

    /// `nativeSetRetrying`: the link downloads Kotlin's AutoRetry has a retry scheduled for, so the resume admission
    /// counts an errored download only while a retry will really start it.
    pub fn set_retrying(&self, ids: Vec<String>) {
        self.downloads.set_retrying(ids);
    }

    /// The answer for a download that waits on a file already in its folder (Keep file, Download again, Continue, Start over).
    /// Continue for another app's shorter file under a download's name: taken over through the allowed folder.
    pub fn take_over_download(&self, id: &str, io: &mut dyn ProviderIo) -> Result<(), EngineError> {
        self.downloads.take_over_part(id, io)
    }

    pub fn resolve_existing_download(&self, id: &str, action: &str) -> Result<(), EngineError> {
        self.downloads.resolve_existing(id, action)
    }

    pub fn resume_download_anyway(&self, id: &str) -> Result<control::Admitted, EngineError> {
        self.downloads.resume_anyway(id)
    }

    /// `auto`: Maglev's own scheduled retry, not a tap on Try again.
    pub fn retry_download(&self, id: &str, auto: bool) -> Result<control::Admitted, EngineError> {
        if auto { self.downloads.retry_auto(id) } else { self.downloads.retry(id) }
    }

    pub fn remove_download(&self, id: &str, delete_files: bool) -> Result<(), EngineError> {
        self.downloads.remove(id, delete_files)
    }

    /// Cancel from a download's own notification: never touches a download that has already finished.
    pub fn cancel_download(&self, id: &str) -> Result<(), EngineError> {
        self.downloads.cancel_unfinished(id)
    }

    pub fn refresh_download_url(&self, id: &str, url: &str, options_json: &str) -> Result<(), EngineError> {
        self.run(Duration::from_secs(60), self.downloads.refresh_url(id, url, options_json))?
    }

    /// The whole links the phone should keep, for Kotlin's encrypted store (`nativeKeptLinks`).
    pub fn kept_links(&self, since: i64) -> serde_json::Value {
        self.downloads.kept_links_since(since)
    }

    pub fn set_download_limits(&self, id: &str, json: &str) -> Result<(), EngineError> {
        self.downloads.set_limits(id, json)
    }

    pub fn version() -> String {
        serde_json::json!({ "engine": "librqbit", "version": librqbit::version() }).to_string()
    }
}

#[cfg(test)]
mod tests;

/// The type folder name for a torrent: the category chosen at Add (an id or an already cleaned
/// name), else the category its files point to. Names come from `folders`, which the caller passes
/// as the set frozen at Add, so a later rename in Settings cannot change the result.
fn pick_type_folder(
    folders: &crate::config::SortByTypeFolders,
    category: Option<&str>,
    files: &[crate::sort::PreviewFile],
) -> Option<String> {
    category
        .and_then(|raw| {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else if let Some(cat) = crate::sort::Category::from_id(trimmed) {
                Some(folders.folder_for(cat).to_string())
            } else {
                let c = crate::config::clean_folder_name(trimmed);
                (!c.is_empty()).then_some(c)
            }
        })
        .or_else(|| crate::sort::torrent_category(files).map(|c| folders.folder_for(c).to_string()))
}

/// Applies a scheduler action to a torrent's metadata only if no user pause/resume bumped `user_gen`
/// since the tick took its snapshot. Returns true if applied.
fn apply_meta_action(m: &mut TorrentMeta, expected_gen: u64, a: &Action) -> bool {
    if m.user_gen != expected_gen {
        return false;
    }
    match a {
        Action::Pause { reason, .. } => {
            m.paused_by = Some(reason.clone());
            m.queued = false;
        }
        Action::Queue { .. } => {
            m.paused_by = None;
            m.queued = true;
        }
        Action::Park { .. } | Action::Resume { .. } => {
            m.paused_by = None;
            m.queued = false;
        }
    }
    true
}
