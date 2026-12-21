//! Governance checks and `dispatch`: every event goes through the machine here, and its effects run here.

use super::*;

impl Downloads {
    // ---- state changes ------------------------------------------------------------------------------------------

    /// The blocking tags that apply to one download, after its "Resume anyway" exemption.
    pub(super) fn blocked_for(&self, id: &str) -> Vec<String> {
        let allowed = self.inner.lock().records.get(id).map(|r| r.allowed_anyway).unwrap_or(false);
        effective_blocked(allowed, &self.blocked.lock())
    }

    pub(super) fn gov_allows_for(&self, id: &str) -> bool {
        self.blocked_for(id).is_empty()
    }

    /// The tag a new or retried download pauses for: the most user-actionable one (`top_block`).
    pub(super) fn first_block(&self) -> Option<String> {
        top_block(&self.blocked.lock()).cloned()
    }

    /// Free and total bytes of the volume holding `folder` (`space_at`).
    pub(super) fn space_of(&self, folder: &Path) -> Option<Space> {
        #[cfg(test)]
        if let Some(s) = *self.space_test.lock() {
            return Some(s);
        }
        space_at(folder)
    }

    /// Total bytes of the volume a stream's size estimate is checked against (`plan::usable_est`): the download folder
    /// Kotlin hands Rust (the default folder, a direct SAF path, or staging), which is the folder the app's
    /// `getFreeSpace` reads its `totalBytes` from, so the app's `usableEstimate` and the engine drop the same
    /// estimates. In staging mode that is the staging volume: Rust never sees the SAF target. Read off the async
    /// workers (`block_in_place`), since statvfs can wait on a slow card.
    pub(super) fn estimate_volume_total(&self) -> Option<u64> {
        tokio::task::block_in_place(|| self.space_of(&self.default_dir)).map(|s| s.total)
    }

    /// Resume admission for one download (`rules::resume_room`): what it still has to write, plus what the transfers
    /// writing on its volume now or next still need (`others_need`), must leave the storage guard's reserve free on its
    /// folder's volume, the one the guard reads too. While the guard's `storage_full` tag holds, the guard's release
    /// level counts instead, so the two agree. The caller holds `admission()` until it has written the outcome.
    pub(super) fn resume_admission(&self, id: &str) -> Admitted {
        let Some((folder, size, held)) =
            self.inner.lock().records.get(id).map(|r| (PathBuf::from(&r.folder), r.size, r.held))
        else {
            return Admitted::GO;
        };
        let guard = self.blocked.lock().iter().any(|t| t == crate::scheduler::TAG_STORAGE_FULL);
        let others = self.others_need(&folder, Some(id));
        resume_room(size, held, others, self.admission_space(&folder), guard)
    }

    /// The resume admission's lock (see the `admission` field). Never taken while holding the download list's lock.
    pub(crate) fn admission(&self) -> parking_lot::MutexGuard<'_, ()> {
        self.admission.lock()
    }

    /// `nativeSetTargetFree`: the SAF target's free bytes in staging mode, `TARGET_NOT_STAGING` (-1) when not
    /// staging or when the target's free space can't be read (the guard then counts the folder's own too). A failed
    /// read sends nothing, so the last figure stays.
    /// A changed figure runs a governance pass, which lets go the downloads a resume held as Storage full while the
    /// figure was unknown or smaller, once their room is there.
    pub fn set_target_free(self: &Arc<Self>, bytes: i64) {
        if self.target_free.swap(bytes, Ordering::SeqCst) != bytes {
            self.pump();
        }
    }

    /// `nativeSetRetrying`: the ids of the downloads with an automatic retry scheduled now, replacing the last list.
    pub fn set_retrying(&self, ids: impl IntoIterator<Item = String>) {
        *self.retrying.lock() = ids.into_iter().collect();
    }

    /// Lets the resume admission of a link download count the torrents that will write soon (the engine sets it once).
    pub fn set_torrent_writers(&self, f: Box<dyn Fn() -> Vec<(PathBuf, u64)> + Send + Sync>) {
        let _ = self.torrent_writers.set(f);
    }

    /// Free space a resume on `folder` can count on: its volume's, and in staging mode for a folder under the download
    /// folder, no more than the SAF target's, where the files are copied when they finish. The storage guard reads
    /// the same smaller free space. While the engine doesn't know yet whether it stages (Kotlin hasn't sent a figure
    /// since the engine started), a folder under the download folder counts as having no
    /// room: counting its own free space alone could let a resume fill a target that is fuller. The resume is held as
    /// Storage full and goes on by itself once a figure comes (`MaglevEngine::set_target_free` runs a pass).
    pub(crate) fn admission_space(&self, folder: &Path) -> Option<Space> {
        let s = self.space_of(folder)?;
        if !folder.starts_with(&self.default_dir) {
            return Some(s);
        }
        match self.target_free.load(Ordering::SeqCst) {
            TARGET_UNKNOWN => Some(Space { free: 0, total: s.total }),
            target if target >= 0 => Some(Space { free: s.free.min(target as u64), total: s.total }),
            _ => Some(s),
        }
    }

    /// The link downloads that will write soon, as `(folder, bytes still to write)`, leaving out `exclude`: the ones
    /// writing now or with an automatic retry scheduled (`writes_on_its_own`, `nativeSetRetrying`), and the queued ones that take the slots free now,
    /// oldest first, as the governance pass starts them. A queued one past the slot limit, and one a rule other than
    /// storage holds (Wi-Fi only, a schedule, battery), write nothing until a slot frees or the rule clears, which may
    /// be never: counting them would hold every resume on the volume back that long. When one starts later the
    /// storage guard catches it. One paused by you or for storage goes through the resume admission itself. One the
    /// engine's startup hold pauses counts like a queued one: it was running when the app closed, and the hold's
    /// lift, moments after the engine starts, puts it back with no check of the room. An unknown size counts as
    /// nothing.
    pub(crate) fn writer_rows(&self, exclude: Option<&str>) -> Vec<(PathBuf, u64)> {
        let blocked = self.blocked.lock().clone();
        let retrying = self.retrying.lock().clone();
        let inner = self.inner.lock();
        let need = |r: &DlRecord| (PathBuf::from(&r.folder), r.size.map(|s| s.saturating_sub(r.held)).unwrap_or(0));
        let mut rows = Vec::new();
        let mut queued: Vec<&DlRecord> = Vec::new();
        for r in inner.records.values().filter(|r| Some(r.id.as_str()) != exclude) {
            if writes_on_its_own(r.state, r.status, retrying.contains(&r.id)) {
                rows.push(need(r));
            } else if r.state == State::Queued && effective_blocked(r.allowed_anyway, &blocked).is_empty() {
                // A queued one a rule still blocks is paused for it by the governance pass, not started.
                queued.push(r);
            } else if matches!(r.state, State::Paused(_)) && r.paused_tag.as_deref() == Some(crate::engine::STARTUP_HOLD) {
                queued.push(r);
            }
        }
        queued.sort_by(|a, b| (a.added_at, &a.id).cmp(&(b.added_at, &b.id)));
        let max = self.max_active.load(Ordering::Relaxed);
        let free = if max == 0 { usize::MAX } else { (max as usize).saturating_sub(Self::active_count(&inner)) };
        rows.extend(queued.into_iter().take(free).map(need));
        rows.retain(|(_, n)| *n > 0);
        rows
    }

    /// The torrents that will write soon (`set_torrent_writers`), as rows like [`Self::writer_rows`].
    pub(super) fn torrent_rows(&self) -> Vec<(PathBuf, u64)> {
        self.torrent_writers.get().map(|f| f()).unwrap_or_default()
    }

    /// Every transfer writing on `folder`'s volume now or next: link downloads and torrents.
    pub(super) fn others_need(&self, folder: &Path, exclude: Option<&str>) -> u64 {
        need_on_volume(&self.writer_rows(exclude), folder).saturating_add(need_on_volume(&self.torrent_rows(), folder))
    }

    pub(super) fn is_offline(&self) -> bool {
        self.blocked.lock().iter().any(|t| t == OFFLINE_TAG)
    }

    /// The downloads that belong to one debrid job, as `(download id, file key)`, whatever their state. A debrid job
    /// calls this at load to find a download that was started but never written into the job (the app was killed
    /// between the two saves), so the file is not started a second time.
    pub fn children_of_job(&self, job_id: &str) -> Vec<(String, String)> {
        let inner = self.inner.lock();
        let mut out: Vec<(String, String)> = inner
            .records
            .values()
            .filter(|r| r.debrid_job_id.as_deref() == Some(job_id) && r.state != State::Gone)
            .map(|r| (r.id.clone(), r.file_key.clone().unwrap_or_default()))
            .collect();
        out.sort();
        out
    }

    /// Unties downloads from debrid jobs that no longer exist: every download whose job id `keep` rejects. Such a
    /// download would otherwise wait for a fresh link that no job will ever fetch, with "Paste new link" hidden. Once
    /// untied it is an ordinary link download; its link stays secret (never saved or logged in full). Returns how many
    /// changed.
    pub fn release_debrid_children(&self, keep: &dyn Fn(&str) -> bool) -> usize {
        let n = {
            let mut inner = self.inner.lock();
            let mut n = 0;
            for r in inner.records.values_mut() {
                if r.debrid_job_id.as_deref().map(|j| !keep(j)).unwrap_or(false) {
                    r.debrid_job_id = None;
                    r.file_key = None;
                    n += 1;
                }
            }
            n
        };
        if n > 0 {
            self.save();
        }
        n
    }

    pub fn network_blocked(&self) -> bool {
        blocks_network(&self.blocked.lock())
    }

    pub(super) fn active_count(inner: &Inner) -> usize {
        inner.records.values().filter(|r| r.state == State::Downloading).count()
    }

    /// Starts the probe or the transfer of one download in place of the task it has now. The caller holds the list's
    /// lock, so the handle is stored before the new task can change anything. Neither waits here for the old task: the
    /// new one does (`Live::turn`).
    pub(super) fn start_task(self: &Arc<Self>, live: &mut Live, id: &str, probe: bool) {
        let (me, id, turn) = (self.clone(), id.to_string(), live.turn.clone());
        let jh = self.handle.spawn(async move {
            let _turn = turn.lock().await;
            if probe {
                me.run_probe(id).await
            } else {
                me.transfer(id).await
            }
        });
        if let Some(old) = live.task.replace(jh) {
            old.abort();
        }
    }

    /// Runs the machine for one download and executes the effects that need the whole list.
    pub(super) fn dispatch(self: &Arc<Self>, id: &str, ev: Event) -> (State, Vec<Effect>) {
        self.dispatch_inner(id, ev, None, None)
    }

    pub(super) fn dispatch_tagged(self: &Arc<Self>, id: &str, ev: Event, tag: Option<&str>) -> (State, Vec<Effect>) {
        self.dispatch_inner(id, ev, tag, None)
    }

    /// `dispatch_tagged` for a rule, offline or a missing room that stops a download. One added to wait for you
    /// (`start_paused`) is paused as paused by you instead, `by_you` being that event for the state it is in, and
    /// loses the wait in the same lock. Paused for the rule with the wait still set, the rule's clearing would queue it
    /// and it would download without a tap.
    pub(super) fn dispatch_blocked(
        self: &Arc<Self>,
        id: &str,
        ev: Event,
        by_you: Event,
        tag: Option<&str>,
    ) -> (State, Vec<Effect>) {
        self.dispatch_if(id, tag, None, |rec, _| {
            if rec.start_paused {
                rec.start_paused = false;
                Some(by_you)
            } else {
                Some(ev)
            }
        })
        .unwrap_or((State::Gone, vec![]))
    }

    pub(super) fn dispatch_inner(self: &Arc<Self>, id: &str, ev: Event, tag: Option<&str>, err_msg: Option<&str>) -> (State, Vec<Effect>) {
        self.dispatch_if(id, tag, err_msg, |_, _| Some(ev)).unwrap_or((State::Gone, vec![]))
    }

    /// Runs `prepare` and the machine step it asks for under one lock, so nothing (a Resume, a pass of the queue) can
    /// slip between a change to the record and its transition. `prepare` returns the event to step, or None to leave
    /// the record as it found it; the result is None then, and when the record is gone.
    pub(super) fn dispatch_if(
        self: &Arc<Self>,
        id: &str,
        tag: Option<&str>,
        err_msg: Option<&str>,
        prepare: impl FnOnce(&mut DlRecord, &mut Live) -> Option<Event>,
    ) -> Option<(State, Vec<Effect>)> {
        let mut guard = self.inner.lock();
        let inner = &mut *guard;
        let rec = inner.records.get_mut(id)?;
        let live = inner.live.entry(id.to_string()).or_default();
        let ev = prepare(rec, live)?;
        live.sidecar_changed();
        let before = rec.state;
        let (next, effects) = step(before, ev);
        rec.state = next;
        // Audio-extraction downloads always hold in Verifying with mux_needed = true until Kotlin finishes or removes them.
        if rec.extract_audio && next == State::Verifying {
            rec.mux_needed = true;
            // Only on the way in: an event that leaves a running conversion in `Verifying` must not wipe its percent.
            if before != State::Verifying {
                rec.mux_progress = None;
            }
        }
        // Count what the stretch that is ending downloaded, before the effects touch `held`.
        account_leave(rec, live, before, self.metered.load(Ordering::Relaxed));

        match next {
            State::Paused(PauseReason::User) => rec.paused_tag = Some("user".to_string()),
            State::Paused(PauseReason::Storage) => {
                rec.paused_tag = Some(storage_pause_tag(tag, rec.paused_tag.as_deref()));
            }
            State::Paused(_) => {
                if before != next || tag.is_some() {
                    rec.paused_tag = tag.map(str::to_string).or_else(|| rec.paused_tag.clone());
                }
            }
            _ => rec.paused_tag = None,
        }
        if next == State::Finished {
            rec.allowed_anyway = false;
        }
        match next {
            State::Error(e) => {
                let message = if e == DlError::MuxFailed && rec.extract_audio {
                    err_msg
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .unwrap_or_else(|| "Couldn't take the sound from this video. Try again.".to_string())
                } else {
                    error_message(e, rec.status)
                };
                rec.error = Some(DlErrInfo {
                    code: e.as_str().to_string(),
                    message,
                    http_status: if e == DlError::HttpStatus { rec.status } else { None },
                });
            }
            State::NeedsLink => {
                rec.error = Some(needs_link_info(rec.status, rec.needs_login, rec.link_login, rec.from_read, rec.page_on_resume));
            }
            State::Downloading | State::Queued | State::Resolving | State::Verifying | State::Finished => {
                rec.error = None;
                rec.page_on_resume = false;
                rec.unproven_whole = false;
            }
            _ => {}
        }
        // Whatever leaves the wait for a link (a pause, an error, a removal path) ends what the wait was about. The pause
        // kept from before a restart (`resume_paused`) goes too: a new link has turned it into the `start_paused` hold in
        // this same step, before the transition, and any other way out (Start over, another file) is your own, so a
        // later wait must not pause it again.
        if before == State::NeedsLink && next != State::NeedsLink {
            rec.page_on_resume = false;
            rec.unproven_whole = false;
            rec.resume_paused = false;
        }
        if next == State::Downloading && before != State::Downloading {
            live.bps = 0;
        }
        if next != State::Downloading {
            live.bps = 0;
            live.stalled = false;
        }

        for e in &effects {
            match e {
                Effect::Probe => {
                    rec.status = None;
                    rec.error = None;
                    rec.page_on_resume = false;
                    rec.unproven_whole = false;
                    self.start_task(live, id, true);
                }
                Effect::StartSegments => {
                    live.attempts = 0;
                    live.denied = 0;
                    live.stalls = 0;
                    live.stalled = false;
                    rec.notice = None;
                    self.start_task(live, id, false);
                }
                Effect::CancelTasks => {
                    if let Some(t) = live.task.take() {
                        t.abort();
                    }
                }
                Effect::FlushSidecar => write_record_sidecar(rec, live),
                Effect::Notice(Notice::ServerSentWholeFile) => rec.notice = Some(WHOLE_FILE_NOTICE.to_string()),
                Effect::Notice(Notice::DiskFull) => rec.notice = None,
                Effect::RenamePart => {
                    if let Err(msg) = finish_files(rec) {
                        warn!("could not finish the download: {msg}");
                        rec.state = State::Error(DlError::Permission);
                        rec.error = Some(DlErrInfo {
                            code: DlError::Permission.as_str().to_string(),
                            message: error_message(DlError::Permission, None),
                            http_status: None,
                        });
                    }
                }
                Effect::DeletePartIf(delete) => {
                    delete_files(rec, *delete, before == State::Finished);
                }
                _ => {}
            }
        }

        account_settle(rec, live, now_secs());
        let final_state = rec.state;
        if final_state == State::Gone {
            inner.records.remove(id);
            inner.live.remove(id);
        }
        drop(guard);
        if before != next || !effects.is_empty() {
            self.save();
        }
        Some((final_state, effects))
    }

    pub(super) fn update<R>(&self, id: &str, f: impl FnOnce(&mut DlRecord, &mut Live) -> R) -> Option<R> {
        let mut guard = self.inner.lock();
        let inner = &mut *guard;
        let rec = inner.records.get_mut(id)?;
        let live = inner.live.entry(id.to_string()).or_default();
        Some(f(rec, live))
    }

    /// `update` for a change that writes or deletes the download's sidecar outside the machine (the shutdown, a
    /// restart from 0): a periodic write staged before it must not land after it (`save_side`).
    pub(super) fn update_side<R>(&self, id: &str, f: impl FnOnce(&mut DlRecord, &mut Live) -> R) -> Option<R> {
        self.update(id, |rec, live| {
            live.sidecar_changed();
            f(rec, live)
        })
    }

    pub(super) fn state_of(&self, id: &str) -> Option<State> {
        self.inner.lock().records.get(id).map(|r| r.state)
    }

    /// Starts a sidecar write that runs with the list unlocked: the download's sidecar count (`Live::side_epoch`), read
    /// with what the write needs from the record. Taken before the snapshot of the positions. None once it is gone.
    pub(super) fn side_ticket<R>(&self, id: &str, read: impl FnOnce(&DlRecord) -> R) -> Option<(u64, R)> {
        let guard = self.inner.lock();
        let rec = guard.records.get(id)?;
        Some((guard.live.get(id).map_or(0, |l| l.side_epoch), read(rec)))
    }

    /// Tests: runs `f` once, in the next periodic sidecar write, after its flush and before its rename.
    #[cfg(test)]
    pub(super) fn in_side_gap(&self, f: impl FnOnce() + Send + 'static) {
        *self.side_gap_test.lock() = Some(Box::new(f));
    }

    /// Writes a running download's sidecar. The write and its flush to the disk, which can take a long while on a busy
    /// phone, happen with no lock held, so snapshots, the governance pass and the other transfers never wait for the
    /// disk. Only the rename runs under the list lock, and only when the download is still there and nothing has written
    /// or deleted its sidecar since `ticket` (`Live::sidecar_changed`): a pause or the shutdown has written its own
    /// sidecar, a removal has deleted it, and neither may be undone by an older snapshot. A write that loses is dropped
    /// with its temp file; the next one comes 2 s later. Blocking file IO.
    pub(super) fn save_side(&self, id: &str, ticket: u64, side: &Sidecar, path: &Path) -> bool {
        let Ok(staged) = side.stage(path) else { return false };
        #[cfg(test)]
        if let Some(gap) = self.side_gap_test.lock().take() {
            gap();
        }
        let guard = self.inner.lock();
        let current = guard.records.contains_key(id) && guard.live.get(id).map_or(0, |l| l.side_epoch) == ticket;
        current && staged.commit().is_ok()
    }
}

/// HTTP statuses worth another try: the auto-retry (Kotlin `AutoRetry.RETRY_STATUSES`) tries a download that failed
/// with one again by itself, and the app's own count (`utils/admission.ts`) takes the same set.
pub(crate) const RETRY_STATUSES: [u16; 6] = [408, 429, 500, 502, 503, 504];

/// Is a link download writing now, or about to by itself? Resolving and downloading ones are, and so is one in an error
/// the auto-retry retries (a network error, a stall, or an HTTP status in [`RETRY_STATUSES`] (`status`)) while a retry
/// is really scheduled (`retrying`: Kotlin's AutoRetry named it in `nativeSetRetrying`). With auto-retry off, or its
/// rounds used up, nothing will start it until a tap. Queued ones count only for a free slot
/// (`Downloads::writer_rows`); paused, finished, verifying and other errors write nothing.
pub(crate) fn writes_on_its_own(state: State, status: Option<u16>, retrying: bool) -> bool {
    match state {
        State::Resolving | State::Downloading => true,
        State::Error(DlError::Network | DlError::Stalled) => retrying,
        State::Error(DlError::HttpStatus) => retrying && status.is_some_and(|s| RETRY_STATUSES.contains(&s)),
        _ => false,
    }
}
