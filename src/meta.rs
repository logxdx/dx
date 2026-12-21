//! Maglev-side torrent metadata, persisted as `sessionDir/maglev_meta.json`.
//!
//! librqbit persists torrents, fastresume bitfields and its own paused flag. This file adds what
//! librqbit does not know: who paused a torrent, queue membership, `added_at`, seeding time,
//! cumulative upload, pending magnet links, the active governance blocks and the last applied config.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::NativeConfig;
use crate::priority::FilePriorityEntry;
use crate::timing::Timing;
use crate::types::ErrorInfo;

pub const META_FILE: &str = "maglev_meta.json";

/// A magnet link that is still looking for its metadata. Survives a restart.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PendingAdd {
    pub source: String,
    pub name: Option<String>,
    pub only_files: Option<Vec<u32>>,
    pub output_folder: Option<String>,
    pub sequential: bool,
    /// Per-file choices to apply once the metadata arrives.
    #[serde(default)]
    pub file_priorities: Option<Vec<FilePriorityEntry>>,
    /// Set when the lookup failed. Cleared on the next start.
    #[serde(default)]
    pub error: Option<ErrorInfo>,
    /// Override sort-by-type captured when the magnet was added.
    #[serde(default)]
    pub sort: Option<bool>,
    /// Optional category id or cleaned folder name captured when the magnet was added.
    #[serde(default)]
    pub category: Option<String>,
    /// The type folder names as they were when the magnet was added, so a rename while the lookup
    /// runs does not change where it lands. Absent in records from before this existed.
    #[serde(default)]
    pub sort_folders: Option<crate::config::SortByTypeFolders>,
    /// `output_folder` is the torrent's own folder, used as it is, not a parent that gets a `<name>`
    /// subfolder. Set for a torrent held for the user's folder choice, and once the user picked a folder.
    #[serde(default)]
    pub folder_exact: bool,
    /// Sum of the file lengths, known once the metadata is: a held torrent shows its size.
    #[serde(default)]
    pub total_bytes: u64,
    /// After a take-over: the files still another app's, because nothing in them matched. They are kept out of the
    /// torrent and asked about (`files_mismatch`) instead of being opened.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub foreign_left: Vec<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct TorrentMeta {
    pub added_at: i64,
    pub paused_by: Option<String>,
    pub queued: bool,
    /// Wall-clock milliseconds spent in SEEDING.
    pub seeding_ms: u64,
    pub uploaded_base: u64,
    pub last_uploaded_seen: u64,
    /// Highest verified byte count seen; used to tell "never started" from "files were deleted".
    pub max_progress_bytes: u64,
    pub limits_waived: bool,
    /// "Stop when done" for this torrent alone: `Some(true)` stops it once finished, `Some(false)` lets it share
    /// whatever Settings say, `None` follows Settings.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_when_done: Option<bool>,
    /// `limits_waived` was given so missing files could download (Recheck, Use same folder), not by Resume: it ends
    /// when the torrent is finished again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub waiver_until_finished: bool,
    /// "Resume anyway": the exemptable rule tags do not pause this torrent.
    pub allowed_anyway: bool,
    /// The exemption was granted while the torrent was already complete (seeding), so finishing does not clear it.
    pub allowed_anyway_seeding: bool,
    pub sequential: bool,
    pub last_error: Option<ErrorInfo>,
    pub pending: Option<PendingAdd>,
    /// Health tag: `files_missing`, `files_foreign`, `files_mismatch`, `files_changed`, `storage_full`,
    /// `storage_unavailable` or `no_peers`. While set the planner keeps the torrent paused.
    pub health: Option<String>,
    /// Files whose verified data was found gone when the engine started (deleted while it was closed).
    /// librqbit's own count for them is lost once it checks the torrent again, so this keeps them
    /// missing until the user chooses. Only read while `health` is `files_missing`.
    pub lost_files: Vec<u32>,
    /// Files counted as gone while `files_missing` holds the torrent, by every path that finds them (the file scan,
    /// Resume, the planner's start, engine start). Only the card's count ("2 files missing") reads it, so
    /// `lost_files` keeps its one job. Each file scan sets it to the files it found gone, keeping a counted file only
    /// when it couldn't look at it this time, so a file put back leaves the count. It goes with the tag, on the user's
    /// answer or a finished recheck.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<u32>,
    /// The folder a "Pick a folder" answer left the torrent's old files in. Shown on the torrent page
    /// while that folder exists.
    pub old_folder: Option<String>,
    /// Why a `files_foreign` hold waits: `longer` when a file of the same name in the folder is bigger than the
    /// torrent's file, None for an earlier install's files. Only read while `health` is `files_foreign`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hold_reason: Option<String>,
    /// Counts of what the folder held when the torrent was held for another app's files. Only read while
    /// `health` is `files_foreign`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing: Option<crate::types::ExistingFiles>,
    /// Indices of the files that were already Maglev's own in the folder when the torrent was added. librqbit's
    /// check hasn't ended while this isn't empty, and the planner leaves the torrent alone until it has: only
    /// then is it known which of them match (`files_mismatch`) before anything is written.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gate: Vec<u32>,
    /// What the check found of the files in `gate`: how many are whole, out of the files the torrent downloads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready: Option<crate::types::ReadyFiles>,
    /// Files that were there and match no piece. Only read while `health` is `files_mismatch`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mismatch: Vec<u32>,
    /// Wall-clock milliseconds when a magnet started looking for its metadata.
    /// Set when the magnet is added, cleared when the metadata arrives.
    pub resolving_since_ms: Option<i64>,
    /// Active time, finish time and the network split. Missing in files from before 0.26.
    pub timing: Timing,
    /// Wall-clock milliseconds since a torrent with metadata, 0 bytes and no connected peer began
    /// waiting for peers. Cleared as soon as a peer connects or a byte arrives.
    /// Never saved: each process start gets a fresh window, so time the app was not running never counts
    /// (a fast-resumed torrent can go live without a check that would reset it).
    #[serde(skip)]
    pub stalled_since_ms: Option<i64>,
    /// Bumped on every user pause/resume so an in-flight scheduler tick never overwrites a newer user action.
    /// Not persisted: a tick never outlives the engine, so a count from before a restart is never compared.
    #[serde(skip)]
    pub user_gen: u64,
    /// Type folder segment chosen for this torrent, or None when unsorted.
    #[serde(default)]
    pub sorted_into: Option<String>,
    /// True when Maglev fell back to the root download folder because the type folder wasn't writable.
    #[serde(default)]
    pub sort_fallback: bool,
    /// The Stats tag the app gave with the add. Absent for torrents added before it existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats: Option<crate::types::StatsTag>,
    /// Whether any of the torrent's files was already on disk when it was added, looked up before librqbit opened
    /// any. None until that look-up ran (a magnet still reading its metadata, a torrent from before it existed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_were_there: Option<bool>,
    /// Another app's files being taken over (Continue): not empty from the start of the run until it ends, so a run
    /// Android cut short is started again once the engine is up.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub takeover: Vec<u32>,
    /// Why the last take-over stopped, for the "Can't use these files" sheet. Cleared by the next one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub takeover_failed: Option<crate::takeover::TakeoverFailed>,
    /// Names Maglev's copies were saved under when a file came back at their own name during a take-over, so the
    /// question about that file can say where Maglev's copy is.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kept_aside: Vec<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct MetaFile {
    pub version: u32,
    pub torrents: BTreeMap<String, TorrentMeta>,
    /// Governance reasons that currently block transfers.
    pub blocked: Vec<String>,
    pub config: Option<NativeConfig>,
}

pub struct MetaStore {
    path: PathBuf,
    pub data: MetaFile,
    dirty: bool,
}

impl MetaStore {
    /// Loads the file. A missing or unreadable file gives an empty store, never an error:
    /// librqbit's own persistence still restores the torrents.
    pub fn load(session_dir: &Path) -> Self {
        let path = session_dir.join(META_FILE);
        let data = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice::<MetaFile>(&b).ok())
            .unwrap_or_default();
        Self {
            path,
            data,
            dirty: false,
        }
    }

    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn get(&self, id: &str) -> Option<&TorrentMeta> {
        self.data.torrents.get(id)
    }

    /// Mutable access that does not mark the store dirty; call `mark_dirty` after a real change.
    pub fn get_mut(&mut self, id: &str) -> Option<&mut TorrentMeta> {
        self.data.torrents.get_mut(id)
    }

    /// Applies `f` to an entry and marks the store dirty.
    pub fn update<R>(&mut self, id: &str, f: impl FnOnce(&mut TorrentMeta) -> R) -> Option<R> {
        let r = self.data.torrents.get_mut(id).map(f);
        if r.is_some() {
            self.dirty = true;
        }
        r
    }

    pub fn insert(&mut self, id: &str, meta: TorrentMeta) {
        self.dirty = true;
        self.data.torrents.insert(id.to_string(), meta);
    }

    pub fn remove(&mut self, id: &str) -> Option<TorrentMeta> {
        self.dirty = true;
        self.data.torrents.remove(id)
    }

    pub fn contains(&self, id: &str) -> bool {
        self.data.torrents.contains_key(id)
    }

    /// Atomic write: temp file, flush to disk, rename over the real file.
    pub fn save(&mut self) -> std::io::Result<()> {
        let bytes = serde_json::to_vec(&self.data).map_err(std::io::Error::other)?;
        write_atomic(&self.path, &bytes)?;
        self.dirty = false;
        Ok(())
    }
}

pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    stage_atomic(path, bytes)?.commit()
}

/// The first half of `write_atomic`: the bytes are in a temp file next to `path` and flushed to the disk, but `path` is
/// untouched until `commit`. The flush is the slow part (it waits for the flash storage), so a caller that must decide
/// under a lock whether the file may still be written stages first, with no lock held, and only renames under it.
/// Dropped without a commit, the temp file is removed.
pub fn stage_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<Staged> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // A name of its own per write: two writers on one temp file truncate each other's bytes before the rename.
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.{n}.tmp", std::process::id()));
    let staged = Staged { tmp: Some(PathBuf::from(tmp)), path: path.to_path_buf() };
    {
        let tmp = staged.tmp.as_deref().unwrap_or(path);
        let mut f = std::fs::File::create(tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    Ok(staged)
}

/// A file written and flushed under a temp name by `stage_atomic`, waiting for its rename.
pub struct Staged {
    tmp: Option<PathBuf>,
    path: PathBuf,
}

impl Staged {
    /// Puts the staged bytes in place. A rename only, so it is quick enough to do under a lock.
    pub fn commit(mut self) -> std::io::Result<()> {
        match self.tmp.take() {
            Some(tmp) => {
                let renamed = std::fs::rename(&tmp, &self.path);
                if renamed.is_err() {
                    let _ = std::fs::remove_file(&tmp);
                }
                renamed
            }
            None => Ok(()),
        }
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        if let Some(tmp) = self.tmp.take() {
            let _ = std::fs::remove_file(tmp);
        }
    }
}

/// The file a temp name of `stage_atomic` (`<file>.<process>.<count>.tmp`) was written for, or None for any other name.
pub fn staged_for(name: &str) -> Option<&str> {
    let rest = name.strip_suffix(".tmp")?;
    let (rest, count) = rest.rsplit_once('.')?;
    let (file, process) = rest.rsplit_once('.')?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    (digits(count) && digits(process) && !file.is_empty()).then_some(file)
}

/// A kill between the temp write and the rename of `write_atomic` leaves `maglev*.json.<process>.<count>.tmp` behind
/// (`maglev*.json.tmp` from older builds). Deletes those in `dir` (not below it) once they are older than
/// `min_age`: a younger one may belong to a write still running. Only Maglev's own names are touched. Returns how
/// many went.
pub fn sweep_stale_tmp(dir: &Path, min_age: std::time::Duration) -> usize {
    sweep_old_files(dir, min_age, |name| {
        let file = staged_for(name).or_else(|| name.strip_suffix(".tmp"));
        file.is_some_and(|f| f.starts_with("maglev") && f.ends_with(".json"))
    })
}

/// Deletes the files in `dir` (not below it) whose name `matches` and that are older than `min_age`. Returns how
/// many went.
pub fn sweep_old_files(dir: &Path, min_age: std::time::Duration, matches: impl Fn(&str) -> bool) -> usize {
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    let mut n = 0;
    for e in rd.flatten() {
        let name = e.file_name();
        let Some(name) = name.to_str() else { continue };
        if !matches(name) {
            continue;
        }
        let old = e
            .metadata()
            .ok()
            .filter(|m| m.is_file())
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age >= min_age);
        if old && std::fs::remove_file(e.path()).is_ok() {
            n += 1;
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("maglev-meta-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn round_trips_through_disk() {
        let dir = temp_dir("rt");
        let mut s = MetaStore::load(&dir);
        assert!(s.data.torrents.is_empty());
        s.insert(
            "abc",
            TorrentMeta {
                added_at: 42,
                paused_by: Some("fgs_timeout".into()),
                queued: true,
                ..Default::default()
            },
        );
        s.data.blocked = vec!["wifi_only".into()];
        let mut cfg = NativeConfig::default();
        cfg.listen_port = 7000;
        s.data.config = Some(cfg);
        s.save().unwrap();
        assert!(!s.is_dirty());
        assert!(!dir.join("maglev_meta.json.tmp").exists());

        let s2 = MetaStore::load(&dir);
        let m = s2.get("abc").unwrap();
        assert_eq!(m.added_at, 42);
        assert_eq!(m.paused_by.as_deref(), Some("fgs_timeout"));
        assert!(m.queued);
        assert_eq!(s2.data.blocked, vec!["wifi_only".to_string()]);
        assert_eq!(s2.data.config.as_ref().unwrap().listen_port, 7000);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_file_gives_empty_store() {
        let dir = temp_dir("bad");
        std::fs::write(dir.join(META_FILE), b"{not json").unwrap();
        let s = MetaStore::load(&dir);
        assert!(s.data.torrents.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_fields_default() {
        let dir = temp_dir("old");
        std::fs::write(
            dir.join(META_FILE),
            br#"{"torrents":{"x":{"added_at":5}}}"#,
        )
        .unwrap();
        let s = MetaStore::load(&dir);
        let m = s.get("x").unwrap();
        assert_eq!(m.added_at, 5);
        assert!(m.paused_by.is_none() && !m.queued);
        // Files written before health existed load with no health and no resolve clock.
        assert!(m.health.is_none() && m.resolving_since_ms.is_none() && m.stalled_since_ms.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn timing_round_trips_and_old_files_have_none() {
        let dir = temp_dir("timing");
        let mut s = MetaStore::load(&dir);
        let mut t = Timing::new();
        t.active_ms = 61_000;
        t.session_bytes = 10;
        t.bytes_mobile = 10;
        s.insert("abc", TorrentMeta { timing: t.clone(), ..Default::default() });
        s.insert("old", TorrentMeta { added_at: 1, ..Default::default() });
        let tag = crate::types::StatsTag { via: Some("share".into()), ..Default::default() };
        s.update("abc", |m| m.stats = Some(tag.clone()));
        s.save().unwrap();
        let s2 = MetaStore::load(&dir);
        // The Stats tag is kept with the torrent; a record from before it has none.
        assert_eq!(s2.get("abc").unwrap().stats, Some(tag));
        assert_eq!(s2.get("old").unwrap().stats, None);
        assert_eq!(s2.get("abc").unwrap().timing, t);
        assert_eq!(s2.get("old").unwrap().timing, Timing::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn health_and_resolve_clock_round_trip() {
        let dir = temp_dir("health");
        let mut s = MetaStore::load(&dir);
        s.insert(
            "abc",
            TorrentMeta {
                health: Some("files_missing".into()),
                resolving_since_ms: Some(1_700_000_000_000),
                stalled_since_ms: Some(1_700_000_005_000),
                ..Default::default()
            },
        );
        s.save().unwrap();
        let s2 = MetaStore::load(&dir);
        let m = s2.get("abc").unwrap();
        assert_eq!(m.health.as_deref(), Some("files_missing"));
        assert!(m.lost_files.is_empty() && m.old_folder.is_none());
        assert_eq!(m.resolving_since_ms, Some(1_700_000_000_000));
        // The stall clock is not saved: a reload starts a fresh window.
        assert_eq!(m.stalled_since_ms, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_staged_write_reaches_its_path_only_on_commit_and_leaves_no_temp_file() {
        let dir = temp_dir("staged");
        let path = dir.join("a.bin.maglev-dl.json");
        std::fs::write(&path, b"old").unwrap();
        // Dropped without a commit: the file keeps its bytes and the temp file goes.
        drop(stage_atomic(&path, b"stale").unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        stage_atomic(&path, b"new").unwrap().commit().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sweep_stale_tmp_removes_only_old_maglev_temp_files() {
        let dir = temp_dir("sweep-tmp");
        for n in [
            "maglev_meta.json.tmp",
            "maglev-limits.json.tmp",
            "maglev_meta.json.812.3.tmp",
            "maglev_meta.json",
            "other.json.tmp",
            "other.json.812.3.tmp",
        ] {
            std::fs::write(dir.join(n), b"x").unwrap();
        }
        // Nothing is a day old yet: a write may still be running.
        assert_eq!(sweep_stale_tmp(&dir, std::time::Duration::from_secs(86_400)), 0);
        assert_eq!(sweep_stale_tmp(&dir, std::time::Duration::ZERO), 3);
        assert!(dir.join("other.json.812.3.tmp").exists());
        assert!(dir.join("maglev_meta.json").exists());
        assert!(dir.join("other.json.tmp").exists());
        assert!(!dir.join("maglev_meta.json.tmp").exists());
    }
}
