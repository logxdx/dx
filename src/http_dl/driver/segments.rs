//! One link download over several connections.
//!
//! A child of `driver`, so it can use the manager's private state. The split is only used when the probe proved the
//! server can do it (`Accept-Ranges: bytes`, a 206 for `Range: bytes=0-0`), the size is at least 8 MiB and there is
//! a strong validator (a strong ETag, else Last-Modified).
//!
//! - The part file is pre-allocated and every segment writes at its own offsets (`pwrite`), so there is no
//!   re-assembly. The sidecar holds one `{start, end, pos}` per segment and is flushed at most every 2 s.
//! - One task per segment, all inside the download's one transfer task (a `JoinSet`): pausing or removing the
//!   download aborts the transfer task, which drops the set and so stops every segment.
//! - The per-download speed limit is paced against the bytes of ALL segments together. The global limit is the
//!   session limiter, which every chunk passes through, so it is shared by nature.
//! - One coordinator loop (the transfer task itself) reports the sum of the segments, runs the stall rule on the sum,
//!   flushes the sidecar and decides what a segment's end means.
//! - A 429 or 503 on a segment is a refusal: servers such as proof.ovh.net allow a few connections
//!   per address and refuse the rest, then hold new connections for minutes. The refused segment waits, the parts
//!   that were accepted keep going, the connection cap drops to what the server accepted, and each finished part
//!   hands its connection slot to the next waiting segment. If every part was refused, the download waits the
//!   server's `Retry-After` and goes on one segment at a time. Nothing already written is thrown away.
//! - A web page (or text, JSON, a 200 with no type) instead of a segment's bytes means the link now leads to a page:
//!   every part stops, the layout is kept as it is and the download waits for a new link, which splits on from there.
//! - Anything else unexpected on a segment (200, 401/403, 416, a Content-Range that does not match, a changed
//!   validator) sets `split_off` for good and the download goes on over ONE connection from the contiguous prefix.
//!   The single connection then does the judging it always did (200 on resume starts over, a changed file is
//!   `FILE_CHANGED`, 429/503 are retried with `Retry-After`). 408/500/502/504 and broken connections are retried on
//!   the segment itself.
//! - Boost: when the download may use mobile data, the file is planned in up to twice as many parts as connections and
//!   Wi-Fi keeps exactly its own connections; mobile data gets extra slots of its own. A mobile part is never retried
//!   in place: when it breaks, it goes back to the queue from its written position. When mobile data answers a part
//!   in a way Wi-Fi's answer would call a fallback, the download stops using mobile data for good (`boost_off`) instead
//!   of leaving the split, and a part goes back to the queue only after the mobile task that had it has ended, so a
//!   part never has two writers.

use std::collections::{HashMap, HashSet, VecDeque};

use tokio::task::{AbortHandle, Id, JoinSet};

use super::*;
use crate::boost;
use crate::http_dl::rules::{is_page, parse_content_range, parse_retry_after, not_a_file, resume_met_a_page, shown_speed, validator_matches, SPEED_QUIET};
use crate::http_dl::sidecar::{contiguous_prefix, held_of, Segment};

/// Below this size a download is never split.
pub(super) const MIN_SPLIT_BYTES: u64 = 8 * 1024 * 1024;
/// A part is never smaller than this, so a file just over `MIN_SPLIT_BYTES` is not cut into slivers whose
/// request overhead outweighs the gain.
pub(super) const MIN_PART_BYTES: u64 = 1024 * 1024;
/// The most connections one download may use (the options accept 1 to 32). `MIN_PART_BYTES` still applies, so a
/// small file never gets 32 slivers.
pub(super) const MAX_PARTS: u32 = 32;
/// A layout may grow past `MAX_PARTS` when the tail rule cuts a slow mobile part in two; this bounds it.
const MAX_LAYOUT_PARTS: usize = 64;
/// Nothing starts on mobile data this long after a mobile connection broke or was refused, so a relay that refuses
/// (no handle, limit reached) does not spin.
const MOBILE_LOST_PAUSE: Duration = Duration::from_secs(5);
/// After a 429 or 503 on mobile data with no mobile part left running.
const MOBILE_BUSY_PAUSE: Duration = Duration::from_secs(30);
/// A mobile part with more than this many seconds left at its own speed holds up the end of the file while Wi-Fi idles.
const TAIL_SECS: f64 = 4.0;
/// A mobile part must have run this long before its speed is trusted for the tail rule.
const TAIL_MIN_AGE: Duration = Duration::from_secs(3);
/// Disk writeback of the written parts is started again after this many more bytes are written.
const WRITEBACK_STEP: u64 = 8 * 1024 * 1024;

// ---- pure decisions ---------------------------------------------------------------------------------------------

/// What the split decision looks at.
pub(super) struct SplitFacts<'a> {
    /// `DlRecord.segments`, the user's setting.
    pub requested: u32,
    pub size: Option<u64>,
    pub validator: Option<&'a str>,
    pub resumable: bool,
    /// Probe: 206 for `bytes=0-0` and `Accept-Ranges: bytes`.
    pub probe_ok: bool,
    /// An earlier segment was refused or drifted.
    pub split_off: bool,
}

/// `--min-split-size` (aria2's `-k`), when set: 0 keeps `MIN_SPLIT_BYTES` and `MIN_PART_BYTES`.
pub(super) static MIN_SPLIT_OVERRIDE: AtomicU64 = AtomicU64::new(0);

/// (smallest file split, smallest part): the engine's own, or aria2's rule for `-k SIZE` (a file under 2 × SIZE
/// isn't split, and no part is smaller than SIZE).
fn split_sizes() -> (u64, u64) {
    split_sizes_for(MIN_SPLIT_OVERRIDE.load(Ordering::Relaxed))
}

fn split_sizes_for(k: u64) -> (u64, u64) {
    match k {
        0 => (MIN_SPLIT_BYTES, MIN_PART_BYTES),
        k => (k.saturating_mul(2), k),
    }
}

/// How many connections to use, or `None` for one.
pub(super) fn split_count(f: &SplitFacts) -> Option<u32> {
    split_count_with(f, split_sizes())
}

fn split_count_with(f: &SplitFacts, (min_split, min_part): (u64, u64)) -> Option<u32> {
    let size = f.size?;
    if f.requested < 2 || f.split_off || !f.probe_ok || !f.resumable || size < min_split {
        return None;
    }
    // Only a validator we can put in `If-Range` proves that every segment is the same file.
    f.validator.filter(|v| !v.trim().is_empty())?;
    let by_size = u32::try_from(size / min_part).unwrap_or(u32::MAX);
    Some(f.requested.min(MAX_PARTS).min(by_size).max(2))
}

/// The probe allows segments: it got a 206 and either the server says it counts in bytes, or the 206 itself
/// carries `Content-Range: bytes a-b/total` with a known total. nginx and many CDNs answer a range request with
/// `206` + `Content-Range` and no `Accept-Ranges` (that header is only on their 200), so the 206 is the proof.
/// An explicit `Accept-Ranges: none` still forbids it.
pub(super) fn parts_probe_ok(info: &ProbeInfo, h: &Headers) -> bool {
    if !info.probe_was_206 {
        return false;
    }
    let ar = h.accept_ranges.as_deref().map(|a| a.trim().to_ascii_lowercase());
    match ar.as_deref() {
        Some(a) if a.contains("bytes") => true,
        Some(a) if a.contains("none") => false,
        _ => matches!(
            h.content_range.as_deref().and_then(parse_content_range),
            Some((Some(a), Some(b), Some(total))) if b >= a && total > b
        ),
    }
}

/// `total` bytes cut into `n` ranges of nearly equal size. The first `total % n` ranges take one byte more, so the
/// sizes add up exactly and the ranges are contiguous.
pub(super) fn plan_split(total: u64, n: u32) -> Vec<Segment> {
    if total == 0 {
        return Vec::new();
    }
    let n = u64::from(n.clamp(1, MAX_PARTS)).min(total.max(1));
    let (base, extra) = (total / n, total % n);
    let mut out = Vec::with_capacity(n as usize);
    let mut start = 0u64;
    for i in 0..n {
        let len = base + u64::from(i < extra);
        out.push(Segment { start, end: start + len - 1, pos: start });
        start += len;
    }
    out
}

/// A saved layout is only trusted when it tiles the file exactly and no position is outside its range.
/// The parts may be stored in any order (a tail cut appends its new part), so they are checked in file order.
pub(super) fn valid_layout(segs: &[Segment], total: u64) -> bool {
    if segs.len() < 2 || segs.len() > MAX_LAYOUT_PARTS || total == 0 {
        return false;
    }
    let mut sorted: Vec<&Segment> = segs.iter().collect();
    sorted.sort_by_key(|s| s.start);
    let mut next = 0u64;
    for s in sorted {
        if s.start != next || s.end < s.start || s.end >= total || s.pos < s.start || s.pos > s.end.saturating_add(1) {
            return false;
        }
        next = s.end + 1;
    }
    next == total
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PartReply {
    /// 206 for exactly the range asked: write the body.
    Body,
    /// Retry this segment (408, 500, 502, 504).
    Retry { retry_after: Option<Duration> },
    /// The server will not take this connection now (429, 503): the segment waits for a free slot.
    Refused { retry_after: Option<Duration> },
    /// A web page, text, JSON or no type instead of the file's bytes: the link now leads to a page (a sign in, an
    /// address that ran out). The split stays as it is and the download waits for a new link.
    Page,
    /// Anything else: stop splitting for good.
    Fallback,
}

/// How a share link's file address answers once it has run out: refused, gone, or a web page instead of bytes.
pub(super) fn direct_ran_out(status: u16, h: &Headers) -> bool {
    matches!(status, 401 | 403 | 404 | 410) || is_page(h.content_type.as_deref())
}

/// Judges the answer to `Range: bytes=start-end` + `If-Range: <validator>` (no `If-Range` when the validator is empty).
pub(super) fn judge_part(status: u16, h: &Headers, start: u64, end: u64, total: u64, validator: &str) -> PartReply {
    // Before the range checks: a page sent as 206 would fail them and end the split, cutting the saved parts down to
    // the bytes that are contiguous from the start.
    let stored = (!validator.is_empty()).then_some(validator);
    if resume_met_a_page(status, h, start, Some(total), stored) {
        // A 200 that looks like the file but can't prove it is the same one (a server that ignores `Range`) is no
        // page: splitting stops and one connection takes over, as it always did. Waiting for a link here could end in
        // a Link expired loop with no way out. Real pages, text and JSON still wait for a new link.
        if status == 200 && !is_page(h.content_type.as_deref()) && !not_a_file(h.content_type.as_deref()) {
            return PartReply::Fallback;
        }
        return PartReply::Page;
    }
    match status {
        206 => {
            let Some((Some(a), Some(b), got_total)) = h.content_range.as_deref().and_then(parse_content_range) else {
                return PartReply::Fallback;
            };
            if a != start || b != end || got_total.map(|t| t != total).unwrap_or(false) {
                return PartReply::Fallback;
            }
            // An empty validator is a link with no ETag or date: the total in the 206 is all there is to compare.
            if stored.is_some_and(|v| validator_matches(h, v) == Some(false)) {
                return PartReply::Fallback;
            }
            PartReply::Body
        }
        408 | 500 | 502 | 504 => PartReply::Retry { retry_after: parse_retry_after(h.retry_after.as_deref()) },
        429 | 503 => PartReply::Refused { retry_after: parse_retry_after(h.retry_after.as_deref()) },
        _ => PartReply::Fallback,
    }
}

// ---- shared state -----------------------------------------------------------------------------------------------

/// What the segment tasks and the coordinator share for one run.
pub(super) struct PartsShared {
    segs: Mutex<Vec<Segment>>,
    /// How far each part's connection has taken bytes off the wire (a file offset, at least its `pos`), by layout
    /// index. Moved only under the `segs` lock, so work stealing can cut a part right past it (`steal`).
    taken: Vec<AtomicU64>,
    active: AtomicU32,
    /// Bytes received in this run, all segments together (stall rule, speed limit).
    bytes: AtomicU64,
    /// Milliseconds spent waiting on our own limiters, summed over the segment tasks.
    wait_ms: AtomicU64,
    /// `DlRecord.down_limit_bps` of the moment (0 = none).
    limit: AtomicU64,
    /// One schedule for every segment on every network, so the limit holds for the sum.
    pacer: Mutex<Pacer>,
    file: File,
    total: u64,
    validator: String,
    /// Segment tasks that run over mobile data right now (they are part of `active` too).
    mobile_active: AtomicU32,
    /// Bytes written by mobile tasks, not yet counted by the timing pass (shared with the download's `Live`).
    mobile_bytes: Arc<AtomicU64>,
    /// The parts ask a share link's file address, and a refusal may read the share link again (`SegEnd::Expired`).
    refresh_direct: bool,
}

impl PartsShared {
    fn new(file: File, segs: Vec<Segment>, total: u64, validator: String, limit: u64, mobile_bytes: Arc<AtomicU64>) -> Self {
        PartsShared {
            refresh_direct: false,
            mobile_active: AtomicU32::new(0),
            mobile_bytes,
            taken: (0..segs.len().max(MAX_LAYOUT_PARTS)).map(|i| AtomicU64::new(segs.get(i).map_or(0, |s| s.pos))).collect(),
            segs: Mutex::new(segs),
            active: AtomicU32::new(0),
            bytes: AtomicU64::new(0),
            wait_ms: AtomicU64::new(0),
            limit: AtomicU64::new(limit),
            pacer: Mutex::new(Pacer::default()),
            file,
            total,
            validator,
        }
    }

    /// The offsets as they are now.
    pub(super) fn snapshot(&self) -> Vec<Segment> {
        self.segs.lock().clone()
    }

    /// How far part `idx`'s connection has received. Read under the `segs` lock where a cut depends on it.
    fn taken(&self, idx: usize) -> u64 {
        self.taken.get(idx).map_or(0, |t| t.load(Ordering::Relaxed))
    }

    /// Call with the `segs` lock held.
    fn set_taken(&self, idx: usize, at: u64) {
        if let Some(t) = self.taken.get(idx) {
            t.store(at, Ordering::Relaxed);
        }
    }

    /// Part `idx`'s connection takes up to `len` more bytes after `received`: returns the part's end as it is now
    /// (work stealing may have moved it down) and notes what the connection holds, in one step under the `segs` lock.
    fn take(&self, idx: usize, received: u64, len: u64) -> u64 {
        let g = self.segs.lock();
        let end = g[idx].end;
        self.set_taken(idx, received.saturating_add(len).min(end.saturating_add(1)).max(self.taken(idx)));
        end
    }

    /// Segment tasks that are running.
    pub(super) fn active(&self) -> u32 {
        self.active.load(Ordering::Relaxed)
    }

    /// Segment tasks that run over mobile data.
    pub(super) fn mobile_active(&self) -> u32 {
        self.mobile_active.load(Ordering::Relaxed)
    }

    fn add_wait(&self, d: Duration) {
        self.wait_ms.fetch_add(d.as_millis() as u64, Ordering::Relaxed);
    }
}

/// Counts a segment task as live for exactly as long as it exists, aborted or not.
struct ActiveTick(Arc<PartsShared>);

impl ActiveTick {
    fn new(shared: &Arc<PartsShared>) -> Self {
        shared.active.fetch_add(1, Ordering::Relaxed);
        ActiveTick(shared.clone())
    }
}

impl Drop for ActiveTick {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Counts a mobile segment task for as long as it exists.
struct MobileTick(Arc<PartsShared>);

impl MobileTick {
    fn new(shared: &Arc<PartsShared>) -> Self {
        shared.mobile_active.fetch_add(1, Ordering::Relaxed);
        MobileTick(shared.clone())
    }
}

impl Drop for MobileTick {
    fn drop(&mut self) {
        self.0.mobile_active.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Takes the run out of the list when the transfer task ends or is aborted. Only the run that put itself there
/// removes itself (a quick pause and resume starts a new run before the old guard drops).
struct PartsGuard {
    dl: Arc<Downloads>,
    id: String,
    shared: Arc<PartsShared>,
}

impl Drop for PartsGuard {
    fn drop(&mut self) {
        let mut inner = self.dl.inner.lock();
        let Some(live) = inner.live.get_mut(&self.id) else {
            return;
        };
        if live.parts.as_ref().is_some_and(|p| Arc::ptr_eq(p, &self.shared)) {
            live.parts = None;
        }
    }
}

/// What a segment task reports.
enum SegEnd {
    Done,
    /// Refused before it got a byte; waits for a slot (only a segment that is not yet `patient`).
    Refused { retry_after: Option<Duration> },
    Fallback,
    /// An error the machine must hear about (storage, the local-network refusal).
    Fatal(Event),
    /// Out of retries.
    Exhausted,
    /// The download is no longer `Downloading`.
    Stopped,
    /// A mobile part: the connection broke, could not open, or the server said 408/5xx. Mobile parts never retry in
    /// place; the part goes back to the queue from its written position.
    MobileLost,
    /// A mobile part got 429 or 503: mobile data takes fewer connections for the rest of the run.
    MobileBusy { retry_after: Option<Duration> },
    /// A mobile part got an answer that would be a fallback on Wi-Fi: mobile data is off for this download. Nothing of
    /// that answer was written.
    MobileRefused,
    /// A share link's file address was refused (it ran out): the coordinator stops every part, keeps the layout and
    /// has the share link read again.
    Expired,
    /// A web page (or anything that isn't the file) came back for a part: every part stops and the layout is kept.
    Page,
}

/// What the coordinator knows about a segment task, by tokio task id.
struct Running {
    idx: usize,
    mobile: bool,
    started: Instant,
    abort: AbortHandle,
    /// The part's lane: its client goes back to the free lanes when the part ends (`spawn_part`).
    lane: Client,
}

/// Boost's side of one run.
struct MobileRun {
    client: Client,
    /// Parts that may run over mobile data at once: half the connections, 1 to 4, lowered by a 429 or 503 on mobile data. Never touches the Wi-Fi count.
    cap: usize,
    /// Nothing starts on mobile data before this.
    pause_until: Option<Instant>,
    /// Mobile data refused this download.
    off: bool,
}

/// A mobile part that stopped goes back to the queue from its written position. With `cut`, its unwritten rest
/// becomes a part of its own at the front of the queue (the tail rule): the old part ends where it was written, the
/// new one starts there, and the layout still tiles the file. Call only once the task that had the part has ended.
fn put_back(shared: &PartsShared, waiting: &mut VecDeque<usize>, idx: usize, cut: bool) {
    let mut g = shared.segs.lock();
    let s = g[idx].clone();
    if s.pos > s.end {
        return;
    }
    if cut && s.pos > s.start && s.end + 1 - s.pos >= MIN_PART_BYTES && g.len() < MAX_LAYOUT_PARTS {
        g[idx].end = s.pos - 1;
        g.push(Segment { start: s.pos, end: s.end, pos: s.pos });
        shared.set_taken(g.len() - 1, s.pos);
        waiting.push_front(g.len() - 1);
    } else if !waiting.contains(&idx) {
        waiting.push_back(idx);
    }
}

/// A part keeps at least this much past what its connection has taken off the wire when its far end is given away:
/// the bytes already on their way to it are not worth a request of their own.
const STEAL_KEEP: u64 = 64 * 1024;
/// The smallest far end worth a new request.
const STEAL_MIN_PART: u64 = 128 * 1024;
/// A part is cut only when it needs longer than this at its own speed: below it a new request (a round trip, a
/// connection that has to speed up again) gains little, and the end of the file would be cut into slivers.
const STEAL_MIN_SECS: f64 = 0.3;

/// Work stealing, as aria2c does it: a free connection with nothing left to start takes the far end of the running
/// Wi-Fi part that would finish last. The running part's `end` moves down (its task stops there, see the body loop)
/// and the rest becomes a new part, so the layout still tiles the file. The cut follows the two speeds when the
/// part's own is known (a slow part keeps less), else halves what is left. The cut goes right past what the part's
/// connection has received (`PartsShared::take`), not past what it has written, so it goes on to the last fraction
/// of a second of the file: a slow connection never holds the last mebibytes alone while the others idle. Returns
/// the part that was cut and the new part's index (a new one, or that of a finished part, see `free_slot`).
fn steal(shared: &PartsShared, running: &HashMap<Id, Running>, stopped: &HashSet<usize>, speed: &[f64]) -> Option<(usize, usize)> {
    let cands: Vec<usize> = running.values().filter(|r| !r.mobile && !stopped.contains(&r.idx)).map(|r| r.idx).collect();
    let busy: Vec<usize> = running.values().map(|r| r.idx).collect();
    let mut g = shared.segs.lock();
    // Read under the lock the parts move them under, so no connection takes a byte past the cut.
    let taken: Vec<u64> = (0..g.len()).map(|i| shared.taken(i)).collect();
    let (cut, new) = steal_from(&mut g, &taken, &cands, &busy, speed)?;
    shared.set_taken(new, g[new].start);
    Some((cut, new))
}

/// The decision of `steal` on a layout: `cands` are the running Wi-Fi parts, `busy` every part a task has, `taken`
/// how far each part's connection has received, `speed` each part's bytes per second.
fn steal_from(g: &mut Vec<Segment>, taken: &[u64], cands: &[usize], busy: &[usize], speed: &[f64]) -> Option<(usize, usize)> {
    let measured: Vec<f64> = cands.iter().filter_map(|i| speed.get(*i).copied()).filter(|s| *s > 0.0).collect();
    let avg = if measured.is_empty() { 0.0 } else { measured.iter().sum::<f64>() / measured.len() as f64 };
    // A cut goes past every byte the part's connection holds.
    let from = |i: usize, s: &Segment| s.pos.max(taken.get(i).copied().unwrap_or(0));
    let (idx, left) = cands
        .iter()
        .filter_map(|&i| {
            let s = g.get(i)?;
            let left = (s.end + 1).saturating_sub(from(i, s));
            // Only a part whose answer is flowing in this run: one not yet answered may still get a page or a
            // refusal, and its saved layout must stay as it was; a fresh part isn't cut before its speed is known.
            let own = speed.get(i).copied().unwrap_or(0.0);
            let worth = own > 0.0 && left as f64 / own >= STEAL_MIN_SECS;
            (worth && left >= STEAL_KEEP + STEAL_MIN_PART).then_some((i, left))
        })
        // Most time left at its own speed.
        .max_by(|a, b| {
            let t = |(i, l): &(usize, u64)| *l as f64 / speed.get(*i).copied().unwrap_or(1.0).max(1.0);
            t(a).total_cmp(&t(b))
        })?;
    let own = speed.get(idx).copied().unwrap_or(0.0);
    let keep_share = if own > 0.0 && avg > 0.0 { own / (own + avg) } else { 0.5 };
    let keep = ((left as f64 * keep_share) as u64).clamp(STEAL_KEEP, left - STEAL_MIN_PART);
    let s = g[idx].clone();
    let cut = from(idx, &s) + keep;
    let slot = free_slot(g, busy)?;
    g[idx].end = cut - 1;
    let new = Segment { start: cut, end: s.end, pos: cut };
    if slot == g.len() {
        g.push(new);
    } else {
        g[slot] = new;
    }
    Some((idx, slot))
}

/// Where a new part goes: a new index while the layout is under `MAX_LAYOUT_PARTS`, else the index of a finished part
/// that is merged into the finished part just before it in the file. Only parts no task has (`busy`), so no task ever
/// sees its part's range change; the layout still tiles the file and holds the same bytes.
fn free_slot(g: &mut [Segment], busy: &[usize]) -> Option<usize> {
    if g.len() < MAX_LAYOUT_PARTS {
        return Some(g.len());
    }
    let idle_done = |i: usize| g[i].pos > g[i].end && !busy.contains(&i);
    let (a, b) = (0..g.len())
        .filter(|&b| idle_done(b))
        .find_map(|b| (0..g.len()).find(|&a| a != b && idle_done(a) && g[a].end + 1 == g[b].start).map(|a| (a, b)))?;
    g[a].end = g[b].end;
    g[a].pos = g[b].pos;
    Some(b)
}

pub(super) enum Parts {
    Single,
    /// `fresh`: the part file has to be created and pre-allocated; otherwise it holds the saved offsets' bytes.
    Split { segs: Vec<Segment>, fresh: bool },
}

pub(super) enum PartsEnd {
    /// All bytes are in and the machine was told.
    Done,
    /// The machine was told, or the download was stopped from outside.
    Stop,
    /// Go on over one connection: `split_off` is set and the sidecar stands at the contiguous prefix.
    Fallback,
    /// A share link's file address was refused. The layout is saved as it is; read the share link again and split on.
    Expired,
    /// A part got a web page instead of the file. The layout is saved as it is and `split_off` is untouched, so a new
    /// link goes on splitting from every part's own offset.
    Page,
}

enum Outcome {
    AllDone,
    Fallback,
    Expired,
    Page,
    Event(Event),
    Stopped,
    Stalled,
}

// ---- the manager's side -----------------------------------------------------------------------------------------

impl Downloads {
    /// Decides between one connection and several, and cleans the sidecar for the one chosen. Blocking file IO.
    pub(super) fn choose_parts(&self, id: &str) -> Parts {
        let Some((folder, name, total, validator, resumable, parts_ok, split_off, requested)) = self.update(id, |r, _| {
            (
                PathBuf::from(&r.folder),
                r.name.clone(),
                r.size,
                r.validator.clone(),
                r.resumable,
                r.parts_ok,
                r.split_off,
                r.segments,
            )
        }) else {
            return Parts::Single;
        };
        let want = split_count(&SplitFacts {
            requested,
            size: total,
            validator: validator.as_deref(),
            resumable,
            probe_ok: parts_ok,
            split_off,
        });
        // A record with no ETag or date (its first probe got a 206 with a total, or a new link was taken on the
        // strength of equal bytes) never starts a split: with no `If-Range`, every part would rest on the slice checks.
        // A split layout it already holds is kept: every segment that is complete stays, and the rest is fetched with a
        // plain `Range`, each 206 held to the saved total, and the whole is looked at again when it is finished.
        let keeps_layout = validator.is_none()
            && split_count(&SplitFacts {
                requested,
                size: total,
                validator: Some("-"),
                resumable,
                probe_ok: parts_ok,
                split_off,
            })
            .is_some();
        let side_path = sidecar_path(&folder, &name);
        let part_len = std::fs::metadata(part_path(&folder, &name)).map(|m| m.len()).unwrap_or(0);
        let side = Sidecar::load(&side_path);
        let side_matches = side.as_ref().map(|s| s.validator == validator && s.total == total).unwrap_or(false);

        if let (Some(mut s), true) = (side.clone(), side_matches) {
            if s.is_split() {
                let reuse = (want.is_some() || keeps_layout)
                    && matches!(total, Some(t) if part_len == t && valid_layout(&s.segments, t));
                if reuse {
                    return Parts::Split { segs: s.segments, fresh: false };
                }
                // Not splitting (any more): one connection continues from the bytes that are all there.
                s.collapse_to_prefix();
                if let Some((ticket, ())) = self.side_ticket(id, |_| ()) {
                    self.save_side(id, ticket, &s, &side_path);
                }
                return Parts::Single;
            }
            // A single-connection partial (an older build, or a fallback) is finished over one connection.
            if s.resume_offset() > 0 {
                return Parts::Single;
            }
        }
        match (want, total) {
            (Some(n), Some(t)) => Parts::Split { segs: plan_split(t, n), fresh: true },
            _ => Parts::Single,
        }
    }

    /// Runs a split download until it is finished, stopped, or has to fall back to one connection. With
    /// `may_refresh`, a refused share link file address ends the run with `Expired` instead of a fallback.
    pub(super) async fn run_parts(
        self: &Arc<Self>,
        id: &str,
        client: &Client,
        segs: Vec<Segment>,
        fresh: bool,
        typed_host: &str,
        may_refresh: bool,
    ) -> PartsEnd {
        let Some((folder, name, total, validator, url, limit, has_direct, origin)) = self.update(id, |r, l| {
            (
                PathBuf::from(&r.folder),
                r.name.clone(),
                r.size,
                r.validator.clone(),
                sidecar_url(r),
                r.down_limit_bps,
                l.direct.is_some(),
                sidecar_origin(r),
            )
        }) else {
            return PartsEnd::Stop;
        };
        // No validator is only for a layout that is already on disk (`choose_parts`); a fresh split needs one.
        let Some(total) = total else {
            return PartsEnd::Fallback;
        };
        if validator.is_none() {
            if fresh {
                return PartsEnd::Fallback;
            }
            // Nothing vouches for the file but the link itself: look at it first, at slices spread over every
            // range that is on disk, exactly as a single connection does before it resumes.
            let ranges = complete_ranges(&segs);
            loop {
                match self.recheck_bare(id, client, &ranges).await {
                    // A resume's look never reports a refusal (`recheck_bare`): the parts that follow judge it.
                    Recheck::Same | Recheck::Refused(_) => break,
                    Recheck::Differs => {
                        self.dispatch(id, Event::ValidatorChanged);
                        return PartsEnd::Stop;
                    }
                    // The link leads to a page now: every part stays where it is for a new link.
                    Recheck::Page => return PartsEnd::Page,
                    Recheck::Unreachable => {
                        if !self.transient(id, None).await {
                            return PartsEnd::Stop;
                        }
                    }
                }
            }
        }
        // Wi-Fi runs at most the connections the setting gives, also on a layout from disk: one saved while Boost was
        // on has up to twice as many parts (more after a tail cut), and resuming it with Boost off must not open a
        // connection per part. Boost is decided once for the run; a fresh plan is cut into twice as many parts so
        // mobile data has parts to take beside Wi-Fi's.
        let boost_client = self.boost_client(id);
        let mut segs = segs;
        let mut conns = segs.len().max(1);
        if !fresh {
            let requested = self.update(id, |r, _| r.segments).unwrap_or(1) as usize;
            conns = conns.min(requested.max(1));
        }
        if boost_client.is_some() && fresh {
            let by_size = usize::try_from(total / split_sizes().1).unwrap_or(usize::MAX);
            let planned = (conns * 2).min(MAX_PARTS as usize).min(by_size).max(conns);
            segs = plan_split(total, planned as u32);
        }
        let validator_key = validator.clone().unwrap_or_default();
        let file = match tokio::task::block_in_place(|| open_parts_file(&folder, &name, total, held_of(&segs), fresh)) {
            Ok(f) => f,
            Err(ev) => {
                self.dispatch(id, ev);
                return PartsEnd::Stop;
            }
        };
        let side_path = sidecar_path(&folder, &name);
        let mut side = Sidecar::new(&url, &name, Some(total), validator).with_origin(origin);
        let mobile_bytes = self
            .update(id, |_, live| {
                live.mobile_bytes.store(0, Ordering::Relaxed);
                live.mobile_bytes.clone()
            })
            .unwrap_or_default();
        let mut parts = PartsShared::new(file, segs, total, validator_key, limit, mobile_bytes);
        parts.refresh_direct = may_refresh && has_direct;
        let shared = Arc::new(parts);
        self.update(id, |r, live| {
            live.parts = Some(shared.clone());
            r.held = held_of(&shared.snapshot());
        });
        let _guard = PartsGuard { dl: self.clone(), id: id.to_string(), shared: shared.clone() };
        // Kotlin keeps mobile data requested for as long as a download that Boost may help is running.
        let mut _want = boost_client.as_ref().map(|_| boost::Want::new());
        let mut mobile = boost_client.map(|client| {
            let slots = (conns / 2).clamp(1, 4);
            MobileRun { client, cap: slots, pause_until: None, off: false }
        });
        // The layout is on disk before the first byte, so a crash at once still resumes per segment.
        self.flush_parts(id, &shared, &mut side, &side_path);

        let mut clock = StallClock::new(Instant::now());
        let mut tick = tokio::time::interval(REPORT_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut last_flush = Instant::now();
        let mut last_report = Instant::now();
        let mut last_bytes = 0u64;
        let mut bps_smooth: f64 = 0.0;
        let mut limit = limit;
        // How many Wi-Fi connections the server takes: the plan, until a refusal lowers it for the rest of
        // the run. After a refusal every segment started is patient (it retries a 429 instead of giving up its turn).
        let mut max_live = conns;
        let mut refused_once = false;
        // Each part's own speed, for the tail rule.
        let mut part_pos: Vec<u64> = Vec::new();
        let mut part_speed: Vec<f64> = Vec::new();
        let mut last_speed = Instant::now();
        // What was written when disk writeback was last started, and whether that start still runs.
        let mut writeback_at = 0u64;
        let writeback_busy = Arc::new(AtomicBool::new(false));

        // Free lanes, Wi-Fi then mobile: clients that ended parts gave back, each with its own connection pool.
        let mut lanes: [Vec<Client>; 2] = Default::default();
        // A probe that just left its HTTP/1.1 connection idle in the download's client: the first part goes out on that
        // client, so on that connection, and starts without a handshake of its own (`Live::warm_probe`).
        let warm = self.update(id, |_, l| l.warm_probe.take()).flatten();
        if fresh && warm.is_some_and(|t| t.elapsed() < Duration::from_secs(5)) {
            lanes[0].push(client.clone());
        }
        loop {
            let mut set: JoinSet<(usize, SegEnd)> = JoinSet::new();
            let mut running: HashMap<Id, Running> = HashMap::new();
            let (mut wifi_n, mut mobile_n) = (0usize, 0usize);
            let mut waiting: VecDeque<usize> = (0..shared.segs.lock().len()).collect();
            // Parts whose mobile task was told to stop. Each goes back to the queue only once that task has ended, so
            // a part never has a Wi-Fi task and a mobile task writing at once.
            let mut stopped: HashSet<usize> = HashSet::new();
            // Of those, the ones to cut at their written position (the tail rule).
            let mut cutting: HashSet<usize> = HashSet::new();
            // Parts whose far end a free connection took: each stops short of what it asked for and drops its answer,
            // and with it the connection, so its lane is the last one picked again.
            let mut shortened: HashSet<usize> = HashSet::new();
            // Set when every running Wi-Fi segment was refused: no Wi-Fi segment starts before the server's Retry-After.
            let mut resume_at: Option<Instant> = None;
            let outcome = loop {
                let now = Instant::now();
                let ready = match resume_at {
                    Some(t) => now >= t,
                    None => true,
                };
                if ready {
                    resume_at = None;
                    // Nothing waits but a connection is free: it takes the far end of the part that would finish last,
                    // so one slow connection no longer holds up the whole file. Not after a refusal (the server limits
                    // connections) and not with Boost's mobile lane, which balances the end of the file with its own
                    // tail rule.
                    if waiting.is_empty() && !refused_once && mobile.is_none() {
                        for _ in wifi_n..max_live {
                            match steal(&shared, &running, &stopped, &part_speed) {
                                Some((cut, new_idx)) => {
                                    shortened.insert(cut);
                                    // Its speed is measured from the next tick on, from where it starts.
                                    if part_pos.len() == new_idx {
                                        part_pos.push(shared.taken(new_idx));
                                        part_speed.push(0.0);
                                    } else if let (Some(p), Some(v)) = (part_pos.get_mut(new_idx), part_speed.get_mut(new_idx)) {
                                        (*p, *v) = (shared.taken(new_idx), 0.0);
                                    }
                                    waiting.push_back(new_idx);
                                }
                                None => break,
                            }
                        }
                    }
                    // One in, one out: a free slot goes to the next waiting segment, lowest index first.
                    while wifi_n < max_live {
                        let Some(idx) = waiting.pop_front() else { break };
                        let s = shared.segs.lock()[idx].clone();
                        if s.pos > s.end {
                            continue;
                        }
                        self.spawn_part(&mut set, &mut running, id, client, &mut lanes, &shared, idx, typed_host, refused_once, false);
                        wifi_n += 1;
                    }
                }
                // Mobile slots are on top of the Wi-Fi ones and take from the other end of the queue, and only while
                // more parts wait than mobile parts run, so mobile data never takes the last parts from Wi-Fi.
                if let Some(m) = &mobile {
                    let open = !m.off
                        && boost::enabled()
                        && m.pause_until.is_none_or(|t| now >= t)
                        && boost::network_on()
                        && !boost::cap_hit();
                    while open && mobile_n < m.cap && waiting.len() > mobile_n {
                        let Some(idx) = waiting.pop_back() else { break };
                        let s = shared.segs.lock()[idx].clone();
                        if s.pos > s.end {
                            continue;
                        }
                        self.spawn_part(&mut set, &mut running, id, &m.client, &mut lanes, &shared, idx, typed_host, false, true);
                        mobile_n += 1;
                    }
                }
                if set.is_empty() && waiting.is_empty() {
                    break Outcome::AllDone;
                }
                tokio::select! {
                    joined = set.join_next_with_id(), if !set.is_empty() => {
                        let (tid, res) = match joined {
                            None => continue,
                            Some(Ok((tid, (_, end)))) => (tid, Ok(end)),
                            Some(Err(e)) => (e.id(), Err(e)),
                        };
                        let Some(info) = running.remove(&tid) else {
                            if res.is_err() {
                                break Outcome::Fallback;
                            }
                            continue;
                        };
                        if info.mobile {
                            mobile_n -= 1;
                        } else {
                            wifi_n -= 1;
                        }
                        let idx = info.idx;
                        // Free lanes are taken from the top: one whose idle connection is still open goes first.
                        let free = &mut lanes[usize::from(info.mobile)];
                        if shortened.remove(&idx) {
                            free.insert(0, info.lane.clone());
                        } else {
                            free.push(info.lane.clone());
                        }
                        let was_stopped = stopped.remove(&idx);
                        let cut_it = cutting.remove(&idx);
                        let end = match res {
                            Ok(end) => end,
                            // Aborted by the coordinator: the part is only back in the queue now that its task is gone.
                            Err(e) if e.is_cancelled() && was_stopped => {
                                put_back(&shared, &mut waiting, idx, cut_it);
                                continue;
                            }
                            Err(_) => break Outcome::Fallback,
                        };
                        match end {
                            SegEnd::Done => {}
                            SegEnd::Refused { retry_after } => {
                                // The server took the others (or none): it stays at that many connections from now on.
                                refused_once = true;
                                waiting.push_back(idx);
                                max_live = max_live.min(wifi_n.max(1));
                                if wifi_n == 0 && resume_at.is_none() {
                                    resume_at = Some(Instant::now() + backoff_delay(0, retry_after, jitter()));
                                }
                            }
                            SegEnd::Fallback => break Outcome::Fallback,
                            SegEnd::Expired => break Outcome::Expired,
                            SegEnd::Page => break Outcome::Page,
                            SegEnd::Fatal(ev) => break Outcome::Event(ev),
                            SegEnd::Exhausted => break Outcome::Event(Event::Transient { attempts: MAX_ATTEMPTS }),
                            SegEnd::Stopped => break Outcome::Stopped,
                            SegEnd::MobileLost => {
                                if let Some(m) = mobile.as_mut() {
                                    // Slower while connects keep failing: asking a dead line every 5 s helps no one.
                                    m.pause_until = Some(m.pause_until.unwrap_or(now).max(Instant::now() + boost::lost_pause(MOBILE_LOST_PAUSE)));
                                }
                                put_back(&shared, &mut waiting, idx, cut_it);
                            }
                            SegEnd::MobileBusy { retry_after } => {
                                if let Some(m) = mobile.as_mut() {
                                    // Mobile data takes as many as are running now (at least one); Wi-Fi is untouched.
                                    m.cap = m.cap.min(mobile_n).max(1);
                                    let wait = if mobile_n == 0 {
                                        MOBILE_BUSY_PAUSE.max(retry_after.unwrap_or_default().min(Duration::from_secs(120)))
                                    } else {
                                        MOBILE_LOST_PAUSE
                                    };
                                    m.pause_until = Some(m.pause_until.unwrap_or(now).max(Instant::now() + wait));
                                }
                                put_back(&shared, &mut waiting, idx, cut_it);
                            }
                            SegEnd::MobileRefused => {
                                // Mobile data was refused, not the split: the download stays split and goes on over
                                // Wi-Fi. Remembered on disk, so no later run asks mobile data again.
                                if let Some(m) = mobile.as_mut() {
                                    m.off = true;
                                }
                                self.update(id, |rec, _| rec.boost_off = true);
                                self.save();
                                _want = None;
                                for r in running.values().filter(|r| r.mobile) {
                                    r.abort.abort();
                                    stopped.insert(r.idx);
                                }
                                put_back(&shared, &mut waiting, idx, false);
                            }
                        }
                    },
                    _ = tick.tick() => {
                        let now = Instant::now();
                        let held = held_of(&shared.snapshot());
                        let bytes = shared.bytes.load(Ordering::Relaxed);
                        let delta = bytes.saturating_sub(last_bytes);
                        last_bytes = bytes;
                        if delta > 0 {
                            clock.on_bytes(now, delta);
                        }
                        // Waiting out the server's Retry-After, tick by tick, is not a stall either.
                        if resume_at.is_some() {
                            clock.excuse(last_report.elapsed(), now);
                        }
                        // Time the segments spent in our own limiters is nobody's stall.
                        let waited = shared.wait_ms.swap(0, Ordering::Relaxed);
                        if waited > 0 {
                            let live_tasks = u64::from(shared.active().max(1));
                            clock.excuse(Duration::from_millis(waited / live_tasks), now);
                        }
                        if self.stall_step(id, limit, &mut clock) {
                            break Outcome::Stalled;
                        }
                        let dt = last_report.elapsed().as_secs_f64().max(0.001);
                        last_report = Instant::now();
                        // Speed counts bytes off the wire, not bytes on disk: each part writes in 1 MiB blocks, so on a
                        // throttled link the written count stands still for seconds and then jumps. A slower blend
                        // (about 1 s) keeps a paced stream from flickering.
                        let inst = delta as f64 / dt;
                        bps_smooth = if bps_smooth == 0.0 { inst } else { bps_smooth * 0.75 + inst * 0.25 };
                        // Quiet parts show no speed, and the average starts over when bytes come back (17.v).
                        let quiet = clock.quiet(now);
                        if quiet >= SPEED_QUIET {
                            bps_smooth = 0.0;
                        }
                        let held_back = resume_at.is_some();
                        let alive = self.update(id, |rec, live| {
                            rec.held = held;
                            live.bps = shown_speed(bps_smooth, quiet);
                            if held_back {
                                // Every part waits for the server's Retry-After.
                                live.stalled = true;
                            }
                            if delta > 0 {
                                live.stalled = false;
                                live.attempts = 0;
                                live.denied = 0;
                            }
                            limit = rec.down_limit_bps;
                            rec.state == State::Downloading
                        });
                        shared.limit.store(limit, Ordering::Relaxed);
                        if alive != Some(true) {
                            break Outcome::Stopped;
                        }
                        if last_flush.elapsed() >= SIDECAR_FLUSH {
                            last_flush = Instant::now();
                            self.flush_parts(id, &shared, &mut side, &side_path);
                        }
                        // Each part's own speed, from how far its connection received (work stealing, tail rule): the
                        // written position moves in blocks of `WRITE_BUF_BYTES`, which a slow part takes seconds to fill.
                        let layout = shared.snapshot();
                        let secs = last_speed.elapsed().as_secs_f64().max(0.001);
                        last_speed = Instant::now();
                        for (i, s) in layout.iter().enumerate() {
                            let at = s.pos.max(shared.taken(i));
                            if i >= part_pos.len() {
                                part_pos.push(at);
                                part_speed.push(0.0);
                                continue;
                            }
                            let moved = at.saturating_sub(part_pos[i]) as f64 / secs;
                            // A part's first reading is taken whole: a new part near the end may be done in a second,
                            // and a blend starting from zero would keep it from ever counting as flowing.
                            part_speed[i] = if part_speed[i] > 0.0 { part_speed[i] * 0.6 + moved * 0.4 } else { moved };
                            part_pos[i] = at;
                        }
                        // The written bytes go to disk while the parts run (`start_writeback`), off this task.
                        if held >= writeback_at + WRITEBACK_STEP && !writeback_busy.swap(true, Ordering::AcqRel) {
                            writeback_at = held;
                            let ranges: Vec<(u64, u64)> =
                                layout.iter().map(|s| (s.start, s.pos.min(s.end + 1))).collect();
                            let (sh, busy) = (shared.clone(), writeback_busy.clone());
                            tokio::task::spawn_blocking(move || {
                                start_writeback(&sh.file, &ranges);
                                busy.store(false, Ordering::Release);
                            });
                        }
                        if mobile.is_some() {
                            // Boost switched off while mobile parts run: they stop, and their parts go back to Wi-Fi.
                            if !boost::enabled() {
                                for r in running.values().filter(|r| r.mobile) {
                                    r.abort.abort();
                                    stopped.insert(r.idx);
                                }
                            }
                            // Tail rule: nothing is left to start, Wi-Fi has a free slot, and a mobile part has more
                            // left than a few seconds at its own speed. Stop it and give its unwritten rest to Wi-Fi.
                            if waiting.is_empty() && wifi_n < max_live && resume_at.is_none() && cutting.is_empty() {
                                let slowest = running
                                    .values()
                                    .filter(|r| r.mobile && !stopped.contains(&r.idx) && r.started.elapsed() >= TAIL_MIN_AGE)
                                    .filter_map(|r| {
                                        let s = layout.get(r.idx)?;
                                        let left = (s.end + 1).saturating_sub(s.pos);
                                        let speed = part_speed.get(r.idx).copied().unwrap_or(0.0);
                                        (left >= MIN_PART_BYTES && left as f64 > TAIL_SECS * speed).then_some((left, r))
                                    })
                                    .max_by_key(|(left, _)| *left);
                                if let Some((_, r)) = slowest {
                                    r.abort.abort();
                                    stopped.insert(r.idx);
                                    cutting.insert(r.idx);
                                }
                            }
                        }
                    }
                }
            };
            // Every segment task is over before anything else happens: no late write can land after this.
            set.abort_all();
            while set.join_next().await.is_some() {}
            drop(set);

            match outcome {
                Outcome::AllDone => {
                    let snap = shared.snapshot();
                    if held_of(&snap) < total || snap.iter().any(|s| s.pos <= s.end) {
                        return self.fall_back(id, &shared, &mut side, &side_path);
                    }
                    self.update(id, |rec, _| {
                        rec.size = Some(total);
                        rec.held = total;
                    });
                    // Parts are always stitched from several answers.
                    self.finish_checked(id, client, &shared.file, true).await;
                    return PartsEnd::Done;
                }
                Outcome::Fallback => return self.fall_back(id, &shared, &mut side, &side_path),
                Outcome::Expired => {
                    self.flush_parts(id, &shared, &mut side, &side_path);
                    self.update(id, |rec, live| {
                        rec.held = held_of(&shared.snapshot());
                        live.bps = 0;
                    });
                    return PartsEnd::Expired;
                }
                // A fresh split with nothing written has no bytes to keep: one connection judges the page as any
                // first request does (not a file, nothing saved). Only for this run: the page says nothing about
                // whether the file can be split, so a later run (a new link, a Retry) may split again.
                Outcome::Page if held_of(&shared.snapshot()) == 0 => {
                    return self.fall_back_once(id, &shared, &mut side, &side_path)
                }
                Outcome::Page => {
                    self.flush_parts(id, &shared, &mut side, &side_path);
                    self.update(id, |rec, live| {
                        rec.held = held_of(&shared.snapshot());
                        live.bps = 0;
                    });
                    return PartsEnd::Page;
                }
                Outcome::Event(ev) => {
                    self.flush_parts(id, &shared, &mut side, &side_path);
                    self.update(id, |rec, _| rec.held = held_of(&shared.snapshot()));
                    self.dispatch(id, ev);
                    return PartsEnd::Stop;
                }
                Outcome::Stopped => return PartsEnd::Stop,
                Outcome::Stalled => {
                    // A stall is often a network change (a Wi-Fi roam): the free lanes' idle connections may be half
                    // open and would each wait out the read timeout, so the next parts start on new ones.
                    lanes = Default::default();
                    self.flush_parts(id, &shared, &mut side, &side_path);
                    self.update(id, |rec, _| rec.held = held_of(&shared.snapshot()));
                    if !self.stall_retry(id, Some(&mut clock)).await {
                        return PartsEnd::Stop;
                    }
                    tick.reset();
                    last_report = Instant::now();
                }
            }
        }
    }

    /// Starts one segment task and notes which network it is on.
    #[allow(clippy::too_many_arguments)]
    fn spawn_part(
        self: &Arc<Self>,
        set: &mut JoinSet<(usize, SegEnd)>,
        running: &mut HashMap<Id, Running>,
        id: &str,
        client: &Client,
        lanes: &mut [Vec<Client>; 2],
        shared: &Arc<PartsShared>,
        idx: usize,
        typed_host: &str,
        patient: bool,
        mobile: bool,
    ) {
        // Each running part on a lane of its own, so parts never share one HTTP/2 connection (see `own_client`): a
        // client an ended part gave back (its idle connection and TLS session reused, which matters over Tor), else a
        // new one. At most as many lanes as parts run at once on that network.
        let lane = lanes[usize::from(mobile)]
            .pop()
            .or_else(|| self.own_client(id, mobile))
            .unwrap_or_else(|| client.clone());
        let (me, id2, client2, sh, host) = (self.clone(), id.to_string(), lane.clone(), shared.clone(), typed_host.to_string());
        let abort = set.spawn(async move { (idx, me.segment_loop(&id2, &client2, &sh, idx, &host, patient, mobile).await) });
        running.insert(abort.id(), Running { idx, mobile, started: Instant::now(), abort, lane });
    }

    /// Splitting is over for this download, for good. The sidecar is cut down to the contiguous prefix, which the
    /// single connection resumes from under the usual rules.
    fn fall_back(self: &Arc<Self>, id: &str, shared: &PartsShared, side: &mut Sidecar, side_path: &Path) -> PartsEnd {
        self.fall_back_as(id, shared, side, side_path, true)
    }

    /// One connection for the rest of this run only: `split_off` stays as it was, so the next run may split again.
    fn fall_back_once(self: &Arc<Self>, id: &str, shared: &PartsShared, side: &mut Sidecar, side_path: &Path) -> PartsEnd {
        self.fall_back_as(id, shared, side, side_path, false)
    }

    fn fall_back_as(
        self: &Arc<Self>,
        id: &str,
        shared: &PartsShared,
        side: &mut Sidecar,
        side_path: &Path,
        for_good: bool,
    ) -> PartsEnd {
        let prefix = contiguous_prefix(&shared.snapshot());
        let alive = self.update(id, |rec, live| {
            if for_good {
                rec.split_off = true;
            }
            rec.held = prefix;
            live.bps = 0;
        });
        if alive.is_none() {
            return PartsEnd::Stop;
        }
        let Some((ticket, ())) = self.side_ticket(id, |_| ()) else { return PartsEnd::Stop };
        tokio::task::block_in_place(|| {
            let _ = shared.file.sync_data();
            side.segments = vec![Segment { start: 0, end: shared.total.saturating_sub(1), pos: prefix }];
            // Skipped when an event ran meanwhile: a split layout left on disk is collapsed to the same prefix at the
            // next start, since `split_off` (or this run's fallback) means no split is reused.
            self.save_side(id, ticket, side, side_path);
        });
        // The flag is saved, so a restart does not try to split again.
        if for_good {
            self.save();
        }
        PartsEnd::Fallback
    }

    fn flush_parts(&self, id: &str, shared: &PartsShared, side: &mut Sidecar, path: &Path) {
        let Some((ticket, ())) = self.side_ticket(id, |_| ()) else { return };
        tokio::task::block_in_place(|| {
            // Snapshot first, then sync: a position only advances after its bytes are written, so every byte the
            // snapshot claims is on disk once sync_data returns. Syncing first could record bytes written after it.
            side.segments = shared.snapshot();
            let _ = shared.file.sync_data();
            self.save_side(id, ticket, side, path);
        });
    }

    /// The ranged GET of one segment, with the same headers as every other request of the download.
    fn build_part_get(
        &self,
        id: &str,
        client: &Client,
        start: u64,
        end: u64,
        validator: &str,
    ) -> Option<(reqwest::RequestBuilder, CookiePicker)> {
        self.update(id, |rec, live| {
            let hdrs = super::LinkHeaders::from_live(live);
            let url = super::target_url(rec, live);
            let mut b = hdrs.apply(client.get(url.as_str()).header(ACCEPT_ENCODING, "identity"), url.as_str());
            if let Some((u, p)) = super::bytes_auth(live) {
                b = b.basic_auth(u, Some(p));
            }
            let b = match HeaderValue::from_str(validator) {
                Ok(_) if validator.is_empty() => b.header(RANGE, format!("bytes={start}-{end}")),
                Ok(v) => b.header(RANGE, format!("bytes={start}-{end}")).header(IF_RANGE, v),
                // Cannot happen (it came from a header), and without a range the answer is a 200: a fallback.
                Err(_) => b,
            };
            (b, hdrs.picker(url.as_str()))
        })
    }

    /// One failed attempt of a segment: wait the backoff, say whether to go on. Offline does not use up tries.
    async fn part_retry(&self, attempts: &mut u32, retry_after: Option<Duration>) -> bool {
        if self.is_offline() {
            tokio::time::sleep(Duration::from_secs(2)).await;
            return true;
        }
        let n = *attempts;
        *attempts += 1;
        if n >= MAX_ATTEMPTS {
            return false;
        }
        tokio::time::sleep(backoff_delay(n, retry_after, jitter())).await;
        true
    }

    /// The global limit is the session's limiter, shared with torrents and every other segment.
    async fn throttle_global(&self, shared: &PartsShared, len: usize) {
        let (Some(session), Some(bps)) = (self.session.as_ref(), self.global_down_bps()) else {
            return;
        };
        let step_max = bps.get().min(16 * 1024) as usize;
        let waiting_since = Instant::now();
        let mut left = len;
        while left > 0 {
            let n = left.min(step_max.max(1));
            if let Some(nz) = NonZeroU32::new(n as u32) {
                let _ = session.ratelimits.prepare_for_download(nz).await;
            }
            left -= n;
        }
        shared.add_wait(waiting_since.elapsed());
    }

    /// The per-download limit, against the bytes of all segments together.
    async fn pace_parts(&self, shared: &PartsShared, len: u64) {
        let limit = shared.limit.load(Ordering::Relaxed);
        let wait = shared.pacer.lock().reserve(Instant::now(), len, limit);
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
            shared.add_wait(wait);
        }
    }

    /// One segment: request its remaining range, write the body at its offsets, retry what is retryable.
    async fn segment_loop(
        self: &Arc<Self>,
        id: &str,
        client: &Client,
        shared: &Arc<PartsShared>,
        idx: usize,
        typed_host: &str,
        patient: bool,
        mobile: bool,
    ) -> SegEnd {
        let _live = ActiveTick::new(shared);
        let _mobile = mobile.then(|| MobileTick::new(shared));
        let mut attempts = 0u32;
        loop {
            let (end, mut pos) = {
                let g = shared.segs.lock();
                (g[idx].end, g[idx].pos)
            };
            if pos > end {
                return SegEnd::Done;
            }
            if self.state_of(id) != Some(State::Downloading) {
                return SegEnd::Stopped;
            }
            let Some((builder, picker)) = self.build_part_get(id, client, pos, end, &shared.validator) else {
                return SegEnd::Stopped;
            };
            let mut resp = match send_following(client, builder, &picker).await {
                Ok(r) => r,
                Err(e) => {
                    // A mobile part never retries in place: Wi-Fi will tell the truth about the link.
                    if mobile {
                        return SegEnd::MobileLost;
                    }
                    if let Some(r) = refusal(&e, typed_host) {
                        return SegEnd::Fatal(refusal_event(r));
                    }
                    if !self.part_retry(&mut attempts, None).await {
                        return SegEnd::Exhausted;
                    }
                    continue;
                }
            };
            let status = resp.status().as_u16();
            let headers = read_headers(resp.headers());
            // A share link's file address that is refused, gone or answers a page has usually run out: every part
            // stops and the share link is read again, instead of leaving the split for good.
            if shared.refresh_direct && direct_ran_out(status, &headers) {
                return SegEnd::Expired;
            }
            match judge_part(status, &headers, pos, end, shared.total, &shared.validator) {
                PartReply::Body => {}
                // Mobile data answering with a page (a carrier's portal) is mobile data refused, not the link gone.
                PartReply::Page if mobile => return SegEnd::MobileRefused,
                PartReply::Page => return SegEnd::Page,
                PartReply::Fallback if mobile => return SegEnd::MobileRefused,
                PartReply::Fallback => return SegEnd::Fallback,
                PartReply::Retry { .. } if mobile => return SegEnd::MobileLost,
                PartReply::Retry { retry_after } => {
                    if !self.part_retry(&mut attempts, retry_after).await {
                        return SegEnd::Exhausted;
                    }
                    continue;
                }
                // Refused: give the turn back to the coordinator, unless this segment already got its turn after a
                // refusal, in which case the server is told to wait its Retry-After like any retry.
                PartReply::Refused { retry_after } if mobile => return SegEnd::MobileBusy { retry_after },
                PartReply::Refused { retry_after } => {
                    if !patient {
                        return SegEnd::Refused { retry_after };
                    }
                    if !self.part_retry(&mut attempts, retry_after).await {
                        return SegEnd::Exhausted;
                    }
                    continue;
                }
            }
            // The body is collected per connection and written in 1 MiB blocks. `segs[idx].pos` (what the sidecar, the
            // progress sum and the contiguous prefix read) moves only to `wb.written()`, after a write returned Ok,
            // so no persisted position is ever ahead of the part file. `pos` below is that written position.
            let mut wb = WriteBuf::new(pos);
            let mut write = |b: &[u8], off: u64| tokio::task::block_in_place(|| write_all_at(&shared.file, b, off));
            loop {
                let chunk = match tokio::time::timeout(STALL_TICK, resp.chunk()).await {
                    Ok(Ok(Some(c))) => c,
                    Ok(Ok(None)) | Ok(Err(_)) => break,
                    Err(_) => {
                        // Nothing for a few seconds: the coordinator's stall rule judges the sum. Held bytes go to
                        // disk now, so a quiet link does not sit on them and a pause finds them written.
                        let flushed = wb.flush(&mut write);
                        publish(shared, idx, &wb, &mut pos, mobile);
                        if let Err(e) = flushed {
                            let ev = io_event(&e, attempts);
                            if matches!(ev, Event::Transient { .. }) {
                                break;
                            }
                            return SegEnd::Fatal(ev);
                        }
                        if self.state_of(id) != Some(State::Downloading) {
                            return SegEnd::Stopped;
                        }
                        continue;
                    }
                };
                // The coordinator may have given the far end of this range to a free connection (work stealing): stop
                // at the part's end as it is now, dropping the rest of this answer.
                let live_end = shared.take(idx, wb.received(), chunk.len() as u64);
                let mut chunk = chunk;
                let mut cut_short = false;
                if live_end < end {
                    let room = live_end.saturating_add(1).saturating_sub(wb.received());
                    if (chunk.len() as u64) >= room {
                        chunk = chunk.slice(..room as usize);
                        cut_short = true;
                    }
                }
                let len = chunk.len() as u64;
                // More than the range asked for: not the server we probed. The held bytes are dropped.
                if wb.received().saturating_add(len) > end.saturating_add(1) {
                    return if mobile { SegEnd::MobileRefused } else { SegEnd::Fallback };
                }
                if len == 0 && cut_short {
                    let stored = wb.flush(&mut write);
                    publish(shared, idx, &wb, &mut pos, mobile);
                    return match stored {
                        Ok(()) => SegEnd::Done,
                        Err(e) => SegEnd::Fatal(io_event(&e, attempts)),
                    };
                }
                self.throttle_global(shared, chunk.len()).await;
                let now = Instant::now();
                let mut stored = wb.push(&chunk, now, &mut write);
                if stored.is_ok() && wb.due(now) {
                    stored = wb.flush(&mut write);
                }
                publish(shared, idx, &wb, &mut pos, mobile);
                if let Err(e) = stored {
                    let ev = io_event(&e, attempts);
                    if matches!(ev, Event::Transient { .. }) {
                        break;
                    }
                    return SegEnd::Fatal(ev);
                }
                // Speed and the stall clock count what arrived; progress counts what is written.
                shared.bytes.fetch_add(len, Ordering::Relaxed);
                attempts = 0;
                self.pace_parts(shared, len).await;
                if cut_short {
                    break;
                }
            }
            // The connection ended or broke (or the part was cut short): write what is held (a failure only means those
            // bytes are asked for again).
            let _ = wb.flush(&mut write);
            publish(shared, idx, &wb, &mut pos, mobile);
            if pos > end || pos > shared.segs.lock()[idx].end {
                return SegEnd::Done;
            }
            // The connection broke or ended early: a mobile part goes back to the queue, any other asks again for what
            // is missing.
            if mobile {
                return SegEnd::MobileLost;
            }
            if !self.part_retry(&mut attempts, None).await {
                return SegEnd::Exhausted;
            }
        }
    }
}

/// Moves a segment's recorded position up to what is on disk. Never past it: `wb.written()` only advances after a
/// successful write.
fn publish(shared: &PartsShared, idx: usize, wb: &WriteBuf, pos: &mut u64, mobile: bool) {
    let written = wb.written();
    if written != *pos {
        if mobile {
            shared.mobile_bytes.fetch_add(written.saturating_sub(*pos), Ordering::Relaxed);
        }
        *pos = written;
        shared.segs.lock()[idx].pos = written;
    }
}

/// Opens the part file. A fresh one is emptied and pre-allocated to the full size after the free-space check; a
/// resumed one keeps its bytes (the check counts only what is still missing).
fn open_parts_file(folder: &Path, name: &str, total: u64, held: u64, fresh: bool) -> Result<File, Event> {
    std::fs::create_dir_all(folder).map_err(|e| io_event(&e, 0))?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(part_path(folder, name))
        .map_err(|e| io_event(&e, 0))?;
    let held = if fresh { 0 } else { held };
    if !fits(Some(total), held, free_space(folder)) {
        return Err(Event::Enospc);
    }
    if fresh {
        file.set_len(0).map_err(|e| io_event(&e, 0))?;
        super::allocate(&file, total, true).map_err(|e| io_event(&e, 0))?;
    }
    if file.metadata().map(|m| m.len()).unwrap_or(0) != total {
        file.set_len(total).map_err(|e| io_event(&e, 0))?;
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http_dl::sidecar::sidecar_path;
    use serde_json::Value;
    use std::sync::atomic::AtomicUsize;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    use super::super::{DlRecord, Live};

    // ---- pure ----

    #[test]
    fn a_free_connection_takes_the_far_end_of_the_part_that_would_finish_last() {
        const M: u64 = 1024 * 1024;
        // Part 0 is done; part 1 is fast with 20 MiB left; part 2 is slow (a fifth of the speed) with 16 MiB left.
        let mut g = vec![
            Segment { start: 0, end: 10 * M - 1, pos: 10 * M },
            Segment { start: 10 * M, end: 40 * M - 1, pos: 20 * M },
            Segment { start: 40 * M, end: 60 * M - 1, pos: 44 * M },
        ];
        let speed = [0.0, 10.0 * M as f64, 2.0 * M as f64];
        assert_eq!(steal_from(&mut g, &[], &[1, 2], &[1, 2], &speed), Some((2, 3)));
        // The slow part keeps its share of the time: 2/(2+6) of 16 MiB (6 MiB/s is the running parts' average).
        assert_eq!(g[2].end + 1 - g[2].pos, 4 * M);
        assert_eq!((g[3].start, g[3].end, g[3].pos), (48 * M, 60 * M - 1, 48 * M));
        assert!(valid_layout(&g, 60 * M), "still tiles the file");
    }

    #[test]
    fn no_cut_of_a_part_not_yet_flowing_or_too_small() {
        const M: u64 = 1024 * 1024;
        let mut g = vec![
            Segment { start: 0, end: 20 * M - 1, pos: 0 },
            Segment { start: 20 * M, end: 20 * M + 150 * 1024, pos: 20 * M },
        ];
        // Part 0 has no speed yet (not answered in this run); part 1 has too little left to share.
        assert_eq!(steal_from(&mut g, &[], &[0, 1], &[0, 1], &[0.0, 1024.0]), None);
        assert_eq!(g.len(), 2);
        // Flowing: part 0 is cut in two (no other speed to compare with).
        assert_eq!(steal_from(&mut g, &[], &[0], &[0], &[M as f64]), Some((0, 2)));
        assert_eq!(g[0].end + 1, 10 * M);
    }

    #[test]
    fn the_cut_goes_past_what_the_connection_received_and_reaches_the_last_slow_bytes() {
        const K: u64 = 1024;
        const M: u64 = 1024 * K;
        // Part 0 wrote up to 4 MiB but its connection holds bytes up to 5 MiB; 1 MiB is left at 400 KiB/s (2.5 s).
        // Part 1 has the same left at 8 MiB/s: an eighth of a second, not worth a request.
        let mut g = vec![
            Segment { start: 0, end: 6 * M - 1, pos: 4 * M },
            Segment { start: 6 * M, end: 12 * M - 1, pos: 11 * M },
        ];
        let taken = [5 * M, 11 * M];
        let speed = [400.0 * K as f64, 8.0 * M as f64];
        assert_eq!(steal_from(&mut g.clone(), &taken, &[1], &[0, 1], &speed), None);
        assert_eq!(steal_from(&mut g, &taken, &[0, 1], &[0, 1], &speed), Some((0, 2)));
        // Part 0 keeps its share of the time past what it received (400 KiB/s of an average of 4.2 MiB/s), never
        // less than a few in-flight bytes, and nothing below 5 MiB is given away.
        let kept = g[0].end + 1 - 5 * M;
        assert!(kept >= STEAL_KEEP && kept < 128 * K, "{kept}");
        assert_eq!((g[2].start, g[2].end), (g[0].end + 1, 6 * M - 1));
        assert!(valid_layout(&g, 12 * M), "still tiles the file");
        // A part with less than a few hundred KiB left at its own speed is not cut.
        let mut g = vec![Segment { start: 0, end: 150 * K - 1, pos: 0 }];
        assert_eq!(steal_from(&mut g, &[0], &[0], &[0], &[K as f64]), None);
    }

    #[test]
    fn a_full_layout_makes_room_by_merging_two_finished_neighbours() {
        const M: u64 = 1024 * 1024;
        let n = MAX_LAYOUT_PARTS as u64;
        // Parts 1 and 2 are done; part 0 is the slow one still running; every other part is done too but has a task.
        let mut g: Vec<Segment> = (0..n).map(|i| Segment { start: i * M, end: (i + 1) * M - 1, pos: (i + 1) * M }).collect();
        g[0].pos = 0;
        let others: Vec<usize> = (3..g.len()).collect();
        let busy: Vec<usize> = [0].into_iter().chain(others.iter().copied()).collect();
        let speed = [64.0 * 1024.0];
        // Nothing idle to merge: no cut.
        let all: Vec<usize> = (0..g.len()).collect();
        assert_eq!(steal_from(&mut g.clone(), &[], &[0], &all, &speed), None);
        // Part 2 goes into part 1, and its index takes the far end of part 0.
        assert_eq!(steal_from(&mut g, &[], &[0], &busy, &speed), Some((0, 2)));
        assert_eq!(g.len(), MAX_LAYOUT_PARTS);
        assert_eq!((g[1].start, g[1].end, g[1].pos), (M, 3 * M - 1, 3 * M));
        assert_eq!((g[2].start, g[2].end, g[2].pos), (M / 2, M - 1, M / 2));
        assert_eq!(g[0].end + 1, M / 2);
        assert!(valid_layout(&g, n * M), "still tiles the file");
    }

    fn facts<'a>(v: Option<&'a str>) -> SplitFacts<'a> {
        SplitFacts { requested: 4, size: Some(MIN_SPLIT_BYTES), validator: v, resumable: true, probe_ok: true, split_off: false }
    }

    #[test]
    fn min_split_size_follows_aria2() {
        const M: u64 = 1024 * 1024;
        let f = |size: u64| SplitFacts { requested: 16, size: Some(size), validator: Some("\"e\""), resumable: true, probe_ok: true, split_off: false };
        // `-k 20M`: a file under 40 MiB isn't split; above, no part is under 20 MiB.
        let k = split_sizes_for(20 * M);
        assert_eq!(k, (40 * M, 20 * M));
        assert_eq!(split_count_with(&f(39 * M), k), None);
        assert_eq!(split_count_with(&f(40 * M), k), Some(2));
        assert_eq!(split_count_with(&f(100 * M), k), Some(5));
        assert_eq!(split_count_with(&f(10_000 * M), k), Some(16));
        // Unset: the engine's own sizes.
        assert_eq!(split_sizes_for(0), (MIN_SPLIT_BYTES, MIN_PART_BYTES));
    }

    #[test]
    fn a_plan_adds_up_to_the_file_and_gives_the_remainder_to_the_first_ranges() {
        let total = 8 * 1024 * 1024 + 3;
        let plan = plan_split(total, 4);
        assert_eq!(plan.len(), 4);
        assert_eq!(plan[0].start, 0);
        assert_eq!(plan[3].end, total - 1);
        let sizes: Vec<u64> = plan.iter().map(|s| s.end - s.start + 1).collect();
        assert_eq!(sizes.iter().sum::<u64>(), total);
        assert_eq!(sizes, vec![2097153, 2097153, 2097153, 2097152]);
        for w in plan.windows(2) {
            assert_eq!(w[0].end + 1, w[1].start);
        }
        assert!(plan.iter().all(|s| s.pos == s.start));
        assert!(valid_layout(&plan, total));
    }

    #[test]
    fn a_plan_of_one_or_an_exact_division_is_still_exact() {
        assert_eq!(plan_split(100, 1), vec![Segment { start: 0, end: 99, pos: 0 }]);
        let even = plan_split(80, 8);
        assert!(even.iter().all(|s| s.end - s.start + 1 == 10));
        // More parts than the cap are cut to the cap; more parts than bytes to one byte each.
        assert_eq!(plan_split(1000, 40).len(), 32);
        assert_eq!(plan_split(3, 8).len(), 3);
    }

    #[test]
    fn eight_mib_is_the_threshold() {
        let mut f = facts(Some("\"v\""));
        f.size = Some(MIN_SPLIT_BYTES - 1);
        assert_eq!(split_count(&f), None);
        f.size = Some(MIN_SPLIT_BYTES);
        assert_eq!(split_count(&f), Some(4));
        f.size = None;
        assert_eq!(split_count(&f), None);
    }

    #[test]
    fn one_connection_unless_the_server_proved_it_can_do_more() {
        // Strong validator, ranges, 206: split.
        assert_eq!(split_count(&facts(Some("\"v\""))), Some(4));
        // No validator (a weak ETag with no Last-Modified is no validator at all).
        assert_eq!(split_count(&facts(None)), None);
        assert_eq!(crate::http_dl::rules::pick_validator(Some("W/\"weak\""), None), None);
        // The probe was a 200, or the server did not say bytes.
        let mut f = facts(Some("\"v\""));
        f.probe_ok = false;
        assert_eq!(split_count(&f), None);
        // Setting of 1, not resumable, or an earlier fallback.
        let mut f = facts(Some("\"v\""));
        f.requested = 1;
        assert_eq!(split_count(&f), None);
        let mut f = facts(Some("\"v\""));
        f.resumable = false;
        assert_eq!(split_count(&f), None);
        let mut f = facts(Some("\"v\""));
        f.split_off = true;
        assert_eq!(split_count(&f), None);
        // Thirty-two is the most.
        let mut f = facts(Some("\"v\""));
        f.requested = 8;
        assert_eq!(split_count(&f), Some(8));
        f.size = Some(100 * 1024 * 1024);
        f.requested = 16;
        assert_eq!(split_count(&f), Some(16));
        f.requested = 32;
        assert_eq!(split_count(&f), Some(32));
        f.requested = 33;
        assert_eq!(split_count(&f), Some(32));
    }

    #[test]
    fn thirty_two_parts_tile_a_big_file_and_a_small_one_gets_parts_no_smaller_than_a_mebibyte() {
        let big = 128 * 1024 * 1024;
        let plan = plan_split(big, 32);
        assert_eq!(plan.len(), 32);
        assert!(plan.iter().all(|s| s.end - s.start + 1 == big / 32));
        assert!(valid_layout(&plan, big));
        assert_eq!(plan_split(big, 33).len(), 32, "33 is clamped to 32");

        let small = 9 * 1024 * 1024;
        let mut f = facts(Some("\"v\""));
        f.requested = 32;
        f.size = Some(small);
        let n = split_count(&f).unwrap();
        assert_eq!(n, 9, "nine mebibytes make nine parts, not thirty-two slivers");
        let plan = plan_split(small, n);
        assert!(plan.iter().all(|s| s.end - s.start + 1 >= MIN_PART_BYTES));
        assert!(valid_layout(&plan, small));
    }

    #[test]
    fn the_probe_must_be_a_206_with_accept_ranges_bytes_or_a_content_range() {
        let info = |is206| ProbeInfo { size: Some(1), validator: Some("v".into()), resumable: true, probe_was_206: is206 };
        let h = |ar: Option<&str>| Headers { accept_ranges: ar.map(str::to_string), ..Headers::default() };
        let hc = |ar: Option<&str>, cr: &str| Headers {
            accept_ranges: ar.map(str::to_string),
            content_range: Some(cr.to_string()),
            ..Headers::default()
        };
        assert!(parts_probe_ok(&info(true), &h(Some("bytes"))));
        assert!(!parts_probe_ok(&info(false), &h(Some("bytes"))));
        assert!(!parts_probe_ok(&info(true), &h(Some("none"))));
        assert!(!parts_probe_ok(&info(true), &h(None)));
        // nginx (proof.ovh.net, Hetzner): 206 + Content-Range, no Accept-Ranges on the 206.
        assert!(parts_probe_ok(&info(true), &hc(None, "bytes 0-0/104857600")));
        // Not a 206, an explicit none, an unknown total or a broken range: no split.
        assert!(!parts_probe_ok(&info(false), &hc(None, "bytes 0-0/104857600")));
        assert!(!parts_probe_ok(&info(true), &hc(Some("none"), "bytes 0-0/104857600")));
        assert!(!parts_probe_ok(&info(true), &hc(None, "bytes 0-0/*")));
        assert!(!parts_probe_ok(&info(true), &hc(None, "bytes */104857600")));
        assert!(!parts_probe_ok(&info(true), &hc(None, "bytes 5-2/100")));
    }

    #[test]
    fn progress_is_the_sum_of_the_segments() {
        let segs = vec![
            Segment { start: 0, end: 99, pos: 40 },
            Segment { start: 100, end: 199, pos: 200 },
            Segment { start: 200, end: 299, pos: 250 },
        ];
        assert_eq!(held_of(&segs), 40 + 100 + 50);
        assert_eq!(contiguous_prefix(&segs), 40);
    }

    #[test]
    fn a_saved_layout_must_tile_the_file() {
        let ok = vec![Segment { start: 0, end: 49, pos: 10 }, Segment { start: 50, end: 99, pos: 50 }];
        assert!(valid_layout(&ok, 100));
        assert!(!valid_layout(&ok, 101), "does not reach the end");
        let gap = vec![Segment { start: 0, end: 49, pos: 0 }, Segment { start: 60, end: 99, pos: 60 }];
        assert!(!valid_layout(&gap, 100));
        let outside = vec![Segment { start: 0, end: 49, pos: 51 }, Segment { start: 50, end: 99, pos: 50 }];
        assert!(!valid_layout(&outside, 100));
        assert!(!valid_layout(&ok[..1], 50), "a single segment is not a split");
    }

    fn part_headers(range: &str, etag: Option<&str>) -> Headers {
        Headers { content_range: Some(range.to_string()), etag: etag.map(str::to_string), ..Headers::default() }
    }

    #[test]
    fn a_segment_held_to_a_date_in_any_zone_form_goes_on_beside_a_weak_etag() {
        let d = "Mon, 01 Jan 2024 00:00:00 -0000";
        let h = Headers {
            content_range: Some("bytes 100-199/1000".into()),
            content_type: Some("application/octet-stream".into()),
            etag: Some("W/\"weak\"".into()),
            last_modified: Some(d.into()),
            ..Headers::default()
        };
        assert_eq!(judge_part(206, &h, 100, 199, 1000, d), PartReply::Body);
        let other = Headers { last_modified: Some("Tue, 02 Jan 2024 00:00:00 -0000".into()), ..h.clone() };
        assert_eq!(judge_part(206, &other, 100, 199, 1000, d), PartReply::Fallback);
    }

    #[test]
    fn a_segment_needs_a_206_for_exactly_its_range() {
        let v = "\"v\"";
        let good = part_headers("bytes 100-199/1000", Some(v));
        assert_eq!(judge_part(206, &good, 100, 199, 1000, v), PartReply::Body);
        // A response without a validator header cannot be compared and is let through (as for a single GET).
        assert_eq!(judge_part(206, &part_headers("bytes 100-199/1000", None), 100, 199, 1000, v), PartReply::Body);
        // Wrong start, wrong end, wrong total, no Content-Range, drifted validator.
        assert_eq!(judge_part(206, &part_headers("bytes 0-199/1000", Some(v)), 100, 199, 1000, v), PartReply::Fallback);
        assert_eq!(judge_part(206, &part_headers("bytes 100-150/1000", Some(v)), 100, 199, 1000, v), PartReply::Fallback);
        assert_eq!(judge_part(206, &part_headers("bytes 100-199/2000", Some(v)), 100, 199, 1000, v), PartReply::Fallback);
        assert_eq!(judge_part(206, &Headers::default(), 100, 199, 1000, v), PartReply::Fallback);
        assert_eq!(judge_part(206, &part_headers("bytes 100-199/1000", Some("\"other\"")), 100, 199, 1000, v), PartReply::Fallback);
        // A page is a page before any range check, sent as 206 or 200, and so is a 200 with no type and no proof.
        let page = Headers { content_type: Some("text/html".into()), ..part_headers("bytes 100-199/1000", Some(v)) };
        assert_eq!(judge_part(206, &page, 100, 199, 1000, v), PartReply::Page);
        let json = Headers { content_type: Some("application/json".into()), ..Headers::default() };
        assert_eq!(judge_part(200, &json, 100, 199, 1000, v), PartReply::Page);
        assert_eq!(judge_part(200, &Headers::default(), 100, 199, 1000, v), PartReply::Page);
        assert_eq!(judge_part(206, &json, 100, 199, 1000, v), PartReply::Page);
    }

    #[test]
    fn a_200_or_another_status_on_a_segment_ends_the_split() {
        let h = Headers::default();
        let file = Headers { content_type: Some("application/octet-stream".into()), ..Headers::default() };
        for s in [401u16, 403, 416, 404, 301] {
            assert_eq!(judge_part(s, &file, 0, 9, 10, "v"), PartReply::Fallback, "{s}");
        }
        // A 200 ends the split when it is the whole file again, or plainly another file (another ETag). One that
        // can't tell is file-looking, so one connection takes over (a page, text or JSON waits for a new link).
        let whole = Headers { content_length: Some(10), etag: Some("v".into()), ..file.clone() };
        assert_eq!(judge_part(200, &whole, 0, 9, 10, "v"), PartReply::Fallback);
        let other = Headers { etag: Some("w".into()), ..file.clone() };
        assert_eq!(judge_part(200, &other, 0, 9, 10, "v"), PartReply::Fallback);
        assert_eq!(judge_part(200, &file, 0, 9, 10, "v"), PartReply::Fallback);
        for s in [408u16, 500, 502, 504] {
            assert!(matches!(judge_part(s, &h, 0, 9, 10, "v"), PartReply::Retry { .. }), "{s}");
        }
    }

    #[test]
    fn a_429_or_a_503_on_a_segment_is_a_refusal_that_keeps_the_split() {
        let h = Headers { retry_after: Some("10".into()), ..Headers::default() };
        for s in [429u16, 503] {
            assert_eq!(
                judge_part(s, &h, 0, 9, 10, "v"),
                PartReply::Refused { retry_after: Some(Duration::from_secs(10)) },
                "{s}"
            );
        }
        assert_eq!(judge_part(429, &Headers::default(), 0, 9, 10, "v"), PartReply::Refused { retry_after: None });
    }

    // ---- a small HTTP server on localhost ----

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Mode {
        Normal,
        /// A closed range that does not start at 0 is answered with the whole file (a server that ignores it).
        Segment200,
        /// 50 ms between 64 KiB pieces, so a download can be paused while it runs.
        Slow,
        /// Like Slow, but at most this many bodies of closed ranges at once; the rest get 429 + `Retry-After: 1`
        /// (proof.ovh.net allows 4 per address).
        Limit(usize),
        /// Like Slow, but the first this-many closed-range requests get 429 + `Retry-After: 1`, whatever is running.
        RefuseFirst(usize),
        /// Every body (ranged or not) sends 1 MiB at a network-like pace (64 KiB per 50 ms, so progress is reported),
        /// goes silent for 5 s, then sends the rest at full speed.
        Gap,
        /// Like Slow, but a part asked for through the Boost relay gets 403.
        RefuseMobile,
        /// Parts come at full speed, except through the Boost relay: 64 KiB per 200 ms.
        SlowMobile,
        /// The first part asked for up to the last byte comes at 64 KiB per 200 ms (one slow connection holding the
        /// end of the file); every other body at full speed.
        SlowLast,
    }

    #[derive(Default)]
    struct Stats {
        /// For every ranged request: its range text and whether it came through the Boost relay.
        nets: Mutex<Vec<(String, bool)>>,
        /// Part bodies sent over a connection that did not come through the relay, now and at the most.
        wifi_now: AtomicUsize,
        wifi_max: AtomicUsize,
        /// Byte range, start and end time of every part body that was sent (also those cut short).
        windows: Mutex<Vec<(u64, u64, Instant, Instant)>>,
        /// The text after `bytes=` of every ranged request.
        ranges: Mutex<Vec<String>>,
        /// Bodies being sent right now.
        inflight: AtomicUsize,
        /// Closed-range bodies admitted under `Limit` and not finished.
        admitted: AtomicUsize,
        /// 429s sent.
        refused: AtomicUsize,
        /// Under `SlowLast`: whether the slow connection was handed out, and the body bytes it sent.
        slow_given: AtomicBool,
        slow_sent: AtomicU64,
    }

    struct Admitted(Arc<Stats>);
    impl Drop for Admitted {
        fn drop(&mut self) {
            self.0.admitted.fetch_sub(1, Ordering::SeqCst);
        }
    }

    struct WifiNow(Arc<Stats>);
    impl Drop for WifiNow {
        fn drop(&mut self) {
            self.0.wifi_now.fetch_sub(1, Ordering::SeqCst);
        }
    }

    struct Sent(Arc<Stats>, u64, u64, Instant);
    impl Drop for Sent {
        fn drop(&mut self) {
            self.0.windows.lock().push((self.1, self.2, self.3, Instant::now()));
        }
    }

    struct Inflight(Arc<Stats>);
    impl Drop for Inflight {
        fn drop(&mut self) {
            self.0.inflight.fetch_sub(1, Ordering::SeqCst);
        }
    }

    const ETAG: &str = "\"v1\"";

    async fn serve(data: Arc<Vec<u8>>, mode: Mode) -> (u16, Arc<Stats>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let stats = Arc::new(Stats::default());
        let st = stats.clone();
        tokio::spawn(async move {
            loop {
                let Ok((sock, _)) = listener.accept().await else { return };
                let (data, st) = (data.clone(), st.clone());
                tokio::spawn(async move {
                    let _ = answer(sock, data, mode, st).await;
                });
            }
        });
        (port, stats)
    }

    async fn answer(mut sock: TcpStream, data: Arc<Vec<u8>>, mode: Mode, st: Arc<Stats>) -> std::io::Result<()> {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 2048];
        loop {
            let n = sock.read(&mut tmp).await?;
            if n == 0 {
                return Ok(());
            }
            buf.extend_from_slice(&tmp[..n]);
            if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
        let text = String::from_utf8_lossy(&buf).into_owned();
        let header = |name: &str| {
            text.lines().find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.trim().eq_ignore_ascii_case(name).then(|| v.trim().to_string())
            })
        };
        let total = data.len() as u64;
        let range = header("range").and_then(|r| r.strip_prefix("bytes=").map(str::to_string));
        let mobile = crate::boost::test_is_relay_port(sock.peer_addr()?.port());
        if let Some(r) = &range {
            st.ranges.lock().push(r.clone());
            st.nets.lock().push((r.clone(), mobile));
        }
        let if_range_ok = header("if-range").map(|v| v == ETAG).unwrap_or(true);
        // (start, end, closed)
        let parsed = range.as_deref().filter(|_| if_range_ok).and_then(|r| {
            let (a, b) = r.split_once('-')?;
            let a: u64 = a.parse().ok()?;
            let b = if b.is_empty() { total - 1 } else { b.parse::<u64>().ok()?.min(total - 1) };
            Some((a, b, !r.ends_with('-')))
        });
        let refuse = mode == Mode::Segment200 && matches!(parsed, Some((a, _, true)) if a > 0);
        // A closed range other than the 0-0 probe: what a part asks for.
        let part = matches!(parsed, Some((a, b, true)) if !(a == 0 && b == 0));
        let mut _admitted = None;
        if mode == Mode::RefuseMobile && mobile && part {
            st.refused.fetch_add(1, Ordering::SeqCst);
            sock.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await?;
            return sock.shutdown().await;
        }
        let too_many = match mode {
            Mode::Limit(n) if part => {
                if st.admitted.fetch_add(1, Ordering::SeqCst) >= n {
                    st.admitted.fetch_sub(1, Ordering::SeqCst);
                    true
                } else {
                    _admitted = Some(Admitted(st.clone()));
                    false
                }
            }
            Mode::RefuseFirst(n) if part => st.refused.load(Ordering::SeqCst) < n,
            _ => false,
        };
        if too_many {
            st.refused.fetch_add(1, Ordering::SeqCst);
            sock.write_all(b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await?;
            return sock.shutdown().await;
        }
        let (status, (from, to), content_range) = match parsed {
            Some((a, b, _)) if !refuse => ("206 Partial Content", (a, b), Some(format!("bytes {a}-{b}/{total}"))),
            _ => ("200 OK", (0, total - 1), None),
        };
        let mut head = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\nAccept-Ranges: bytes\r\nETag: {ETAG}\r\nConnection: close\r\n",
            to - from + 1
        );
        if let Some(cr) = content_range {
            head.push_str(&format!("Content-Range: {cr}\r\n"));
        }
        head.push_str("\r\n");
        sock.write_all(head.as_bytes()).await?;
        st.inflight.fetch_add(1, Ordering::SeqCst);
        let _gone = Inflight(st.clone());
        let mut _sent = Some(Sent(st.clone(), from, to, Instant::now()));
        let mut _wifi = (part && !mobile).then(|| {
            let n = st.wifi_now.fetch_add(1, Ordering::SeqCst) + 1;
            st.wifi_max.fetch_max(n, Ordering::SeqCst);
            WifiNow(st.clone())
        });
        let (start, mut at, end) = (from as usize, from as usize, to as usize + 1);
        let slow = matches!(mode, Mode::Slow | Mode::Limit(_) | Mode::RefuseFirst(_) | Mode::RefuseMobile);
        let slow_last = mode == Mode::SlowLast && part && to == total - 1 && !st.slow_given.swap(true, Ordering::SeqCst);
        let mut gapped = false;
        while at < end {
            let next = (at + 64 * 1024).min(end);
            if next == end {
                // Counted as over before the last bytes leave, so the client's next request never meets the old count.
                _wifi = None;
                _sent = None;
            }
            sock.write_all(&data[at..next]).await?;
            if slow_last {
                st.slow_sent.fetch_add((next - at) as u64, Ordering::SeqCst);
                pause(&mut sock, Duration::from_millis(200)).await?;
            }
            at = next;
            if slow || (mode == Mode::Gap && !gapped) {
                pause(&mut sock, Duration::from_millis(50)).await?;
            }
            if mode == Mode::SlowMobile && mobile {
                pause(&mut sock, Duration::from_millis(200)).await?;
            }
            if mode == Mode::Gap && !gapped && at - start >= 1024 * 1024 {
                gapped = true;
                pause(&mut sock, Duration::from_secs(5)).await?;
            }
        }
        // A finished part frees its slot before the client can ask again.
        drop(_admitted);
        sock.shutdown().await
    }

    /// Sleeps like a slow link, but ends the moment the client hangs up. A body that went on sleeping after the client
    /// cut it would keep its window open into the time of the request that replaced it, and the one-writer check would
    /// then blame a slow test machine for an overlap that never happened in the client.
    async fn pause(sock: &mut TcpStream, d: Duration) -> std::io::Result<()> {
        let sleep = tokio::time::sleep(d);
        tokio::pin!(sleep);
        let mut buf = [0u8; 64];
        loop {
            tokio::select! {
                biased;
                r = sock.read(&mut buf) => match r {
                    Ok(0) | Err(_) => return Err(std::io::ErrorKind::BrokenPipe.into()),
                    Ok(_) => {}
                },
                _ = &mut sleep => return Ok(()),
            }
        }
    }

    fn sample(n: usize) -> Vec<u8> {
        (0..n).map(|i| ((i.wrapping_mul(31)) ^ (i >> 7)) as u8).collect()
    }

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("maglev-dl-parts-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn manager(dir: &Path) -> Arc<Downloads> {
        Downloads::build(tokio::runtime::Handle::current(), None, dir, dir, None, Vec::new())
    }

    async fn wait_for(d: &Arc<Downloads>, state: &str) -> Value {
        let t0 = Instant::now();
        loop {
            let snap = d.snapshots();
            let cur = snap.first().cloned().unwrap_or(Value::Null);
            if cur["state"] == state {
                return cur;
            }
            assert!(cur["state"] != "error", "download failed: {cur}");
            assert!(t0.elapsed() < Duration::from_secs(60), "timed out in {}: {cur}", cur["state"]);
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// The closed ranges that were asked for, as (start, end), not counting the 0-0 probe.
    fn closed_ranges(stats: &Stats) -> Vec<(u64, u64)> {
        let mut v: Vec<(u64, u64)> = stats
            .ranges
            .lock()
            .iter()
            .filter(|r| !r.ends_with('-') && r.as_str() != "0-0")
            .filter_map(|r| {
                let (a, b) = r.split_once('-')?;
                Some((a.parse().ok()?, b.parse().ok()?))
            })
            .collect();
        v.sort();
        v
    }

    const BIG: usize = 9 * 1024 * 1024 + 123;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn four_parts_are_written_at_their_offsets_and_make_the_file() {
        let dir = tmpdir("e2e");
        let data = Arc::new(sample(BIG));
        let (port, stats) = serve(data.clone(), Mode::Normal).await;
        let d = manager(&dir);
        d.add(&format!("http://127.0.0.1:{port}/big.bin"), r#"{"segments":4}"#).unwrap();
        let snap = wait_for(&d, "finished").await;
        assert_eq!(snap["downloaded"].as_u64(), Some(BIG as u64));
        assert_eq!(std::fs::read(dir.join("big.bin")).unwrap(), *data);
        let want: Vec<(u64, u64)> = plan_split(BIG as u64, 4).iter().map(|s| (s.start, s.end)).collect();
        assert_eq!(closed_ranges(&stats), want);
        assert!(!part_path(&dir, "big.bin").exists());
        assert!(!sidecar_path(&dir, "big.bin").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn free_connections_take_the_last_bytes_of_a_slow_connection() {
        let dir = tmpdir("slowlast");
        let data = Arc::new(sample(BIG));
        let (port, stats) = serve(data.clone(), Mode::SlowLast).await;
        let d = manager(&dir);
        d.add(&format!("http://127.0.0.1:{port}/big.bin"), r#"{"segments":4}"#).unwrap();
        wait_for(&d, "finished").await;
        assert_eq!(std::fs::read(dir.join("big.bin")).unwrap(), *data);
        // The last part (2.25 MiB) starts on a 320 KiB/s connection while the others are done at once. The free
        // connections keep taking the far end of what it has not received yet, down to well under a second of its
        // speed, instead of leaving it the last mebibyte or more.
        let slow = stats.slow_sent.load(Ordering::SeqCst);
        assert!(slow > 0 && slow < 768 * 1024, "the slow connection sent {slow} bytes: {:?}", closed_ranges(&stats));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_setting_of_one_uses_one_plain_connection() {
        let dir = tmpdir("one");
        let data = Arc::new(sample(BIG));
        let (port, stats) = serve(data.clone(), Mode::Normal).await;
        let d = manager(&dir);
        d.add(&format!("http://127.0.0.1:{port}/big.bin"), r#"{"segments":1}"#).unwrap();
        wait_for(&d, "finished").await;
        assert_eq!(std::fs::read(dir.join("big.bin")).unwrap(), *data);
        assert!(closed_ranges(&stats).is_empty(), "{:?}", stats.ranges.lock());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_200_on_a_segment_falls_back_to_one_connection_for_good() {
        let dir = tmpdir("fallback");
        let data = Arc::new(sample(BIG));
        let (port, _stats) = serve(data.clone(), Mode::Segment200).await;
        let d = manager(&dir);
        d.add(&format!("http://127.0.0.1:{port}/big.bin"), r#"{"segments":4}"#).unwrap();
        let snap = wait_for(&d, "finished").await;
        assert_eq!(snap["downloaded"].as_u64(), Some(BIG as u64));
        assert_eq!(std::fs::read(dir.join("big.bin")).unwrap(), *data);
        assert!(d.inner.lock().records.values().all(|r| r.split_off));
        // Saved, so a restart does not try to split again.
        let saved = std::fs::read_to_string(dir.join("maglev-downloads.json")).unwrap();
        assert!(saved.contains("\"split_off\":true"), "{saved}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn each_segment_resumes_from_its_own_saved_offset() {
        let dir = tmpdir("resume");
        let data = Arc::new(sample(BIG));
        let total = BIG as u64;
        let (port, stats) = serve(data.clone(), Mode::Normal).await;
        let url = format!("http://127.0.0.1:{port}/big.bin");
        let mut segs = plan_split(total, 4);
        segs[0].pos = segs[0].end + 1; // done
        segs[1].pos = segs[1].start + 1000;
        // segment 2 has not started
        segs[3].pos = segs[3].start + 777_777;
        // The bytes that were "saved" are right; everything else in the file is junk that must be overwritten.
        let mut part = vec![0xAAu8; BIG];
        for s in &segs {
            let (a, b) = (s.start as usize, s.pos as usize);
            part[a..b].copy_from_slice(&data[a..b]);
        }
        std::fs::write(part_path(&dir, "big.bin"), &part).unwrap();
        let mut sc = Sidecar::new(&url, "big.bin", Some(total), Some(ETAG.into()));
        sc.segments = segs.clone();
        sc.save(&sidecar_path(&dir, "big.bin")).unwrap();

        let d = manager(&dir);
        let rec = DlRecord {
            id: "dl_1".into(),
            url: url.clone(),
            final_url: Some(url.clone()),
            name: "big.bin".into(),
            folder: dir.to_string_lossy().into_owned(),
            state: State::Downloading,
            size: Some(total),
            held: held_of(&segs),
            validator: Some(ETAG.into()),
            resumable: true,
            parts_ok: true,
            segments: 4,
            ..DlRecord::default()
        };
        {
            let mut inner = d.inner.lock();
            inner.live.insert("dl_1".into(), Live::default());
            inner.records.insert("dl_1".into(), rec);
        }
        d.clone().transfer("dl_1".into()).await;
        wait_for(&d, "finished").await;
        assert_eq!(std::fs::read(dir.join("big.bin")).unwrap(), *data);
        // Only what was missing was asked for, from each segment's own offset; the finished one not at all.
        let want: Vec<(u64, u64)> = segs.iter().filter(|s| s.pos <= s.end).map(|s| (s.pos, s.end)).collect();
        assert_eq!(want.len(), 3);
        assert_eq!(closed_ranges(&stats), want);
        assert!(!stats.ranges.lock().iter().any(|r| r == "0-0"), "no probe on resume");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_saved_layout_with_more_parts_than_the_setting_opens_only_the_setting() {
        // A layout saved while Boost was on holds twice the parts; resumed without Boost, Wi-Fi keeps to the setting.
        let dir = tmpdir("resume-cap");
        let data = Arc::new(sample(BIG));
        let total = BIG as u64;
        let (port, stats) = serve(data.clone(), Mode::Slow).await;
        let url = format!("http://127.0.0.1:{port}/big.bin");
        let segs = plan_split(total, 8);
        std::fs::write(part_path(&dir, "big.bin"), vec![0u8; BIG]).unwrap();
        let mut sc = Sidecar::new(&url, "big.bin", Some(total), Some(ETAG.into()));
        sc.segments = segs.clone();
        sc.save(&sidecar_path(&dir, "big.bin")).unwrap();
        let d = manager(&dir);
        let rec = DlRecord {
            id: "dl_1".into(),
            url: url.clone(),
            final_url: Some(url.clone()),
            name: "big.bin".into(),
            folder: dir.to_string_lossy().into_owned(),
            state: State::Downloading,
            size: Some(total),
            held: held_of(&segs),
            validator: Some(ETAG.into()),
            resumable: true,
            parts_ok: true,
            segments: 2,
            ..DlRecord::default()
        };
        {
            let mut inner = d.inner.lock();
            inner.live.insert("dl_1".into(), Live::default());
            inner.records.insert("dl_1".into(), rec);
        }
        d.clone().transfer("dl_1".into()).await;
        wait_for(&d, "finished").await;
        assert_eq!(std::fs::read(dir.join("big.bin")).unwrap(), *data);
        assert_eq!(closed_ranges(&stats).len(), 8, "every saved part was fetched");
        let most = stats.wifi_max.load(Ordering::SeqCst);
        assert!(most <= 2, "{most} connections at once with a setting of 2");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_download_limit_is_shared_by_every_part() {
        let dir = tmpdir("limit");
        let data = Arc::new(sample(BIG));
        let (port, _stats) = serve(data.clone(), Mode::Normal).await;
        let d = manager(&dir);
        let t0 = Instant::now();
        // 8 MiB/s for the whole download: 9 MiB takes about 1.1 s, less the quarter second of idle time the pacer may
        // bank at the start, so a correct run can end just under 0.9 s. A limit that applied to each of the 4 parts would
        // allow 32 MiB/s and finish in about 0.3 s, well under the bound.
        d.add(&format!("http://127.0.0.1:{port}/big.bin"), r#"{"segments":4,"down_limit_bps":8388608}"#).unwrap();
        wait_for(&d, "finished").await;
        let took = t0.elapsed();
        assert!(took >= Duration::from_millis(700), "finished in {took:?}");
        assert_eq!(std::fs::read(dir.join("big.bin")).unwrap(), *data);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pausing_stops_every_part_and_resuming_goes_on_from_the_saved_offsets() {
        let dir = tmpdir("pause");
        let data = Arc::new(sample(BIG));
        let (port, stats) = serve(data.clone(), Mode::Slow).await;
        let d = manager(&dir);
        let id = d.add(&format!("http://127.0.0.1:{port}/big.bin"), r#"{"segments":4}"#).unwrap().id;
        let t0 = Instant::now();
        loop {
            let snap = d.snapshots();
            if snap[0]["segments_active"].as_u64().unwrap_or(0) >= 2 && snap[0]["downloaded"].as_u64().unwrap_or(0) > 0 {
                break;
            }
            assert!(t0.elapsed() < Duration::from_secs(20), "never ran in parts: {}", snap[0]);
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        d.pause(&id).unwrap();
        let t1 = Instant::now();
        loop {
            let snap = d.snapshots();
            let none_left = d.inner.lock().live.get(&id).map(|l| l.parts.is_none()).unwrap_or(true);
            if snap[0]["state"] == "paused"
                && snap[0]["segments_active"].as_u64() == Some(0)
                && none_left
                && stats.inflight.load(Ordering::SeqCst) == 0
            {
                break;
            }
            assert!(t1.elapsed() < Duration::from_secs(5), "parts kept running: {}", snap[0]);
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let saved = Sidecar::load(&sidecar_path(&dir, "big.bin")).expect("sidecar after a pause");
        assert!(saved.is_split());
        assert!(saved.held() > 0 && saved.held() < BIG as u64);
        d.resume(&id).unwrap();
        let snap = wait_for(&d, "finished").await;
        assert_eq!(snap["downloaded"].as_u64(), Some(BIG as u64));
        assert_eq!(std::fs::read(dir.join("big.bin")).unwrap(), *data);
        // Every unfinished segment was asked again from its own saved offset, not from its start.
        let asked = closed_ranges(&stats);
        for s in saved.segments.iter().filter(|s| s.pos <= s.end) {
            assert!(asked.contains(&(s.pos, s.end)), "{s:?} not in {asked:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
    // ---- refused parts, and no speed while nothing moves ----

    /// proof.ovh.net took 4 of 8 parts and refused the rest with 429. The accepted parts keep going, each refused
    /// part waits for a slot, nothing falls back to one connection, and no range is fetched twice.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn refused_parts_wait_for_a_slot_and_the_accepted_parts_keep_their_bytes() {
        let dir = tmpdir("refused");
        let data = Arc::new(sample(BIG));
        let (port, stats) = serve(data.clone(), Mode::Limit(2)).await;
        let d = manager(&dir);
        d.add(&format!("http://127.0.0.1:{port}/big.bin"), r#"{"segments":4}"#).unwrap();
        let snap = wait_for(&d, "finished").await;
        assert_eq!(snap["downloaded"].as_u64(), Some(BIG as u64));
        assert_eq!(std::fs::read(dir.join("big.bin")).unwrap(), *data);
        let refused = stats.refused.load(Ordering::SeqCst);
        assert!(refused >= 2, "the server refused {refused}");
        assert!(!stats.ranges.lock().iter().any(|r| r.ends_with('-')), "fell back to one connection: {:?}", stats.ranges.lock());
        assert!(d.inner.lock().records.values().all(|r| !r.split_off));
        // Every request was one of the planned parts; each accepted part was asked once, each refusal once more.
        let plan: Vec<(u64, u64)> = plan_split(BIG as u64, 4).iter().map(|s| (s.start, s.end)).collect();
        let asked = closed_ranges(&stats);
        assert!(asked.iter().all(|r| plan.contains(r)), "{asked:?}");
        assert!(plan.iter().all(|r| asked.contains(r)), "{asked:?}");
        assert_eq!(asked.len(), plan.len() + refused, "{asked:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Every part refused: the download waits the server's Retry-After and goes on one part at a time, keeping the
    /// layout, instead of opening a new connection for the whole rest of the file.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn when_every_part_is_refused_the_download_waits_then_goes_on_one_part_at_a_time() {
        let dir = tmpdir("allrefused");
        let data = Arc::new(sample(BIG));
        let (port, stats) = serve(data.clone(), Mode::RefuseFirst(4)).await;
        let d = manager(&dir);
        let t0 = Instant::now();
        d.add(&format!("http://127.0.0.1:{port}/big.bin"), r#"{"segments":4}"#).unwrap();
        // The engine's own count of running parts, once the server has refused all four.
        let mut most_after = 0u64;
        loop {
            let snap = d.snapshots();
            let cur = snap.first().cloned().unwrap_or(Value::Null);
            if cur["state"] == "finished" {
                break;
            }
            assert!(cur["state"] != "error", "download failed: {cur}");
            assert!(t0.elapsed() < Duration::from_secs(60), "timed out: {cur}");
            if stats.refused.load(Ordering::SeqCst) >= 4 {
                most_after = most_after.max(cur["segments_active"].as_u64().unwrap_or(0));
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(std::fs::read(dir.join("big.bin")).unwrap(), *data);
        assert_eq!(stats.refused.load(Ordering::SeqCst), 4);
        assert!(t0.elapsed() >= Duration::from_millis(950), "did not wait Retry-After: {:?}", t0.elapsed());
        assert_eq!(most_after, 1, "more than one part at a time after a full refusal");
        assert!(!stats.ranges.lock().iter().any(|r| r.ends_with('-')), "fell back: {:?}", stats.ranges.lock());
        assert!(d.inner.lock().records.values().all(|r| !r.split_off));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// AGENTS reality rule 2: a download whose server goes quiet shows no speed within a few seconds, over one
    /// connection and over parts. (On the phone a fading average read "15.2 KB/s, 50 min left" while nothing moved.)
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_download_that_goes_quiet_shows_no_speed() {
        for parts in [1u32, 4] {
            let dir = tmpdir(&format!("quiet{parts}"));
            let data = Arc::new(sample(BIG));
            let (port, _stats) = serve(data.clone(), Mode::Gap).await;
            let d = manager(&dir);
            d.add(&format!("http://127.0.0.1:{port}/big.bin"), &format!(r#"{{"segments":{parts}}}"#)).unwrap();
            let t0 = Instant::now();
            let (mut last_bytes, mut last_change) = (0u64, Instant::now());
            let mut seen_quiet = false;
            loop {
                let snap = d.snapshots();
                let cur = snap.first().cloned().unwrap_or(Value::Null);
                if cur["state"] == "finished" {
                    break;
                }
                assert!(cur["state"] != "error", "download failed: {cur}");
                assert!(t0.elapsed() < Duration::from_secs(60), "timed out: {cur}");
                let got = cur["downloaded"].as_u64().unwrap_or(0);
                if got != last_bytes {
                    last_bytes = got;
                    last_change = Instant::now();
                }
                // SPEED_QUIET is 2 s; a second more covers the report tick and the read timeout.
                if got > 0 && last_change.elapsed() >= SPEED_QUIET + Duration::from_secs(1) {
                    assert_eq!(cur["down_bps"].as_u64(), Some(0), "{parts} part(s), quiet {:?}: {cur}", last_change.elapsed());
                    seen_quiet = true;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            assert!(seen_quiet, "{parts} part(s): the server's 5 s silence was never seen");
            assert_eq!(std::fs::read(dir.join("big.bin")).unwrap(), *data);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// Redirect cookies: the link is on 127.0.0.1 and redirects to `localhost` (another host name). Only that second
    /// host answers, and only with its own cookie; the first host's cookie must not follow the redirect.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_redirect_to_another_host_carries_that_hosts_cookie_and_not_the_first() {
        let data = Arc::new(sample(3000));
        let cookies: Arc<Mutex<Vec<Option<String>>>> = Arc::new(Mutex::new(Vec::new()));

        // The second "host": needs `Cookie: c=1`, honours Range.
        let second = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let pb = second.local_addr().unwrap().port();
        let (d2, seen) = (data.clone(), cookies.clone());
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = second.accept().await else { return };
                let (data, seen) = (d2.clone(), seen.clone());
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 2048];
                    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        match sock.read(&mut tmp).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => buf.extend_from_slice(&tmp[..n]),
                        }
                    }
                    let text = String::from_utf8_lossy(&buf).into_owned();
                    let header = |name: &str| {
                        text.lines().find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.trim().eq_ignore_ascii_case(name).then(|| v.trim().to_string())
                        })
                    };
                    let cookie = header("cookie");
                    seen.lock().push(cookie.clone());
                    if cookie.as_deref() != Some("c=1") {
                        let _ = sock
                            .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                        return;
                    }
                    let total = data.len() as u64;
                    let range = header("range").and_then(|r| {
                        let (a, b) = r.strip_prefix("bytes=")?.split_once('-')?;
                        let a: u64 = a.parse().ok()?;
                        let b = if b.is_empty() { total - 1 } else { b.parse::<u64>().ok()?.min(total - 1) };
                        Some((a, b))
                    });
                    let (status, (from, to), cr) = match range {
                        Some((a, b)) => ("206 Partial Content", (a, b), format!("Content-Range: bytes {a}-{b}/{total}\r\n")),
                        None => ("200 OK", (0, total - 1), String::new()),
                    };
                    let head = format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\nAccept-Ranges: bytes\r\nETag: {ETAG}\r\n{cr}Connection: close\r\n\r\n",
                        to - from + 1
                    );
                    let _ = sock.write_all(head.as_bytes()).await;
                    let _ = sock.write_all(&data[from as usize..=to as usize]).await;
                    let _ = sock.shutdown().await;
                });
            }
        });

        // The first "host": redirects every request to the second one.
        let first = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let pa = first.local_addr().unwrap().port();
        let first_saw: Arc<Mutex<Vec<Option<String>>>> = Arc::new(Mutex::new(Vec::new()));
        let fs = first_saw.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = first.accept().await else { return };
                let fs = fs.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 2048];
                    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        match sock.read(&mut tmp).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => buf.extend_from_slice(&tmp[..n]),
                        }
                    }
                    let text = String::from_utf8_lossy(&buf).into_owned();
                    fs.lock().push(text.lines().find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.trim().eq_ignore_ascii_case("cookie").then(|| v.trim().to_string())
                    }));
                    let reply = format!(
                        "HTTP/1.1 302 Found\r\nLocation: http://localhost:{pb}/file.bin\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    let _ = sock.write_all(reply.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });

        let dir = tmpdir("redir-cookie");
        let d = manager(&dir);
        let opts = r#"{"headers":{"Cookie":"sid=1","Cookies":[{"host":"localhost","cookie":"c=1"}]}}"#;
        d.add(&format!("http://127.0.0.1:{pa}/dl"), opts).unwrap();
        wait_for(&d, "finished").await;
        assert_eq!(std::fs::read(dir.join("file.bin")).unwrap(), *data);
        // The first host got its own cookie; the second only ever saw its own.
        assert!(first_saw.lock().iter().all(|c| c.as_deref() == Some("sid=1")));
        let seen = cookies.lock();
        assert!(!seen.is_empty());
        assert!(seen.iter().all(|c| c.as_deref() == Some("c=1")), "{seen:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- Boost: parts over mobile data ----

    /// Boost on, a loopback "mobile network" (any handle works off Android), and a count folder.
    fn boost_on(tag: &str) {
        let dir = tmpdir(&format!("{tag}-count"));
        boost::set_network(0);
        boost::test_reset_relay();
        boost::init(&dir);
        boost::set_limit(1_000_000_000, boost::Period::Day, 1);
        boost::reset_count();
        boost::set_enabled(true);
        boost::set_network(7);
    }

    fn boost_reset() {
        boost::set_enabled(false);
        boost::set_network(0);
    }

    fn boosted(dir: &Path) -> Arc<Downloads> {
        let d = manager(dir);
        d.boost_test.store(true, Ordering::Relaxed);
        d
    }

    fn mobile_requests(stats: &Stats) -> usize {
        stats.nets.lock().iter().filter(|(_, mobile)| *mobile).count()
    }

    fn used_bytes() -> u64 {
        boost::status_json()["used_bytes"].as_u64().unwrap_or(0)
    }

    const SLACK: Duration = Duration::from_millis(250);

    /// No two bodies were being sent for overlapping bytes at the same time: no part had two writers.
    fn assert_one_writer(stats: &Stats) {
        let w = stats.windows.lock();
        for (i, a) in w.iter().enumerate() {
            for b in w.iter().skip(i + 1) {
                let bytes_overlap = a.0 <= b.1 && b.0 <= a.1;
                // The server only learns that a cut body is gone a moment after the client hung up, and the
                // replacement's request can already be in by then. A real second writer keeps sending for as long
                // as the part takes (seconds), so a short slack tells the two apart without depending on speed.
                let time_overlap = a.2 + SLACK < b.3 && b.2 + SLACK < a.3;
                assert!(!(bytes_overlap && time_overlap), "{a:?} and {b:?} wrote the same bytes at once");
            }
        }
    }

    #[test]
    fn a_layout_may_be_stored_out_of_order_and_still_tile_the_file() {
        // The tail rule appends the new part, so it is last in the list but not last in the file.
        let cut = vec![
            Segment { start: 0, end: 49, pos: 50 },
            Segment { start: 50, end: 99, pos: 60 },
            Segment { start: 100, end: 149, pos: 100 },
            Segment { start: 60, end: 79, pos: 60 },
        ];
        // (the part 50..=99 was cut at 60: its end would be 59 and 60..=99 the new part)
        assert!(!valid_layout(&cut, 150), "an overlap is not a tiling");
        let cut = vec![
            Segment { start: 0, end: 49, pos: 50 },
            Segment { start: 50, end: 59, pos: 60 },
            Segment { start: 100, end: 149, pos: 100 },
            Segment { start: 60, end: 99, pos: 60 },
        ];
        assert!(valid_layout(&cut, 150));
        assert_eq!(contiguous_prefix(&cut), 60);
        let many: Vec<Segment> = (0..65).map(|i| Segment { start: i, end: i, pos: i }).collect();
        assert!(!valid_layout(&many, 65), "more than the layout limit is not trusted");
    }

    // The periodic write of a split run, and the collapse to one connection, are flushed with the list unlocked: a pause,
    // a removal or the shutdown in that gap wins, and the older layout never lands after it.
    #[test]
    fn a_split_flush_never_lands_over_what_an_event_wrote_in_its_gap() {
        use super::super::tests::{flush_across_gap, gap_download, GAP_EVENTS, STALE_URL};
        for event in GAP_EVENTS {
            let (rt, dir, d, file) = gap_download("gap_split");
            let path = sidecar_path(&dir, "a.bin");
            let segs = vec![Segment { start: 0, end: 499, pos: 300 }, Segment { start: 500, end: 999, pos: 800 }];
            let shared = PartsShared::new(file, segs, 1000, "v".into(), 0, Arc::default());
            let d2 = d.clone();
            flush_across_gap(&rt, &dir, &d, event, move || {
                let mut side = Sidecar::new(STALE_URL, "a.bin", Some(1000), Some("\"v\"".into()));
                d2.flush_parts("dl_a", &shared, &mut side, &path);
            });
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn a_fallback_collapse_never_lands_over_what_an_event_wrote_in_its_gap() {
        use super::super::tests::{flush_across_gap, gap_download, GAP_EVENTS, STALE_URL};
        for event in GAP_EVENTS {
            let (rt, dir, d, file) = gap_download("gap_fallback");
            let path = sidecar_path(&dir, "a.bin");
            let segs = vec![Segment { start: 0, end: 499, pos: 300 }, Segment { start: 500, end: 999, pos: 800 }];
            let shared = PartsShared::new(file, segs, 1000, "v".into(), 0, Arc::default());
            let d2 = d.clone();
            flush_across_gap(&rt, &dir, &d, event, move || {
                let mut side = Sidecar::new(STALE_URL, "a.bin", Some(1000), Some("\"v\"".into()));
                d2.fall_back_once("dl_a", &shared, &mut side, &path);
            });
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn a_part_that_goes_back_to_the_queue_is_cut_where_it_was_written() {
        let dir = tmpdir("putback");
        let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(dir.join("f")).unwrap();
        let mib = MIN_PART_BYTES;
        let segs = vec![Segment { start: 0, end: 10 * mib - 1, pos: 3 * mib }, Segment { start: 10 * mib, end: 12 * mib - 1, pos: 10 * mib }];
        let shared = PartsShared::new(file, segs, 12 * mib, "v".into(), 0, Arc::default());
        let mut waiting: VecDeque<usize> = VecDeque::new();
        put_back(&shared, &mut waiting, 0, true);
        let layout = shared.snapshot();
        assert_eq!(layout.len(), 3);
        assert_eq!(layout[0], Segment { start: 0, end: 3 * mib - 1, pos: 3 * mib });
        assert_eq!(layout[2], Segment { start: 3 * mib, end: 10 * mib - 1, pos: 3 * mib });
        assert_eq!(waiting, VecDeque::from([2]));
        assert!(valid_layout(&layout, 12 * mib));
        // A part with little left, or one that wrote nothing, goes back whole; a finished one not at all.
        let mut waiting = VecDeque::new();
        put_back(&shared, &mut waiting, 1, true);
        assert_eq!(waiting, VecDeque::from([1]));
        put_back(&shared, &mut waiting, 1, false);
        assert_eq!(waiting, VecDeque::from([1]), "never queued twice");
        let mut waiting = VecDeque::new();
        put_back(&shared, &mut waiting, 0, true);
        assert!(waiting.is_empty(), "the cut part is complete");
        assert_eq!(shared.snapshot().len(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn debrid_cookie_and_signed_in_downloads_are_never_boosted() {
        let rec = DlRecord { url: "https://releases.ubuntu.com/a.iso".into(), ..DlRecord::default() };
        assert!(!boost_skips(&rec, &Live::default()));
        let mut debrid = rec.clone();
        debrid.secret_link = true;
        assert!(boost_skips(&debrid, &Live::default()));
        let mut job = rec.clone();
        job.debrid_job_id = Some("dj_1".into());
        assert!(boost_skips(&job, &Live::default()));
        assert!(boost_skips(&rec, &Live { cookie: Some("a=b".into()), ..Live::default() }));
        assert!(boost_skips(&rec, &Live { host_cookies: vec![("x.test".into(), "a=b".into())], ..Live::default() }));
        assert!(boost_skips(&rec, &Live { auth: Some(("u".into(), "p".into())), ..Live::default() }));
        let tube = DlRecord { url: "https://rr3---sn-abc.googlevideo.com/videoplayback".into(), ..DlRecord::default() };
        assert!(boost_skips(&tube, &Live::default()));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn with_boost_on_parts_also_come_through_the_relay_and_the_file_is_right() {
        let _g = boost::test_lock();
        boost_on("on");
        let dir = tmpdir("boost-on");
        let data = Arc::new(sample(BIG));
        let (port, stats) = serve(data.clone(), Mode::Slow).await;
        let d = boosted(&dir);
        d.add(&format!("http://127.0.0.1:{port}/big.bin"), r#"{"segments":2}"#).unwrap();
        let t0 = Instant::now();
        let mut most_mobile = 0u64;
        let snap = loop {
            let cur = d.snapshots().first().cloned().unwrap_or(Value::Null);
            most_mobile = most_mobile.max(cur["segments_mobile"].as_u64().unwrap_or(0));
            if cur["state"] == "finished" {
                break cur;
            }
            assert!(cur["state"] != "error", "download failed: {cur}");
            assert!(t0.elapsed() < Duration::from_secs(60), "timed out: {cur}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert_eq!(std::fs::read(dir.join("big.bin")).unwrap(), *data);
        assert_eq!(snap["downloaded"].as_u64(), Some(BIG as u64));
        // Twice as many parts as the two connections, all of them tile the file.
        let plan: Vec<(u64, u64)> = plan_split(BIG as u64, 4).iter().map(|s| (s.start, s.end)).collect();
        assert_eq!(closed_ranges(&stats), plan);
        assert!(mobile_requests(&stats) >= 1, "no part came through the relay: {:?}", stats.nets.lock());
        assert!(used_bytes() > 0, "the relay counted nothing");
        assert!(most_mobile >= 1, "the snapshot never showed a mobile part");
        assert!(stats.wifi_max.load(Ordering::SeqCst) <= 2, "Wi-Fi went past its two connections");
        assert!(snap["bytes_mobile"].as_u64().unwrap_or(0) > 0, "{snap}");
        assert_eq!(snap["boost_mobile_bytes"].as_u64(), snap["bytes_mobile"].as_u64(), "{snap}");
        assert_eq!(snap["bytes_wifi"].as_u64().unwrap_or(0) + snap["bytes_mobile"].as_u64().unwrap_or(0), BIG as u64);
        assert_eq!(snap["boost_off"], false);
        assert!(d.inner.lock().records.values().all(|r| !r.boost_off && !r.split_off));
        assert_one_writer(&stats);
        boost_reset();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Model `Cell403`: mobile data is refused, the split is not. The download goes on over Wi-Fi with the same
    /// connections, remembers the refusal on disk, and no part ever has two writers.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_403_on_a_mobile_part_turns_boost_off_for_the_download_and_not_the_split() {
        let _g = boost::test_lock();
        boost_on("403");
        let dir = tmpdir("boost-403");
        let data = Arc::new(sample(BIG));
        let (port, stats) = serve(data.clone(), Mode::RefuseMobile).await;
        let d = boosted(&dir);
        d.add(&format!("http://127.0.0.1:{port}/big.bin"), r#"{"segments":2}"#).unwrap();
        let snap = wait_for(&d, "finished").await;
        assert_eq!(snap["downloaded"].as_u64(), Some(BIG as u64));
        assert_eq!(std::fs::read(dir.join("big.bin")).unwrap(), *data);
        assert!(stats.refused.load(Ordering::SeqCst) >= 1, "the mobile part was never refused");
        assert!(mobile_requests(&stats) >= 1);
        {
            let inner = d.inner.lock();
            assert!(inner.records.values().all(|r| r.boost_off), "boost_off not set");
            assert!(inner.records.values().all(|r| !r.split_off), "the split was turned off");
        }
        assert_eq!(snap["boost_off"], true);
        let saved = std::fs::read_to_string(dir.join("maglev-downloads.json")).unwrap();
        assert!(saved.contains("\"boost_off\":true"), "{saved}");
        assert!(!saved.contains("\"split_off\":true"), "{saved}");
        // Still split (no single connection for the rest of the file), over the two Wi-Fi connections only.
        assert!(!stats.ranges.lock().iter().any(|r| r.ends_with('-')), "fell back: {:?}", stats.ranges.lock());
        assert!(stats.wifi_max.load(Ordering::SeqCst) <= 2, "Wi-Fi went past its two connections");
        // After the refusal nothing else is asked through the relay, and every part's bytes are written once.
        assert_eq!(mobile_requests(&stats), stats.refused.load(Ordering::SeqCst), "a mobile request got a body");
        assert_one_writer(&stats);
        boost_reset();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn with_boost_off_the_plan_is_what_it_always_was() {
        let _g = boost::test_lock();
        boost_on("off");
        boost::set_enabled(false);
        let dir = tmpdir("boost-off");
        let data = Arc::new(sample(BIG));
        let (port, stats) = serve(data.clone(), Mode::Normal).await;
        let d = boosted(&dir);
        d.add(&format!("http://127.0.0.1:{port}/big.bin"), r#"{"segments":4}"#).unwrap();
        let snap = wait_for(&d, "finished").await;
        assert_eq!(std::fs::read(dir.join("big.bin")).unwrap(), *data);
        let want: Vec<(u64, u64)> = plan_split(BIG as u64, 4).iter().map(|s| (s.start, s.end)).collect();
        assert_eq!(closed_ranges(&stats), want);
        assert_eq!(mobile_requests(&stats), 0);
        assert_eq!(used_bytes(), 0);
        assert_eq!(snap["bytes_mobile"].as_u64(), Some(0));
        assert_eq!(snap["boost_mobile_bytes"].as_u64(), Some(0));
        assert_eq!(snap["segments_mobile"].as_u64(), Some(0));
        boost_reset();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_download_with_a_cookie_keeps_its_plan_and_never_asks_mobile_data() {
        let _g = boost::test_lock();
        boost_on("cookie");
        let dir = tmpdir("boost-cookie");
        let data = Arc::new(sample(BIG));
        let (port, stats) = serve(data.clone(), Mode::Normal).await;
        let d = boosted(&dir);
        d.add(&format!("http://127.0.0.1:{port}/big.bin"), r#"{"segments":4,"headers":{"Cookie":"sid=1"}}"#).unwrap();
        let t0 = Instant::now();
        let mut listed_off = false;
        let snap = loop {
            let cur = d.snapshots().first().cloned().unwrap_or(Value::Null);
            listed_off |= cur["boost_off"] == true;
            if cur["state"] == "finished" {
                break cur;
            }
            assert!(cur["state"] != "error", "download failed: {cur}");
            assert!(t0.elapsed() < Duration::from_secs(60), "timed out: {cur}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert!(listed_off, "a skipped download should say so: {snap}");
        assert_eq!(std::fs::read(dir.join("big.bin")).unwrap(), *data);
        let want: Vec<(u64, u64)> = plan_split(BIG as u64, 4).iter().map(|s| (s.start, s.end)).collect();
        assert_eq!(closed_ranges(&stats), want);
        assert_eq!(mobile_requests(&stats), 0);
        boost_reset();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The tail rule: the queue is empty, Wi-Fi is idle, and a slow mobile part still has seconds to go. It is stopped
    /// where it was written and its rest is fetched over Wi-Fi as a part of its own.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_slow_mobile_part_is_cut_at_the_tail_and_its_rest_goes_to_wifi() {
        let _g = boost::test_lock();
        boost_on("tail");
        let dir = tmpdir("boost-tail");
        let data = Arc::new(sample(32 * 1024 * 1024 + 5));
        let (port, stats) = serve(data.clone(), Mode::SlowMobile).await;
        let d = boosted(&dir);
        d.add(&format!("http://127.0.0.1:{port}/big.bin"), r#"{"segments":2}"#).unwrap();
        wait_for(&d, "finished").await;
        assert_eq!(std::fs::read(dir.join("big.bin")).unwrap(), *data);
        let plan: Vec<(u64, u64)> = plan_split(data.len() as u64, 4).iter().map(|s| (s.start, s.end)).collect();
        let asked = closed_ranges(&stats);
        let mobile_part = stats
            .nets
            .lock()
            .iter()
            .filter(|(_, mobile)| *mobile)
            .filter_map(|(r, _)| r.split_once('-').and_then(|(a, b)| Some((a.parse::<u64>().ok()?, b.parse::<u64>().ok()?))))
            .find(|r| plan.contains(r))
            .expect("a planned part came through the relay");
        // Wi-Fi asked for the part's tail: it starts inside the part and ends where the part ends.
        assert!(
            asked.iter().any(|&(a, b)| b == mobile_part.1 && a > mobile_part.0),
            "no tail request for {mobile_part:?}: {asked:?}"
        );
        assert_one_writer(&stats);
        boost_reset();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
