//! Per-torrent limits, global limits, config and network state.

use super::*;

impl MaglevEngine {
    // ---- per-torrent speed limits -------------------------------------------------------------------

    /// Saves a torrent's limits to the sidecar. "No limit" in both directions removes the entry.
    pub(super) fn remember_limits(&self, id: &str, l: TorrentLimits) {
        let mut store = self.limits.lock();
        store.set(id, l);
        if let Err(e) = store.save() {
            warn!("could not save torrent limits: {e}");
        }
    }

    pub(super) fn forget_limits(&self, id: &str) {
        let mut store = self.limits.lock();
        if store.remove(id) {
            if let Err(e) = store.save() {
                warn!("could not save torrent limits: {e}");
            }
        }
    }

    /// Gives a handle the limits saved for `id`, if there are any.
    pub(super) fn apply_saved_limits(&self, id: &str, h: &Handle20) {
        let saved: Option<TorrentLimits> = self.limits.lock().get(id);
        if let Some(l) = saved {
            h.set_ratelimits(limits_config(l));
        }
    }

    /// Run once at start: torrents that librqbit restored get their saved limits.
    pub(super) fn restore_limits(&self) {
        for h in self.handles() {
            let id = h.info_hash().as_string();
            self.apply_saved_limits(&id, &h);
            self.apply_no_seed(&id, &h);
        }
    }

    /// Tells librqbit whether this torrent may upload once it is finished ("Stop when done"). librqbit then
    /// refuses every piece request from the finishing piece on, so nothing is uploaded while the planner has not
    /// stopped it yet. Config and metadata are read one after the other, never one inside the other.
    pub(super) fn apply_no_seed(&self, id: &str, h: &Handle20) {
        let global = self.config.lock().stop_when_done;
        let own = self.meta.lock().get(id).and_then(|m| m.stop_when_done);
        h.set_maglev_no_seed(stops_when_done(own, global));
    }

    /// `nativeSetTorrentLimits`: `{"down_bps":u64,"up_bps":u64}`, 0 = no limit. The session-wide limits still apply.
    pub fn set_torrent_limits(&self, id: &str, json: &str) -> Result<(), EngineError> {
        let (id, hash) = Self::parse_id(id)?;
        let limits = parse_limits(json)?;
        let handle = self.find(hash);
        if handle.is_none() {
            // A magnet that is still looking for its info has no handle yet; the limit is applied once it has.
            let pending = self
                .meta
                .lock()
                .get(&id)
                .map(|m| m.pending.is_some())
                .unwrap_or(false);
            if !pending {
                return Err(EngineError::not_found());
            }
        }
        self.remember_limits(&id, limits);
        if let Some(h) = handle {
            h.set_ratelimits(limits_config(limits));
        }
        Ok(())
    }

    /// `nativeSetTorrentStopWhenDone`: `true`, `false` or `null` (follow Settings). Saved with the torrent's
    /// metadata, so it outlives a restart. The pass that follows stops the torrent at once when it is finished and
    /// the switch now applies; turning it off never starts a stopped torrent (Resume does).
    pub fn set_torrent_stop_when_done(&self, id: &str, json: &str) -> Result<(), EngineError> {
        let (id, hash) = Self::parse_id(id)?;
        let value: Option<bool> = serde_json::from_str(json.trim())
            .map_err(|_| EngineError::new(ErrorCode::InvalidSource, "The choice couldn't be read"))?;
        let handle = self.find(hash);
        {
            let mut meta = self.meta.lock();
            if let Some(h) = &handle {
                if !meta.contains(&id) {
                    meta.insert(&id, default_meta(h, now_secs()));
                }
            }
            // A new user_gen drops whatever the pass running now planned for this torrent from the old choice.
            let found = meta.update(&id, |m| {
                m.stop_when_done = value;
                m.user_gen = m.user_gen.wrapping_add(1);
            });
            if found.is_none() {
                return Err(EngineError::not_found());
            }
        }
        self.save_meta();
        if let Some(h) = &handle {
            self.apply_no_seed(&id, h);
        }
        let _ = self.run(OP_TIMEOUT, self.tick_soon());
        Ok(())
    }
}

impl MaglevEngine {
    // ---- settings and governance ----------------------------------------------------------------

    fn apply_limits(&self, down: u64, up: u64) {
        self.session.ratelimits.set_download_bps(nonzero_bps(down));
        self.session.ratelimits.set_upload_bps(nonzero_bps(up));
    }

    pub fn set_global_limits(&self, down_bps: i64, up_bps: i64) -> Result<(), EngineError> {
        let down = down_bps.max(0) as u64;
        let up = up_bps.max(0) as u64;
        self.apply_limits(down, up);
        let snapshot = {
            let mut c = self.config.lock();
            c.download_limit_bps = down;
            c.upload_limit_bps = up;
            c.clone()
        };
        self.meta.lock().data.config = Some(snapshot);
        self.meta.lock().mark_dirty();
        self.save_meta();
        Ok(())
    }

    pub fn apply_config(self: &Arc<Self>, config_json: &str) -> Result<ApplyConfigResult, EngineError> {
        let new = NativeConfig::from_json(config_json)?;
        let old = self.config.lock().clone();
        let restart_required = old.restart_required(&new);
        self.apply_limits(new.download_limit_bps, new.upload_limit_bps);
        self.downloads.set_proxy(new.proxy_url.clone());
        self.downloads.set_max_active(new.max_active_downloads);
        self.debrid.set_settings(debrid_settings(&new));
        self.downloads.set_sort_config(new.sort_by_type.clone());
        {
            // A pass copies the config once and then tells every torrent whether it may upload. Without the tick
            // lock, a pass that copied the old config could undo the upload refusal set below, and finished
            // torrents would share until the next pass. Lock order: tick lock, then config, then metadata, as in
            // a pass. Should a pass hold it past the timeout, the settings still apply and the pass that follows
            // sets every torrent right.
            let _tick = self.run(OP_TIMEOUT, self.tick_lock.lock()).ok();
            *self.config.lock() = new.clone();
            {
                let mut m = self.meta.lock();
                m.data.config = Some(new);
                m.mark_dirty();
            }
            for h in self.handles() {
                self.apply_no_seed(&h.info_hash().as_string(), &h);
            }
        }
        // Saved, and the tags and pass below run, once the tick lock is let go: `set_health` and `tick_soon` take it.
        self.save_meta();
        // Never: a torrent that gave up waiting for peers is released at once. Clearing
        // the tag the same way Keep trying does lets the planner resume it (or restarts a magnet's lookup).
        if peer_timeout_is_never(&self.config.lock()) {
            let gave_up: Vec<String> = self
                .meta
                .lock()
                .data
                .torrents
                .iter()
                .filter(|(_, m)| m.health.as_deref() == Some(HEALTH_NO_PEERS))
                .map(|(id, _)| id.clone())
                .collect();
            for id in gave_up {
                let _ = self.set_health(&id, "");
            }
        }
        let _ = self.run(OP_TIMEOUT, self.tick_soon());
        Ok(ApplyConfigResult { restart_required })
    }

    pub fn effective_config(&self) -> EffectiveConfig {
        let config = self.config.lock().clone();
        let restart_pending = self.session_config.restart_required(&config);
        let blocklist = self.blocklist_status_for(&config);
        EffectiveConfig { config, restart_pending, blocklist }
    }

    pub fn sort_folders(&self) -> crate::config::SortByTypeFolders {
        self.config.lock().sort_by_type.folders.clone()
    }

    /// The running session knows how many rules it loaded; a file chosen after the session
    /// started (a restart is pending) is counted from its text.
    fn blocklist_status_for(&self, cfg: &NativeConfig) -> BlocklistStatus {
        let path = match cfg.ip_filter_path.as_deref() {
            Some(p) => p,
            None => return blocklist_status(false, false, None),
        };
        let meta = std::fs::metadata(path).ok().filter(|m| m.is_file() && m.len() >= 2);
        let usable = meta.is_some();
        let rules = match meta {
            None => None,
            Some(m) => {
                let loaded_here = self.session_config.ip_filter_path.as_deref() == Some(path);
                // The session tried this path at start: its count is the truth, and 0 means it parsed nothing
                // (a corrupt gzip included), so the file is unreadable. Never re-read and guess "on".
                if loaded_here {
                    Some(self.session.blocklist.len())
                } else {
                    let key = (path.to_string(), m.len(), m.modified().ok());
                    let hit = self
                        .blocklist_count_cache
                        .lock()
                        .as_ref()
                        .filter(|e| e.0 == key.0 && e.1 == key.1 && e.2 == key.2)
                        .map(|e| e.3);
                    match hit {
                        Some(n) => n,
                        None => {
                            // Chosen after the session started: count its text once per file version.
                            let n = match std::fs::read(path) {
                                Ok(bytes) => count_plain_rules(&bytes),
                                Err(_) => Some(0),
                            };
                            *self.blocklist_count_cache.lock() = Some((key.0, key.1, key.2, n));
                            n
                        }
                    }
                }
            }
        };
        blocklist_status(true, usable, rules)
    }

    pub fn set_transfers_allowed(&self, allowed: bool, reason: &str) -> Result<(), EngineError> {
        let reason = reason.trim().to_string();
        {
            let mut b = self.blocked.lock();
            if allowed {
                b.retain(|r| *r != reason);
            } else if !b.contains(&reason) {
                b.push(reason);
                b.sort();
            }
            let mut m = self.meta.lock();
            m.data.blocked = b.clone();
            m.mark_dirty();
        }
        self.save_meta();
        self.run(OP_TIMEOUT, self.tick_soon())?;
        Ok(())
    }

    /// Kotlin's word on the active network: metered (mobile data) or not. Used only to split the bytes an item moved
    /// by network. It never pauses anything. Unknown counts as unmetered, so Kotlin sends false then.
    pub fn set_network_metered(&self, metered: bool) {
        self.network_metered.store(metered, Ordering::Relaxed);
        self.downloads.set_metered(metered);
    }

    /// Kotlin's word that the default network changed to another live one: link downloads
    /// reconnect on it. Torrents are untouched (the BitTorrent session finds the new route itself).
    pub fn network_changed(&self) {
        self.downloads.network_changed();
    }
}
