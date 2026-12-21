//! Files changed outside Maglev. Pure logic, no session.
//!
//! Two parts:
//! - the sidecar `maglev-filehealth.json`: per torrent, the size and modified time of every included
//!   file, taken when the torrent finishes and after Remove file or Move;
//! - the comparison of what is on disk against what the torrent had: which files are `ok`, `missing`
//!   or `changed`, and the health tag the whole torrent gets from that.
//!
//! The engine gathers the facts (`FileProbe`) and applies the answer; nothing here touches librqbit.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::meta::{write_atomic, TorrentMeta};
use crate::scheduler::{HEALTH_FILES_CHANGED, HEALTH_FILES_MISSING, PAUSED_BY_SEED_LIMIT};

pub const SIDECAR_FILE: &str = "maglev-filehealth.json";

/// Size and modified time (milliseconds since the Unix epoch) of one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileStamp {
    pub size: u64,
    pub mtime_ms: i64,
}

/// What a look at one path found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnDisk {
    Present(FileStamp),
    /// The path does not exist.
    Absent,
    /// The path could not be read for another reason (permissions, an unmounted volume). Never reported.
    Unknown,
}

/// The state of one file, as `nativeFileHealth` reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FileState {
    Ok,
    Missing,
    Changed,
}

/// Everything the comparison needs to know about one file of a torrent.
#[derive(Debug, Clone)]
pub struct FileProbe {
    pub index: u32,
    /// In the include set. A skipped file is never checked.
    pub included: bool,
    /// BEP 47 padding file: no file on disk.
    pub padding: bool,
    /// Some of the file's bytes are verified, so a missing file means lost data.
    pub had_data: bool,
    pub on_disk: OnDisk,
}

/// The state of one file. `finished` enables the size comparison; `snap` is the stamp taken when the
/// torrent finished (None when there is no snapshot yet, which never counts as a change). Only a
/// different size counts as changed: the media scanner, file managers and players touch
/// timestamps without touching the contents. `refresh_mtimes` brings such stamps up to date.
pub fn classify_file(p: &FileProbe, finished: bool, snap: Option<&FileStamp>) -> FileState {
    if p.padding || !p.included {
        return FileState::Ok;
    }
    match p.on_disk {
        OnDisk::Unknown => FileState::Ok,
        OnDisk::Absent => {
            if p.had_data {
                FileState::Missing
            } else {
                FileState::Ok
            }
        }
        OnDisk::Present(now) => match snap {
            Some(s) if finished && s.size != now.size => FileState::Changed,
            _ => FileState::Ok,
        },
    }
}

/// The snapshot with the modified time of every included file that kept its size but got a new
/// modified time. `None` when no stamp needs updating. Only for a finished torrent with a snapshot;
/// a file with a different size is left alone (it is reported as changed) and so is one that is gone.
pub fn refresh_mtimes(
    probes: &[FileProbe],
    finished: bool,
    snapshot: &BTreeMap<u32, FileStamp>,
) -> Option<BTreeMap<u32, FileStamp>> {
    if !finished {
        return None;
    }
    let mut next = snapshot.clone();
    let mut touched = false;
    for p in probes.iter().filter(|p| p.included && !p.padding) {
        if let (OnDisk::Present(now), Some(old)) = (p.on_disk, snapshot.get(&p.index)) {
            if old.size == now.size && old.mtime_ms != now.mtime_ms {
                next.insert(p.index, now);
                touched = true;
            }
        }
    }
    touched.then_some(next)
}

/// `(index, state)` for every included, non-padding file.
pub fn classify_files(
    probes: &[FileProbe],
    finished: bool,
    snapshot: Option<&BTreeMap<u32, FileStamp>>,
) -> Vec<(u32, FileState)> {
    probes
        .iter()
        .filter(|p| p.included && !p.padding)
        .map(|p| {
            let snap = snapshot.and_then(|s| s.get(&p.index));
            (p.index, classify_file(p, finished, snap))
        })
        .collect()
}

/// The health tag a set of file states gives the torrent. Missing wins over changed.
pub fn rollup(states: &[(u32, FileState)]) -> Option<&'static str> {
    if states.iter().any(|(_, s)| *s == FileState::Missing) {
        Some(HEALTH_FILES_MISSING)
    } else if states.iter().any(|(_, s)| *s == FileState::Changed) {
        Some(HEALTH_FILES_CHANGED)
    } else {
        None
    }
}

/// What to do with a torrent's file snapshot on a governance pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotStep {
    Keep,
    /// Take a new one: the torrent just finished.
    Take,
    /// Drop it: the torrent is not finished, so its files are being written by Maglev itself.
    Drop,
}

/// A snapshot describes a finished torrent. It is taken on the finished edge (no health tag on the
/// torrent) and dropped as soon as the torrent is unfinished again, so files Maglev rewrites itself
/// (a file included again, Download again, the neighbours of a removed file) never read as changed.
pub fn snapshot_step(has_snapshot: bool, finished: bool, health_clear: bool) -> SnapshotStep {
    match (finished, has_snapshot) {
        (true, false) if health_clear => SnapshotStep::Take,
        (false, true) => SnapshotStep::Drop,
        _ => SnapshotStep::Keep,
    }
}

/// True for the two tags a file check owns. Resume does not clear them; Recheck does.
pub fn is_file_health_tag(tag: &str) -> bool {
    tag == HEALTH_FILES_CHANGED || tag == HEALTH_FILES_MISSING
}

/// The end of a Recheck, once librqbit has checked every piece. The health tag goes, and
/// so does the pause it left behind (`paused_by` set to a file health tag), so the planner may start the
/// torrent. A pause by the user or a seed limit stays. Returns true when the caller must take the file
/// snapshot now: every piece is valid (`finished`), so the files on disk are the finished torrent. With bad
/// pieces the torrent downloads them again and the tick takes the snapshot when it finishes.
pub fn settle_recheck(m: &mut TorrentMeta, finished: bool) -> bool {
    m.health = None;
    m.lost_files.clear();
    m.missing.clear();
    if m.paused_by.as_deref().map(is_file_health_tag).unwrap_or(false) {
        m.paused_by = None;
        m.queued = true;
    }
    finished
}

/// Adds files found gone to the count while `files_missing` holds the torrent. For the paths that only look for gone
/// files (Resume, the planner's start, engine start); the file scan, which sees every file, uses `refresh_missing`.
/// Nothing is written for a torrent the tag doesn't hold. Returns true when the count changed.
pub fn grow_missing(m: &mut TorrentMeta, found: &[u32]) -> bool {
    if m.health.as_deref() != Some(HEALTH_FILES_MISSING) {
        return false;
    }
    let mut changed = false;
    for i in found {
        if !m.missing.contains(i) {
            m.missing.push(*i);
            changed = true;
        }
    }
    if changed {
        m.missing.sort_unstable();
    }
    changed
}

/// The file scan's count while `files_missing` holds the torrent: the files it found gone (`found`), and of the files
/// counted before only those it couldn't look at this time (`unknown`, a stat that failed), so a file put back leaves
/// the count and one the scan couldn't read doesn't drop out on its own. Nothing is written for a torrent the tag
/// doesn't hold. Returns true when the count changed.
pub fn refresh_missing(m: &mut TorrentMeta, found: &[u32], unknown: &[u32]) -> bool {
    if m.health.as_deref() != Some(HEALTH_FILES_MISSING) {
        return false;
    }
    let mut next: Vec<u32> = found.to_vec();
    next.extend(m.missing.iter().filter(|i| unknown.contains(i) && !found.contains(i)));
    next.sort_unstable();
    next.dedup();
    if next == m.missing {
        return false;
    }
    m.missing = next;
    true
}

/// How many files the card says are gone: the ones counted while the tag holds and the ones found gone at engine
/// start, each once. 0 for a torrent the tag doesn't hold.
pub fn missing_count(m: &TorrentMeta) -> u32 {
    if m.health.as_deref() != Some(HEALTH_FILES_MISSING) {
        return 0;
    }
    let extra = m.lost_files.iter().filter(|i| !m.missing.contains(i)).count();
    u32::try_from(m.missing.len() + extra).unwrap_or(u32::MAX)
}

/// The user answered missing files with a download (Use same folder, or a Recheck). The pause the missing files left
/// goes, and so does a seed-limit stop, or the planner would stop the torrent again before a byte came in. That waiver
/// lasts only until the torrent is finished again (`end_download_waiver`): the seed limits then apply as before. A
/// pause by the user stays: the torrent waits paused with the tag gone, and the user's Resume starts it. Any other
/// pause reason is a rule's, which the planner lifts on its next tick once the rule no longer blocks.
pub fn release_for_download(m: &mut TorrentMeta) {
    match m.paused_by.as_deref() {
        Some(PAUSED_BY_SEED_LIMIT) => {
            m.limits_waived = true;
            m.waiver_until_finished = true;
            m.paused_by = None;
        }
        Some(tag) if is_file_health_tag(tag) => m.paused_by = None,
        _ => {}
    }
    m.queued = m.paused_by.is_none();
    m.user_gen = m.user_gen.wrapping_add(1);
}

/// Ends the seed-limit waiver `release_for_download` gave, once the torrent is finished again: the missing files are
/// back, so the seed limits apply again. A waiver from Resume (`waiver_until_finished` false) is the user's and stays.
/// `finished` must come from a torrent librqbit has checked (live or paused), never one still checking. Returns true
/// when it changed something.
pub fn end_download_waiver(m: &mut TorrentMeta, finished: bool) -> bool {
    if !(m.waiver_until_finished && finished) {
        return false;
    }
    m.limits_waived = false;
    m.waiver_until_finished = false;
    true
}

/// A Recheck the user asked for on a torrent that `files_missing` holds, applied as the torrent is added back. The
/// tag, the files found gone and the count go at once: librqbit's check now decides which pieces are there, and the
/// add makes the deleted files again so they download. Waiting for the check to end instead would leave a long check
/// held by files the old count still names. Returns false and changes nothing for any other torrent.
pub fn start_missing_recheck(m: &mut TorrentMeta) -> bool {
    if m.health.as_deref() != Some(HEALTH_FILES_MISSING) {
        return false;
    }
    m.health = None;
    m.lost_files.clear();
    m.missing.clear();
    release_for_download(m);
    true
}

/// True when the scan may look at a torrent whose health is `current`. Storage and no-peers tags
/// belong to other owners and are left alone.
pub fn scan_owns(current: Option<&str>) -> bool {
    matches!(
        current,
        None | Some(HEALTH_FILES_MISSING) | Some(HEALTH_FILES_CHANGED)
    )
}

/// What a scan changes in a torrent's health tag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HealthChange {
    /// Nothing to do.
    Keep,
    /// Put this tag on the torrent.
    Set(&'static str),
    /// `files_missing` is over: every missing file is back. The caller checks the files, then clears.
    ClearMissing,
    /// `files_changed` is over: the files match the snapshot again.
    ClearChanged,
}

pub fn health_change(current: Option<&str>, found: Option<&'static str>) -> HealthChange {
    match (current, found) {
        (Some(c), Some(f)) if c == f => HealthChange::Keep,
        (_, Some(f)) => HealthChange::Set(f),
        (Some(HEALTH_FILES_MISSING), None) => HealthChange::ClearMissing,
        (Some(HEALTH_FILES_CHANGED), None) => HealthChange::ClearChanged,
        _ => HealthChange::Keep,
    }
}

/// True when the folder can be scanned: it, or its nearest existing parent, can be listed. A folder
/// that exists but can't be read (permissions, a volume that is gone) gives false, and the torrent is
/// skipped rather than reported. A folder that was deleted is fine: its files are then missing.
pub fn folder_scannable(folder: &Path) -> bool {
    let mut dir: Option<&Path> = Some(folder);
    while let Some(d) = dir {
        match std::fs::read_dir(d) {
            Ok(_) => return true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => dir = d.parent(),
            Err(_) => return false,
        }
    }
    false
}

/// Looks at one path.
pub fn stat_path(path: &Path) -> OnDisk {
    match std::fs::metadata(path) {
        Ok(md) if md.is_file() => {
            let mtime_ms = md
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            OnDisk::Present(FileStamp {
                size: md.len(),
                mtime_ms,
            })
        }
        Ok(_) => OnDisk::Unknown,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => OnDisk::Absent,
        Err(_) => OnDisk::Unknown,
    }
}

/// One torrent's entry in the sidecar.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct TorrentSnapshot {
    /// File index (as a string, JSON keys are strings) to its stamp.
    pub files: BTreeMap<String, FileStamp>,
}

impl TorrentSnapshot {
    pub fn by_index(&self) -> BTreeMap<u32, FileStamp> {
        self.files
            .iter()
            .filter_map(|(k, v)| k.parse::<u32>().ok().map(|i| (i, *v)))
            .collect()
    }
}

/// The sidecar file `maglev-filehealth.json`. A missing or unreadable file is an empty store.
pub struct HealthStore {
    path: PathBuf,
    map: BTreeMap<String, TorrentSnapshot>,
}

impl HealthStore {
    pub fn load(session_dir: &Path) -> Self {
        let path = session_dir.join(SIDECAR_FILE);
        let map = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice::<BTreeMap<String, TorrentSnapshot>>(&b).ok())
            .unwrap_or_default();
        Self { path, map }
    }

    pub fn has(&self, id: &str) -> bool {
        self.map.contains_key(id)
    }

    pub fn get(&self, id: &str) -> Option<&TorrentSnapshot> {
        self.map.get(id)
    }

    /// Stores the stamps of a torrent, replacing any earlier ones.
    pub fn set(&mut self, id: &str, stamps: &BTreeMap<u32, FileStamp>) {
        let files = stamps.iter().map(|(i, s)| (i.to_string(), *s)).collect();
        self.map.insert(id.to_string(), TorrentSnapshot { files });
    }

    pub fn remove(&mut self, id: &str) -> bool {
        self.map.remove(id).is_some()
    }

    pub fn save(&self) -> std::io::Result<()> {
        let bytes = serde_json::to_vec(&self.map).map_err(std::io::Error::other)?;
        write_atomic(&self.path, &bytes)
    }
}

/// One included file of a persisted torrent, looked at before librqbit restores the session.
#[derive(Debug, Clone)]
pub struct StartFile {
    pub index: u32,
    /// The pieces that hold some of the file's bytes.
    pub pieces: std::ops::Range<u32>,
    pub on_disk: OnDisk,
}

/// True when any piece in `pieces` is set in a librqbit bitfield (`<hash>.bitv`): BitTorrent order,
/// the high bit of byte 0 is piece 0. Pieces past the end of the bitfield count as not verified.
pub fn have_any(bitfield: &[u8], pieces: std::ops::Range<u32>) -> bool {
    pieces.into_iter().any(|p| {
        let p = p as usize;
        bitfield.get(p / 8).is_some_and(|b| b & (0x80 >> (p % 8)) != 0)
    })
}

/// True when a librqbit bitfield covers all `num_pieces` pieces (one bit each, rounded up to whole bytes).
/// A missing or cut-short `.bitv` can't say which pieces were verified.
pub fn bitfield_complete(bitfield: &[u8], num_pieces: u32) -> bool {
    bitfield.len() >= num_pieces.div_ceil(8) as usize
}

/// Whether a file could have lost data: it has a verified piece, or the bitfield can't be trusted
/// (`bitfield_ok` false) for a torrent known to have had data. Only these files need looking at.
pub fn may_have_had_data(bitfield: &[u8], bitfield_ok: bool, pieces: std::ops::Range<u32>) -> bool {
    !bitfield_ok || have_any(bitfield, pieces)
}

/// The files that had verified pieces and are gone from disk: deleted while Maglev was closed. A file
/// that can't be looked at (`Unknown`, an unmounted volume) is never counted, and neither is a file that
/// never had a verified piece (its first write makes it). `bitfield_ok` false means the bitfield is
/// missing or cut short while the torrent did have data: every absent file counts, because reading
/// "no bitfield" as "no data" would let the session make the files again and start over from zero.
pub fn lost_while_closed(files: &[StartFile], bitfield: &[u8], bitfield_ok: bool) -> Vec<u32> {
    files
        .iter()
        .filter(|f| f.on_disk == OnDisk::Absent && may_have_had_data(bitfield, bitfield_ok, f.pieces.clone()))
        .map(|f| f.index)
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn files_deleted_while_closed_are_the_absent_ones_with_verified_pieces() {
        let stamp = OnDisk::Present(FileStamp { size: 1, mtime_ms: 0 });
        // Pieces 0 and 9 verified: byte 0 = 1000_0000, byte 1 = 0100_0000.
        let bits = [0x80u8, 0x40];
        assert!(have_any(&bits, 0..1) && have_any(&bits, 8..10) && !have_any(&bits, 1..8));
        assert!(!have_any(&bits, 40..50));
        let files = vec![
            StartFile { index: 0, pieces: 0..2, on_disk: OnDisk::Absent },
            StartFile { index: 1, pieces: 2..8, on_disk: OnDisk::Absent },
            StartFile { index: 2, pieces: 8..10, on_disk: stamp },
            StartFile { index: 3, pieces: 9..12, on_disk: OnDisk::Unknown },
        ];
        // File 1 never had a piece; file 2 is there; file 3 can't be looked at.
        assert_eq!(lost_while_closed(&files, &bits, true), vec![0]);
        assert!(lost_while_closed(&files, &[0u8; 2], true).is_empty());
        // No usable bitfield for a torrent that had data: every absent file counts, an unreadable one still doesn't.
        assert!(bitfield_complete(&bits, 12) && bitfield_complete(&bits, 16) && !bitfield_complete(&bits, 17));
        assert!(!bitfield_complete(&[], 1) && bitfield_complete(&[], 0));
        assert_eq!(lost_while_closed(&files, &[], false), vec![0, 1]);
    }

    use super::*;

    fn stamp(size: u64, mtime_ms: i64) -> FileStamp {
        FileStamp { size, mtime_ms }
    }

    fn probe(index: u32, on_disk: OnDisk) -> FileProbe {
        FileProbe {
            index,
            included: true,
            padding: false,
            had_data: true,
            on_disk,
        }
    }

    #[test]
    fn absent_file_with_data_is_missing_without_data_is_fine() {
        let p = probe(0, OnDisk::Absent);
        assert_eq!(classify_file(&p, false, None), FileState::Missing);
        let mut empty = probe(0, OnDisk::Absent);
        empty.had_data = false;
        assert_eq!(classify_file(&empty, false, None), FileState::Ok);
    }

    #[test]
    fn skipped_files_are_never_reported() {
        let mut p = probe(3, OnDisk::Absent);
        p.included = false;
        assert_eq!(classify_file(&p, true, Some(&stamp(1, 1))), FileState::Ok);
        // And they are left out of the per-file list entirely.
        let list = classify_files(&[p, probe(1, OnDisk::Present(stamp(5, 5)))], false, None);
        assert_eq!(list, vec![(1, FileState::Ok)]);
    }

    #[test]
    fn padding_files_are_never_reported() {
        let mut p = probe(2, OnDisk::Absent);
        p.padding = true;
        assert_eq!(classify_file(&p, true, None), FileState::Ok);
        assert!(classify_files(&[p], true, None).is_empty());
    }

    #[test]
    fn unreadable_files_are_never_reported() {
        let p = probe(0, OnDisk::Unknown);
        assert_eq!(classify_file(&p, true, Some(&stamp(1, 1))), FileState::Ok);
    }

    #[test]
    fn changed_needs_a_finished_torrent_and_a_snapshot() {
        let p = probe(0, OnDisk::Present(stamp(10, 200)));
        let snap = stamp(9, 100);
        assert_eq!(classify_file(&p, true, Some(&snap)), FileState::Changed);
        // Same size and time: fine. Size differs: changed. Time differs alone: fine.
        assert_eq!(classify_file(&p, true, Some(&stamp(10, 200))), FileState::Ok);
        assert_eq!(classify_file(&p, true, Some(&stamp(11, 200))), FileState::Changed);
        assert_eq!(classify_file(&p, true, Some(&stamp(10, 100))), FileState::Ok);
        // Still downloading: files grow, so nothing is compared.
        assert_eq!(classify_file(&p, false, Some(&snap)), FileState::Ok);
        // No snapshot yet: nothing to compare with.
        assert_eq!(classify_file(&p, true, None), FileState::Ok);
    }

    #[test]
    fn mtime_only_change_is_not_changed_and_refreshes_the_snapshot() {
        let probes = [
            probe(0, OnDisk::Present(stamp(10, 900))),
            probe(1, OnDisk::Present(stamp(20, 50))),
        ];
        let mut snap = BTreeMap::new();
        snap.insert(0u32, stamp(10, 100));
        snap.insert(1u32, stamp(20, 50));
        // No tag: every file is fine although file 0 has a new time.
        let states = classify_files(&probes, true, Some(&snap));
        assert_eq!(rollup(&states), None);
        // The snapshot takes the new time for file 0 and keeps file 1.
        let next = refresh_mtimes(&probes, true, &snap).expect("file 0 needs a new stamp");
        assert_eq!(next.get(&0), Some(&stamp(10, 900)));
        assert_eq!(next.get(&1), Some(&stamp(20, 50)));
        // Once refreshed there is nothing more to do.
        assert_eq!(refresh_mtimes(&probes, true, &next), None);
        // Not finished: nothing is refreshed.
        assert_eq!(refresh_mtimes(&probes, false, &snap), None);
    }

    #[test]
    fn size_change_is_changed_and_is_not_refreshed() {
        let probes = [probe(0, OnDisk::Present(stamp(11, 900)))];
        let mut snap = BTreeMap::new();
        snap.insert(0u32, stamp(10, 100));
        let states = classify_files(&probes, true, Some(&snap));
        assert_eq!(states, vec![(0, FileState::Changed)]);
        assert_eq!(rollup(&states), Some("files_changed"));
        assert_eq!(refresh_mtimes(&probes, true, &snap), None);
    }

    #[test]
    fn missing_file_is_missing_not_refreshed() {
        let probes = [probe(0, OnDisk::Absent)];
        let mut snap = BTreeMap::new();
        snap.insert(0u32, stamp(10, 100));
        let states = classify_files(&probes, true, Some(&snap));
        assert_eq!(states, vec![(0, FileState::Missing)]);
        assert_eq!(rollup(&states), Some("files_missing"));
        assert_eq!(refresh_mtimes(&probes, true, &snap), None);
    }

    #[test]
    fn recheck_with_good_pieces_clears_the_tag_and_asks_for_a_snapshot() {
        let dir = temp_dir("recheck");
        let mut m = TorrentMeta::default();
        m.health = Some("files_changed".to_string());
        m.paused_by = Some("files_changed".to_string());
        m.queued = false;
        assert!(settle_recheck(&mut m, true));
        assert_eq!(m.health, None);
        assert_eq!(m.paused_by, None);
        assert!(m.queued);
        // The snapshot is taken in the same flow: the stamps are stored and read back.
        let mut store = HealthStore::load(&dir);
        let mut stamps = BTreeMap::new();
        stamps.insert(0u32, stamp(10, 100));
        store.set("abc", &stamps);
        assert!(store.has("abc"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recheck_with_bad_pieces_takes_no_snapshot() {
        let mut m = TorrentMeta::default();
        m.health = Some("files_missing".to_string());
        m.paused_by = Some("files_missing".to_string());
        assert!(!settle_recheck(&mut m, false));
        assert_eq!(m.health, None);
        assert_eq!(m.paused_by, None);
    }

    #[test]
    fn recheck_keeps_a_pause_by_the_user() {
        let mut m = TorrentMeta::default();
        m.health = Some("files_changed".to_string());
        m.paused_by = Some("user".to_string());
        assert!(settle_recheck(&mut m, true));
        assert_eq!(m.health, None);
        assert_eq!(m.paused_by.as_deref(), Some("user"));
    }

    #[test]
    fn the_missing_count_follows_the_scan_while_the_tag_holds() {
        let mut m = TorrentMeta::default();
        // No tag: nothing is counted.
        assert!(!grow_missing(&mut m, &[1]));
        assert!(!refresh_missing(&mut m, &[1], &[]));
        assert_eq!(missing_count(&m), 0);
        m.health = Some("files_missing".to_string());
        assert!(grow_missing(&mut m, &[2, 0]));
        assert_eq!(m.missing, vec![0, 2]);
        // The next scan couldn't stat file 2 (Unknown, so not in its list): file 2 stays counted.
        let probes = [probe(0, OnDisk::Absent), probe(2, OnDisk::Unknown)];
        let found: Vec<u32> = classify_files(&probes, true, None)
            .into_iter()
            .filter(|(_, s)| *s == FileState::Missing)
            .map(|(i, _)| i)
            .collect();
        assert_eq!(found, vec![0]);
        assert!(!refresh_missing(&mut m, &found, &[2]));
        assert_eq!(missing_count(&m), 2);
        // File 2 was put back and file 0 is still gone: the count drops to 1.
        assert!(refresh_missing(&mut m, &[0], &[]));
        assert_eq!(m.missing, vec![0]);
        assert_eq!(missing_count(&m), 1);
        // A file that was never counted and can't be read is not added.
        assert!(!refresh_missing(&mut m, &[0], &[7]));
        assert_eq!(m.missing, vec![0]);
        m.missing = vec![0, 2];
        // Files found gone at engine start count once, beside the scan's.
        m.lost_files = vec![2, 5];
        assert_eq!(missing_count(&m), 3);
        // The tag going takes the count with it.
        settle_recheck(&mut m, false);
        assert_eq!(missing_count(&m), 0);
        assert!(m.missing.is_empty() && m.lost_files.is_empty());
    }

    #[test]
    fn a_recheck_of_missing_files_lets_the_torrent_go_at_once_and_lifts_a_seed_limit() {
        let mut m = TorrentMeta::default();
        m.health = Some("files_missing".to_string());
        m.paused_by = Some("seed_limit".to_string());
        m.lost_files = vec![1];
        m.missing = vec![1, 2];
        assert!(start_missing_recheck(&mut m));
        assert_eq!(m.health, None);
        assert!(m.lost_files.is_empty() && m.missing.is_empty());
        assert_eq!(m.paused_by, None);
        assert!(m.limits_waived && m.waiver_until_finished && m.queued);
        // Still downloading: the waiver holds. Finished again: it ends, and the seed limit applies.
        assert!(!end_download_waiver(&mut m, false));
        assert!(m.limits_waived);
        assert!(end_download_waiver(&mut m, true));
        assert!(!m.limits_waived && !m.waiver_until_finished);
        // Another torrent's recheck changes nothing here.
        let mut other = TorrentMeta::default();
        other.health = Some("files_changed".to_string());
        other.paused_by = Some("user".to_string());
        assert!(!start_missing_recheck(&mut other));
        assert_eq!(other.paused_by.as_deref(), Some("user"));
        assert_eq!(other.health.as_deref(), Some("files_changed"));
    }

    #[test]
    fn a_download_answer_keeps_a_pause_by_the_user() {
        let mut m = TorrentMeta::default();
        m.health = Some("files_missing".to_string());
        m.paused_by = Some("user".to_string());
        assert!(start_missing_recheck(&mut m));
        assert_eq!(m.health, None);
        assert_eq!(m.paused_by.as_deref(), Some("user"), "the user's pause stays");
        assert!(!m.queued && !m.limits_waived && !m.waiver_until_finished);
        // The pause the tag left goes; a rule's pause is left for the planner.
        let mut held = TorrentMeta::default();
        held.paused_by = Some("files_missing".to_string());
        release_for_download(&mut held);
        assert_eq!(held.paused_by, None);
        assert!(held.queued);
        let mut rule = TorrentMeta::default();
        rule.paused_by = Some("wifi_only".to_string());
        release_for_download(&mut rule);
        assert_eq!(rule.paused_by.as_deref(), Some("wifi_only"));
        assert!(!rule.queued);
    }

    #[test]
    fn a_waiver_from_resume_outlives_the_finish() {
        let mut m = TorrentMeta::default();
        m.limits_waived = true;
        assert!(!end_download_waiver(&mut m, true));
        assert!(m.limits_waived);
    }

    #[test]
    fn snapshot_follows_the_finished_edge() {
        use SnapshotStep as S;
        assert_eq!(snapshot_step(false, true, true), S::Take);
        // A tagged torrent (missing files) is not snapshotted.
        assert_eq!(snapshot_step(false, true, false), S::Keep);
        assert_eq!(snapshot_step(true, true, true), S::Keep);
        // Unfinished again (file included, Download again, neighbours of a removed file): drop it.
        assert_eq!(snapshot_step(true, false, true), S::Drop);
        assert_eq!(snapshot_step(true, false, false), S::Drop);
        assert_eq!(snapshot_step(false, false, true), S::Keep);
    }

    #[test]
    fn rewriting_a_file_while_unfinished_never_reads_as_changed() {
        // The old stamp is gone once the torrent is unfinished; with no snapshot nothing is compared,
        // and an unfinished torrent compares nothing anyway.
        let rewritten = probe(1, OnDisk::Present(stamp(500, 9_999)));
        assert_eq!(classify_file(&rewritten, false, Some(&stamp(500, 1))), FileState::Ok);
        assert_eq!(classify_file(&rewritten, true, None), FileState::Ok);
    }

    #[test]
    fn rollup_prefers_missing_over_changed() {
        assert_eq!(rollup(&[]), None);
        assert_eq!(rollup(&[(0, FileState::Ok)]), None);
        assert_eq!(
            rollup(&[(0, FileState::Changed), (1, FileState::Ok)]),
            Some("files_changed")
        );
        assert_eq!(
            rollup(&[(0, FileState::Changed), (1, FileState::Missing)]),
            Some("files_missing")
        );
    }

    #[test]
    fn health_change_table() {
        use HealthChange as C;
        assert_eq!(health_change(None, None), C::Keep);
        assert_eq!(health_change(None, Some("files_missing")), C::Set("files_missing"));
        assert_eq!(health_change(Some("files_missing"), Some("files_missing")), C::Keep);
        assert_eq!(health_change(Some("files_missing"), None), C::ClearMissing);
        assert_eq!(health_change(Some("files_changed"), None), C::ClearChanged);
        assert_eq!(
            health_change(Some("files_changed"), Some("files_missing")),
            C::Set("files_missing")
        );
        // Tags owned by other parts are not touched by a clean scan.
        assert_eq!(health_change(Some("storage_full"), None), C::Keep);
        assert_eq!(health_change(Some("no_peers"), None), C::Keep);
    }

    #[test]
    fn scan_leaves_foreign_health_tags_alone() {
        assert!(scan_owns(None));
        assert!(scan_owns(Some("files_missing")));
        assert!(scan_owns(Some("files_changed")));
        assert!(!scan_owns(Some("storage_full")));
        assert!(!scan_owns(Some("storage_unavailable")));
        assert!(!scan_owns(Some("no_peers")));
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("maglev-fh-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn sidecar_round_trips_through_disk() {
        let dir = temp_dir("rt");
        let mut s = HealthStore::load(&dir);
        assert!(!s.has("abc"));
        let mut stamps = BTreeMap::new();
        stamps.insert(0u32, stamp(100, 1_700_000_000_000));
        stamps.insert(2u32, stamp(7, -5));
        s.set("abc", &stamps);
        s.save().unwrap();
        assert!(!dir.join("maglev-filehealth.json.tmp").exists());

        let raw = std::fs::read_to_string(dir.join(SIDECAR_FILE)).unwrap();
        // The saved shape: id -> files -> index -> {size, mtime_ms}.
        let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(v["abc"]["files"]["0"]["size"], 100);
        assert_eq!(v["abc"]["files"]["2"]["mtime_ms"], -5);

        let s2 = HealthStore::load(&dir);
        assert_eq!(s2.get("abc").unwrap().by_index(), stamps);
        let mut s3 = HealthStore::load(&dir);
        assert!(s3.remove("abc"));
        assert!(!s3.remove("abc"));
        s3.save().unwrap();
        assert!(!HealthStore::load(&dir).has("abc"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_sidecar_is_an_empty_store() {
        let dir = temp_dir("bad");
        std::fs::write(dir.join(SIDECAR_FILE), b"{nope").unwrap();
        assert!(!HealthStore::load(&dir).has("x"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stat_path_tells_present_absent() {
        let dir = temp_dir("stat");
        let f = dir.join("a.bin");
        assert_eq!(stat_path(&f), OnDisk::Absent);
        std::fs::write(&f, b"12345").unwrap();
        match stat_path(&f) {
            OnDisk::Present(s) => assert_eq!(s.size, 5),
            other => panic!("expected a stamp, got {other:?}"),
        }
        // A folder where a file should be is not a file: unknown, never reported.
        assert_eq!(stat_path(&dir), OnDisk::Unknown);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn deleted_folder_is_scannable_when_its_parent_is() {
        let dir = temp_dir("scan");
        assert!(folder_scannable(&dir));
        assert!(folder_scannable(&dir.join("deleted").join("deeper")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
