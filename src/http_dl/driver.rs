//! The IO half of URL downloads: reqwest requests, the part file, the sidecar,
//! the persisted download list and the governance pass. Every decision comes from `machine::step` and `rules`.
//!
//! One download is one tokio task (`transfer`) on the engine's runtime. A task only reads and writes through
//! `Downloads::dispatch`, which runs the machine and executes the effects that need the whole list (cancel,
//! rename, delete, flush). Pause, governance and remove abort the task; positions are only advanced after
//! the bytes are written, so an abort at any `await` leaves the part file and the sidecar consistent.
//!
//! API verified against reqwest 0.13 (docs.rs/reqwest/0.13): `Client::builder`, `ClientBuilder::{redirect,
//! connect_timeout, read_timeout, user_agent, proxy}`, `redirect::Policy::custom`, `redirect::Attempt::{url,
//! stop, error}`, `RequestBuilder::{header, basic_auth, send}`, `Response::{status, headers, url,
//! chunk}`. `chunk()` needs no cargo feature, so only the `rustls` feature that librqbit already turns on is used.

use std::collections::{BTreeMap, HashMap};
use std::fs::{File, OpenOptions};
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use librqbit::Session;
use parking_lot::Mutex;
use reqwest::header::{
    HeaderMap, HeaderValue, ACCEPT_ENCODING, ACCEPT_RANGES, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE,
    CONTENT_TYPE, COOKIE, ETAG, IF_RANGE, LAST_MODIFIED, RANGE, REFERER, RETRY_AFTER, USER_AGENT,
};
use reqwest::redirect;

use super::client::{Client, Proto};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::runtime::Handle;
use tokio::task::JoinHandle;
use tracing::warn;

use super::content_disposition::{choose_name, has_extension, sanitize_filename, sniff_extension, unique_name, with_type_extension};
use super::machine::{step, DlError, Effect, Event, Notice, PauseReason, State, MAX_ATTEMPTS, MAX_STALL_ATTEMPTS};
use super::rules::{
    backoff_delay, backups_to_delete, bare_resume_holds, classify_probe, fits, has_secret_query, is_secret_key, judge_get, overruns, Pacer,
    is_lan_host, overlap_slices, parse_content_range, slot_free, stall_floor, waiting_for_server, Headers, LanScope, ProbeInfo, ProbeVerdict, Reply, StallCheck,
    resume_fits_space, resume_room, Admitted, Space, StallClock, SPEED_QUIET,
};
use super::sidecar::{complete_ranges, final_path, part_path, safe_url, sidecar_path, Segment, Sidecar};
use super::redirect::{send_following, CookiePicker};
use super::share_link::{self, Resolved, ShareProblem};
use super::stream::fetch::{host_in_domain, host_lower, pick_cookie};
use super::stream::{PartsSpec, StreamError, StreamKind, StreamRec, StreamSpec, PART_CHUNK};
use crate::boost;
use crate::error::{EngineError, ErrorCode};
use crate::meta::write_atomic;
use crate::timing::{gained, Timing};
use crate::types::StatsTag;

/// How many link downloads transfer at once until the engine passes `max_active_downloads` (0 = no limit).
/// Torrents have their own plan (`scheduler.rs`).
pub const DEFAULT_MAX_ACTIVE_DOWNLOADS: u32 = 3;
/// `nativeSetTargetFree`: a folder's own free space is all a resume counts. Maglev isn't staging, or it stages into a
/// SAF tree whose free space can't be read, where the storage guard counts the folder's own free space too.
pub const TARGET_NOT_STAGING: i64 = -1;
/// The engine doesn't know yet whether Maglev stages or how full the SAF target is: the value a new engine starts
/// with, until Kotlin's first figure. Kotlin never sends it.
pub const TARGET_UNKNOWN: i64 = -2;
/// How long one wait for the next chunk lasts before the stall rule looks at the clock again.
const STALL_TICK: Duration = Duration::from_secs(5);
const STORE_FILE: &str = "maglev-downloads.json";
/// How often the progress record is made durable (the part file synced, then its sidecar saved). Each sync waits
/// for every byte written since the last one, which on a slow drive stalls the transfer for a moment, so it is
/// rare: a crash costs at most this much re-downloading (aria2c saves every 60 s). Pause and stop flush at once.
const SIDECAR_FLUSH: Duration = Duration::from_secs(15);
/// How often a download of unknown size checks the free space.
const SPACE_CHECK: Duration = Duration::from_secs(2);
const REPORT_EVERY: Duration = Duration::from_millis(250);
const USER_AGENT_DEFAULT: &str = "Maglev";
const WHOLE_FILE_NOTICE: &str = "Server sent the whole file again; starting over.";
const NO_RESUME_NOTICE: &str = "This server can't resume. Starting over.";
/// Governance tag Kotlin sends while the phone has no validated network. It pauses URL downloads only.
const OFFLINE_TAG: &str = "offline";
/// The text `attempt.error` carries out of the redirect policy; `is_local_redirect` looks for it.
const LOCAL_REDIRECT_MSG: &str = "redirect to a device on the local network";
const BLOCKED_MSG: &str = "Blocked by your Wi-Fi-only or VPN setting.";
const AUTH_AGAIN_COPY: &str = "Sign in again: paste the link again.";
const REFUSED_COPY: &str = "The site refused this link. Open its page again, then retry.";
const REFUSED_PROBE_COPY: &str =
    "The site refused this link. Open the page in Maglev's browser and start the download from there, or paste a fresh link.";
const EXPIRED_COPY: &str = "This link has expired. Paste a new one.";
/// A link whose only secret was its query (`keep_link`) came back from a restart without it: the phone's store had no
/// whole link for it, couldn't open it (its Keystore key is gone), or held one for another path. Nobody has to sign in.
const NOT_KEPT_COPY: &str = "Paste the link again to continue.";
/// A link from a video-site read: the app reads the page again for a fresh one (`refreshVideoSiteDownload`). The card
/// offers Update, or Paste new link once an unlisted page gave none, so the words name no button.
const READ_EXPIRED_COPY: &str = "This link expired. It needs a fresh one to continue.";
const STALLED_COPY: &str = "The server stopped sending data. Try again later.";
const LOCAL_REDIRECT_COPY: &str = "A redirect tried to send Maglev to a device on your network, so it stopped.";
const LAN_ADDRESS_COPY: &str = "This address points to a device on your network.";

/// HLS and DASH downloads: probe, transfer, join and refresh live in this child module.
mod stream_run;
/// Several connections for one link download.
mod segments;

use segments::{Parts, PartsEnd, PartsShared};

mod options;
mod record;
mod manager;
pub use manager::set_kept_links;
mod dispatch;
mod actions;
mod govern;
mod transfer;
mod files;
/// Files already in the folder: the first look, and the user's answer.
mod existing_run;
mod conn_test;
pub use conn_test::ConnTest;
use existing_run::Inspect;

pub use self::options::{AudioConvert, DownloadOptions, ExpectedHash, HeaderOptions, HostCookie};
pub use self::record::{DlErrInfo, DlRecord};
// Code moved out of this file names `super::stream` and `super::content_disposition`; these keep both
// paths pointing at the http_dl modules they meant before the move.
use super::{content_disposition, stream};
use self::files::{delete_files, delete_partial, finish_files, sniff_part, stage_name, ts_name};

fn clip_text(s: Option<&str>, max: usize) -> String {
    s.map(str::trim).unwrap_or("").chars().filter(|c| !c.is_control()).take(max).collect()
}

/// `name` with its extension replaced by `.<ext>` (added when there is none). The converted sound goes into `<name>`, and
/// players and the media store pick the type from the extension, so a link ending in `.mp4` or an old `.m4a` default must
/// not keep its own. Only a short letters-and-digits ending counts as an extension: `Live at 3.30pm` stays whole.
fn with_extension(name: &str, ext: &str) -> String {
    let stem = match name.rsplit_once('.') {
        Some((stem, e))
            if !stem.is_empty() && (1..=5).contains(&e.len()) && e.chars().all(|c| c.is_ascii_alphanumeric()) =>
        {
            stem
        }
        _ => name,
    };
    format!("{stem}.{ext}")
}

/// The file extension of an `audio_format` that has a post-step (`mp3`, `opus`, and `m4a`, which writes the tags);
/// `None` when the site's sound is kept as it is.
fn convert_ext(format: Option<&str>) -> Option<&'static str> {
    match format {
        Some("mp3") => Some("mp3"),
        Some("opus") => Some("opus"),
        Some("m4a") => Some("m4a"),
        _ => None,
    }
}

fn parse_options(json: &str) -> Result<DownloadOptions, EngineError> {
    let t = json.trim();
    if t.is_empty() || t == "null" {
        return Ok(DownloadOptions::default());
    }
    let mut o: DownloadOptions = serde_json::from_str(t)
        .map_err(|_| EngineError::new(ErrorCode::InvalidArgument, "Those download options aren't valid"))?;
    if let Some(s) = o.segments {
        if !(1..=segments::MAX_PARTS).contains(&s) {
            return Err(EngineError::new(ErrorCode::InvalidArgument, "Use 1 to 32 connections"));
        }
    }
    // A stream count outside the range is not an error: the setting only ever offers 3 to 12, so anything else is a
    // stale or hand-made value and is pulled into range.
    o.stream_chunks = o.stream_chunks.map(|n| n.clamp(1, super::stream::MAX_IN_FLIGHT as u32));
    if o.expected_hash.is_some() {
        return Err(EngineError::new(
            ErrorCode::Unsupported,
            "Checking a checksum isn't available yet",
        ));
    }
    match o.audio_format.as_deref() {
        None => {}
        // M4A keeps the site's AAC sound and writes the tags into it afterwards, a post-step like Opus. A plain file that
        // is already the sound is kept as it is when the tags can't be written; a stream's or a video's sound is copied
        // out as before.
        Some("m4a") => {
            o.audio_as_is = !o.extract_audio && o.stream.is_none();
            o.extract_audio = true;
        }
        Some("mp3") => {
            if !crate::mp3::kbps_allowed(o.mp3_bitrate.unwrap_or(0)) {
                return Err(EngineError::new(ErrorCode::InvalidArgument, "Those download options aren't valid"));
            }
            // The conversion reads the one downloaded file, exactly like extracting audio does.
            o.extract_audio = true;
        }
        // Opus has no bit rate to choose: the packets are kept as they are.
        Some("opus") => o.extract_audio = true,
        Some(_) => return Err(EngineError::new(ErrorCode::InvalidArgument, "Those download options aren't valid")),
    }
    Ok(o)
}

/// Runtime only: credentials, request headers, the task and the speed meter.
#[derive(Default)]
struct Live {
    auth: Option<(String, String)>,
    cookie: Option<String>,
    referer: Option<String>,
    user_agent: Option<String>,
    /// Stream downloads only: the page's `Origin` and the per-host cookies (memory only, like `cookie`).
    origin: Option<String>,
    /// Direct files: the `Origin` kept for the one retry after a refusal (never sent first).
    retry_origin: Option<String>,
    host_cookies: Vec<(String, String)>,
    /// The site's other headers (`HeaderOptions::extra`), memory only like the cookie.
    extra: Vec<(String, String)>,
    /// `options.parts` of a video-site download (the audio link is signed, so it is memory only).
    two_files: Option<PartsSpec>,
    task: Option<JoinHandle<()>>,
    /// Held by the task that works on this download's files. An aborted task stops only at its next await, so the
    /// next one waits here for it: two tasks never write the same part file, and no progress is read too early.
    turn: Arc<tokio::sync::Mutex<()>>,
    attempts: u32,
    denied: u32,
    bps: u64,
    /// Stall retries since the last healthy minute. Progress does not reset it (a trickle must not buy more tries).
    stalls: u32,
    /// Active, but no byte for 30 s.
    stalled: bool,
    /// The positions of a download that runs over several connections right now.
    parts: Option<Arc<PartsShared>>,
    /// The last `held` the timing pass saw; bytes between two readings are what was downloaded.
    acct: Option<u64>,
    /// Bytes written that came over mobile data and are not yet counted by the timing pass (Boost).
    mobile_bytes: Arc<AtomicU64>,
    /// Stream downloads: segments being fetched over mobile data right now.
    stream_mobile: u32,
    /// Share links: the file's own address found behind the share link, with the cookie its host set on the way.
    /// Memory only: the host signs it and the signature runs out, so it is read again after a restart, a refusal,
    /// Retry and Change link (`specs/cloud-share-links`). `None` for any other link.
    direct: Option<Resolved>,
    /// Counts every write or deletion of this download's sidecar made under the list lock: each event it steps, and
    /// the steps outside the machine that touch the sidecar (the shutdown's last write, a restart from 0, the
    /// extension a nameless file takes). A transfer's periodic sidecar write is flushed to the disk with the list
    /// unlocked, then put in place under the lock only while this count is the one it read before taking its
    /// snapshot: anything in between has written or deleted the sidecar itself, and an older snapshot landing after
    /// it would undo that. Bumped through `Live::sidecar_changed` only. `specs/sidecar-flush` models this.
    side_epoch: u64,
    /// When the probe left its HTTP/1.1 connection idle in the download's client (its one-byte answer read to the
    /// end): the first part of a split taken soon after goes out on that client and so on that connection.
    warm_probe: Option<std::time::Instant>,
}

impl Live {
    /// Marks that the sidecar was just written or deleted under the list lock, so a periodic write staged before it
    /// is dropped (`Downloads::save_side`).
    fn sidecar_changed(&mut self) {
        self.side_epoch = self.side_epoch.wrapping_add(1);
    }
}

/// The address a request for bytes goes to: the share link's file address when one was found, else the link itself.
fn target_url(rec: &DlRecord, live: &Live) -> String {
    live.direct.as_ref().map(|d| d.url.clone()).unwrap_or_else(|| rec.url.clone())
}

/// The user name and password a request for bytes carries. A share link's file address is on another server (Google's
/// or MediaFire's file host), which must never see the password typed for the link.
fn bytes_auth(live: &Live) -> Option<&(String, String)> {
    live.auth.as_ref().filter(|_| live.direct.is_none())
}

#[derive(Default)]
struct Inner {
    records: BTreeMap<String, DlRecord>,
    live: HashMap<String, Live>,
}

#[derive(Serialize, Deserialize, Default)]
struct StoreFile {
    version: u32,
    downloads: Vec<DlRecord>,
}

// ---- pure helpers ---------------------------------------------------------------------------------------------

/// How often a running download's timing is written to disk. A crash or kill loses at most this much.
const TIMING_SAVE_EVERY: Duration = Duration::from_secs(30);

/// One second of timing for one download. Time counts while it is `Downloading` or `Verifying`:
/// joining a video's separate video and audio parts happens in `Verifying` and can take a while, and "Done in"
/// must cover it. Bytes count only while `Downloading`, since nothing is fetched during the join.
/// Returns whether the timing changed, so the caller knows the record changed.
fn account_one(rec: &mut DlRecord, live: &mut Live, elapsed: Duration, metered: bool) -> bool {
    let downloading = rec.state == State::Downloading;
    let timed = downloading || rec.state == State::Verifying;
    rec.timing.tick(elapsed, timed);
    let got = gained(&mut live.acct, downloading, rec.held);
    add_down_split(rec, live, got, metered);
    timed
}

/// Counts `got` downloaded bytes: those Boost fetched over mobile data go to the mobile side whatever the default
/// network is, the rest follow `metered`. The mobile bytes are counted as they are written, so a pass that sees fewer
/// new bytes than that leaves the rest for the next one.
fn add_down_split(rec: &mut DlRecord, live: &Live, got: u64, metered: bool) {
    let pending = live.mobile_bytes.load(Ordering::Relaxed);
    let m = pending.min(got);
    if m > 0 {
        live.mobile_bytes.fetch_sub(m, Ordering::Relaxed);
    }
    rec.timing.add_down(got - m, metered);
    if m > 0 {
        rec.timing.add_boost_down(m);
    }
}

/// A download leaves `Downloading` (or the machine ran an event while it downloads): counts the bytes of the stretch
/// that ended. Call it before the effects touch `held`.
fn account_leave(rec: &mut DlRecord, live: &mut Live, before: State, metered: bool) {
    if before == State::Downloading {
        let got = gained(&mut live.acct, true, rec.held);
        add_down_split(rec, live, got, metered);
    }
}

/// After a state change: the baseline follows `held` so bytes already on disk at a resume are never counted, and
/// the finish is stamped once.
fn account_settle(rec: &mut DlRecord, live: &mut Live, now: i64) {
    live.acct = Some(rec.held);
    rec.timing.observe_finished(rec.state == State::Finished, now);
}

/// `scheme://host[:port]/path` with no user name, password, query or fragment. Safe to show and to log. A share link
/// whose file is named in its query (`drive.google.com/uc?id=`, MediaFire's `/?KEY`) keeps that part
/// (`share_link::file_id_query`, as the resume file does): without it two files there would look like one download, and
/// the share card would call a new file "Already in Maglev".
pub fn display_url(url: &str) -> String {
    match reqwest::Url::parse(url) {
        Ok(u) => {
            let host = u.host_str().unwrap_or("");
            let port = u.port().map(|p| format!(":{p}")).unwrap_or_default();
            let id = share_link::file_id_query(url).map(|q| format!("?{q}")).unwrap_or_default();
            format!("{}://{}{}{}{}", u.scheme(), host, port, u.path(), id)
        }
        Err(_) => String::new(),
    }
}

/// The URL as we store it: no credentials and no fragment. Returns the credentials separately.
fn split_credentials(mut u: reqwest::Url) -> (reqwest::Url, Option<(String, String)>) {
    let user = super::content_disposition::percent_decode(u.username());
    let pass = u.password().map(super::content_disposition::percent_decode);
    let auth = if user.is_empty() && pass.is_none() {
        None
    } else {
        Some((
            String::from_utf8_lossy(&user).into_owned(),
            pass.map(|p| String::from_utf8_lossy(&p).into_owned()).unwrap_or_default(),
        ))
    };
    let _ = u.set_username("");
    let _ = u.set_password(None);
    u.set_fragment(None);
    (u, auth)
}

fn parse_http_url(raw: &str) -> Result<(reqwest::Url, Option<(String, String)>), EngineError> {
    let parsed = reqwest::Url::parse(raw.trim());
    let url_ok = matches!(&parsed, Ok(u) if (u.scheme() == "http" || u.scheme() == "https") && u.host_str().is_some());
    // The machine owns the rule: only http and https start a download.
    let (_, effects) = step(State::None, Event::Add { url_ok });
    if effects.contains(&Effect::RejectInvalidSource) {
        return Err(EngineError::new(
            ErrorCode::InvalidSource,
            "That isn't a link. Use a link that starts with http or https.",
        ));
    }
    let u = parsed.map_err(|_| EngineError::new(ErrorCode::InvalidSource, "That link doesn't look right."))?;
    Ok(split_credentials(u))
}

/// Maps a governance tag from `setTransfersAllowed` to a pause reason.
pub fn reason_for_tag(tag: &str) -> PauseReason {
    match tag {
        "battery" | "charging_only" => PauseReason::Battery,
        "schedule" => PauseReason::Schedule,
        "storage_full" | "storage_unavailable" => PauseReason::Storage,
        "offline" => PauseReason::Offline,
        _ => PauseReason::Network,
    }
}

/// Does any blocking tag come from the Wi-Fi-only or VPN-only setting? `offline` does not count: a probe while
/// offline just fails as a network error, and an add while offline is paused instead.
fn blocks_network(tags: &[String]) -> bool {
    tags.iter().any(|t| t != OFFLINE_TAG && reason_for_tag(t) == PauseReason::Network)
}

/// The tags that pause one download: an exempt one ignores the exemptable rule tags.
fn effective_blocked(allowed_anyway: bool, blocked: &[String]) -> Vec<String> {
    blocked
        .iter()
        .filter(|t| !(allowed_anyway && crate::scheduler::is_exemptable(t)))
        .cloned()
        .collect()
}

/// Tags that only concern torrents (`seed_metered`) never pause a link download.
fn download_tags(blocked: &[String]) -> Vec<String> {
    blocked
        .iter()
        .filter(|t| t.as_str() != crate::scheduler::TAG_SEED_METERED)
        .cloned()
        .collect()
}

/// How user-actionable a blocking tag is; the lowest rank wins when several apply.
fn tag_rank(tag: &str) -> u8 {
    match tag {
        "storage_unavailable" => 0,
        "storage_full" => 1,
        "battery" | "charging_only" => 3,
        "schedule" => 4,
        "offline" => 5,
        _ => 2, // Wi-Fi only, VPN only and any tag we don't know
    }
}

/// The tag a download pauses for: the most user-actionable blocking one (first among equals).
fn top_block(blocked: &[String]) -> Option<&String> {
    blocked.iter().min_by_key(|t| tag_rank(t))
}

/// The tag `paused_by` shows for a storage pause: the real governance tag, else the one it already had, else
/// `storage_full` (no space found by the probe or the write).
fn storage_pause_tag(tag: Option<&str>, existing: Option<&str>) -> String {
    let is_storage = |t: &&str| matches!(*t, "storage_full" | "storage_unavailable");
    tag.filter(is_storage).or(existing.filter(is_storage)).unwrap_or("storage_full").to_string()
}

/// The governance event that applies to a download in `state` for the blocked tags, with the tag to remember.
/// A working, waiting or probing download pauses for the top tag. Nothing else is touched here.
fn gov_event(state: State, blocked: &[String]) -> Option<(Event, String)> {
    match state {
        State::Downloading | State::Queued | State::Resolving => {
            top_block(blocked).map(|t| (Event::GovBlock(reason_for_tag(t)), t.clone()))
        }
        _ => None,
    }
}

/// True when the error, or anything it wraps, says the redirect policy refused a local address.
fn chain_contains(e: &(dyn std::error::Error + 'static), needle: &str) -> bool {
    let mut cur: Option<&(dyn std::error::Error + 'static)> = Some(e);
    while let Some(x) = cur {
        if x.to_string().contains(needle) {
            return true;
        }
        cur = x.source();
    }
    false
}

fn is_local_redirect(e: &reqwest::Error) -> bool {
    chain_contains(e, LOCAL_REDIRECT_MSG)
}

/// The event for a request that failed because of the local-network rules.
fn refusal_event(r: Refusal) -> Event {
    match r {
        Refusal::LanAddress => Event::LanAddress,
        Refusal::Redirect => Event::LocalRedirect,
    }
}

/// Free bytes for a normal app on the file system holding `path` (the nearest existing parent when the folder is
/// not created yet). `None` when it can't be read; callers then let the download go on.
pub fn free_space(path: &Path) -> Option<u64> {
    space_at(path).map(|s| s.free)
}

/// Free and total bytes of the file system holding `path` (the nearest existing parent when the folder is not
/// created yet). The total is what a stream's size estimate is checked against (`plan::usable_est`). `None` when it
/// can't be read.
#[cfg(unix)]
pub fn space_at(path: &Path) -> Option<Space> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let mut p = path.to_path_buf();
    while !p.exists() {
        if !p.pop() {
            return None;
        }
    }
    let c = CString::new(p.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a valid NUL-terminated path and `st` is a valid, zeroed out-parameter.
    let rc = unsafe { libc::statvfs(c.as_ptr(), &mut st) };
    if rc != 0 {
        return None;
    }
    let bs = if st.f_frsize > 0 { st.f_frsize as u64 } else { st.f_bsize as u64 };
    Some(Space { free: (st.f_bavail as u64).saturating_mul(bs), total: (st.f_blocks as u64).saturating_mul(bs) })
}

#[cfg(not(unix))]
pub fn space_at(_path: &Path) -> Option<Space> {
    None
}

/// True when `a` and `b` (or their nearest existing parents) are on the same file system, so writes to one use the
/// other's free space. Unknown counts as the same: the resume admission then counts a writer it can't place, which
/// can only hold a resume, never let one overcommit.
#[cfg(unix)]
pub fn same_volume(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    fn dev(path: &Path) -> Option<u64> {
        let mut p = path.to_path_buf();
        while !p.exists() {
            if !p.pop() {
                return None;
            }
        }
        std::fs::metadata(&p).ok().map(|m| m.dev())
    }
    match (dev(a), dev(b)) {
        (Some(x), Some(y)) => x == y,
        _ => true,
    }
}

#[cfg(not(unix))]
pub fn same_volume(_a: &Path, _b: &Path) -> bool {
    true
}

/// What the rows `(folder, bytes still to write)` on `folder`'s volume add up to. Each row costs a stat, so callers
/// build their rows once per pass.
pub fn need_on_volume(rows: &[(PathBuf, u64)], folder: &Path) -> u64 {
    rows.iter()
        .filter(|(f, n)| *n > 0 && same_volume(f, folder))
        .fold(0u64, |a, (_, n)| a.saturating_add(*n))
}

pub fn state_name(s: State) -> &'static str {
    match s {
        State::None => "resolving",
        State::Resolving => "resolving",
        State::Queued => "queued",
        State::Downloading => "downloading",
        State::Paused(_) => "paused",
        State::Verifying => "verifying",
        State::Finished => "finished",
        State::NeedsLink => "needs_link",
        State::Error(_) => "error",
        State::Gone => "gone",
    }
}

fn error_message(e: DlError, status: Option<u16>) -> String {
    match e {
        DlError::HttpStatus => match status {
            Some(404) | Some(410) => "The file isn't there anymore (404).".to_string(),
            Some(s) => format!("The server returned an error ({s})."),
            None => "The server returned an error.".to_string(),
        },
        DlError::Network => "Couldn't reach the server. Check your connection, then retry.".to_string(),
        DlError::FileChanged => FILE_CHANGED_MSG.to_string(),
        DlError::ChangedWhileDownloading => "The file changed on the server while downloading.".to_string(),
        DlError::NotAFile => "This link opens a web page, not a file.".to_string(),
        DlError::ChecksumMismatch => "File doesn't match the checksum.".to_string(),
        DlError::Permission => "Maglev can't write to that folder.".to_string(),
        DlError::LocalRedirect => LOCAL_REDIRECT_COPY.to_string(),
        DlError::LanAddress => LAN_ADDRESS_COPY.to_string(),
        DlError::StorageUnavailable => "The folder isn't available. Is the SD card in?".to_string(),
        DlError::FileTooLarge => {
            "This file is bigger than the card's format allows (4 GB). Use phone storage.".to_string()
        }
        DlError::Stalled => STALLED_COPY.to_string(),
        DlError::StreamProtected => crate::error::STREAM_PROTECTED_MSG.to_string(),
        DlError::StreamLive => crate::error::STREAM_LIVE_MSG.to_string(),
        DlError::StreamUnsupported => crate::error::STREAM_UNSUPPORTED_MSG.to_string(),
        DlError::MuxFailed => crate::error::MUX_FAILED_MSG.to_string(),
        DlError::SharePrivate => ShareProblem::Private.message().to_string(),
        DlError::ShareQuota => ShareProblem::Quota.message().to_string(),
        DlError::ShareNotAFile => ShareProblem::NotAFile.message().to_string(),
        DlError::ShareFolder => ShareProblem::Folder.message().to_string(),
        DlError::ShareGone => ShareProblem::Gone.message().to_string(),
        DlError::ShareChanged => ShareProblem::Changed.message().to_string(),
    }
}

/// The error of a download in `NeedsLink`. A 401, a 403 on a link that carried a user name and password
/// (`link_login`), or a restart that lost the secrets (no status), is a sign in. Any other 403 is a refused link
/// (`LINK_REFUSED`): sites refuse requests that lack the page's headers or carry a token that expired. Browser
/// cookies never make a 403 a sign in. Anything else (410, 404, an expired signed link) is an expired link.
///
/// `read_page`: the link came from a video-site read (`from_read`). Its signed query and the cookies the read set
/// lived in memory only, so a restart that lost them is an expired link, not a sign in: nobody signed in, and the
/// app reads the page again for a fresh link, which only `LINK_EXPIRED` and `LINK_REFUSED` trigger.
///
/// `page_on_resume`: the link answered a resume with a web page instead of the file. Nothing was lost to a restart,
/// so a link that carried a cookie or a signed query has expired; it does not ask for a sign in.
fn needs_link_info(status: Option<u16>, needs_login: bool, link_login: bool, read_page: bool, page_on_resume: bool) -> DlErrInfo {
    let refused = status == Some(403) && !link_login;
    let lost = status.is_none() && needs_login && !page_on_resume;
    let auth = status == Some(401) || (status == Some(403) && link_login) || (lost && !read_page);
    let (code, message) = if refused {
        ("LINK_REFUSED", REFUSED_COPY)
    } else if auth {
        ("AUTH_REQUIRED", AUTH_AGAIN_COPY)
    } else if read_page {
        ("LINK_EXPIRED", READ_EXPIRED_COPY)
    } else {
        ("LINK_EXPIRED", EXPIRED_COPY)
    };
    DlErrInfo { code: code.to_string(), message: message.to_string(), http_status: status }
}

/// What a download waits with when a restart couldn't give back its kept link (`keep_link`): `LINK_EXPIRED`, so no
/// sign-in is asked for and nothing retries it by itself, with words that say what to do.
fn not_kept_info() -> DlErrInfo {
    DlErrInfo { code: "LINK_EXPIRED".to_string(), message: NOT_KEPT_COPY.to_string(), http_status: None }
}

/// Is this a download that waits because a restart couldn't give back its kept link? The row then says "Paste the link
/// again to continue" (`link_not_kept` in the snapshot).
fn lost_kept_link(r: &DlRecord) -> bool {
    r.state == State::NeedsLink && r.keep_link && r.error.as_ref().is_some_and(|e| e.message == NOT_KEPT_COPY)
}

/// Can the phone keep this link whole across a restart (`keep_link`)? Only when its one secret is the query: a sign-in,
/// a cookie or the browser's cookies live in memory only and are never stored, a debrid link is renewed by its job, a
/// video-site read is read again from its page, and a stream is out of scope.
fn keeps_whole_link(rec: &DlRecord, signed_in: bool) -> bool {
    !signed_in
        && has_secret_query(&rec.url)
        && !rec.secret_link
        && !rec.from_read
        && rec.stream.is_none()
        && rec.video.is_none()
}

/// Is `url` the link of this download? After a restart a link with a secret query is saved without it, so a
/// download waiting for a new link (`needs_link`) also matches the same link by scheme, host and path: pasting it
/// again refreshes that download instead of adding a second one.
fn same_link(r: &DlRecord, url: &str, folder: &str) -> bool {
    if r.folder != folder || matches!(r.state, State::Finished | State::Gone) {
        return false;
    }
    r.url == url || (r.state == State::NeedsLink && r.needs_login && safe_url(&r.url) == safe_url(url))
}

/// The record as it is written to disk: no query that looks like a secret, and `final_url` cut down to host and path.
fn persisted(rec: &DlRecord) -> DlRecord {
    let mut r = rec.clone();
    r.final_url = r.final_url.as_deref().map(safe_url);
    if r.secret_link {
        // A debrid link can carry its secret in the path (AllDebrid), so only the host stays.
        r.url = origin_only(&r.url);
        r.final_url = r.final_url.as_deref().map(origin_only);
        r.needs_login = true;
    } else if has_secret_query(&r.url) {
        r.url = safe_url(&r.url);
        r.needs_login = true;
    }
    r.page_url = r.page_url.as_deref().and_then(persisted_page_url);
    r
}

/// The link a resume record may hold. A secret link (a debrid direct link, whose path is the secret) is cut to its
/// host: a resume always asks the debrid job for a fresh link, so the record never needs the path.
pub(super) fn sidecar_url(rec: &DlRecord) -> String {
    let url = rec.final_url.as_deref().unwrap_or(&rec.url);
    if rec.secret_link {
        origin_only(url)
    } else {
        url.to_string()
    }
}

/// The video mark a resume record carries (see `Sidecar::origin`), so a later add of the same video and quality can
/// continue the partial file. None for a plain link.
pub(super) fn sidecar_origin(rec: &DlRecord) -> Option<String> {
    rec.video.as_ref().and_then(|v| v.sidecar_origin())
}

/// `scheme://host[:port]/` of a link, for a link whose whole path is a secret.
pub(super) fn origin_only(url: &str) -> String {
    match reqwest::Url::parse(url) {
        Ok(u) => {
            let mut o = u.clone();
            o.set_path("/");
            o.set_query(None);
            o.set_fragment(None);
            let _ = o.set_username("");
            let _ = o.set_password(None);
            o.to_string()
        }
        Err(_) => String::new(),
    }
}

/// The page URL a download is added with: http(s) only, no blanks. `None` when there is nothing usable.
fn clean_page_url(raw: Option<&str>) -> Option<String> {
    let t = raw?.trim();
    let u = reqwest::Url::parse(t).ok()?;
    (matches!(u.scheme(), "http" | "https") && u.host_str().is_some()).then(|| t.to_string())
}

/// Is a link from a read of another video than the one this download is? When both the download and the new link
/// name their video (the `video` option: site and id, from the read), that settles it. Otherwise their pages are
/// compared by `PageKey`, so the same page spelled another way (`www.` or `m.`, a trailing slash, a share or
/// tracking query, `youtu.be`, or a secret query cut off when the record was saved) is the same video. Two hosts of
/// one site (TikTok's `vm.` share link against its `www.` page) can't be compared by path, so they are unknown.
/// Unknown on either side is not another video: the file checks still apply.
fn another_video(rec: &DlRecord, opts: &DownloadOptions) -> bool {
    let named = |v: Option<&crate::http_dl::existing::VideoMark>| v.map(|v| v.origin.trim().to_string()).filter(|o| !o.is_empty());
    if let (Some(a), Some(b)) = (named(rec.video.as_ref()), named(opts.video.as_ref())) {
        return a != b;
    }
    let old = rec.page_url.as_deref().and_then(PageKey::of);
    let new = clean_page_url(opts.page_url.as_deref()).as_deref().and_then(PageKey::of);
    match (old, new) {
        (Some(a), Some(b)) if a.host != b.host && site_of(&a.host) == site_of(&b.host) => false,
        (Some(a), Some(b)) => !a.same_page(&b),
        _ => false,
    }
}

/// The site a host belongs to: its last two labels, or three under a two-letter country code with a short second
/// level (`bbc.co.uk`). Close enough to tell one site's share hosts from another site.
fn site_of(host: &str) -> String {
    let labels: Vec<&str> = host.split('.').collect();
    let n = labels.len();
    let take = if n >= 3 && labels[n - 1].len() == 2 && labels[n - 2].len() <= 3 { 3 } else { 2 };
    labels[n.saturating_sub(take)..].join(".")
}

/// A taken link from a read names the video the download now is, so a later link is compared with that one. A
/// record with no video (from an older build, or a read with no id) takes it from the link.
fn take_video(rec: &mut DlRecord, opts: &DownloadOptions) {
    let Some(o) = opts.video.as_ref().map(|v| v.origin.trim()).filter(|o| !o.is_empty()) else {
        return;
    };
    match rec.video.as_mut() {
        Some(v) => v.origin = o.to_string(),
        None => rec.video = Some(crate::http_dl::existing::VideoMark { origin: o.to_string(), ..Default::default() }),
    }
}

/// A page link without the parts that change between copies of it: the host without `www.`, `m.` or `mobile.`,
/// the path without a trailing slash, and the query without share and tracking keys. YouTube's short forms
/// (`youtu.be/<id>`, `/shorts/<id>`, `/live/<id>`, `/embed/<id>`) become its watch page with only `v`.
#[derive(Debug, PartialEq)]
struct PageKey {
    host: String,
    path: String,
    query: Vec<(String, String)>,
}

impl PageKey {
    fn of(url: &str) -> Option<PageKey> {
        let u = reqwest::Url::parse(url).ok()?;
        let mut host = u.host_str()?.to_ascii_lowercase();
        for p in ["www.", "m.", "mobile."] {
            if let Some(rest) = host.strip_prefix(p) {
                host = rest.to_string();
                break;
            }
        }
        let path = u.path().trim_end_matches('/').to_string();
        let query: Vec<(String, String)> = u
            .query_pairs()
            .filter(|(k, _)| !share_key(&k.to_ascii_lowercase()))
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        let youtube = host == "youtube.com" || host == "music.youtube.com";
        let id = if host == "youtu.be" {
            path.trim_start_matches('/').split('/').next().map(str::to_string)
        } else if youtube && path == "/watch" {
            query.iter().find(|(k, _)| k == "v").map(|(_, v)| v.clone())
        } else if youtube {
            ["/shorts/", "/live/", "/embed/"]
                .iter()
                .find_map(|p| path.strip_prefix(p))
                .map(|rest| rest.split('/').next().unwrap_or("").to_string())
        } else {
            None
        };
        if let Some(id) = id.filter(|i| !i.is_empty()) {
            return Some(PageKey { host: "youtube.com".into(), path: "/watch".into(), query: vec![("v".into(), id)] });
        }
        Some(PageKey { host, path, query })
    }

    /// The same host and path, and no query key the two give different values. A key only one side has is no
    /// difference: the saved page may have lost its whole query to the secret rule (`persisted_page_url`).
    fn same_page(&self, other: &PageKey) -> bool {
        self.host == other.host
            && self.path == other.path
            && self.query.iter().all(|(k, v)| other.query.iter().filter(|(k2, _)| k2 == k).all(|(_, v2)| v2 == v))
    }
}

/// Query keys that sites and apps add when a page link is shared or tracked; they never name another video.
fn share_key(k: &str) -> bool {
    k.starts_with("utm_")
        || matches!(
            k,
            "si" | "feature" | "fbclid" | "gclid" | "igshid" | "igsh" | "_r" | "_t" | "ref" | "ref_src" | "share" | "s" | "t"
                | "lang" | "is_from_webapp" | "sender_device" | "sender_web_id" | "mibextid" | "pp"
        )
}

/// What is written to disk of a page URL: the secret-looking query keys are cut off (the rest stay, so a saved page
/// still names its video, as `watch?v=` does), and with them the fragment, a user name and a password. A URL that is
/// then empty is not saved. Records saved before kept no query at all; `PageKey::same_page` reads that as unknown.
fn persisted_page_url(url: &str) -> Option<String> {
    let kept = match reqwest::Url::parse(url) {
        Ok(mut u) if has_secret_query(url) || !u.username().is_empty() || u.password().is_some() => {
            let pairs: Vec<(String, String)> =
                u.query_pairs().filter(|(k, _)| !is_secret_key(k)).map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
            let _ = u.set_username("");
            let _ = u.set_password(None);
            u.set_fragment(None);
            if pairs.is_empty() {
                u.set_query(None);
            } else {
                u.query_pairs_mut().clear().extend_pairs(pairs);
            }
            u.to_string()
        }
        _ => url.to_string(),
    };
    (!kept.trim().is_empty()).then_some(kept)
}

/// Writes the resume record of a download that stops now: one offset, or the offsets of every segment when it runs
/// over several connections.
fn write_record_sidecar(rec: &DlRecord, live: &Live) {
    if !(can_resume(rec.resumable, rec.validator.as_deref(), rec.size) && !rec.name.is_empty()) {
        return;
    }
    let path = sidecar_path(Path::new(&rec.folder), &rec.name);
    let mut sc = Sidecar::new(&sidecar_url(rec), &rec.name, rec.size, rec.validator.clone()).with_origin(sidecar_origin(rec));
    match &live.parts {
        Some(p) => sc.segments = p.snapshot(),
        None => match single_pos_to_write(Sidecar::load(&path).as_ref(), rec.held) {
            Some(pos) => sc.set_single_pos(pos),
            None => return,
        },
    }
    let _ = sc.save(&path);
}

/// With no split run live, the single offset to record, or None to keep the sidecar on disk.
/// After a restart a split download's `held` is the sum of its parts, not a contiguous prefix. Writing it as one
/// offset (a pause, an offline pause or storage full before the parts start again) would make the next resume
/// skip the unfinished middle of every part and finish with holes. A split sidecar stays as it is; the parts run
/// (or its fall-back to one connection, which collapses to the prefix) owns it.
fn single_pos_to_write(existing: Option<&Sidecar>, held: u64) -> Option<u64> {
    match existing {
        Some(sc) if sc.is_split() => None,
        _ => Some(held),
    }
}

/// What `maglev-downloads.json` held, entry by entry.
struct ParsedStore {
    records: Vec<DlRecord>,
    /// Entries that could not be read (or had no id).
    skipped: usize,
    /// The file is not JSON or has no `downloads` list.
    unreadable: bool,
}

/// One bad entry never costs the good ones. Only the id and the kind of error are logged, never the link.
fn parse_store(bytes: &[u8]) -> ParsedStore {
    let unreadable = ParsedStore { records: vec![], skipped: 0, unreadable: true };
    let Ok(root) = serde_json::from_slice::<Value>(bytes) else {
        return unreadable;
    };
    let Some(items) = root.get("downloads").and_then(Value::as_array) else {
        return unreadable;
    };
    let mut records = Vec::new();
    let mut skipped = 0;
    for item in items {
        let id = item.get("id").and_then(Value::as_str).unwrap_or("?").to_string();
        match serde_json::from_value::<DlRecord>(item.clone()) {
            Ok(r) if !r.id.is_empty() => records.push(r),
            Ok(_) => {
                warn!("skipped a saved download with no id");
                skipped += 1;
            }
            Err(e) => {
                warn!("skipped a saved download ({id}): {:?}", e.classify());
                skipped += 1;
            }
        }
    }
    ParsedStore { records, skipped, unreadable: false }
}

fn corrupt_backup_name(now: i64) -> String {
    format!("maglev-downloads.corrupt-{now}.json")
}

// ---- resolving names ----------------------------------------------------------------------------------------------

/// reqwest's resolver, with every answer checked against the download's own `LanScope`. Runs for the
/// first request and for every redirect hop, so a public name that answers a private address is refused (DNS
/// rebinding).
struct GuardedResolver {
    scope: LanScope,
}

impl reqwest::dns::Resolve for GuardedResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().trim_end_matches('.').to_ascii_lowercase();
        let scope = self.scope.clone();
        Box::pin(async move {
            guarded_lookup(host, &scope).await.map(|v| Box::new(v.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

async fn guarded_lookup(
    host: String,
    scope: &LanScope,
) -> Result<Vec<SocketAddr>, Box<dyn std::error::Error + Send + Sync>> {
    let found: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0u16)).await?.collect();
    let ips: Vec<IpAddr> = found.iter().map(|a| a.ip()).collect();
    let keep = scope.keep(&host, &ips);
    if keep.is_empty() && !found.is_empty() {
        // The error chain carries the host, so `refusal` can tell the typed host (LAN_ADDRESS) from a redirect.
        return Err(format!("{LOCAL_REDIRECT_MSG} (host: {host})").into());
    }
    let addrs: Vec<SocketAddr> = found.into_iter().filter(|a| keep.contains(&a.ip())).collect();
    Ok(reachable_first(&host, addrs).await)
}

static CONNECT_TIMEOUT_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(15_000);

/// aria2's `--connect-timeout`, for every download in this process (default 15 s).
pub fn set_connect_timeout(d: Duration) {
    CONNECT_TIMEOUT_MS.store(d.as_millis().clamp(1, u64::MAX as u128) as u64, std::sync::atomic::Ordering::Relaxed);
}

fn connect_timeout() -> Duration {
    Duration::from_millis(CONNECT_TIMEOUT_MS.load(std::sync::atomic::Ordering::Relaxed))
}

/// aria2's `-k/--min-split-size`, for every download in this process: a file is split only when it holds at least
/// two parts of this size, and no part starts smaller. 0 keeps the engine's own rule (8 MiB files, 1 MiB parts).
pub fn set_min_split_size(bytes: u64) {
    segments::MIN_SPLIT_OVERRIDE.store(bytes, std::sync::atomic::Ordering::Relaxed);
}

/// How a part file is given its length before the bytes come (aria2's `--file-allocation`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileAllocation {
    /// The file grows as bytes are written (a split download still sets its length: its parts write at offsets).
    None,
    /// The length is set (sparse on most file systems): the engine's default.
    Trunc,
    /// The blocks are reserved on the disk (`posix_fallocate`, which writes zeros where the file system can't).
    Falloc,
}

static FILE_ALLOCATION: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(1);

/// aria2's `--file-allocation` for every download in this process: `none`, `trunc` (default), `falloc`, or
/// `prealloc` (the same as `falloc` here: both reserve the blocks before the download).
pub fn set_file_allocation(mode: FileAllocation) {
    let v = match mode {
        FileAllocation::None => 0,
        FileAllocation::Trunc => 1,
        FileAllocation::Falloc => 2,
    };
    FILE_ALLOCATION.store(v, std::sync::atomic::Ordering::Relaxed);
}

fn file_allocation() -> FileAllocation {
    match FILE_ALLOCATION.load(std::sync::atomic::Ordering::Relaxed) {
        0 => FileAllocation::None,
        2 => FileAllocation::Falloc,
        _ => FileAllocation::Trunc,
    }
}

/// Gives a fresh part file its length `total` as `--file-allocation` says. `split` is a download over several
/// connections, which writes at offsets and so always has its length set.
fn allocate(file: &File, total: u64, split: bool) -> io::Result<()> {
    allocate_as(file, total, split, file_allocation())
}

fn allocate_as(file: &File, total: u64, split: bool, mode: FileAllocation) -> io::Result<()> {
    if mode == FileAllocation::None && !split {
        return Ok(());
    }
    if file.metadata().map(|m| m.len()).unwrap_or(0) != total {
        file.set_len(total)?;
    }
    if mode == FileAllocation::Falloc && total > 0 {
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            // SAFETY: the descriptor is open for writing for as long as `file` lives.
            let r = unsafe { libc::posix_fallocate(file.as_raw_fd(), 0, total as libc::off_t) };
            if r != 0 && r != libc::EOPNOTSUPP && r != libc::EINVAL {
                return Err(io::Error::from_raw_os_error(r));
            }
        }
    }
    Ok(())
}

/// aria2's `--allow-overwrite`/`--auto-file-renaming=false` and yt-dlp's `--force-overwrites`/`--no-overwrites`
/// need the caller to decide about every file already at a download's name: set, a finished file there always waits
/// for an answer (`existing` on the download, `resolve_existing_download`) instead of the download taking a free name
/// on its own when the file differs.
pub fn set_hold_every_existing(on: bool) {
    existing_run::HOLD_EVERY.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// The address that answered a quick connect race, per host, and when (kept a few minutes).
fn reachable_memo() -> &'static parking_lot::Mutex<std::collections::HashMap<String, (std::time::Instant, IpAddr)>> {
    static M: std::sync::OnceLock<parking_lot::Mutex<std::collections::HashMap<String, (std::time::Instant, IpAddr)>>> =
        std::sync::OnceLock::new();
    M.get_or_init(Default::default)
}

/// Puts an address that actually connects first. A host with several addresses may have one that is black-holed
/// from this network (seen: one of GitHub's four asset servers): the connector tries them in order and gives each a
/// share of the connect timeout, so every connection of a split download lost seconds on it. Browsers race the
/// addresses instead; so does this, once per host every few minutes (TCP connects to 443, 150 ms apart, the first
/// to answer wins), and every connection after that starts on the winner. With no winner the order stays.
async fn reachable_first(host: &str, mut addrs: Vec<SocketAddr>) -> Vec<SocketAddr> {
    const KEEP: Duration = Duration::from_secs(300);
    if addrs.len() < 2 {
        return addrs;
    }
    let cached = reachable_memo().lock().get(host).filter(|(t, _)| t.elapsed() < KEEP).map(|(_, ip)| *ip);
    let winner = match cached {
        Some(ip) => Some(ip),
        None => {
            let mut set = tokio::task::JoinSet::new();
            for (i, a) in addrs.iter().take(6).enumerate() {
                let ip = a.ip();
                set.spawn(async move {
                    tokio::time::sleep(Duration::from_millis(150 * i as u64)).await;
                    match tokio::time::timeout(Duration::from_secs(3), tokio::net::TcpStream::connect((ip, 443))).await {
                        Ok(Ok(_)) => Some(ip),
                        _ => None,
                    }
                });
            }
            let mut won = None;
            let deadline = tokio::time::sleep(Duration::from_secs(4));
            tokio::pin!(deadline);
            loop {
                tokio::select! {
                    r = set.join_next() => match r {
                        Some(Ok(Some(ip))) => { won = Some(ip); break; }
                        Some(_) => continue,
                        None => break,
                    },
                    _ = &mut deadline => break,
                }
            }
            if let Some(ip) = won {
                reachable_memo().lock().insert(host.to_string(), (std::time::Instant::now(), ip));
            }
            won
        }
    };
    if let Some(ip) = winner {
        if let Some(i) = addrs.iter().position(|a| a.ip() == ip) {
            let a = addrs.remove(i);
            addrs.insert(0, a);
        }
    }
    addrs
}

/// Why a request was refused by the local-network rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    /// The typed host itself resolved onto the local network.
    LanAddress,
    /// A redirect led there.
    Redirect,
}

/// Looks for the refusal in an error chain. `typed_host` is the host of the link the user typed.
fn refusal(e: &(dyn std::error::Error + 'static), typed_host: &str) -> Option<Refusal> {
    let mut cur: Option<&(dyn std::error::Error + 'static)> = Some(e);
    while let Some(x) = cur {
        let msg = x.to_string();
        if let Some(at) = msg.find(LOCAL_REDIRECT_MSG) {
            let host = msg[at..].split("(host: ").nth(1).and_then(|r| r.split(')').next());
            return Some(match host {
                Some(h) if h.eq_ignore_ascii_case(typed_host.trim_end_matches('.')) => Refusal::LanAddress,
                _ => Refusal::Redirect,
            });
        }
        cur = x.source();
    }
    None
}

/// The addresses of a host, as text, for pinning.
async fn resolve_ips(host: &str) -> Result<Vec<String>, EngineError> {
    let found = tokio::net::lookup_host((host, 0u16))
        .await
        .map_err(|_| EngineError::new(ErrorCode::Network, "Couldn't find that address. Check your connection."))?;
    let mut ips: Vec<String> = found.map(|a| a.ip().to_string()).collect();
    ips.sort();
    ips.dedup();
    if ips.is_empty() {
        return Err(EngineError::new(ErrorCode::Network, "Couldn't find that address. Check your connection."));
    }
    Ok(ips)
}

/// Downloads Boost never touches: a debrid link, anything signed in (a cookie, basic auth) that a second address
/// would not be allowed to use, and hosts that sign links for one address.
fn boost_skips(r: &DlRecord, live: &Live) -> bool {
    r.secret_link
        || r.debrid_job_id.is_some()
        || live.cookie.is_some()
        || !live.host_cookies.is_empty()
        || live.auth.is_some()
        || boost::skip_host(&host_of(&r.url))
        || r.final_url.as_deref().is_some_and(|u| boost::skip_host(&host_of(u)))
}

fn host_of(url: &str) -> String {
    reqwest::Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_default()
}

/// The size of one ranged request for a link that must not be fetched with a single long request, or `None`.
/// YouTube's media servers (`googlevideo.com/videoplayback`) slow one long request for an adaptive (DASH) format
/// to a crawl, and that includes a plain request for a small audio file. yt-dlp avoids it by asking for 10 MiB
/// ranges (`http_chunk_size`). A progressive format carries `ratebypass=yes` and needs nothing.
fn chunk_span(url: &str) -> Option<u64> {
    let u = reqwest::Url::parse(url).ok()?;
    let host = u.host_str()?.to_ascii_lowercase();
    // Bilibili's video CDNs answer only bounded ranges: `bytes=0-` and a plain GET get 403.
    let bili = host.ends_with(".bilivideo.com")
        || host.ends_with(".bilivideo.cn")
        || (host.starts_with("upos-") && (host.ends_with(".akamaized.net") || host.ends_with(".bilivideo.com")));
    if bili && u.path().ends_with(".m4s") {
        return Some(PART_CHUNK);
    }
    if !(host == "googlevideo.com" || host.ends_with(".googlevideo.com")) || u.path() != "/videoplayback" {
        return None;
    }
    if u.query_pairs().any(|(k, v)| k == "ratebypass" && v == "yes") {
        return None;
    }
    Some(PART_CHUNK)
}

const FILE_CHANGED_MSG: &str = "That link points to a different file";
const CANT_CONTINUE_MSG: &str = "That link can't continue from where this download stopped";
const CHANGED_MEANWHILE_MSG: &str = "The download changed while the link was checked";

/// What a checked new link puts on a download: the link, the secrets that go with it (memory only), and the page.
struct NewLinkBind<'a> {
    clean: &'a reqwest::Url,
    final_url: &'a str,
    auth: Option<(String, String)>,
    opts: &'a DownloadOptions,
    /// The local-network permission the link goes on with: asked for now, or carried from the old link.
    allow_lan: bool,
    pinned: Vec<String>,
}

impl NewLinkBind<'_> {
    fn apply(&self, rec: &mut DlRecord, live: &mut Live) {
        let h = self.opts.headers.clone().unwrap_or_default();
        let host_cookies = h.host_cookies();
        rec.url = self.clean.to_string();
        rec.final_url = Some(self.final_url.to_string());
        rec.status = None;
        rec.needs_login = self.auth.is_some()
            || h.cookie.is_some()
            || !host_cookies.is_empty()
            || has_secret_query(&rec.url)
            || rec.secret_link;
        rec.link_login = self.auth.is_some();
        rec.allow_lan = self.allow_lan;
        rec.lan_pinned = self.pinned.clone();
        if let Some(p) = clean_page_url(self.opts.page_url.as_deref()) {
            rec.page_url = Some(p);
        }
        take_video(rec, self.opts);
        rec.keep_link = keeps_whole_link(rec, self.auth.is_some() || h.cookie.is_some() || !host_cookies.is_empty());
        live.auth = self.auth.clone();
        live.extra = h.extra_pairs();
        live.cookie = h.cookie;
        live.referer = h.referer;
        live.user_agent = h.user_agent;
        live.origin = h.origin;
        live.retry_origin = h.retry_origin;
        live.host_cookies = host_cookies;
        live.attempts = 0;
        live.denied = 0;
        // A new link is read again by the transfer, never sent to the old link's file address.
        live.direct = None;
    }
}

/// How a paused download that holds bytes may take a link (`specs/link-downloads`). The size must be known on both
/// sides and equal, and the server must be able to continue (a range answer and a validator of its own, or no
/// validator but a 206 and a size, see `link_can_continue`). Then the
/// bytes are kept when the ETag or date agree, or when slices of the new link equal the same bytes on disk
/// (`overlap`, see `overlap_matches`): validators belong to one server, so a mirror on another host rarely repeats
/// them, while the same bytes prove the same file. An unknown size can't be checked either way. With no bytes there
/// is nothing to keep: an unknown record takes any link, a known one still wants the same file.
fn paused_link_fit(
    size: Option<u64>,
    validator: Option<&str>,
    held: u64,
    info: &ProbeInfo,
    overlap: Option<bool>,
) -> Result<(), &'static str> {
    if held == 0 {
        let known = size.is_some() && validator.is_some();
        return if !known || link_matches(size, validator, info) { Ok(()) } else { Err(FILE_CHANGED_MSG) };
    }
    let Some(total) = size else {
        return Err(CANT_CONTINUE_MSG);
    };
    if info.size != Some(total) {
        return Err(FILE_CHANGED_MSG);
    }
    if !link_can_continue(info) {
        return Err(CANT_CONTINUE_MSG);
    }
    if validators_agree(validator, info) || overlap == Some(true) {
        Ok(())
    } else {
        Err(FILE_CHANGED_MSG)
    }
}

/// Can a download be continued from a position, with `Range`? The probe says so (`resumable`): a range answer and a
/// size, with a validator for `If-Range` or without one. A record with no validator (a link that has no ETag or date:
/// its first probe got a 206 with a total, or a new link was accepted because slices of it equal the bytes on disk)
/// resumes with a plain `Range`: its size is then what it is checked against, see `bare_resume_holds` and
/// `Downloads::recheck_bare`.
fn can_resume(resumable: bool, validator: Option<&str>, size: Option<u64>) -> bool {
    resumable && (validator.is_some() || size.is_some())
}

/// A new link that can serve a continuation: the probe says so, or it has no ETag or date but answered the range
/// probe with a 206 and a size (the overlap slices then prove the ranges and the bytes).
fn link_can_continue(info: &ProbeInfo) -> bool {
    info.resumable || (info.validator.is_none() && info.probe_was_206 && info.size.is_some())
}

/// Both sides have a validator and it is the same one.
fn validators_agree(stored: Option<&str>, info: &ProbeInfo) -> bool {
    matches!((stored, info.validator.as_deref()), (Some(a), Some(b)) if a == b)
}

/// The most time the slices of one overlap check may take in all.
const OVERLAP_TIMEOUT: Duration = Duration::from_secs(60);

/// What an overlap check reads and what it must still find when it decides: the part file's complete ranges as they
/// were when the old link had stopped writing, and the record facts they belong to.
struct OverlapPlan {
    part: PathBuf,
    slices: Vec<(u64, u64)>,
    /// The resume record the new link takes over (split layouts survive), written with the new link's validator.
    segments: Vec<Segment>,
    name: String,
    size: Option<u64>,
    validator: Option<String>,
    held: u64,
    part_len: u64,
}

impl OverlapPlan {
    /// A check is wanted when the paused download holds bytes, both sizes are known and equal, the new link can
    /// continue, and the validators don't vouch for the file by themselves. Only bytes known to be written are
    /// compared: the one run `[0, held)` of a single connection, or the finished stretch of each part of a split
    /// download (its holes are not on disk yet).
    fn take(rec: &DlRecord, live: &Live, info: &ProbeInfo) -> Option<Self> {
        let total = rec.size?;
        if rec.held == 0
            || rec.name.is_empty()
            || rec.stream.is_some()
            || info.size != Some(total)
            || !link_can_continue(info)
            || validators_agree(rec.validator.as_deref(), info)
        {
            return None;
        }
        let folder = PathBuf::from(&rec.folder);
        let segments = match &live.parts {
            Some(p) => p.snapshot(),
            None => match Sidecar::load(&sidecar_path(&folder, &rec.name)) {
                Some(sc) if sc.is_split() => sc.segments,
                _ => vec![Segment { start: 0, end: total.saturating_sub(1), pos: rec.held }],
            },
        };
        let slices = overlap_slices(&complete_ranges(&segments));
        if slices.is_empty() {
            return None;
        }
        let part = part_path(&folder, &rec.name);
        let part_len = std::fs::metadata(&part).map(|m| m.len()).ok()?;
        Some(OverlapPlan {
            part,
            slices,
            segments,
            name: rec.name.clone(),
            size: rec.size,
            validator: rec.validator.clone(),
            held: rec.held,
            part_len,
        })
    }

    /// Nothing the check relied on moved while it ran: the same file, the same bytes on disk.
    fn still_holds(&self, rec: &DlRecord) -> bool {
        rec.name == self.name
            && rec.size == self.size
            && rec.validator == self.validator
            && rec.held == self.held
            && std::fs::metadata(&self.part).map(|m| m.len()).ok() == Some(self.part_len)
    }
}

/// Why a slice could not be read.
enum SliceErr {
    /// The request or the body failed on the way: the link may be fine, try again.
    Net,
    /// The server answered, but not with a 206 (a refusal, a busy host, a redirect to a page, no ranges): its status.
    Status(u16),
    /// A 206 that is not the range asked for, or whose body is not that long.
    Wrong,
    /// A 206 that is a web page, or text, JSON or XML that is not the range asked for: the link leads to a page now.
    Page,
}

/// Fetches `len` bytes at `off` of a link: one ranged GET with the link's own headers, cookies and sign-in,
/// through the same client (proxy, address guard, timeouts). Gives the bytes and the file's total size from
/// `Content-Range` (`None` for `*`).
async fn fetch_slice_checked(
    client: &Client,
    url: &str,
    auth: Option<&(String, String)>,
    hdrs: &LinkHeaders,
    off: u64,
    len: u64,
) -> Result<(Vec<u8>, Option<u64>), SliceErr> {
    let last = off.checked_add(len).and_then(|e| e.checked_sub(1)).ok_or(SliceErr::Wrong)?;
    let mut b = hdrs.apply(client.get(url).header(ACCEPT_ENCODING, "identity").header(RANGE, format!("bytes={off}-{last}")), url);
    if let Some((u, p)) = auth {
        b = b.basic_auth(u, Some(p));
    }
    let mut resp = send_following(client, b, &hdrs.picker(url)).await.map_err(|_| SliceErr::Net)?;
    let status = resp.status().as_u16();
    if status != 206 {
        return Err(SliceErr::Status(status));
    }
    let cr = resp.headers().get(CONTENT_RANGE).and_then(|v| v.to_str().ok());
    let ct = resp.headers().get(CONTENT_TYPE).and_then(|v| v.to_str().ok());
    let span_ok = cr.and_then(content_range_span) == Some((off, last));
    // Judged as a resume judges its answer (`resume_met_a_page`): a page is not another file, only a link that ran
    // out, and a text file's own range is still its bytes.
    if super::rules::is_page(ct) || (ct.is_some() && super::rules::not_a_file(ct) && !span_ok) {
        return Err(SliceErr::Page);
    }
    if !span_ok {
        return Err(SliceErr::Wrong);
    }
    let total = cr.and_then(parse_content_range).and_then(|(_, _, t)| t);
    let mut got: Vec<u8> = Vec::with_capacity(len as usize);
    while let Some(chunk) = resp.chunk().await.map_err(|_| SliceErr::Net)? {
        got.extend_from_slice(&chunk);
        if got.len() as u64 > len {
            return Err(SliceErr::Wrong);
        }
    }
    if got.len() as u64 == len {
        Ok((got, total))
    } else {
        Err(SliceErr::Wrong)
    }
}

/// `fetch_slice_checked` for the overlap check: anything but the exact bytes is `None`.
async fn fetch_slice(
    client: &Client,
    url: &str,
    auth: Option<&(String, String)>,
    hdrs: &LinkHeaders,
    off: u64,
    len: u64,
) -> Option<Vec<u8>> {
    fetch_slice_checked(client, url, auth, hdrs, off, len).await.ok().map(|x| x.0)
}

/// `bytes 10-19/100` gives `(10, 19)`.
fn content_range_span(v: &str) -> Option<(u64, u64)> {
    let rest = v.trim().strip_prefix("bytes ")?;
    let (span, _total) = rest.split_once('/')?;
    let (a, b) = span.split_once('-')?;
    Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
}

fn read_local(part: &Path, off: u64, len: u64) -> io::Result<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = File::open(part)?;
    f.seek(SeekFrom::Start(off))?;
    let mut buf = vec![0u8; len as usize];
    f.read_exact(&mut buf)?;
    Ok(buf)
}

/// Do the new link's bytes at each slice equal the bytes on disk? Any difference, short read, refusal or time-out
/// is "no": the link is then treated as another file and the user chooses. Reads the network, never the record.
async fn overlap_matches(
    client: &Client,
    url: &str,
    auth: Option<&(String, String)>,
    hdrs: &LinkHeaders,
    plan: &OverlapPlan,
) -> bool {
    let all = async {
        for &(off, len) in &plan.slices {
            let Some(remote) = fetch_slice(client, url, auth, hdrs, off, len).await else {
                return false;
            };
            match read_local(&plan.part, off, len) {
                Ok(local) if local == remote => {}
                _ => return false,
            }
        }
        true
    };
    tokio::time::timeout(OVERLAP_TIMEOUT, all).await.unwrap_or(false)
}

/// What asking the link of a validator-less record found.
enum Recheck {
    /// The same bytes sit before the resume offset and the size is the saved one.
    Same,
    /// Another file now: other bytes, another total, or nothing like the part file.
    Differs,
    /// Nothing to compare yet: the network failed, or the final look got a busy or failing host (408, 429, 5xx) or
    /// any other answer that is not a range (a 200 from a node that ignores `Range`). Ask again after the usual
    /// back-off; the retries running out end it as any unreachable link, with every byte kept.
    Unreachable,
    /// The final look was refused (401, 403, 404, 410): the link no longer serves the file, which says nothing about
    /// the bytes. A 403 is first asked again after a back-off and counts as refusing only at the third in a row; the
    /// others end the look at once. A plain link waits for a new link with every byte kept; a share link's file address may just have
    /// run out, so `finish_checked` reads the share link again first (only `check_finished_bare` gives it).
    Refused(u16),
    /// A web page (or text, JSON or XML) instead of the slice: the link leads to a page now, so it waits for a new
    /// link with its bytes, as an expired link. Nothing says the file changed.
    Page,
}

impl Downloads {
    /// A record with no ETag or date can't ask "still the same file?" with `If-Range`, so before every resume or
    /// reconnect the link is asked itself: up to six 64 KiB slices spread over the bytes on disk (`ranges`, see
    /// `overlap_slices`), whose 206 must carry the saved total and whose bytes must equal the part file's. A change
    /// anywhere inside those slices is caught before a byte is written; a change between them is not, which is why
    /// `check_finished_bare` looks again at the end. Any other answer (a refusal, no ranges) is left to the request
    /// that follows, which judges it as it does for every download. Never writes.
    async fn recheck_bare(&self, id: &str, client: &Client, ranges: &[(u64, u64)]) -> Recheck {
        self.compare_slices(id, client, ranges, false).await
    }

    /// The same look once every byte is in: the whole file is compared at the same spread of slices. Unlike a
    /// resume, no request follows to judge another answer, so the look sorts it itself: a refusal is `Refused`, and
    /// a busy host or any other answer that is not a range is `Unreachable`. Only other bytes or another total are
    /// `Differs`: a link that can't answer now never makes a whole file "changed".
    async fn check_finished_bare(&self, id: &str, client: &Client, total: u64) -> Recheck {
        self.compare_slices(id, client, &[(0, total)], true).await
    }

    async fn compare_slices(&self, id: &str, client: &Client, ranges: &[(u64, u64)], strict: bool) -> Recheck {
        let Some((url, auth, hdrs, part, total)) = self.update(id, |r, l| {
            (target_url(r, l), bytes_auth(l).cloned(), LinkHeaders::from_live(l), part_path(Path::new(&r.folder), &r.name), r.size)
        }) else {
            return Recheck::Same;
        };
        let slices = overlap_slices(ranges);
        let all = async {
            for &(off, len) in &slices {
                match fetch_slice_checked(client, &url, auth.as_ref(), &hdrs, off, len).await {
                    Err(SliceErr::Net) => return Recheck::Unreachable,
                    Err(SliceErr::Status(s)) => {
                        return match (strict, s) {
                            (false, _) => Recheck::Same,
                            (true, 401 | 403 | 404 | 410) => Recheck::Refused(s),
                            (true, _) => Recheck::Unreachable,
                        };
                    }
                    Err(SliceErr::Wrong) => return Recheck::Differs,
                    Err(SliceErr::Page) => return Recheck::Page,
                    Ok((remote, got_total)) => {
                        if total.is_none() || got_total != total {
                            return Recheck::Differs;
                        }
                        match tokio::task::block_in_place(|| read_local(&part, off, len)) {
                            Ok(local) if local == remote => {}
                            _ => return Recheck::Differs,
                        }
                    }
                }
            }
            Recheck::Same
        };
        tokio::time::timeout(OVERLAP_TIMEOUT, all).await.unwrap_or(Recheck::Unreachable)
    }
}

/// Does a link to the same file match what was stored? Size must agree; validators must agree when both exist,
/// and a stored validator that the new link cannot prove is a mismatch.
pub fn link_matches(stored_size: Option<u64>, stored_validator: Option<&str>, probe: &ProbeInfo) -> bool {
    if let (Some(a), Some(b)) = (stored_size, probe.size) {
        if a != b {
            return false;
        }
    }
    if stored_size.is_some() && probe.size.is_none() {
        return false;
    }
    match (stored_validator, probe.validator.as_deref()) {
        (Some(a), Some(b)) => a == b,
        (Some(_), None) => false,
        _ => true,
    }
}

fn now_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn jitter() -> f64 {
    let n = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
    (n % 1000) as f64 / 1000.0
}

fn is_enospc(e: &io::Error) -> bool {
    matches!(e.raw_os_error(), Some(28) | Some(122))
}

fn is_eacces(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::PermissionDenied || matches!(e.raw_os_error(), Some(1) | Some(13) | Some(30))
}

/// EFBIG: the file system can't hold a file this big (FAT32 stops at 4 GB).
fn is_too_large(e: &io::Error) -> bool {
    matches!(e.raw_os_error(), Some(27))
}

/// The folder is gone or the storage fails: ENOENT, EIO, ENXIO, ENODEV, ENOTDIR, ESTALE (a removed SD card).
fn is_unavailable(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::NotFound || matches!(e.raw_os_error(), Some(2) | Some(5) | Some(6) | Some(19) | Some(20) | Some(116))
}

fn io_event(e: &io::Error, attempts: u32) -> Event {
    if is_enospc(e) {
        Event::Enospc
    } else if is_too_large(e) {
        Event::FileTooLarge
    } else if is_eacces(e) {
        Event::Eacces
    } else if is_unavailable(e) {
        Event::StorageGone
    } else {
        Event::Transient { attempts }
    }
}

#[cfg(unix)]
fn write_all_at(f: &File, buf: &[u8], off: u64) -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    f.write_all_at(buf, off)
}

/// Asks the kernel to start writing these byte ranges (start, end exclusive) of `f` to disk, and returns without
/// waiting for it. A file's sync at the end then waits only for what came in last: without it the kernel holds most of
/// a download of a few hundred MB in memory, and the final sync writes all of it while the download looks finished.
/// Only whole pages, so no page a writer is still filling goes under writeback. Linux only; elsewhere it does nothing.
pub(super) fn start_writeback(f: &File, ranges: &[(u64, u64)]) {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        const PAGE: u64 = 4096;
        for &(start, end) in ranges {
            let (a, b) = (start.div_ceil(PAGE) * PAGE, end / PAGE * PAGE);
            if b > a {
                // SAFETY: a plain syscall on a descriptor `f` keeps open; no memory is passed.
                unsafe { libc::sync_file_range(f.as_raw_fd(), a as _, (b - a) as _, libc::SYNC_FILE_RANGE_WRITE) };
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (f, ranges);
}

#[cfg(windows)]
fn write_all_at(f: &File, mut buf: &[u8], mut off: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = f.seek_write(buf, off)?;
        buf = &buf[n..];
        off += n as u64;
    }
    Ok(())
}

/// How much one connection collects before it writes. One `pwrite` per network chunk (a few KiB) is thousands of
/// calls a second, and on Android shared storage every one goes through FUSE. Memory is bounded by this times the
/// connection count: at most `MAX_PARTS` (32) buffers, 16 MiB in the worst case. It is half of what it was when 16
/// was the most, so the worst case stays the same. Each connection carries a small share of the speed at 32 parts, so
/// it mostly writes on the age timer below, not on a full buffer, and the write count hardly changes.
pub(super) const WRITE_BUF_BYTES: usize = 512 * 1024;
/// A part-filled buffer is written once it has waited this long, so a slow link still shows true progress and
/// loses at most this much on an abort.
pub(super) const WRITE_BUF_MAX_AGE: Duration = Duration::from_millis(250);

/// Collects the body of one connection and writes it in large blocks at the right offsets.
///
/// Two positions: `written()` is what is on disk and is the only one that may be persisted for resume (sidecar,
/// `held`, segment `pos`). `received()` counts the bytes taken off the wire and may drive speed and overrun checks.
/// `written()` moves only after a write returned `Ok`, so it can never be ahead of the file.
pub(super) struct WriteBuf {
    buf: Vec<u8>,
    /// File offset of `buf[0]`; equals the number of bytes safely written (counted from offset 0).
    start: u64,
    /// When the oldest unwritten byte arrived.
    since: Option<Instant>,
}

impl WriteBuf {
    pub(super) fn new(offset: u64) -> Self {
        WriteBuf { buf: Vec::with_capacity(WRITE_BUF_BYTES), start: offset, since: None }
    }

    /// Bytes on disk up to here (a file offset). Safe to persist.
    pub(super) fn written(&self) -> u64 {
        self.start
    }

    /// Bytes taken off the wire up to here, written or not.
    pub(super) fn received(&self) -> u64 {
        self.start + self.buf.len() as u64
    }

    #[cfg(test)]
    pub(super) fn pending(&self) -> usize {
        self.buf.len()
    }

    /// Adds `data`; writes a full buffer. A write error leaves `written()` where it was.
    pub(super) fn push<W>(&mut self, mut data: &[u8], now: Instant, write: &mut W) -> io::Result<()>
    where
        W: FnMut(&[u8], u64) -> io::Result<()>,
    {
        while !data.is_empty() {
            if self.buf.is_empty() {
                self.since = Some(now);
            }
            let take = (WRITE_BUF_BYTES - self.buf.len()).min(data.len());
            self.buf.extend_from_slice(&data[..take]);
            data = &data[take..];
            if self.buf.len() >= WRITE_BUF_BYTES {
                self.flush(write)?;
            }
        }
        Ok(())
    }

    /// Writes whatever is held with one call at its start offset. On error nothing moves and the bytes stay held.
    pub(super) fn flush<W>(&mut self, write: &mut W) -> io::Result<()>
    where
        W: FnMut(&[u8], u64) -> io::Result<()>,
    {
        if self.buf.is_empty() {
            return Ok(());
        }
        write(&self.buf, self.start)?;
        self.start += self.buf.len() as u64;
        self.buf.clear();
        self.since = None;
        Ok(())
    }

    /// True when something is held and has waited `WRITE_BUF_MAX_AGE`.
    pub(super) fn due(&self, now: Instant) -> bool {
        self.since.map(|t| now.saturating_duration_since(t) >= WRITE_BUF_MAX_AGE).unwrap_or(false)
    }
}

#[cfg(test)]
mod write_buf_tests;

fn read_headers(h: &HeaderMap) -> Headers {
    let text = |name: reqwest::header::HeaderName| {
        h.get(name)
            .map(|v: &HeaderValue| String::from_utf8_lossy(v.as_bytes()).into_owned())
    };
    Headers {
        content_type: text(CONTENT_TYPE),
        content_length: text(CONTENT_LENGTH).and_then(|s| s.trim().parse().ok()),
        content_range: text(CONTENT_RANGE),
        accept_ranges: text(ACCEPT_RANGES),
        etag: text(ETAG),
        // A Last-Modified within seconds of the answer's own Date is the moment the answer was generated, sent fresh
        // with every answer (Apple's iCloud CDN stamps it 0-1 s before Date): no proof the bytes are the same, so it
        // is not used as a validator.
        last_modified: text(LAST_MODIFIED).filter(|l| {
            let date = text(reqwest::header::DATE);
            let near = |d: &str| {
                use crate::http_dl::share_link::http_date;
                d.trim() == l.trim() || matches!((http_date(d), http_date(l)), (Some(a), Some(b)) if (a - b).abs() <= 5)
            };
            !date.as_deref().is_some_and(near)
        }),
        content_disposition: text(CONTENT_DISPOSITION),
        retry_after: text(RETRY_AFTER),
    }
}

/// Hosts the download client never sends through the user's proxy (see `build_client_with`).
const LOOPBACK_DIRECT: &str = "127.0.0.1";

#[cfg(test)]
pub(super) fn build_client(proxy: Option<&str>, scope: LanScope) -> Result<Client, String> {
    build_client_with(proxy, scope, true)
}

/// `loopback_direct` is false only for Boost's relay, which is itself the way out for every host it is given.
///
/// Requests start over HTTP/1.1; a host that refuses one is asked again over HTTP/2, and back (see `http_dl::client`).
pub(super) fn build_client_with(proxy: Option<&str>, scope: LanScope, loopback_direct: bool) -> Result<Client, String> {
    let proxy = proxy.map(str::to_string);
    Client::build(move |proto| build_one(proxy.as_deref(), scope.clone(), loopback_direct, proto))
}

/// One protocol's client: `Proto::H1` speaks only HTTP/1.1; `Proto::H2` offers `h2` and `http/1.1` (ALPN) and lets
/// the server pick.
fn build_one(proxy: Option<&str>, scope: LanScope, loopback_direct: bool, proto: Proto) -> Result<reqwest::Client, String> {
    // Redirects are followed by `redirect::send_following` (a cookie per hop's own host, at most
    // 10 hops, https to http refused). This policy never follows: it refuses a hop onto the local network (unless the
    // link the user typed was already there; the scope was chosen from the typed host and also knows an allowed
    // host) and otherwise returns the 3xx answer as it is.
    let policy_scope = scope.clone();
    let policy = redirect::Policy::custom(move |attempt| {
        if !policy_scope.redirect_allowed(attempt.url().host_str().unwrap_or("")) {
            return attempt.error(LOCAL_REDIRECT_MSG);
        }
        attempt.stop()
    });
    let mut b = reqwest::Client::builder()
        .redirect(policy)
        .connect_timeout(connect_timeout())
        .read_timeout(Duration::from_secs(45))
        // Every connection, redirects included, goes through the address check. A proxy resolves names itself.
        .dns_resolver(Arc::new(GuardedResolver { scope }))
        .user_agent(USER_AGENT_DEFAULT);
    if let Some(p) = proxy {
        // A file a web page built is offered to this engine at 127.0.0.1 on the phone. Through a proxy on another
        // machine that address is the proxy's own loopback, so the file could never be fetched. 127.0.0.1 always
        // means this phone, so going direct reaches what was meant and hides nothing a proxy could carry; every
        // other host still goes through the proxy.
        let all = reqwest::Proxy::all(p).map_err(|e| e.to_string())?;
        b = b.proxy(if loopback_direct { all.no_proxy(reqwest::NoProxy::from_string(LOOPBACK_DIRECT)) } else { all });
    }
    if proto == Proto::H1 {
        b = b.http1_only();
    }
    b.build().map_err(|e| e.to_string())
}

// ---- results for the JNI layer ---------------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct ProbeResult {
    pub name: String,
    pub size: Option<u64>,
    pub resumable: bool,
    /// Several parts could be used: the probe allows ranges and the server sent an ETag or date for `If-Range`
    /// (`split_count` needs both). A link without one resumes on one part only.
    pub splittable: bool,
    pub url_display: String,
    /// The server's `Content-Type`, so the app can name a file whose link has no extension.
    pub content_type: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AddedDownload {
    pub id: String,
    /// Nothing was added: `id` waits for a new link and this is it. The caller gives it the link with
    /// `refresh_download_url`, which reads the network, so it can do that outside any lock it holds over an add.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub refresh_link: bool,
}

#[derive(Debug)]
enum ProbeFail {
    Net,
    /// The typed host resolved onto the local network and wasn't allowed.
    LanAddress,
    /// 401 (or 403 on a link with a user name and password): a sign in.
    Auth(u16),
    /// 403 with no sign-in details: the site refused the link.
    Refused(u16),
    Status(u16, Option<Duration>),
    Html,
    /// The link is an HLS or DASH playlist: the app saves it as a stream.
    Playlist,
    /// A share link (Drive, MediaFire, OneDrive) has no file to give; the words are the exact ones for this link.
    Share(ShareProblem, &'static str),
    LocalRedirect,
    /// Not enough free storage space while preparing the type folder.
    Enospc,
    /// The playlist can't be saved.
    Stream(StreamError),
}

struct ProbeReply {
    info: ProbeInfo,
    /// Segments are allowed by what the probe saw (206 and `Accept-Ranges: bytes`).
    ranges_ok: bool,
    name: String,
    final_url: String,
    content_type: Option<String>,
    /// The whole address the probe's redirects ended on (memory only, never stored).
    landed: String,
    /// The probe's HTTP/1.1 connection went back to the client's pool (see `Live::warm_probe`).
    warm: bool,
}

enum Streamed {
    Done(u64),
    Broken(u64),
    /// Too slow or silent for too long (the stall rule).
    Stalled(u64),
    Stopped,
}

// ---- the manager ------------------------------------------------------------------------------------------------

pub struct Downloads {
    handle: Handle,
    /// `None` only in unit tests. The session holds the global speed limiter shared with torrents.
    session: Option<Arc<Session>>,
    session_dir: PathBuf,
    default_dir: PathBuf,
    inner: Mutex<Inner>,
    blocked: Mutex<Vec<String>>,
    proxy: Mutex<Option<String>>,
    /// One client per proxy and local-network scope (a handful at most).
    clients: Mutex<HashMap<(Option<String>, LanScope), Client>>,
    counter: AtomicU64,
    /// `NativeConfig.max_active_downloads`; 0 = no limit.
    max_active: AtomicU32,
    /// Held while a download takes a slot, so the cap can't be passed by two starts at once.
    start_lock: Mutex<()>,
    /// The active network is metered, as the engine last said. Splits bytes only.
    metered: AtomicBool,
    /// When the list was last written; the timing pass writes again once this is older than `TIMING_SAVE_EVERY`.
    last_save: Mutex<Instant>,
    sort_config: Mutex<crate::config::SortByTypeConfig>,
    /// Tests share the process-wide Boost switch, so only a manager that opts in takes part in Boost.
    #[cfg(test)]
    boost_test: AtomicBool,
    /// Free and total bytes the space checks read instead of the disk, so a test can put a volume in any state.
    #[cfg(test)]
    space_test: Mutex<Option<Space>>,
    /// Runs once between a periodic sidecar write's flush and its rename, so a test can step an event in that gap.
    #[cfg(test)]
    side_gap_test: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Held by every resume admission (torrents and link downloads) from reading free space and what the other
    /// writers still need until the outcome is written, so two resumes, or a resume and a storage clear, can't both
    /// pass against the same reading and together write past the reserve. Taken after the engine's tick lock and
    /// before the meta or download-list locks, never the other way round.
    admission: Mutex<()>,
    /// Free bytes of the SAF target in staging mode, as Kotlin's storage guard last read them (`nativeSetTargetFree`);
    /// `TARGET_NOT_STAGING` when not staging, `TARGET_UNKNOWN` until Kotlin says. Staged files are copied there on
    /// completion, so the smaller free space is what a resume can count on, the same the guard reads.
    target_free: std::sync::atomic::AtomicI64,
    /// The torrents that will write soon, as `(folder, bytes still to write)` (the engine's `torrent_writer_rows`). Set
    /// by the engine once it exists; unset (unit tests) counts nothing.
    torrent_writers: std::sync::OnceLock<Box<dyn Fn() -> Vec<(PathBuf, u64)> + Send + Sync>>,
    /// Moves when a save finds the set of whole links to keep changed (`kept_links_since`).
    kept_gen: AtomicU64,
    /// The fingerprint of that set at the last save.
    kept_print: Mutex<u64>,
    /// The downloads with an automatic retry scheduled right now, as Kotlin's AutoRetry last said (`nativeSetRetrying`).
    /// Only those count as writers while in an error: the retry starts them with no check. Auto-retry off, or the
    /// rounds used up, means no retry is coming, and counting the download would hold resumes back for ever.
    retrying: Mutex<std::collections::HashSet<String>>,
}

impl Downloads {

    pub(super) fn finalize_pending_sort(
        &self,
        id: &str,
        probed_name: &str,
        content_type: Option<&str>,
    ) -> Result<(), ProbeFail> {
        let snap = self.inner.lock().records.get(id).and_then(|r| {
            r.sort_pending.then(|| {
                (
                    r.base_folder.clone().unwrap_or_else(|| r.folder.clone()),
                    r.requested_name.clone(),
                    r.sort_category.clone(),
                    r.extract_audio,
                    r.stream.is_some(),
                    r.sort_folders.clone(),
                    r.subfolder.clone(),
                )
            })
        });
        let Some((base, req_name, sort_cat, extract_audio, is_stream, frozen, sub)) = snap else {
            return Ok(());
        };
        let effective_name = req_name.as_deref().unwrap_or(probed_name);
        let type_folder = self.resolve_sort_folder_name(
            frozen.as_ref(),
            sort_cat.as_deref(),
            Some(effective_name),
            content_type,
            extract_audio,
            is_stream,
        );
        if type_folder.is_some() || sub.is_some() {
            let tf = type_folder.unwrap_or_default();
            let (dir, sorted_into, sort_fallback) = tokio::task::block_in_place(|| {
                crate::relocate::resolve_type_subfolder_in(Path::new(&base), &tf, sub.as_deref())
            })
            .map_err(|_| ProbeFail::Enospc)?;
            let mut inner = self.inner.lock();
            if let Some(rec) = inner.records.get_mut(id) {
                if rec.sort_pending {
                    rec.folder = dir.to_string_lossy().into_owned();
                    rec.sorted_into = sorted_into;
                    rec.sort_fallback = sort_fallback;
                    rec.sort_pending = false;
                }
            }
        } else {
            let mut inner = self.inner.lock();
            if let Some(rec) = inner.records.get_mut(id) {
                rec.sort_pending = false;
            }
        }
        Ok(())
    }
}

// ---- probe request ------------------------------------------------------------------------------------------------

/// `GET` with `Range: bytes=0-0`. A one-byte 206 over HTTP/1.x is read to its end, so its connection goes back to the
/// client's pool for the first part (aria2c's first request is its first part); any other body is never read, and
/// dropping the response closes the connection.
async fn probe_request(
    client: &Client,
    url: &str,
    auth: Option<&(String, String)>,
    hdrs: &LinkHeaders,
) -> Result<ProbeReply, ProbeFail> {
    let mut b = hdrs.apply(client.get(url).header(ACCEPT_ENCODING, "identity").header(RANGE, "bytes=0-0"), url);
    if let Some((u, p)) = auth {
        b = b.basic_auth(u, Some(p));
    }
    let resp = send_following(client, b, &hdrs.picker(url)).await.map_err(|e| match refusal(&e, &host_of(url)) {
        Some(Refusal::LanAddress) => ProbeFail::LanAddress,
        Some(Refusal::Redirect) => ProbeFail::LocalRedirect,
        None => ProbeFail::Net,
    })?;
    let status = resp.status().as_u16();
    let headers = read_headers(resp.headers());
    let final_url = resp.url().to_string();
    let small = status == 206 && resp.content_length().is_some_and(|n| n <= 64) && resp.version() <= reqwest::Version::HTTP_11;
    let warm = small && matches!(tokio::time::timeout(Duration::from_secs(2), resp.bytes()).await, Ok(Ok(_)));
    match classify_probe(status, &headers, &final_url) {
        ProbeVerdict::Ok(info) => {
            let name = with_type_extension(
                &choose_name(headers.content_disposition.as_deref(), &final_url),
                headers.content_type.as_deref(),
            );
            let ranges_ok = segments::parts_probe_ok(&info, &headers);
            Ok(ProbeReply {
                info,
                ranges_ok,
                name,
                final_url: display_url(&final_url),
                content_type: headers.content_type,
                landed: final_url,
                warm,
            })
        }
        ProbeVerdict::Auth => Err(ProbeFail::Auth(status)),
        ProbeVerdict::Refused => Err(with_link_login(ProbeFail::Refused(status), auth.is_some())),
        ProbeVerdict::Status(s) => Err(ProbeFail::Status(s, None)),
        ProbeVerdict::Html => Err(ProbeFail::Html),
        ProbeVerdict::Stream => Err(ProbeFail::Playlist),
    }
}

/// A refused link (403) is a sign-in problem only when the link itself carried a user name and password.
fn with_link_login(f: ProbeFail, link_login: bool) -> ProbeFail {
    match f {
        ProbeFail::Refused(s) if link_login => ProbeFail::Auth(s),
        other => other,
    }
}

/// The headers every request for a direct file carries (the probe and every GET, resumes included), like streams:
/// user agent and referer when given, and the cookie chosen by the request's own host. `Origin` is not among them: a
/// browser's own file or media request carries none, and a CDN behind a redirect may refuse a request that has one.
/// It is kept only as `retry_origin`, for the one retry a refusal gets. (Streams send it on every request: they are
/// the player's script fetches, see `stream::fetch`.)
#[derive(Debug, Clone, Default)]
struct LinkHeaders {
    user_agent: Option<String>,
    referer: Option<String>,
    /// Not sent on the first try; `redirect::send_following` adds it once when the server answers 400, 401 or 403.
    retry_origin: Option<String>,
    /// The `Cookie` option: goes to the link's host only.
    cookie: Option<String>,
    /// The in-app browser jar: one cookie per host, the longest domain match wins.
    host_cookies: Vec<(String, String)>,
    /// The site's other headers, sent on every request.
    extra: Vec<(String, String)>,
}

impl LinkHeaders {
    fn from_options(h: &HeaderOptions) -> Self {
        Self {
            user_agent: h.user_agent.clone(),
            referer: h.referer.clone(),
            retry_origin: h.retry_origin.clone().or_else(|| h.origin.clone()),
            cookie: h.cookie.clone(),
            host_cookies: h.host_cookies(),
            extra: h.extra_pairs(),
        }
    }

    fn from_live(l: &Live) -> Self {
        let h = Self {
            user_agent: l.user_agent.clone(),
            referer: l.referer.clone(),
            retry_origin: l.retry_origin.clone().or_else(|| l.origin.clone()),
            cookie: l.cookie.clone(),
            host_cookies: l.host_cookies.clone(),
            extra: l.extra.clone(),
        };
        match &l.direct {
            Some(d) => h.for_direct(d),
            None => h,
        }
    }

    /// The headers for a share link's file address: its host's own cookie (OneDrive's session) goes as the link's
    /// cookie, and only to that host.
    fn for_direct(&self, d: &Resolved) -> Self {
        // The link's own cookie belongs to the share link's host; the file address gets only what its host set.
        // `d.cookie` already holds the browser's cookie for that host merged with the read's fresh ones, so a browser
        // entry for the file's own host is dropped: it would be picked over `d.cookie` and bring back a stale value.
        let mut h = self.clone();
        h.cookie = d.cookie.clone();
        let file_host = host_lower(&d.url);
        h.host_cookies.retain(|(domain, _)| !host_in_domain(&file_host, domain.trim_start_matches('.').to_ascii_lowercase().as_str()));
        h
    }

    /// The cookie for each host a request for `link_url` may be redirected to: the old host's cookie never goes
    /// along, each hop gets the one picked for its own host (`redirect::send_following`).
    fn picker(&self, link_url: &str) -> CookiePicker {
        CookiePicker::for_link(link_url, self.cookie.as_deref(), &self.host_cookies).with_origin(self.retry_origin.as_deref())
    }

    /// The cookie for a request to `url` (the link itself).
    fn cookie_for_url(&self, url: &str) -> Option<&str> {
        let host = host_lower(url);
        pick_cookie(&self.host_cookies, self.cookie.as_deref(), &host, &host)
    }

    fn apply(&self, mut b: reqwest::RequestBuilder, url: &str) -> reqwest::RequestBuilder {
        if let Some(ua) = self.user_agent.as_deref().and_then(|v| HeaderValue::from_str(v).ok()) {
            b = b.header(USER_AGENT, ua);
        }
        if let Some(r) = self.referer.as_deref().and_then(|v| HeaderValue::from_str(v).ok()) {
            b = b.header(REFERER, r);
        }
        b = crate::http_dl::stream::fetch::add_extra(b, &self.extra);
        if let Some(c) = self.cookie_for_url(url).and_then(|v| HeaderValue::from_str(v).ok()) {
            b = b.header(COOKIE, c);
        }
        b
    }
}

/// What Add a link says when the server answers 429 or 503: it is busy, and a second try may work.
const BUSY_PROBE_COPY: &str = "The server is busy right now. Try again in a moment.";

fn probe_error(f: ProbeFail) -> EngineError {
    match f {
        ProbeFail::Net => EngineError::new(
            ErrorCode::Network,
            "Couldn't reach that link. Check your connection and the address.",
        ),
        ProbeFail::Auth(s) => {
            let mut e = EngineError::new(ErrorCode::AuthRequired, "This link needs a sign in, or it has expired.");
            e.http_status = Some(s);
            e
        }
        ProbeFail::Refused(s) => {
            let mut e = EngineError::new(ErrorCode::LinkRefused, REFUSED_PROBE_COPY);
            e.http_status = Some(s);
            e
        }
        ProbeFail::Status(s, _) => EngineError::http_status(
            s,
            if s == 404 || s == 410 {
                "The file isn't there (404).".to_string()
            } else if s == 429 || s == 503 {
                BUSY_PROBE_COPY.to_string()
            } else {
                format!("The server returned an error ({s}).")
            },
        ),
        ProbeFail::Html => EngineError::new(ErrorCode::NotAFile, "This link opens a web page, not a file."),
        ProbeFail::Playlist => EngineError::new(ErrorCode::IsStream, "This link is a video stream, not a file."),
        ProbeFail::LocalRedirect => EngineError::new(ErrorCode::LocalRedirect, LOCAL_REDIRECT_COPY),
        ProbeFail::LanAddress => EngineError::new(ErrorCode::LanAddress, LAN_ADDRESS_COPY),
        ProbeFail::Enospc => EngineError::new(ErrorCode::DiskFull, "Not enough free storage space"),
        ProbeFail::Stream(e) => EngineError::new(e.code(), e.message()),
        ProbeFail::Share(p, msg) => EngineError::new(p.error_code(), msg),
    }
}

/// Reads a share link to its file's own address (`share_link::resolve`), with the link's user agent and the cookies it
/// came with (a download started in Maglev's browser carries the page's sign-in, which a file shared only with that
/// account needs). The probe, Change link and the transfer all come here, so each request for bytes starts from a
/// fresh read.
async fn read_share(client: &Client, link: &share_link::ShareLink, typed: &str, hdrs: &LinkHeaders) -> Result<Resolved, ProbeFail> {
    share_link::resolve(client, link, hdrs.user_agent.as_deref(), Some(&hdrs.picker(typed))).await.map_err(|f| match f {
        share_link::ResolveFail::Problem(p, msg) => ProbeFail::Share(p, msg),
        share_link::ResolveFail::Status(s, retry_after) => ProbeFail::Status(s, retry_after),
        share_link::ResolveFail::TimedOut => ProbeFail::Net,
        share_link::ResolveFail::Send(e) => match refusal(&e, &host_of(typed)) {
            Some(Refusal::LanAddress) => ProbeFail::LanAddress,
            Some(Refusal::Redirect) => ProbeFail::LocalRedirect,
            None => ProbeFail::Net,
        },
    })
}

/// `probe_request` for any link. A share link is read to its file's address first and that address is probed, with
/// the cookie its host set; the reply then names the share link as its `final_url`, so the record, its resume file
/// and the add sheet keep the share link and never the signed address. The found address comes back for the caller to
/// hold in memory.
async fn probe_any(
    client: &Client,
    url: &str,
    auth: Option<&(String, String)>,
    hdrs: &LinkHeaders,
) -> Result<(ProbeReply, Option<Resolved>), ProbeFail> {
    let Some(link) = share_link::recognise(url) else {
        let reply = probe_request(client, url, auth, hdrs).await?;
        let pinned = mirror_pin(url, &reply.landed, hdrs);
        return Ok((reply, pinned));
    };
    let found = read_share(client, &link, url, hdrs).await?;
    let mut reply = probe_request(client, &found.url, None, &hdrs.for_direct(&found)).await?;
    reply.final_url = url.to_string();
    Ok((reply, Some(found)))
}

/// A link that redirects to a mirror on another host keeps that mirror for every request of the download. Mirror
/// networks (media.ccc.de's CDN, SourceForge, distribution mirrors) send each request to a host picked anew, and each
/// mirror has its own ETag: the parts of one download would read as different files. Only an unsigned address (no
/// query) is kept, since a signed one runs out and a plain link has no share link to read it again from, and only
/// when no cookie goes along (the mirror's host would get none of the link's).
fn mirror_pin(url: &str, landed: &str, hdrs: &LinkHeaders) -> Option<Resolved> {
    let (Ok(a), Ok(b)) = (reqwest::Url::parse(url), reqwest::Url::parse(landed)) else { return None };
    let other_host = a.host_str().map(str::to_ascii_lowercase) != b.host_str().map(str::to_ascii_lowercase);
    let unsigned = b.query().is_none_or(str::is_empty);
    let no_cookie = hdrs.cookie.is_none() && hdrs.host_cookies.is_empty();
    (other_host && unsigned && no_cookie && matches!(b.scheme(), "http" | "https"))
        .then(|| Resolved { url: landed.to_string(), cookie: None })
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod mirror_pin_tests {
    use super::*;

    fn h() -> LinkHeaders {
        LinkHeaders { user_agent: None, referer: None, retry_origin: None, cookie: None, host_cookies: Vec::new(), extra: Vec::new() }
    }

    #[test]
    fn only_an_unsigned_mirror_on_another_host_is_kept() {
        let cdn = "https://cdn.media.ccc.de/a/b.webm";
        let pin = mirror_pin(cdn, "https://ftp.fau.de/cdn.media.ccc.de/a/b.webm", &h()).unwrap();
        assert_eq!(pin.url, "https://ftp.fau.de/cdn.media.ccc.de/a/b.webm");
        assert!(pin.cookie.is_none());
        // No redirect, or one on the same host.
        assert!(mirror_pin(cdn, cdn, &h()).is_none());
        assert!(mirror_pin(cdn, "https://CDN.media.ccc.de/other.webm", &h()).is_none());
        // A signed address runs out.
        assert!(mirror_pin("https://github.com/o/r/releases/download/v1/x.zip", "https://objects.githubusercontent.com/x?X-Amz-Signature=1", &h()).is_none());
        // A cookie for the link would not reach the mirror.
        let mut c = h();
        c.cookie = Some("a=b".into());
        assert!(mirror_pin(cdn, "https://ftp.fau.de/x.webm", &c).is_none());
    }
}

#[cfg(test)]
mod allocation_tests {
    use super::*;

    #[test]
    fn file_allocation_modes() {
        let dir = std::env::temp_dir().join(format!("dx-alloc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let open = |n: &str| std::fs::OpenOptions::new().create(true).truncate(true).read(true).write(true).open(dir.join(n)).unwrap();
        const SIZE: u64 = 4 << 20;
        // none: a single-connection file grows as it is written; a split one still gets its length.
        let f = open("none");
        allocate_as(&f, SIZE, false, FileAllocation::None).unwrap();
        assert_eq!(f.metadata().unwrap().len(), 0);
        allocate_as(&f, SIZE, true, FileAllocation::None).unwrap();
        assert_eq!(f.metadata().unwrap().len(), SIZE);
        // trunc: the length, no blocks (sparse where the file system can).
        let f = open("trunc");
        allocate_as(&f, SIZE, false, FileAllocation::Trunc).unwrap();
        assert_eq!(f.metadata().unwrap().len(), SIZE);
        // falloc: the length and the blocks.
        let f = open("falloc");
        allocate_as(&f, SIZE, false, FileAllocation::Falloc).unwrap();
        assert_eq!(f.metadata().unwrap().len(), SIZE);
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let (t, fa) = (open_meta(&dir.join("trunc")), open_meta(&dir.join("falloc")));
            assert!(fa.blocks() * 512 >= SIZE || fa.blocks() > t.blocks(), "falloc reserves the blocks");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn open_meta(p: &std::path::Path) -> std::fs::Metadata {
        std::fs::metadata(p).unwrap()
    }
}

#[cfg(test)]
mod split_sidecar_tests;

#[cfg(test)]
mod resume_anyway_tests;

#[cfg(test)]
mod timing_tests;

#[cfg(test)]
mod link_refused_tests;

#[cfg(test)]
mod relink_tests;

#[cfg(test)]
mod spread_tests;
#[cfg(test)]
mod probe_reuse_tests;

#[cfg(test)]
mod sort_tests;

#[cfg(test)]
mod share_tests;

#[cfg(test)]
mod header_tests {
    use super::*;

    #[test]
    fn a_last_modified_stamped_with_the_answer_date_is_no_validator() {
        let mut h = HeaderMap::new();
        h.insert(reqwest::header::DATE, HeaderValue::from_static("Tue, 22 Dec 2026 08:00:00 GMT"));
        h.insert(LAST_MODIFIED, HeaderValue::from_static("Tue, 22 Dec 2026 08:00:00 GMT"));
        assert_eq!(read_headers(&h).last_modified, None);
        h.insert(LAST_MODIFIED, HeaderValue::from_static("Tue, 22 Dec 2026 07:59:59 GMT"));
        assert_eq!(read_headers(&h).last_modified, None, "a second before Date is still the answer's own time");
        h.insert(LAST_MODIFIED, HeaderValue::from_static("Mon, 01 Jan 2024 00:00:00 GMT"));
        assert_eq!(read_headers(&h).last_modified.as_deref(), Some("Mon, 01 Jan 2024 00:00:00 GMT"));
        h.remove(reqwest::header::DATE);
        assert!(read_headers(&h).last_modified.is_some());
    }
}
