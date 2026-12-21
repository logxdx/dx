//! Pause, resume, recheck, delete, the included files and their priorities.

use super::*;
pub use crate::http_dl::rules::Admitted;
use crate::http_dl::driver::need_on_volume;

impl MaglevEngine {
    // ---- user actions ---------------------------------------------------------------------------

    pub fn pause(&self, id: &str) -> Result<(), EngineError> {
        let (id, hash) = Self::parse_id(id)?;
        self.reject_if_moving(&id)?;
        let h = self.find(hash);
        {
            let mut meta = self.meta.lock();
            if let Some(hh) = &h {
                if !meta.contains(&id) {
                    meta.insert(&id, default_meta(hh, now_secs()));
                }
            }
            let found = meta
                .update(&id, |m| {
                    // A torrent held for the user's folder choice is already stopped, and its tag is what
                    // lets Pick a folder start it. Marking it user-paused would leave it stopped after that.
                    let held = m.health.as_deref() == Some(HEALTH_FILES_FOREIGN) && m.pending.is_some();
                    if !held {
                        m.paused_by = Some(PAUSED_BY_USER.to_string());
                    }
                    m.queued = false;
                    // A pause by the user ends "Resume anyway".
                    m.allowed_anyway = false;
                    m.allowed_anyway_seeding = false;
                    m.user_gen = m.user_gen.wrapping_add(1);
                })
                .is_some();
            if !found {
                return Err(EngineError::not_found());
            }
        }
        self.save_meta();
        if let Some(h) = h {
            self.run(OP_TIMEOUT, self.ensure_paused(&h))?;
        }
        Ok(())
    }

    pub fn resume(&self, id: &str) -> Result<Admitted, EngineError> {
        self.resume_with(id, false)
    }

    /// "Resume anyway": resume, and exempt the torrent from the rule tags until it finishes,
    /// is removed or the user pauses it.
    pub fn resume_anyway(&self, id: &str) -> Result<Admitted, EngineError> {
        self.resume_with(id, true)
    }

    fn resume_with(&self, id: &str, allow: bool) -> Result<Admitted, EngineError> {
        let (id, hash) = Self::parse_id(id)?;
        self.reject_if_moving(&id)?;
        let h = self.find(hash);
        // A torrent in librqbit's error state is restarted below. Hold the tick lock from clearing
        // its health until the restart: a tick in between still sees the disk-full error, tags it
        // storage_full again and then pauses it, so the user would have to resume twice.
        let restart_lock = match &h {
            Some(hh) if rq_state(&hh.stats()) == RqState::Error => {
                Some(self.run(OP_TIMEOUT, self.tick_lock.lock())?)
            }
            _ => None,
        };
        if restart_lock.is_some() {
            self.reject_if_moving(&id)?;
        }
        // A health tag keeps a torrent stopped. Resume does not override it, except a
        // full disk: it goes below once the room check passes, and a new write error puts the tag back.
        let health = self.meta.lock().get(&id).and_then(|m| m.health.clone());
        match health.as_deref() {
            None => {}
            Some(HEALTH_STORAGE_FULL) => {}
            Some(HEALTH_FILES_MISSING) => {
                return Err(EngineError::new(
                    ErrorCode::FilesMissing,
                    "Some files are missing. Choose what to do with them first.",
                ))
            }
            Some(HEALTH_FILES_CHANGED) => {
                return Err(EngineError::new(
                    ErrorCode::Unsupported,
                    "Files were changed after downloading. Recheck them first.",
                ))
            }
            Some(HEALTH_FILES_FOREIGN) => {
                return Err(EngineError::new(
                    ErrorCode::Unsupported,
                    "Files from an earlier install are in this folder. Choose a folder first.",
                ))
            }
            Some(HEALTH_FILES_MISMATCH) => {
                return Err(EngineError::new(
                    ErrorCode::Unsupported,
                    "Some files here are different. Choose what to do with them first.",
                ))
            }
            Some(HEALTH_STORAGE_UNAVAILABLE) => {
                return Err(EngineError::new(
                    ErrorCode::Unsupported,
                    "The SD card isn't there.",
                ))
            }
            Some(_) => {
                return Err(EngineError::new(
                    ErrorCode::Unsupported,
                    "No one is sharing this yet. Tap Keep trying.",
                ))
            }
        }
        if let Some(hh) = &h {
            let gone = self.missing_files_now(&id, hh);
            if !gone.is_empty() {
                // Needs your choice: stopped, nothing made again, until the user picks what to do.
                self.meta.lock().update(&id, |m| {
                    m.health = Some(HEALTH_FILES_MISSING.to_string());
                    grow_missing(m, &gone);
                    m.queued = false;
                });
                self.save_meta();
                return Err(EngineError::new(
                    ErrorCode::FilesMissing,
                    "Some downloaded files are missing. Recheck to download them again.",
                ));
            }
        }
        // Read before the metadata lock: the two locks are never held one inside the other.
        let sched = self.config.lock().scheduler();
        let stop_globally = sched.stop_when_done;
        // Resume admission: what the torrent still has to write, with what the other transfers on its volume will write on
        // their own, must leave the storage guard's reserve free. The check and the meta change it allows are one step
        // under the admission lock, so another resume or the free-space poll can't pass against the same reading.
        let admission = self.downloads.admission();
        let room = h.as_ref().map(|hh| self.torrent_resume_room(&id, hh)).unwrap_or(Admitted::GO);
        {
            let mut meta = self.meta.lock();
            if let Some(hh) = &h {
                if !meta.contains(&id) {
                    meta.insert(&id, default_meta(hh, now_secs()));
                }
            }
            let stats = h.as_ref().map(|hh| hh.stats());
            let finished_now = match (&h, &stats) {
                (Some(hh), Some(s)) => real_finished(hh, s),
                _ => false,
            };
            let found = meta
                .update(&id, |m| {
                    m.last_error = None;
                    m.user_gen = m.user_gen.wrapping_add(1);
                    // "Stop when done" on a finished torrent: Resume has nothing left to download, and sharing is
                    // what the user turned off. It stays the finished stop (COMPLETED), and nothing is waived, so
                    // turning the switch off later still lets a Resume share.
                    if finished_now && stops_when_done(m.stop_when_done, stop_globally) {
                        m.paused_by = Some(PAUSED_BY_SEED_LIMIT.to_string());
                        m.queued = false;
                        return;
                    }
                    if allow {
                        m.allowed_anyway = true;
                        m.allowed_anyway_seeding = finished_now;
                    }
                    if room.held {
                        hold_for_room(m);
                        return;
                    }
                    if m.health.as_deref() == Some(HEALTH_STORAGE_FULL) {
                        m.health = None;
                    }
                    // The waiver is for sharing past a limit; a torrent with something left to download has not
                    // reached one, so its limits stay in force for when it finishes. The same `seed_limit` tag is
                    // also "Stop when done", which stops a torrent at its finish whatever it has shared, and the code
                    // cannot tell the two stops apart: the waiver applies only if the ratio or time limit in
                    // Settings is reached at the moment of Resume.
                    if m.paused_by.as_deref() == Some(PAUSED_BY_SEED_LIMIT) && finished_now {
                        let (progress, up_now) = stats.as_ref().map(|s| (s.progress_bytes, s.uploaded_bytes)).unwrap_or((0, 0));
                        let (uploaded, _, _) = uploaded_total(m.uploaded_base, m.last_uploaded_seen, up_now);
                        let ratio = if progress == 0 { 0.0 } else { uploaded as f64 / progress as f64 };
                        if ratio_or_time_limit_reached(ratio, (m.seeding_ms / 1000) as i64, &sched) {
                            m.limits_waived = true;
                        }
                    }
                    m.paused_by = None;
                    // Released into the queue; the planner decides whether it starts now.
                    m.queued = true;
                })
                .is_some();
            if !found {
                return Err(EngineError::not_found());
            }
        }
        drop(admission);
        self.save_meta();
        if room.held {
            // Held, not started: no restart, nothing written. Kotlin's free-space poll clears the tag once the room is
            // back (StorageHealth.hasRoom, the same rule) and the planner starts it then.
            drop(restart_lock);
            if let Some(hh) = &h {
                self.run(OP_TIMEOUT, self.ensure_paused(hh))?;
            }
            let _ = self.run(OP_TIMEOUT, self.tick_soon());
            return Ok(room);
        }
        if let Some(h) = h {
            self.run(OP_TIMEOUT, async {
                // A torrent in librqbit's error state needs a restart before the planner can see it as paused.
                let stats = h.stats();
                if rq_state(&stats) == RqState::Error {
                    if let Err(e) = self.session.unpause(&h).await {
                        let (code, message) = classify_runtime_error(&format!("{e:#}"));
                        return Err(EngineError::new(code, message));
                    }
                    self.repause_if_held(&id, &h).await;
                }
                Ok(())
            })??;
            // tick_soon takes the tick lock itself.
            drop(restart_lock);
            self.run(OP_TIMEOUT, self.tick_soon())?;
        }
        Ok(Admitted::GO)
    }

    /// Resume admission for a torrent (`rules::resume_room`): the bytes its included files still need, plus what the
    /// transfers writing on its volume now or next still need (`torrent_writer_rows`, `Downloads::writer_rows`), must
    /// leave the storage guard's reserve free on its folder's volume (the smaller of it and the SAF target in staging
    /// mode), with the guard's release level while the guard's `storage_full` tag holds. Skipped only when the meta
    /// has no `paused_by` and no Storage full hold: nobody stopped that torrent, so the planner starts it whatever this
    /// resume does. Not on librqbit's state: a torrent the tick is pausing for a rule still runs for a moment, and its
    /// resume must be checked like any other. A finished torrent writes nothing. The caller holds the admission lock.
    pub(super) fn torrent_resume_room(&self, id: &str, h: &Handle20) -> Admitted {
        let stopped = self
            .meta
            .lock()
            .get(id)
            .map(|m| m.paused_by.is_some() || m.health.as_deref() == Some(HEALTH_STORAGE_FULL))
            .unwrap_or(false);
        if !stopped {
            return Admitted::GO;
        }
        let stats = h.stats();
        if real_finished(h, &stats) {
            return Admitted::GO;
        }
        let need = torrent_remaining(h, &stats);
        let folder = h.output_folder().to_path_buf();
        let others = need_on_volume(&self.torrent_writer_rows(Some(id)), &folder)
            .saturating_add(need_on_volume(&self.downloads.writer_rows(None), &folder));
        let guard = self.blocked.lock().iter().any(|t| t == crate::scheduler::TAG_STORAGE_FULL);
        crate::http_dl::rules::resume_room(Some(need), 0, others, self.downloads.admission_space(&folder), guard)
    }

    /// The torrents that will write soon, as `(folder, bytes still to write)`, leaving out `exclude`: the unfinished
    /// ones in a download slot or next in line for one, in the planner's order (`added_at`, then id) and up to
    /// `max_active_downloads` (`scheduler::download_slots`). A torrent is in that line when nobody stopped it (running
    /// or queued), the storage guard paused it (`paused_by` storage_full with no health tag): the guard lets it go
    /// at the same free space a resume is checked against, and the planner then starts it without a check, or the
    /// engine's startup hold paused it: it was running when the app closed, and the hold's lift puts it back with no
    /// check (a link download's rule lift in the same pass is checked before the tick plans that). Left out:
    /// one you paused, one a health tag holds (Storage full from a resume or a full disk, missing or changed files,
    /// no peers after the stall clock gave up), one in an error, and one held by another rule (Wi-Fi only, a schedule,
    /// battery): those write nothing until a resume, a check or a rule that may never clear lets them, and counting
    /// them would hold every resume on the volume back for as long as they wait. Also left out, as the tick leaves
    /// them out of the plan: one whose files are moving, one whose check of files already on disk hasn't ended (a
    /// non-empty `gate`) and one with no file ticked. Taking a slot here for one of those would push a real writer
    /// past `max_active_downloads` and out of the count. One that starts later on its own is the storage guard's to
    /// catch. Stats are read only until the slots are full.
    pub(crate) fn torrent_writer_rows(&self, exclude: Option<&str>) -> Vec<(PathBuf, u64)> {
        let max = self.config.lock().scheduler().max_active_downloads;
        let handles = self.handles();
        let moving: HashSet<String> = self.moves.lock().keys().cloned().collect();
        let mut line: Vec<(i64, String, Handle20)> = {
            let meta = self.meta.lock();
            handles
                .into_iter()
                .filter_map(|h| {
                    let id = h.info_hash().as_string();
                    if Some(id.as_str()) == exclude {
                        return None;
                    }
                    let planned = !moving.contains(&id) && !nothing_selected(&h);
                    let added_at = writer_line_key(meta.get(&id), planned)?;
                    Some((added_at, id, h))
                })
                .collect()
        };
        line.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
        crate::scheduler::download_slots(line, max, |(_, _, h)| {
            let stats = h.stats();
            if real_finished(h, &stats) || rq_state(&stats) == RqState::Error {
                None
            } else {
                Some((h.output_folder().to_path_buf(), torrent_remaining(h, &stats)))
            }
        })
    }

    /// Adds a torrent back (paused, reusing the files on disk) after a forget, and gives the new handle
    /// the saved download order and speed limits. Shared by Recheck and Move. The caller holds the tick lock.
    pub(super) async fn readd_at(
        &self,
        id: &str,
        bytes: Bytes,
        only_files: Option<Vec<usize>>,
        folder: String,
    ) -> Result<(), EngineError> {
        let opts = AddTorrentOptions {
            paused: true,
            overwrite: true,
            only_files,
            output_folder: Some(folder),
            // The file's own `url-list`, filtered like at the first add instead of merged back in as it is.
            web_seeds: Some(super::add::web_seeds_for(&[], &bytes)),
            replace_web_seeds: true,
            ..Default::default()
        };
        match self
            .session
            .add_torrent(AddTorrent::from_bytes(bytes), Some(opts))
            .await
        {
            Ok(AddTorrentResponse::Added(_, new_handle)) => {
                // The re-added torrent is a new handle; give it its saved settings back.
                self.apply_saved_order(id, &new_handle);
                self.apply_saved_limits(id, &new_handle);
                self.apply_no_seed(id, &new_handle);
                self.apply_saved_trackers(id, &new_handle);
                Ok(())
            }
            Ok(_) => Ok(()),
            Err(e) => Err(classify_add_error(&format!("{e:#}"))),
        }
    }

    /// User actions are refused while a torrent's files are moving.
    ///
    /// A move holds the tick lock only to pause the torrent and to swap it to the new folder; the copy in
    /// between runs without it. So a caller that takes the tick lock and then touches a torrent's handle must
    /// call this again after the lock is taken: a check made before the wait can be stale by then, and an
    /// unpause or re-add during the copy would start the torrent writing to files that are being moved.
    pub(super) fn reject_if_moving(&self, id: &str) -> Result<(), EngineError> {
        if self.moves.lock().contains_key(id) {
            return Err(EngineError::new(
                ErrorCode::Unsupported,
                "This torrent is moving. Wait for the move to finish.",
            ));
        }
        Ok(())
    }

    /// A governance pass for callers that just changed something.
    pub(super) async fn tick_soon(&self) {
        self.tick().await;
    }

    /// `nativeRecheck`. `user` is true for the Recheck the user tapped, false for Kotlin's own check after it read
    /// a folder's files into staging: only the user's answers missing files and lets a held torrent go.
    pub fn recheck(&self, id: &str, user: bool) -> Result<(), EngineError> {
        let (id, hash) = Self::parse_id(id)?;
        self.reject_if_moving(&id)?;
        let h = self.find(hash).ok_or_else(EngineError::not_found)?;
        self.run(DELETE_TIMEOUT, self.recheck_async(&id, hash, &h, None, None, user))??;
        let _ = self.run(OP_TIMEOUT, self.tick_soon());
        Ok(())
    }

    /// Forget the torrent and add it back (paused, reusing the files on disk), so librqbit checks every
    /// piece again. `folder` re-points the torrent at another output folder (the "Pick folder" fix);
    /// `None` keeps the current one. The file snapshot is dropped: a new one is taken when
    /// the torrent finishes again. `asked` is true only for a Recheck the user tapped: on a torrent that
    /// `files_missing` holds, the tag and the pause it left go as it is added back (`start_missing_recheck`), so the
    /// missing files download as the Recheck row promises. A pause by the user stays.
    pub(super) async fn recheck_async(
        &self,
        id: &str,
        hash: Id20,
        h: &Handle20,
        folder: Option<String>,
        only_files_override: Option<Vec<usize>>,
        asked: bool,
    ) -> Result<(), EngineError> {
        let bytes = h
            .with_metadata(|m| m.torrent_bytes.clone())
            .map_err(|_| EngineError::internal("This torrent has no info to check yet"))?;
        let only_files = only_files_override.or_else(|| h.only_files());
        let picked = folder.is_some();
        let folder = folder.unwrap_or_else(|| h.output_folder().to_string_lossy().into_owned());
        // The add below sets every included file to the torrent's length before checking a piece, so a longer
        // file of the same name would lose its end. Refused before the torrent is forgotten, so it stays as it was.
        let included: Vec<(String, u64)> = h
            .with_metadata(|md| {
                md.file_infos
                    .iter()
                    .enumerate()
                    .filter(|(i, fi)| !fi.attrs.padding && only_files.as_ref().is_none_or(|o| o.contains(i)))
                    .map(|(_, fi)| (fi.relative_filename.to_string_lossy().into_owned(), fi.len))
                    .collect()
            })
            .unwrap_or_default();
        if longer_file_in(Path::new(&folder), &included) {
            return Err(if picked {
                longer_folder_error()
            } else {
                EngineError::new(
                    ErrorCode::Permission,
                    "A file in this torrent's folder is bigger than the torrent's file of the same name. Maglev left it alone.",
                )
            });
        }
        let added = {
            // Holding the tick lock keeps the governance pass (and its stale-entry sweep) away from
            // this torrent between the delete and the re-add, so its Maglev metadata survives.
            let _tick = self.tick_lock.lock().await;
            self.reject_if_moving(id)?;
            self.session
                .delete(TorrentIdOrHash::Hash(hash), false)
                .await
                .map_err(|e| {
                    let (code, message) = classify_runtime_error(&format!("{e:#}"));
                    EngineError::new(code, message)
                })?;
            let added = self.readd_at(id, bytes, only_files, folder).await;
            // added_at, paused_by, uploaded totals and seeding time are kept; only error state resets.
            let readded = added.is_ok();
            self.meta.lock().update(id, |m| {
                m.last_error = None;
                m.max_progress_bytes = 0;
                if asked && readded {
                    start_missing_recheck(m);
                }
                m.queued = m.paused_by.is_none();
            });
            added
        };
        // Saved before the wait for the check below (up to `RECHECK_SETTLE`): Android closing Maglev during it must not
        // bring the old tag and count back on the next start.
        self.save_meta();
        self.forget_file_snapshot(id);
        if added.is_ok() {
            self.settle_after_check(id, hash).await;
        }
        self.save_meta();
        added
    }

    /// The end of a Recheck. The health tag still holds the torrent paused, so the planner
    /// cannot start it yet. Wait for librqbit to check every piece; when they are all valid take the file
    /// snapshot now, then clear the health tag and the pause it left behind. If the check takes longer than
    /// `RECHECK_SETTLE` the callers clear the tag as before, and the tick takes the snapshot once the
    /// torrent has finished.
    async fn settle_after_check(&self, id: &str, hash: Id20) {
        let Some(h) = self.find(hash) else { return };
        match tokio::time::timeout(RECHECK_SETTLE, h.wait_until_initialized()).await {
            Ok(Ok(())) => {}
            _ => return,
        }
        let stats = h.stats();
        if !matches!(rq_state(&stats), RqState::Live | RqState::Paused) {
            return;
        }
        let finished = real_finished(&h, &stats);
        if finished {
            self.snapshot_files(id, &h);
        }
        self.meta.lock().update(id, |m| {
            settle_recheck(m, finished);
        });
    }

    pub fn delete(&self, id: &str, delete_files: bool) -> Result<(), EngineError> {
        let (id, hash) = Self::parse_id(id)?;
        self.reject_if_moving(&id)?;
        if let Some(t) = self.pending_tasks.lock().remove(&id) {
            t.abort();
        }
        let had_handle = self.find(hash).is_some();
        if had_handle {
            self.run(DELETE_TIMEOUT, async {
                self.session
                    .delete(TorrentIdOrHash::Hash(hash), delete_files)
                    .await
                    .map_err(|e| {
                        let raw = format!("{e:#}");
                        if raw.contains("could not delete files") {
                            EngineError::new(
                                ErrorCode::Permission,
                                "The torrent was removed, but some files couldn't be deleted",
                            )
                        } else {
                            let (code, message) = classify_runtime_error(&raw);
                            EngineError::new(code, message)
                        }
                    })
            })??;
        }
        let in_meta = self.meta.lock().remove(&id).is_some();
        let _ = std::fs::remove_file(held_torrent_path(&self.session_dir, &id));
        self.forget_take_over(&id);
        self.forget_priorities(&id);
        self.forget_limits(&id);
        self.forget_trackers(&id);
        self.forget_file_snapshot(&id);
        self.reannounce_limiter.lock().release(&id);
        self.peer_cache.lock().retain(|k, _| !k.starts_with(&format!("{id}|")));
        self.save_meta();
        if !had_handle && !in_meta {
            return Err(EngineError::not_found());
        }
        Ok(())
    }

    pub fn set_included_files(self: &Arc<Self>, id: &str, indices_json: &str) -> Result<(), EngineError> {
        let (id, hash) = Self::parse_id(id)?;
        self.reject_if_moving(&id)?;
        let h = self.find(hash).ok_or_else(EngineError::not_found)?;
        let indices: Vec<u32> = serde_json::from_str(indices_json)
            .map_err(|_| EngineError::internal("The file selection couldn't be read"))?;
        let set: HashSet<usize> = indices.into_iter().map(|i| i as usize).collect();
        let was_finished = h.stats().finished;
        self.run(OP_TIMEOUT, async {
            self.session.update_only_files(&h, &set).await.map_err(|e| {
                let raw = format!("{e:#}");
                if raw.contains("invalid value") {
                    EngineError::new(ErrorCode::NotFound, "One of those files isn't in the torrent")
                } else {
                    EngineError::internal("Couldn't change the file selection right now. Try again in a moment.")
                }
            })
        })??;
        let _ = self.run(OP_TIMEOUT, self.tick_soon());
        self.reannounce_if_reopened(&id, &h, was_finished);
        Ok(())
    }

    // ---- file priority ----------------------------------------------------------------------------

    /// Saves the `first` files of a torrent to the sidecar.
    pub(super) fn remember_first_files(&self, id: &str, first: Vec<u32>) {
        let mut store = self.priorities.lock();
        store.set(id, first);
        if let Err(e) = store.save() {
            warn!("could not save file priorities: {e}");
        }
    }

    fn forget_priorities(&self, id: &str) {
        let mut store = self.priorities.lock();
        if store.remove(id) {
            if let Err(e) = store.save() {
                warn!("could not save file priorities: {e}");
            }
        }
    }

    /// Gives a handle the download order saved for `id`, if there is one.
    fn apply_saved_order(&self, id: &str, h: &Handle20) {
        let first: Option<Vec<u32>> = self.priorities.lock().get(id).map(|f| f.to_vec());
        let Some(first) = first else { return };
        let file_count = h.with_metadata(|m| m.file_infos.len()).unwrap_or(0);
        if file_count > 0 {
            h.set_file_priority_order(order_from_first(&first, file_count));
        }
    }

    /// Run once at start: torrents that librqbit restored get their saved order.
    pub(super) fn restore_priorities(&self) {
        for h in self.handles() {
            let id = h.info_hash().as_string();
            self.apply_saved_order(&id, &h);
        }
    }

    /// `nativeSetFilePriorities`: the include set and the download order change together.
    pub fn set_file_priorities(self: &Arc<Self>, id: &str, json: &str) -> Result<(), EngineError> {
        let (id, hash) = Self::parse_id(id)?;
        self.reject_if_moving(&id)?;
        let h = self.find(hash).ok_or_else(EngineError::not_found)?;
        let entries = parse_priorities(json)?;
        let (valid, file_count): (Vec<usize>, usize) = h
            .with_metadata(|m| {
                (
                    m.file_infos
                        .iter()
                        .enumerate()
                        .filter(|(_, fi)| !fi.attrs.padding)
                        .map(|(i, _)| i)
                        .collect::<Vec<usize>>(),
                    m.file_infos.len(),
                )
            })
            .map_err(|_| EngineError::not_found())?;
        // Nothing is changed until the whole list has been checked.
        let plan = plan_priorities(&entries, &valid, file_count)?;

        let current = h.only_files();
        let was_finished = h.stats().finished;
        if include_set_changed(current.as_deref(), &valid, &plan.included) {
            self.run(OP_TIMEOUT, async {
                self.session
                    .update_only_files(&h, &plan.included)
                    .await
                    .map_err(|e| {
                        let raw = format!("{e:#}");
                        if raw.contains("invalid value") {
                            EngineError::new(
                                ErrorCode::InvalidSource,
                                "One of those files isn't in the torrent",
                            )
                        } else {
                            EngineError::internal(
                                "Couldn't change the file selection right now. Try again in a moment.",
                            )
                        }
                    })
            })??;
        }
        // Only reached when the include set is in place, so the two never disagree.
        h.set_file_priority_order(plan.order);
        self.remember_first_files(&id, plan.first);
        let _ = self.run(OP_TIMEOUT, self.tick_soon());
        self.reannounce_if_reopened(&id, &h, was_finished);
        Ok(())
    }

    // ---- remove a file's data -----------------------------------------------------------------------

    /// `nativeRemoveFiles`: the files stop downloading, their data is deleted
    /// from disk and the pieces that overlap them lose their have bits. Returns the verified bytes freed.
    ///
    /// librqbit can only rewrite the chunk tracker and delete files safely while the torrent is paused, so a
    /// live torrent is paused first and started again afterwards. The tick lock is held for the whole round
    /// trip, as in `reannounce`, so the governance pass never sees the torrent paused. `paused_by`, `queued`
    /// and `added_at` are not touched. A torrent that is checking or in error is refused with `UNSUPPORTED`.
    pub fn remove_files(&self, id: &str, indices_json: &str) -> Result<serde_json::Value, EngineError> {
        let (id, hash) = Self::parse_id(id)?;
        self.reject_if_moving(&id)?;
        let h = self.find(hash).ok_or_else(EngineError::not_found)?;
        let indices: Vec<u32> = serde_json::from_str(indices_json)
            .map_err(|_| EngineError::new(ErrorCode::InvalidSource, "The file choices couldn't be read"))?;
        let (valid, file_count): (Vec<usize>, usize) = h
            .with_metadata(|m| {
                (
                    m.file_infos
                        .iter()
                        .enumerate()
                        .filter(|(_, fi)| !fi.attrs.padding)
                        .map(|(i, _)| i)
                        .collect::<Vec<usize>>(),
                    m.file_infos.len(),
                )
            })
            .map_err(|_| EngineError::not_found())?;
        // Nothing is changed until the whole request has been checked.
        let remove = plan_removal(&indices, &valid)?;
        // What the files take on disk now. A skipped file can hold preallocated bytes that no verified
        // piece accounts for, and "Freed" should count them.
        let folder = h.output_folder().to_path_buf();
        let on_disk: u64 = h
            .with_metadata(|md| {
                remove
                    .iter()
                    .filter_map(|i| md.file_infos.get(*i))
                    .map(|fi| match stat_path(&folder.join(&fi.relative_filename)) {
                        OnDisk::Present(s) => s.size,
                        _ => 0,
                    })
                    .sum::<u64>()
            })
            .unwrap_or(0);

        let busy = || {
            EngineError::new(
                ErrorCode::Unsupported,
                "Wait until the torrent has been checked, then remove files",
            )
        };
        let freed = self.run(DELETE_TIMEOUT, async {
            let _tick = self.tick_lock.lock().await;
            // The state may have changed while this call waited for the lock.
            self.reject_if_moving(&id)?;
            let was_live = match h.stats().state {
                TorrentStatsState::Live => true,
                TorrentStatsState::Paused => false,
                _ => return Err(busy()),
            };
            if was_live {
                // librqbit restarts its upload counter when a torrent goes live again.
                // Fold what it has counted so far into the saved total first.
                let uploaded_now = h.stats().uploaded_bytes;
                self.meta.lock().update(&id, |m| {
                    let (_, base, last) =
                        uploaded_total(m.uploaded_base, m.last_uploaded_seen, uploaded_now);
                    m.uploaded_base = base;
                    m.last_uploaded_seen = last;
                });
                self.session.pause(&h).await.map_err(|e| {
                    let (code, message) = classify_runtime_error(&format!("{e:#}"));
                    EngineError::new(code, message)
                })?;
            }
            let removed = self.session.remove_files_data(&h, &remove).await;
            // A torrent left with nothing selected has nothing to download: it stays paused, and the planner
            // leaves it alone until a file is ticked again.
            if was_live && !nothing_selected(&h) {
                if let Err(e) = self.session.unpause(&h).await {
                    warn!("remove_files could not restart the torrent: {e:#}");
                    // Leave it for the planner to start again instead of stuck paused.
                    self.meta.lock().update(&id, |m| {
                        if m.paused_by.is_none() {
                            m.queued = true;
                        }
                    });
                } else {
                    self.repause_if_held(&id, &h).await;
                }
            }
            removed.map_err(|e| {
                let raw = format!("{e:#}");
                if raw.contains("must be paused") {
                    return busy();
                }
                if raw.contains("invalid value") {
                    return EngineError::new(ErrorCode::InvalidSource, "One of those files isn't in the torrent");
                }
                let (code, message) = classify_runtime_error(&raw);
                if code == ErrorCode::Internal {
                    EngineError::new(code, "Couldn't delete those files. Try again in a moment.")
                } else {
                    EngineError::new(code, message)
                }
            })
        })??;

        // The files are skipped now; forget them in the "download first" list too.
        let first: Vec<u32> = self.priorities.lock().get(&id).map(|f| f.to_vec()).unwrap_or_default();
        let pruned: Vec<u32> = first
            .iter()
            .copied()
            .filter(|i| !remove.contains(&(*i as usize)))
            .collect();
        if pruned.len() != first.len() {
            h.set_file_priority_order(order_from_first(&pruned, file_count));
            self.remember_first_files(&id, pruned);
        }
        // Progress went down on purpose: the files_missing check must not read that as lost data.
        self.meta.lock().update(&id, |m| {
            m.max_progress_bytes = 0;
        });
        self.save_meta();
        self.refresh_file_snapshot(&id, &h);
        let _ = self.run(OP_TIMEOUT, self.tick_soon());
        Ok(serde_json::json!({ "freed_bytes": freed.max(on_disk) }))
    }
}


/// What a torrent's included files still need, counted per file as its snapshot counts them; librqbit's totals when
/// the per-file progress isn't there yet.
pub(super) fn torrent_remaining(h: &Handle20, stats: &TorrentStats) -> u64 {
    let only: Option<HashSet<usize>> = h.only_files().map(|o| o.into_iter().collect());
    let exact = if stats.file_progress.is_empty() {
        None
    } else {
        h.with_metadata(|md| {
            torrent_bytes(md.file_infos.iter().enumerate().map(|(i, fi)| FileBytes {
                len: fi.len,
                padding: fi.attrs.padding,
                included: only.as_ref().map(|o| o.contains(&i)).unwrap_or(true),
                have: stats.file_progress.get(i).copied().unwrap_or(0),
            }))
        })
        .ok()
    };
    let (total, progress) = match exact {
        Some(b) => (b.total, b.progress),
        None => (stats.total_bytes, stats.progress_bytes.min(stats.total_bytes)),
    };
    total.saturating_sub(progress)
}

/// A torrent's place in the planner's download line for `torrent_writer_rows`: its `added_at`, or `None` when it is not
/// in the line. `planned` is false for a torrent the tick leaves out of the plan for something outside its meta (its
/// files are moving, or no file is ticked). Out of the line too: one whose check of files already on disk hasn't ended
/// (`gate`), one a health tag holds, one in an error, and one paused by you or by a rule other than the storage guard
/// and the engine's startup hold.
/// A torrent not in the meta yet was paused by nobody, so the planner treats it as the newest.
pub(crate) fn writer_line_key(m: Option<&TorrentMeta>, planned: bool) -> Option<i64> {
    if !planned {
        return None;
    }
    let Some(m) = m else { return Some(i64::MAX) };
    let in_line = m.gate.is_empty()
        && m.health.is_none()
        && m.last_error.is_none()
        && matches!(m.paused_by.as_deref(), None | Some(crate::scheduler::TAG_STORAGE_FULL | super::STARTUP_HOLD));
    in_line.then_some(m.added_at)
}

/// A resume that found no room above the storage reserve: the torrent stays stopped as Storage full, held by its health
/// tag (the planner never starts a torrent with one), and writes nothing. `user_gen` moves on, so a tick planned before
/// this tap doesn't apply its old plan.
pub(super) fn hold_for_room(m: &mut TorrentMeta) {
    m.health = Some(HEALTH_STORAGE_FULL.to_string());
    m.paused_by = Some(HEALTH_STORAGE_FULL.to_string());
    // The row shows Storage full, not an error: an error left here would show first (derive_state reads it before
    // anything else), keep Resume all off the row and keep the planner off it after the free-space poll clears the
    // hold, so it would never start again. A real error that still applies (a folder it lost) comes back when the
    // torrent runs again.
    m.last_error = None;
    m.queued = false;
    m.user_gen = m.user_gen.wrapping_add(1);
}
