//! The JSON shapes the engine exchanges with Kotlin: snapshots, details (files, peers, trackers), metadata and add options.

use serde::{Deserialize, Serialize};

use crate::error::ErrorCode;
use crate::priority::{FilePriority, FilePriorityEntry};
use crate::scheduler::TorrentState;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ErrorInfo {
    pub code: ErrorCode,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct FileEntry {
    pub index: u32,
    pub path: String,
    pub length: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Metadata {
    pub info_hash: String,
    pub name: String,
    pub total_bytes: u64,
    pub files: Vec<FileEntry>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Snapshot {
    pub id: String,
    pub name: String,
    pub state: TorrentState,
    pub paused_by: Option<String>,
    /// True once every included piece is present.
    pub finished: bool,
    pub progress_bytes: u64,
    pub total_bytes: u64,
    /// Downloaded bytes of every file, skipped ones too: what deleting the files frees.
    pub held_bytes: u64,
    pub uploaded_bytes: u64,
    pub down_bps: u64,
    pub up_bps: u64,
    pub peers_live: u32,
    /// Peer addresses found so far. `None` when nothing measured it (a pending add that is not a magnet
    /// lookup), so the app shows no count instead of a made-up 0.
    pub peers_seen: Option<u32>,
    /// Connected peers that have the whole torrent. `None` while there are no live stats.
    pub seeds_live: Option<u32>,
    /// Of `peers_live`, the extra peers reached over mobile data for Boost (download only).
    pub peers_mobile: u32,
    /// Web seeds (BEP 19) configured for the torrent, from `url-list`, `ws=` or added later. 0 when none.
    pub web_seeds: u32,
    pub eta_secs: i64,
    pub ratio: f64,
    pub seeding_secs: i64,
    pub added_at: i64,
    pub output_folder: String,
    pub error: Option<ErrorInfo>,
    /// Per-torrent limits in bytes per second. 0 = none.
    pub down_limit_bps: u64,
    pub up_limit_bps: u64,
    /// This torrent's own "Stop when done" choice, or null when it follows Settings.
    pub stop_when_done: Option<bool>,
    /// 0 to 1 by bytes while the state is `MOVING`, otherwise null.
    pub move_progress: Option<f64>,
    /// Health tag, or null.
    pub health: Option<String>,
    /// The folder a "Pick a folder" answer left the old files in, while it still exists; otherwise null.
    pub old_folder: Option<String>,
    /// Why a `files_foreign` hold waits: `longer` when a file of the same name in its folder is bigger than the
    /// torrent's file. Null for an earlier install's files, and whenever the torrent isn't held.
    pub hold_reason: Option<String>,
    /// What the torrent's folder already holds, for a torrent held for another app's files: the counts the
    /// "files already here" sheet shows. Null otherwise.
    pub existing: Option<ExistingFiles>,
    /// Files that were already there and read as right once the check ended, out of the files it downloads.
    /// Null when none were there. The card says "5 ready · 7 to go" from it.
    pub ready_files: Option<ReadyFiles>,
    /// While `files_mismatch` holds the torrent: the indices of the files that were there and don't match.
    pub mismatch_files: Vec<u32>,
    /// While `files_missing` holds the torrent: how many files are gone from disk. 0 when the engine hasn't counted
    /// them yet, and whenever the torrent isn't held. The card says "2 files missing" from it.
    pub missing_files: u32,
    /// While the check of files that were already there hasn't ended: their indices, so the page can list them.
    pub checking_files: Vec<u32>,
    /// True while another app's files are being taken over (Continue): the card offers Cancel.
    pub taking_over: bool,
    /// Why the last take-over stopped, while the torrent waits again: the "Can't use these files" sheet.
    pub take_over_failed: Option<crate::takeover::TakeoverFailed>,
    /// Names Maglev's copies were saved under because a file came back at their own name during a take-over: the
    /// question about that file says so.
    pub kept_aside: Vec<String>,
    /// True when some of its files were already on disk when it was added, false when none were, null until that
    /// is known. Removing a batch's add with its files is safe only on false: the files were all written since.
    pub files_were_there: Option<bool>,
    /// Sum of the lengths of the included, non-padding files. 0 until the metadata is known.
    pub included_bytes: u64,
    /// True when the torrent has its file list and every file is skipped (all removed or unticked). It is stopped
    /// with nothing to download, shows as `PAUSED` with no `pausedBy`, and is never finished or seeding.
    pub all_skipped: bool,
    /// File name (last path part) of the largest included, non-padding file, so the list can
    /// show the file's kind. Null until the metadata is known.
    pub main_file: Option<String>,
    /// Seconds a magnet has been looking for its metadata, or null once it has it.
    pub resolving_secs: Option<i64>,
    /// Seconds a torrent with metadata has waited with no peer and no byte, or null.
    pub stalled_secs: Option<i64>,
    /// "Resume anyway": the rule pauses (Wi-Fi only, battery, charging, schedule,
    /// seeding on mobile data) do not apply to this torrent.
    pub allowed_anyway: bool,
    /// Seconds spent downloading, not counting pauses, queue, checking or seeding. 0 for items from before 0.26.
    pub active_secs: i64,
    /// Unix seconds when every wanted piece was first in. 0 until then, and 0 for items that were done before 0.26.
    pub finished_at: i64,
    /// Payload bytes this engine downloaded for the torrent, not counting bytes already on disk.
    pub session_bytes: u64,
    /// Of `session_bytes` plus `uploaded_bytes`: moved on an unmetered link.
    pub bytes_wifi: u64,
    /// The same on a metered link.
    pub bytes_mobile: u64,
    /// Downloaded payload bytes fetched over mobile data by Boost (a subset of `bytes_mobile`).
    pub boost_mobile_bytes: u64,
    /// Type folder segment chosen for this torrent, or None when unsorted.
    pub sorted_into: Option<String>,
    /// True when Maglev fell back to the root download folder because the type folder wasn't writable.
    pub sort_fallback: bool,
    /// What the Stats screen needs to know about where the item came from. Echoed as it was added.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stats: Option<StatsTag>,
}

/// Longest text a stats tag keeps for `via`, `format` and `batch`.
const STATS_TEXT_MAX: usize = 24;
/// Longest `site`: the longest host name there is.
const STATS_SITE_MAX: usize = 253;
/// A duration outside this many seconds (1 s to 48 h) is not a real video length, so it is not kept.
const STATS_DURATION_MAX: u64 = 172_800;

/// The origin of an add, tagged by the app and stored unchanged with the item. Older files and older builds
/// never see it: every field is optional and an empty tag is not stored.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct StatsTag {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "lenient_seconds")]
    pub duration_sec: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub batch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub site: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub no_site: bool,
}

/// Reads a length in seconds from any JSON value. A whole or fractional positive number is rounded; anything else
/// (negative, not a number, too big for the type) reads as absent. A stray stats value must never fail an add.
fn lenient_seconds<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(v.as_f64().filter(|f| f.is_finite() && *f >= 0.0 && *f < u64::MAX as f64).map(|f| f.round() as u64))
}

impl StatsTag {
    /// The tag with every field that is too long or out of range dropped, or `None` when nothing is left.
    /// Done where the tag comes in, so a stray value from any caller never reaches the saved record.
    pub fn cleaned(self) -> Option<StatsTag> {
        fn text(v: Option<String>, max: usize) -> Option<String> {
            v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty() && s.chars().count() <= max)
        }
        let tag = StatsTag {
            via: text(self.via, STATS_TEXT_MAX),
            format: text(self.format, STATS_TEXT_MAX),
            duration_sec: self.duration_sec.filter(|d| (1..=STATS_DURATION_MAX).contains(d)),
            batch: text(self.batch, STATS_TEXT_MAX),
            site: text(self.site, STATS_SITE_MAX),
            no_site: self.no_site,
        };
        (tag != StatsTag::default()).then_some(tag)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct FileDetail {
    pub index: u32,
    pub path: String,
    pub length: u64,
    pub progress_bytes: u64,
    /// Size on disk of a skipped file, 0 when it is not there (and always 0 for an included file). A
    /// skipped file can still hold preallocated or partial data, which Remove deletes.
    pub on_disk_bytes: u64,
    pub included: bool,
    /// `first`, `normal` or `skip`. `included` is true for the first two.
    pub priority: FilePriority,
    /// Contiguous downloaded bytes from the start of the file (from the piece bitfield).
    pub stream_ready_bytes: u64,
    /// True when the last piece of the file is present.
    pub tail_ready: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct PeerDetail {
    pub addr: String,
    pub client: String,
    pub down_bps: u64,
    pub up_bps: u64,
    pub progress: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct TrackerDetail {
    pub url: String,
    pub status: String,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Detail {
    pub snapshot: Snapshot,
    pub files: Vec<FileDetail>,
    pub peers: Vec<PeerDetail>,
    pub trackers: Vec<TrackerDetail>,
    pub piece_count: u32,
    pub piece_length: u32,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct AddOptions {
    pub only_files: Option<Vec<u32>>,
    pub paused: bool,
    pub output_folder: Option<String>,
    /// Stored only; librqbit has no sequential switch (streaming reads steer piece order instead).
    pub sequential: bool,
    /// Per-file choices from the add sheet. When present, this replaces `only_files`.
    pub file_priorities: Option<Vec<FilePriorityEntry>>,
    /// Per-torrent speed limits in bytes per second. Missing or 0 = no limit.
    pub down_limit_bps: Option<u64>,
    pub up_limit_bps: Option<u64>,
    /// Override sort-by-type for this add. Absent follows config (`sort_by_type.enabled`).
    pub sort: Option<bool>,
    /// Optional category id or cleaned folder name when already previewed.
    pub category: Option<String>,
    /// Where the add came from, for the Stats screen. Stored with the torrent as it is.
    pub stats: Option<StatsTag>,
    /// Type folder names frozen when the add was made. Set by the engine, never read from JSON.
    #[serde(skip)]
    pub sort_folders: Option<crate::config::SortByTypeFolders>,
    /// `output_folder` is the torrent's own folder: no `<name>` subfolder is added. Never read from JSON;
    /// set by the engine for a held torrent whose folder the user chose.
    #[serde(skip)]
    pub folder_exact: bool,
    /// Files of another app's that a take-over left in the folder because nothing in them matched: kept out of the
    /// torrent and asked about. Never read from JSON.
    #[serde(skip)]
    pub foreign_left: Vec<u32>,
    /// An included file that isn't in the folder yet is left missing at the add (librqbit makes it on its first write)
    /// instead of being made empty at once. Kotlin sets it for a folder in staging mode: the user's own copy of the
    /// file is read into staging after the add, and that read never writes over a file that is already there.
    pub keep_missing_files: bool,
}

/// Folder name used under a custom output folder, so two multi-file torrents never mix files.
/// librqbit does the same for the default folder; it does not when `output_folder` is given.
pub fn subfolder_for(name: &str, file_count: usize) -> Option<String> {
    let n = name.trim();
    if file_count < 2
        || n.is_empty()
        || n == "."
        || n == ".."
        || n.contains('/')
        || n.contains('\\')
        || n.contains('\0')
    {
        return None;
    }
    Some(n.to_string())
}

/// True when a file of the torrent already sits under `dir` and this app cannot open it for writing.
/// On Android 11+ a file left by an earlier install (or after "Clear data") belongs to another UID, so
/// the open fails with EACCES even though the folder is visible and writable for new files. Such a folder
/// needs the user's choice; Maglev never writes around it into another folder on its own.
pub fn foreign_file_in(dir: &std::path::Path, rel_files: &[String], can_write: &dyn Fn(&std::path::Path) -> bool) -> bool {
    rel_files.iter().any(|rel| {
        let p = dir.join(rel);
        p.symlink_metadata().is_ok() && !can_write(&p)
    })
}

/// True when a file of the torrent already sits under `dir` and is longer than the torrent says it is.
/// librqbit sets every included file to the torrent's length when it adds the torrent, before any piece is
/// checked, so such a file would lose its end: most likely it is another file that only shares the name.
/// A shorter or equal file is fine: growing a file loses nothing, and the pieces in it are checked.
/// `files` holds the included files only, as `(relative path, length)`; skipped files are never opened.
pub fn longer_file_in(dir: &std::path::Path, files: &[(String, u64)]) -> bool {
    files.iter().any(|(rel, len)| {
        // Followed like librqbit's open: a link to a longer file would be cut the same way.
        std::fs::metadata(dir.join(rel)).is_ok_and(|m| m.is_file() && m.len() > *len)
    })
}

/// What a torrent's folder already holds, counted from names and sizes alone: nothing is opened, so another
/// app's files can be counted too. Only the torrent's included, non-padding files are looked at.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExistingFiles {
    /// Included files already on disk with some bytes in them.
    pub files: u32,
    /// Files the torrent downloads.
    pub of: u32,
    /// Bytes in those files, each capped at the torrent's length for it.
    pub bytes: u64,
    /// Bytes of the files the torrent downloads.
    pub of_bytes: u64,
    /// Of `files`, those this install can't open for writing: another app's, or an earlier install's.
    pub foreign: u32,
    /// Of `files`, those longer than the torrent says.
    pub longer: u32,
}

/// Files that were there before the add and read as right once its check ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadyFiles {
    pub ready: u32,
    pub of: u32,
}

/// The `stat` pass over a torrent's included files, as `(index, relative path, length)`. Also returns the
/// indices of the files that are Maglev's own to check: there, not empty, writable and not longer than the
/// torrent's file (a longer one is never opened by librqbit's check, see `longer_file_in`).
pub fn existing_in(
    dir: &std::path::Path,
    files: &[(u32, String, u64)],
    can_write: &dyn Fn(&std::path::Path) -> bool,
) -> (ExistingFiles, Vec<u32>) {
    let mut e = ExistingFiles { of: files.len() as u32, ..Default::default() };
    let mut own = Vec::new();
    for (idx, rel, len) in files {
        e.of_bytes += len;
        let p = dir.join(rel);
        let Ok(meta) = std::fs::metadata(&p) else { continue };
        if !meta.is_file() || meta.len() == 0 {
            continue;
        }
        e.files += 1;
        e.bytes += meta.len().min(*len);
        let longer = meta.len() > *len;
        let foreign = !can_write(&p);
        e.longer += u32::from(longer);
        e.foreign += u32::from(foreign);
        if !longer && !foreign {
            own.push(*idx);
        }
    }
    (e, own)
}

/// True when the file holds only zero bytes (or nothing). A file a torrent made itself and never wrote to is
/// all zeros; a file with any other byte is somebody's data. A file that can't be read isn't called blank, so
/// it is asked about rather than written over.
pub fn file_is_blank(p: &std::path::Path) -> bool {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(p) else { return false };
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match f.read(&mut buf) {
            Ok(0) => return true,
            Ok(n) => {
                if buf[..n].iter().any(|b| *b != 0) {
                    return false;
                }
            }
            Err(_) => return false,
        }
    }
}

/// The torrent's own folder for a folder the user picked. A torrent with several files gets
/// `picked/<name>`, the way an add does, unless `picked` itself already holds some of its files (the user
/// picked the folder the files were moved to): then the files are where they are. A single file goes
/// straight into `picked`. `exists` is the disk lookup, passed in so the rule can be tested.
pub fn choose_torrent_dir(
    picked: &std::path::Path,
    name: &str,
    file_count: usize,
    rel_files: &[String],
    exists: &dyn Fn(&std::path::Path) -> bool,
) -> std::path::PathBuf {
    match subfolder_for(name, file_count) {
        Some(sub) if !rel_files.iter().any(|rel| exists(&picked.join(rel))) => picked.join(sub),
        _ => picked.to_path_buf(),
    }
}

/// Real write probe: opens the file for writing without creating or truncating it.
pub fn can_open_for_write(p: &std::path::Path) -> bool {
    std::fs::OpenOptions::new().write(true).open(p).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_options_defaults() {
        let o: AddOptions = serde_json::from_str("{}").unwrap();
        assert!(o.only_files.is_none() && !o.paused && !o.sequential && o.output_folder.is_none());
        let o: AddOptions = serde_json::from_str(
            r#"{"only_files":[0,2],"paused":true,"output_folder":"/x","sequential":true}"#,
        )
        .unwrap();
        assert_eq!(o.only_files, Some(vec![0, 2]));
        assert!(o.paused && o.sequential);
        assert!(o.file_priorities.is_none());
        let o: AddOptions = serde_json::from_str(
            r#"{"only_files":[0],"file_priorities":[{"index":0,"priority":"first"},{"index":1,"priority":"skip"}]}"#,
        )
        .unwrap();
        let p = o.file_priorities.unwrap();
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].priority, FilePriority::First);
        assert!(o.down_limit_bps.is_none() && o.up_limit_bps.is_none());
        let o: AddOptions =
            serde_json::from_str(r#"{"down_limit_bps":1000000,"up_limit_bps":0}"#).unwrap();
        assert_eq!(o.down_limit_bps, Some(1_000_000));
        assert_eq!(o.up_limit_bps, Some(0));
    }

    #[test]
    fn subfolder_rules() {
        assert_eq!(subfolder_for("Show S01", 3).as_deref(), Some("Show S01"));
        assert_eq!(subfolder_for("movie.mkv", 1), None);
        assert_eq!(subfolder_for("../evil", 2), None);
        assert_eq!(subfolder_for("a/b", 2), None);
        assert_eq!(subfolder_for("", 2), None);
    }
    #[test]
    fn foreign_files_are_found_and_never_numbered_around() {
        use std::path::{Path, PathBuf};
        let root = std::env::temp_dir().join(format!("maglev-foreign-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("Sintel");
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub/a.srt"), b"x").unwrap();
        let files = vec!["sub/a.srt".to_string(), "b.mp4".to_string()];
        // Everything writable: no problem, the partial download resumes in place.
        assert!(!foreign_file_in(&dir, &files, &|_| true));
        // An existing file that can't be opened for writing is an earlier install's.
        assert!(foreign_file_in(&dir, &files, &|p: &Path| !p.ends_with("sub/a.srt")));
        // A file that does not exist is never a problem.
        let none: Vec<String> = vec!["missing.bin".into()];
        assert!(!foreign_file_in(&dir, &none, &|_| false));
        // Real probe: an existing file we own is writable; a missing one is not.
        assert!(can_open_for_write(&dir.join("sub/a.srt")));
        assert!(!can_open_for_write(&PathBuf::from(dir.join("nope"))));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn only_a_longer_included_file_counts_as_longer() {
        let root = std::env::temp_dir().join(format!("maglev-longer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/a.srt"), b"12345").unwrap();
        let f = |len: u64| vec![("sub/a.srt".to_string(), len), ("missing.bin".to_string(), 1)];
        assert!(longer_file_in(&root, &f(4)), "bigger than the torrent says");
        assert!(!longer_file_in(&root, &f(5)), "same length");
        assert!(!longer_file_in(&root, &f(6)), "shorter");
        // A file left out of the list (skipped) is never looked at.
        assert!(!longer_file_in(&root, &[("missing.bin".to_string(), 0)]));
        // A folder where a file should be is not a file to cut.
        assert!(!longer_file_in(&root, &[("sub".to_string(), 0)]));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_stat_pass_counts_what_is_there_without_opening_it() {
        let root = std::env::temp_dir().join(format!("maglev-existing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.mkv"), vec![1u8; 10]).unwrap();
        std::fs::write(root.join("b.mkv"), vec![1u8; 30]).unwrap(); // longer than its 20
        std::fs::write(root.join("c.srt"), vec![1u8; 5]).unwrap(); // not writable below
        std::fs::write(root.join("empty.nfo"), b"").unwrap(); // nothing in it: not there
        let files = vec![
            (0u32, "a.mkv".to_string(), 10u64),
            (1, "b.mkv".to_string(), 20),
            (2, "c.srt".to_string(), 8),
            (3, "empty.nfo".to_string(), 4),
            (4, "gone.mkv".to_string(), 100),
        ];
        let (e, own) = existing_in(&root, &files, &|p: &std::path::Path| !p.ends_with("c.srt"));
        assert_eq!(
            e,
            ExistingFiles { files: 3, of: 5, bytes: 10 + 20 + 5, of_bytes: 142, foreign: 1, longer: 1 }
        );
        assert_eq!(own, vec![0], "only a writable file that is not longer is Maglev's to check");
        let (none, own) = existing_in(&root, &[], &|_| true);
        assert_eq!((none, own), (ExistingFiles::default(), vec![]));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_file_of_zeros_is_blank_and_anything_else_is_somebody_s_data() {
        let root = std::env::temp_dir().join(format!("maglev-blank-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("zeros"), vec![0u8; 200_000]).unwrap();
        let mut late = vec![0u8; 200_000];
        *late.last_mut().unwrap() = 1;
        std::fs::write(root.join("late"), late).unwrap();
        assert!(file_is_blank(&root.join("zeros")));
        assert!(!file_is_blank(&root.join("late")), "a byte past the first read still counts");
        assert!(!file_is_blank(&root.join("missing")), "a file that can't be read is asked about");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_picked_folder_becomes_the_torrent_folder() {
        use std::path::{Path, PathBuf};
        let picked = PathBuf::from("/x/Movies");
        let files = vec!["sub/a.srt".to_string(), "b.mp4".to_string()];
        // An empty folder gets the torrent's own subfolder, as an add does.
        assert_eq!(choose_torrent_dir(&picked, "Sintel", 2, &files, &|_| false), picked.join("Sintel"));
        // The folder the files were moved to is used as it is.
        let moved = |p: &Path| p == Path::new("/x/Movies/b.mp4");
        assert_eq!(choose_torrent_dir(&picked, "Sintel", 2, &files, &moved), picked);
        // A single file lands straight in the picked folder.
        assert_eq!(choose_torrent_dir(&picked, "movie.mkv", 1, &["movie.mkv".into()], &|_| false), picked);
        // A name that can't be a folder name never becomes one.
        assert_eq!(choose_torrent_dir(&picked, "../evil", 2, &files, &|_| false), picked);
    }
}
