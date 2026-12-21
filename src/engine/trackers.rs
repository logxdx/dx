//! Peer sources, reannounce, tracker edits and the .torrent export.

use super::*;

impl MaglevEngine {
    // ---- reannounce -------------------------------------------------------------------------------

    /// True while the torrent shows as DOWNLOADING or SEEDING.
    fn is_active_transfer(&self, id: &str, h: &Handle20) -> bool {
        let stats = h.stats();
        let m = self
            .meta
            .lock()
            .get(id)
            .cloned()
            .unwrap_or_else(|| default_meta(h, now_secs()));
        matches!(
            self.snapshot(id, h, &m, &stats).state,
            TorrentState::Downloading | TorrentState::Seeding
        )
    }

    /// Pauses and unpauses the same handle so trackers, DHT and LSD are asked again. Only valid while
    /// the torrent is DOWNLOADING or SEEDING (`UNSUPPORTED` otherwise).
    ///
    /// The tick lock is held for the whole round trip, so the governance pass never sees the
    /// torrent paused. `paused_by`, `queued`, `added_at` and the seeding clock are not touched.
    pub(super) async fn restart_peer_sources(&self, id: &str, h: &Handle20) -> Result<(), EngineError> {
        let not_running = || {
            EngineError::new(
                ErrorCode::Unsupported,
                "Find more peers only works while a torrent is downloading or seeding",
            )
        };
        let _tick = self.tick_lock.lock().await;
        // The state may have changed while this call waited for the lock.
        self.reject_if_moving(id)?;
        if !self.is_active_transfer(id, h) {
            return Err(not_running());
        }
        // librqbit restarts its upload counter when a torrent goes live again.
        // Fold what it has counted so far into the saved total first.
        let uploaded_now = h.stats().uploaded_bytes;
        self.meta.lock().update(id, |m| {
            let (_, base, last) = uploaded_total(m.uploaded_base, m.last_uploaded_seen, uploaded_now);
            m.uploaded_base = base;
            m.last_uploaded_seen = last;
        });
        self.session.pause(h).await.map_err(|e| {
            let (code, message) = classify_runtime_error(&format!("{e:#}"));
            EngineError::new(code, message)
        })?;
        if let Err(e) = self.session.unpause(h).await {
            warn!("reannounce could not restart the torrent: {e:#}");
            // Leave it for the planner to start again instead of stuck paused.
            self.meta.lock().update(id, |m| {
                if m.paused_by.is_none() {
                    m.queued = true;
                }
            });
            let (code, message) = classify_runtime_error(&format!("{e:#}"));
            return Err(EngineError::new(code, message));
        }
        self.repause_if_held(id, h).await;
        Ok(())
    }

    /// `nativeReannounce`: pause and unpause the same handle so trackers, DHT and LSD are asked again.
    ///
    /// The tick lock is held for the whole round trip, so the governance pass never sees the
    /// torrent paused. `paused_by`, `queued`, `added_at` and the seeding clock are not touched.
    pub fn reannounce(&self, id: &str) -> Result<(), EngineError> {
        let (id, hash) = Self::parse_id(id)?;
        self.reject_if_moving(&id)?;
        let h = self.find(hash).ok_or_else(EngineError::not_found)?;
        let not_running = || {
            EngineError::new(
                ErrorCode::Unsupported,
                "Find more peers only works while a torrent is downloading or seeding",
            )
        };
        if !self.is_active_transfer(&id, &h) {
            return Err(not_running());
        }
        if let Err(secs) = self.reannounce_limiter.lock().try_acquire(&id, Instant::now()) {
            return Err(EngineError::retry_later(
                format!("Try again in {secs} seconds"),
                secs,
            ));
        }
        let outcome = self
            .run(OP_TIMEOUT, self.restart_peer_sources(&id, &h))
            .and_then(|r| r);
        if outcome.is_err() {
            // A call that did not reach the trackers must not use up the minute.
            self.reannounce_limiter.lock().release(&id);
        }
        outcome
    }

    /// A file ticked back on in a torrent that had finished. Its trackers were last told it had nothing left to
    /// fetch (`left=0`); many trackers answer that with no seeds and wait out their whole interval (often 30 minutes)
    /// before the next announce. A torrent that finished before a restart never met its seeds in this session, so
    /// the file crawled along on the few peers that came anyway. A fresh announce reports the bytes left and brings
    /// the seeds. Shares Find more peers' once-a-minute limit; nothing happens when the torrent isn't running.
    ///
    /// The pause and unpause run on the engine's runtime, off the caller's path: the file change has already used
    /// its own time budget, and this is only a nudge to the trackers.
    pub(super) fn reannounce_if_reopened(self: &Arc<Self>, id: &str, h: &Handle20, was_finished: bool) {
        if !reopened(was_finished, h.stats().finished) {
            return;
        }
        if self.reannounce_limiter.lock().try_acquire(id, Instant::now()).is_err() {
            // The once-a-minute limit is shared with Find more peers; say so, so a slow first seed isn't a mystery.
            info!("not re-announcing {id} after its files changed: one went out in the last minute");
            return;
        }
        let me = Arc::clone(self);
        let (id, h) = (id.to_string(), h.clone());
        self.handle.spawn(async move {
            let outcome = match tokio::time::timeout(OP_TIMEOUT, me.restart_peer_sources(&id, &h)).await {
                Ok(r) => r,
                Err(_) => Err(EngineError::internal("That took too long. Try again.")),
            };
            if let Err(e) = outcome {
                warn!("re-announce after a file change failed for {id}: {}", e.message);
                me.reannounce_limiter.lock().release(&id);
            }
        });
    }

    // ---- trackers and .torrent export ---------------------------------------

    fn save_trackers(&self, change: impl FnOnce(&mut TrackerStore)) {
        let mut store = self.trackers.lock();
        change(&mut store);
        if let Err(e) = store.save() {
            warn!("could not save tracker changes: {e}");
        }
    }

    pub(super) fn forget_trackers(&self, id: &str) {
        let mut store = self.trackers.lock();
        if store.forget(id) {
            if let Err(e) = store.save() {
                warn!("could not save tracker changes: {e}");
            }
        }
    }

    /// Gives a handle the tracker edits saved for `id`. True when its list changed.
    pub(super) fn apply_saved_trackers(&self, id: &str, h: &Handle20) -> bool {
        let saved = self.trackers.lock().get(id);
        let Some(edits) = saved else { return false };
        let current = h.trackers();
        let next = apply_edits(&current, &edits);
        if next == current {
            return false;
        }
        h.set_trackers(next);
        true
    }

    /// Run once at start: torrents that librqbit restored get their tracker edits back. A torrent that
    /// is already running restarts its peer sources so a removed tracker is not asked again.
    pub(super) fn restore_trackers(&self) {
        for h in self.handles() {
            let id = h.info_hash().as_string();
            if self.apply_saved_trackers(&id, &h) && self.is_active_transfer(&id, &h) {
                let _ = self.run(OP_TIMEOUT, self.restart_peer_sources(&id, &h));
            }
        }
    }

    /// The handle a tracker or export call works on. A magnet that is still resolving has none (`NOT_READY`).
    fn handle_with_metadata(&self, id: &str) -> Result<(String, Handle20), EngineError> {
        let (id, hash) = Self::parse_id(id)?;
        self.reject_if_moving(&id)?;
        match self.find(hash) {
            Some(h) => Ok((id, h)),
            None => {
                let pending = self
                    .meta
                    .lock()
                    .get(&id)
                    .map(|m| m.pending.is_some())
                    .unwrap_or(false);
                if pending {
                    Err(EngineError::new(
                        ErrorCode::NotReady,
                        "Maglev is still getting this torrent's details. Try again in a moment.",
                    ))
                } else {
                    Err(EngineError::not_found())
                }
            }
        }
    }

    /// Private torrents use only the tracker they came with, and librqbit keeps just one of several.
    fn reject_if_private(h: &Handle20) -> Result<(), EngineError> {
        if h.with_metadata(|m| m.info.info().private).unwrap_or(false) {
            return Err(EngineError::new(
                ErrorCode::Unsupported,
                "Private torrents only use the trackers they came with.",
            ));
        }
        Ok(())
    }

    /// Restarts the peer sources after a tracker change so the new list is used now. Best effort:
    /// a torrent that is not running picks the list up the next time it starts.
    fn announce_after_tracker_change(&self, id: &str, h: &Handle20) -> bool {
        if !self.is_active_transfer(id, h) {
            return false;
        }
        match self
            .run(OP_TIMEOUT, self.restart_peer_sources(id, h))
            .and_then(|r| r)
        {
            Ok(()) => true,
            Err(e) => {
                warn!("trackers changed but the torrent could not announce yet: {e}");
                false
            }
        }
    }

    /// `nativeAddTrackers`: `urls_json` is a JSON array of announce URLs. Nothing changes unless every one is valid.
    pub fn add_trackers(&self, id: &str, urls_json: &str) -> Result<TrackersAdded, EngineError> {
        let urls = parse_url_list(urls_json)?;
        let (id, h) = self.handle_with_metadata(id)?;
        Self::reject_if_private(&h)?;
        let current = h.trackers();
        let (fresh, skipped) = plan_add(&current, &urls);
        if fresh.is_empty() {
            return Ok(TrackersAdded {
                added: 0,
                skipped,
                announced: false,
            });
        }
        let mut next = current;
        next.extend(fresh.iter().cloned());
        next.sort();
        h.set_trackers(next);
        self.save_trackers(|s| s.record_added(&id, &fresh));
        let announced = self.announce_after_tracker_change(&id, &h);
        Ok(TrackersAdded {
            added: fresh.len(),
            skipped,
            announced,
        })
    }

    /// A duplicate add brings its trackers to the torrent that already exists. Returns how many
    /// were new. Private torrents, torrents still resolving, invalid addresses and any failure give 0 or skip.
    pub(super) fn merge_duplicate_trackers(&self, id: &str, urls: &[String]) -> usize {
        let valid: Vec<String> = urls
            .iter()
            .filter_map(|u| validate_tracker_url(u).ok())
            .collect();
        if valid.is_empty() {
            return 0;
        }
        let Ok(json) = serde_json::to_string(&valid) else {
            return 0;
        };
        match self.add_trackers(id, &json) {
            Ok(r) => r.added,
            Err(_) => 0,
        }
    }

    /// `nativeRemoveTracker`: drops one announce URL. Removing the last one is allowed (DHT and PEX still work).
    pub fn remove_tracker(&self, id: &str, url: &str) -> Result<TrackerRemoved, EngineError> {
        let wanted = url.trim();
        if wanted.is_empty() {
            return Err(EngineError::new(
                ErrorCode::InvalidArgument,
                "Choose which tracker to remove",
            ));
        }
        let (id, h) = self.handle_with_metadata(id)?;
        Self::reject_if_private(&h)?;
        let current = h.trackers();
        let found = find_tracker(&current, wanted).ok_or_else(|| {
            EngineError::new(ErrorCode::NotFound, "That tracker isn't in the list")
        })?;
        let next: Vec<String> = current.into_iter().filter(|u| *u != found).collect();
        h.set_trackers(next);
        self.save_trackers(|s| s.record_removed(&id, &found));
        let announced = self.announce_after_tracker_change(&id, &h);
        Ok(TrackerRemoved { announced })
    }

    /// `nativeExportTorrent`: writes the original info dictionary and the current tracker list to `dest_path`
    /// (an absolute path ending in `.torrent`). The info-hash of the file equals the torrent's.
    pub fn export_torrent(&self, id: &str, dest_path: &str) -> Result<TorrentExported, EngineError> {
        let dest = check_export_path(dest_path)?;
        let (_, h) = self.handle_with_metadata(id)?;
        let info_bytes = h.with_metadata(|m| m.info_bytes.clone()).map_err(|_| {
            EngineError::new(
                ErrorCode::NotReady,
                "Maglev is still getting this torrent's details. Try again in a moment.",
            )
        })?;
        let trackers = h.trackers();
        let bytes = build_torrent_file(&info_bytes, &trackers);
        write_atomic(&dest, &bytes).map_err(|e| {
            warn!("could not write the .torrent file: {e}");
            let (code, message) = classify_runtime_error(&e.to_string());
            match code {
                ErrorCode::DiskFull | ErrorCode::Permission => EngineError::new(code, message),
                _ => EngineError::internal("Couldn't save the .torrent file. Try again."),
            }
        })?;
        Ok(TorrentExported {
            path: dest.to_string_lossy().into_owned(),
            bytes: bytes.len() as u64,
            trackers: trackers.len(),
        })
    }
}

/// True when a change to the file selection turned a finished torrent back into one with something to fetch.
pub(super) fn reopened(was_finished: bool, now_finished: bool) -> bool {
    was_finished && !now_finished
}
