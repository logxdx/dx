//! File health: probing the files on disk, judging them and the user's answers.

use super::*;
use super::control::Admitted;

impl MaglevEngine {
    // ---- health: files, storage, no peers ----------------------------

    /// What the torrent knows about each file and what is on disk. A skipped or padding file is never
    /// looked up on disk.
    fn probe_files(&self, h: &Handle20, stats: &TorrentStats) -> Vec<FileProbe> {
        let folder = h.output_folder().to_path_buf();
        let only: Option<HashSet<usize>> = h.only_files().map(|o| o.into_iter().collect());
        h.with_metadata(|md| {
            md.file_infos
                .iter()
                .enumerate()
                .map(|(i, fi)| {
                    let included = only.as_ref().map(|o| o.contains(&i)).unwrap_or(true);
                    let on_disk = if included && !fi.attrs.padding {
                        stat_path(&folder.join(&fi.relative_filename))
                    } else {
                        OnDisk::Unknown
                    };
                    FileProbe {
                        index: i as u32,
                        included,
                        padding: fi.attrs.padding,
                        had_data: stats.file_progress.get(i).copied().unwrap_or(0) > 0,
                        on_disk,
                    }
                })
                .collect::<Vec<FileProbe>>()
        })
        .unwrap_or_default()
    }

    /// The probes and the per-file states of a torrent, or `None` when it can't be judged right now:
    /// it is still checking, has no verified data yet, or its folder can't be read.
    pub(super) fn judge_files(
        &self,
        id: &str,
        h: &Handle20,
        stats: &TorrentStats,
    ) -> Option<(Vec<FileProbe>, Vec<(u32, FileState)>)> {
        if !matches!(rq_state(stats), RqState::Live | RqState::Paused) || stats.file_progress.is_empty() {
            return None;
        }
        let had_progress = self
            .meta
            .lock()
            .get(id)
            .map(|m| m.max_progress_bytes > 0)
            .unwrap_or(false);
        // Files found gone when the engine started have no verified bytes left in librqbit's count, but
        // they did have data: they stay missing until the user chooses.
        let lost = self.lost_files(id);
        if !had_progress && stats.progress_bytes == 0 && lost.is_empty() {
            return None;
        }
        if !folder_scannable(h.output_folder()) {
            return None;
        }
        let mut probes = self.probe_files(h, stats);
        for p in probes.iter_mut().filter(|p| lost.contains(&p.index)) {
            p.had_data = true;
        }
        let mut snapshot = self.filehealth.lock().get(id).map(|s| s.by_index());
        // Only a size change counts as changed. A file that kept its size but got a new
        // modified time (media scanner, file manager, player) gets its stamp refreshed in this pass.
        if let Some(snap) = snapshot.as_ref() {
            if let Some(next) = refresh_mtimes(&probes, stats.finished, snap) {
                let mut store = self.filehealth.lock();
                store.set(id, &next);
                if let Err(e) = store.save() {
                    warn!("could not save the file snapshot: {e}");
                }
                snapshot = Some(next);
            }
        }
        let states = classify_files(&probes, stats.finished, snapshot.as_ref());
        Some((probes, states))
    }

    /// Drops the open handle of every included file that is gone from disk, so the next write makes
    /// the file again instead of writing into the deleted file.
    pub(super) fn close_absent_handles(&self, h: &Handle20) {
        let stats = h.stats();
        for p in self.probe_files(h, &stats) {
            if p.included && !p.padding && p.on_disk == OnDisk::Absent {
                if let Err(e) = h.close_file(p.index as usize) {
                    warn!("could not close the handle of file {}: {e:#}", p.index);
                }
            }
        }
    }

    /// Takes the size and time of every included file that exists and stores them in the sidecar.
    pub(super) fn snapshot_files(&self, id: &str, h: &Handle20) {
        let folder = h.output_folder().to_path_buf();
        let only: Option<HashSet<usize>> = h.only_files().map(|o| o.into_iter().collect());
        let stamps: BTreeMap<u32, FileStamp> = h
            .with_metadata(|md| {
                md.file_infos
                    .iter()
                    .enumerate()
                    .filter(|(i, fi)| {
                        !fi.attrs.padding && only.as_ref().map(|o| o.contains(i)).unwrap_or(true)
                    })
                    .filter_map(|(i, fi)| match stat_path(&folder.join(&fi.relative_filename)) {
                        OnDisk::Present(stamp) => Some((i as u32, stamp)),
                        _ => None,
                    })
                    .collect::<BTreeMap<u32, FileStamp>>()
            })
            .unwrap_or_default();
        let mut store = self.filehealth.lock();
        store.set(id, &stamps);
        if let Err(e) = store.save() {
            warn!("could not save the file snapshot: {e}");
        }
    }

    /// Brings the snapshot in line after Maglev changed files itself (Remove file or Move), but only for
    /// a torrent that already has one. A snapshot describes a finished torrent: when the change left it
    /// unfinished (removing a file clears the pieces it shares with its neighbours, so the neighbours
    /// are downloaded and rewritten again) the snapshot is dropped, and the tick takes a new one on the
    /// next finished edge. Otherwise our own rewrites would show up as "Files changed".
    pub(super) fn refresh_file_snapshot(&self, id: &str, h: &Handle20) {
        let has = self.filehealth.lock().has(id);
        if !has {
            return;
        }
        let stats = h.stats();
        if real_finished(h, &stats) && matches!(rq_state(&stats), RqState::Live | RqState::Paused) {
            self.snapshot_files(id, h);
        } else {
            self.forget_file_snapshot(id);
        }
    }

    pub(super) fn forget_file_snapshot(&self, id: &str) {
        let mut store = self.filehealth.lock();
        if store.remove(id) {
            if let Err(e) = store.save() {
                warn!("could not save the file snapshot: {e}");
            }
        }
    }

    pub(super) fn set_meta_health(&self, id: &str, tag: Option<&str>) {
        self.meta.lock().update(id, |m| {
            m.health = tag.map(str::to_string);
            if tag != Some(HEALTH_FILES_MISSING) {
                m.lost_files.clear();
                m.missing.clear();
            }
        });
        self.save_meta();
    }

    /// A scan's verdict, written only if it still describes the torrent. A Recheck or Pick a folder forgets
    /// the torrent and adds it back (a new handle) under the tick lock, then clears the tag; a verdict on the
    /// old handle would undo that. Holding the tick lock here, the handle is either still the one judged (no
    /// re-add has started) or a new one (the verdict is dropped). The tag must also be the one the scan read.
    /// Lock order: tick lock, then the session's handle lookup, then the meta lock; no file work.
    async fn set_health_if_current(
        &self,
        id: &str,
        judged: &Handle20,
        read: Option<&str>,
        tag: Option<&str>,
    ) -> bool {
        let _tick = self.tick_lock.lock().await;
        let same_handle = self.find(judged.info_hash()).is_some_and(|cur| Arc::ptr_eq(&cur, judged));
        if !same_handle {
            return false;
        }
        let mut written = false;
        self.meta.lock().update(id, |m| {
            if m.health.as_deref() != read {
                return;
            }
            m.health = tag.map(str::to_string);
            if tag != Some(HEALTH_FILES_MISSING) {
                m.lost_files.clear();
                m.missing.clear();
            }
            written = true;
        });
        drop(_tick);
        if written {
            self.save_meta();
        }
        written
    }

    /// The files found gone at engine start, while the torrent still waits for the user's choice.
    pub(super) fn lost_files(&self, id: &str) -> Vec<u32> {
        self.meta
            .lock()
            .get(id)
            .filter(|m| m.health.as_deref() == Some(HEALTH_FILES_MISSING))
            .map(|m| m.lost_files.clone())
            .unwrap_or_default()
    }

    /// `scan_file_health()`: looks at the files of every torrent and sets or clears
    /// `files_missing` and `files_changed`. Returns how many torrents changed. Scans never overlap.
    pub async fn scan_file_health(&self) -> usize {
        if self.scanning.swap(true, Ordering::SeqCst) {
            return 0;
        }
        let _reset = ScanReset(&self.scanning);
        let mut changed = 0;
        for h in self.handles() {
            if self.shutting_down.load(Ordering::SeqCst) {
                break;
            }
            let id = h.info_hash().as_string();
            if self.scan_one(&id, &h).await {
                changed += 1;
            }
        }
        changed
    }

    async fn scan_one(&self, id: &str, h: &Handle20) -> bool {
        if self.moves.lock().contains_key(id) {
            return false;
        }
        let health = match self.meta.lock().get(id) {
            Some(m) => m.health.clone(),
            None => return false,
        };
        // Storage and no-peers tags belong to other owners.
        if !scan_owns(health.as_deref()) {
            return false;
        }
        let stats = h.stats();
        let Some((probes, states)) = self.judge_files(id, h, &stats) else {
            return false;
        };
        for p in probes
            .iter()
            .filter(|p| p.included && !p.padding && p.on_disk == OnDisk::Absent)
        {
            if let Err(e) = h.close_file(p.index as usize) {
                warn!("could not close the handle of file {}: {e:#}", p.index);
            }
        }
        let found = rollup(&states);
        let missing: Vec<u32> = states
            .iter()
            .filter(|(_, s)| *s == FileState::Missing)
            .map(|(i, _)| *i)
            .collect();
        // Files this scan couldn't look at: a file counted as gone before stays counted only if it is one of these.
        let unknown: Vec<u32> = probes
            .iter()
            .filter(|p| p.included && !p.padding && p.on_disk == OnDisk::Unknown)
            .map(|p| p.index)
            .collect();
        match health_change(health.as_deref(), found) {
            HealthChange::Keep => {
                // Still missing: the count is what this scan found, so a file that went since the last scan joins it
                // and one that was put back leaves it.
                if health.as_deref() == Some(HEALTH_FILES_MISSING) && found == Some(HEALTH_FILES_MISSING) {
                    self.remember_missing(id, &missing, &unknown);
                }
                false
            }
            HealthChange::Set(tag) => {
                if !self.set_health_if_current(id, h, health.as_deref(), Some(tag)).await {
                    return false;
                }
                if tag == HEALTH_FILES_MISSING {
                    self.remember_missing(id, &missing, &unknown);
                }
                self.tick_soon().await;
                true
            }
            HealthChange::ClearChanged => {
                if !self.set_health_if_current(id, h, health.as_deref(), None).await {
                    return false;
                }
                self.tick_soon().await;
                true
            }
            HealthChange::ClearMissing => {
                // Every missing file is back. Check the torrent again, then let the planner resume it.
                let rechecked =
                    tokio::time::timeout(DELETE_TIMEOUT, self.recheck_async(id, h.info_hash(), h, None, None, false)).await;
                match rechecked {
                    Ok(Ok(())) => {
                        self.set_meta_health(id, None);
                        self.tick_soon().await;
                        true
                    }
                    _ => {
                        warn!("could not recheck {id} after its files came back");
                        false
                    }
                }
            }
        }
    }

    /// Counts files found gone while `files_missing` holds the torrent, so the snapshot can say how many ("2 files
    /// missing") for files deleted while Maglev was open too. Only the count (`missing`) is written, never
    /// `lost_files`, and only while the tag still holds: a Recheck that cleared it must not get the count back.
    /// `unknown` are the files the scan couldn't look at (see `refresh_missing`).
    pub(super) fn remember_missing(&self, id: &str, missing: &[u32], unknown: &[u32]) {
        let mut changed = false;
        self.meta.lock().update(id, |m| {
            changed = refresh_missing(m, missing, unknown);
        });
        if changed {
            self.save_meta();
        }
    }

    /// `nativeScanFileHealth`: one scan now (Kotlin calls it when the app comes to the front).
    pub fn scan_file_health_now(&self) -> Result<ScanResult, EngineError> {
        let changed = self.run(DELETE_TIMEOUT, self.scan_file_health())?;
        Ok(ScanResult { changed })
    }

    /// `nativeFileHealth`: the state of every included file. A torrent that can't be judged right now
    /// (checking, nothing downloaded yet, folder not readable) reports every file `ok`.
    pub fn file_health(&self, id: &str) -> Result<FileHealthReport, EngineError> {
        let (id, hash) = Self::parse_id(id)?;
        let h = self.find(hash).ok_or_else(EngineError::not_found)?;
        if self.moves.lock().contains_key(&id) {
            return Err(EngineError::new(
                ErrorCode::InvalidState,
                "This torrent is moving. Wait for the move to finish.",
            ));
        }
        let stats = h.stats();
        let states: Vec<(u32, FileState)> = match self.judge_files(&id, &h, &stats) {
            Some((_, states)) => states,
            None => self
                .probe_files(&h, &stats)
                .iter()
                .filter(|p| p.included && !p.padding)
                .map(|p| (p.index, FileState::Ok))
                .collect(),
        };
        Ok(FileHealthReport {
            files: states
                .into_iter()
                .map(|(index, state)| FileHealthEntry { index, state })
                .collect(),
        })
    }

    /// `nativeSetHealth`: `tag` is a health tag, or `""` to clear it.
    /// Clearing `storage_full` goes through the resume admission like a Resume: without room for this torrent and the
    /// other writers on its volume the tag stays and the answer says `held`. Kotlin's free-space poll asks only for
    /// torrents that fit together; this check, under the admission lock, is what makes that hold when a resume or
    /// another clear lands between its reading and this call.
    pub fn set_health(self: &Arc<Self>, id: &str, tag: &str) -> Result<Admitted, EngineError> {
        let (id, hash) = Self::parse_id(id)?;
        // A moving torrent is paused by the move and its files are being copied. Clearing a full disk
        // here would restart it in the middle of the copy (the copy frees space on the source).
        self.reject_if_moving(&id)?;
        let tag = tag.trim();
        if !tag.is_empty() && !is_health_tag(tag) {
            return Err(EngineError::new(
                ErrorCode::InvalidArgument,
                "That isn't a known health state",
            ));
        }
        let h = self.find(hash);
        {
            let mut meta = self.meta.lock();
            if !meta.contains(&id) {
                match &h {
                    Some(hh) => meta.insert(&id, default_meta(hh, now_secs())),
                    None => return Err(EngineError::not_found()),
                }
            }
        }
        // Clearing a full disk restarts a torrent in librqbit's error state. Hold the tick lock from
        // clearing the tag until that restart: a tick in between still sees the disk-full error and
        // tags the torrent storage_full again, and the restart would be undone.
        let restart_lock = match &h {
            Some(hh) if tag.is_empty() && rq_state(&hh.stats()) == RqState::Error => {
                Some(self.run(OP_TIMEOUT, self.tick_lock.lock())?)
            }
            _ => None,
        };
        if restart_lock.is_some() {
            self.reject_if_moving(&id)?;
        }
        let clearing_full = tag.is_empty()
            && self.meta.lock().get(&id).is_some_and(|m| m.health.as_deref() == Some(HEALTH_STORAGE_FULL));
        let admission = clearing_full.then(|| self.downloads.admission());
        if clearing_full {
            if let Some(hh) = &h {
                let room = self.torrent_resume_room(&id, hh);
                if room.held {
                    return Ok(room);
                }
            }
        }
        let previous: Option<String> = self
            .meta
            .lock()
            .update(&id, |m| {
                let before = m.health.take();
                m.health = if tag.is_empty() { None } else { Some(tag.to_string()) };
                // The room is back: whatever error the hold sat on must not keep the planner off the torrent now,
                // or it would never start again. One that still applies comes back when it runs.
                if tag.is_empty() && before.as_deref() == Some(HEALTH_STORAGE_FULL) {
                    m.last_error = None;
                }
                // Keep trying (and any health change) starts the stall clock over.
                m.stalled_since_ms = None;
                before
            })
            .flatten();
        drop(admission);

        if tag.is_empty() {
            match previous.as_deref() {
                Some(HEALTH_FILES_MISSING) | Some(HEALTH_STORAGE_UNAVAILABLE) => {
                    // The files_missing check runs before the torrent may resume: if files are still
                    // gone the torrent stays stopped, now under the files_missing tag.
                    if let Some(hh) = &h {
                        let gone = self.missing_files_now(&id, hh);
                        if !gone.is_empty() {
                            self.meta.lock().update(&id, |m| {
                                m.health = Some(HEALTH_FILES_MISSING.to_string());
                                grow_missing(m, &gone);
                            });
                        }
                    }
                }
                Some(HEALTH_NO_PEERS) => self.restart_lookup(&id),
                Some(HEALTH_STORAGE_FULL) => {
                    if let Some(hh) = &h {
                        self.restart_after_disk_full(&id, hh)?;
                    }
                }
                _ => {}
            }
        } else if tag == HEALTH_NO_PEERS {
            if let Some(t) = self.pending_tasks.lock().remove(&id) {
                t.abort();
            }
        }
        self.save_meta();
        // tick_soon takes the tick lock itself.
        drop(restart_lock);
        let _ = self.run(OP_TIMEOUT, self.tick_soon());
        Ok(Admitted::GO)
    }

    /// `nativeReleaseToHealth`: hands a user-paused torrent with a storage health tag (SD card gone, disk full)
    /// back to that tag without starting it. Storage coming back then starts it by itself, as if the user had
    /// never paused it. A plain resume can't do this: it refuses while the card is gone, and it treats a full
    /// disk as freed. Any other torrent is left as it is. The value says whether the torrent was handed back.
    pub fn release_to_health(&self, id: &str) -> Result<bool, EngineError> {
        let (id, _) = Self::parse_id(id)?;
        let released = self
            .meta
            .lock()
            .update(&id, |m| {
                let storage = matches!(
                    m.health.as_deref(),
                    Some(HEALTH_STORAGE_FULL) | Some(HEALTH_STORAGE_UNAVAILABLE)
                );
                if storage && m.paused_by.as_deref() == Some(PAUSED_BY_USER) {
                    m.paused_by = m.health.clone();
                    m.queued = false;
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
        if released {
            self.save_meta();
            let _ = self.run(OP_TIMEOUT, self.tick_soon());
        }
        Ok(released)
    }

    /// Starts a magnet's metadata lookup again with a fresh ten minute clock.
    fn restart_lookup(self: &Arc<Self>, id: &str) {
        let pending = self
            .meta
            .lock()
            .update(id, |m| {
                m.resolving_since_ms = Some(now_ms());
                if let Some(p) = m.pending.as_mut() {
                    p.error = None;
                }
                m.pending.clone()
            })
            .flatten();
        if let Some(p) = pending {
            let running = self.pending_tasks.lock().contains_key(id);
            if !running {
                self.spawn_pending(id.to_string(), p);
            }
        }
    }

    /// A torrent that librqbit stopped with a write error needs a restart once the space is back.
    /// A user-paused or seed-limit stopped one stays as it is until the user resumes it.
    fn restart_after_disk_full(&self, id: &str, h: &Handle20) -> Result<(), EngineError> {
        // A torrent the user paused, or a finished one stopped by a seed limit or "Stop when done", stays as it is:
        // restarting it would download or share against the user's choice.
        let held = self
            .meta
            .lock()
            .get(id)
            .map(|m| matches!(m.paused_by.as_deref(), Some(PAUSED_BY_USER) | Some(PAUSED_BY_SEED_LIMIT)))
            .unwrap_or(false);
        // A move owns the torrent until it ends; the move's re-add starts it again.
        let moving = self.moves.lock().contains_key(id);
        if rq_state(&h.stats()) != RqState::Error || held || moving {
            return Ok(());
        }
        let restarted = self.run(OP_TIMEOUT, async {
            let r = self.session.unpause(h).await;
            if r.is_ok() {
                self.repause_if_held(id, h).await;
            }
            r
        })?;
        if let Err(e) = restarted {
            let (code, message) = classify_runtime_error(&format!("{e:#}"));
            warn!("could not restart {id} after the disk had space again: {e:#}");
            self.meta.lock().update(id, |m| {
                if code == ErrorCode::DiskFull {
                    m.health = Some(HEALTH_STORAGE_FULL.to_string());
                } else {
                    m.last_error = Some(ErrorInfo { code, message });
                }
            });
        }
        Ok(())
    }
}
