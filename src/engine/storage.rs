//! Moving a torrent's files to another folder.

use super::*;

impl MaglevEngine {
    // ---- move storage ---------------------------------------------------------------------------------

    /// `nativeMoveStorage`: checks the request, then moves the files on a background thread and returns at once.
    pub fn move_storage(self: &Arc<Self>, id: &str, dest_dir: &str) -> Result<(), EngineError> {
        let (id, hash) = Self::parse_id(id)?;
        let h = match self.find(hash) {
            Some(h) => h,
            None => {
                let pending = self
                    .meta
                    .lock()
                    .get(&id)
                    .map(|m| m.pending.is_some())
                    .unwrap_or(false);
                return Err(if pending {
                    EngineError::new(
                        ErrorCode::Unsupported,
                        "Wait until this torrent has its info, then move it",
                    )
                } else {
                    EngineError::not_found()
                });
            }
        };
        self.reject_if_moving(&id)?;
        let state = {
            let stats = h.stats();
            let m = self
                .meta
                .lock()
                .get(&id)
                .cloned()
                .unwrap_or_else(|| default_meta(&h, now_secs()));
            self.snapshot(&id, &h, &m, &stats)
        };
        if matches!(state.state, TorrentState::Checking | TorrentState::Initializing) {
            return Err(EngineError::new(
                ErrorCode::Unsupported,
                "Wait until the torrent has been checked, then move it",
            ));
        }
        let dest = dest_dir.trim();
        if dest.is_empty() {
            return Err(EngineError::new(
                ErrorCode::InvalidSource,
                "Pick a folder to move this torrent to",
            ));
        }
        let dest = PathBuf::from(dest);

        let (name, file_count, rels, torrent_bytes) = h
            .with_metadata(|md| {
                (
                    h.name().unwrap_or_default(),
                    md.file_infos.len(),
                    md.file_infos
                        .iter()
                        .filter(|fi| !fi.attrs.padding)
                        .map(|fi| fi.relative_filename.clone())
                        .collect::<Vec<PathBuf>>(),
                    md.torrent_bytes.clone(),
                )
            })
            .map_err(|_| EngineError::internal("This torrent has no info to move yet"))?;
        let old_folder = h.output_folder().to_path_buf();
        let new_folder = destination_folder(&dest, &name, file_count);
        let own_folder = subfolder_for(&name, file_count).is_some();
        check_destination(&dest, &old_folder, &new_folder, own_folder)?;

        // Only files that exist move. A destination file with the same name is never overwritten.
        let moves: Vec<crate::relocate::FileMove> = plan_moves(&old_folder, &new_folder, &rels)
            .into_iter()
            .filter(|m| m.from.is_file())
            .collect();
        if moves.iter().any(|m| m.to.exists()) {
            return Err(EngineError::new(
                ErrorCode::Unsupported,
                "That folder already has files with the same names",
            ));
        }
        probe_writable(&new_folder).map_err(|e| {
            let (code, message) = move_error(&e);
            EngineError::new(code, message)
        })?;
        let total: u64 = moves
            .iter()
            .filter_map(|m| std::fs::metadata(&m.from).ok())
            .map(|md| md.len())
            .sum();

        let progress = Arc::new(MoveProgress::new(total));
        let entry = Arc::new(MoveEntry {
            progress: progress.clone(),
            name: if name.is_empty() {
                "Unnamed torrent".to_string()
            } else {
                name
            },
            total_bytes: state.total_bytes,
            progress_bytes: state.progress_bytes,
            finished: state.finished,
            folder: old_folder.to_string_lossy().into_owned(),
        });
        {
            let mut mv = self.moves.lock();
            if mv.contains_key(&id) {
                return Err(EngineError::new(
                    ErrorCode::Unsupported,
                    "This torrent is moving. Wait for the move to finish.",
                ));
            }
            mv.insert(id.clone(), entry);
        }
        // A failed earlier move leaves an error on the torrent; a new attempt starts clean.
        self.meta.lock().update(&id, |m| m.last_error = None);

        let job = MoveJob {
            id: id.clone(),
            hash,
            only_files: h.only_files(),
            torrent_bytes,
            old_folder,
            new_folder,
            own_folder,
            rels,
            moves,
            progress,
        };
        let me = self.clone();
        // A blocking thread: the copy is long blocking I/O, and the task never needs to be `Send`.
        self.handle.spawn_blocking(move || {
            let _guard = MoveGuard {
                engine: me.clone(),
                id: job.id.clone(),
            };
            me.handle.block_on(me.run_move(job));
        });
        Ok(())
    }

    /// Runs the move and records the outcome in the torrent's metadata.
    async fn run_move(&self, job: MoveJob) {
        let outcome = self.do_move(&job).await;
        {
            let mut meta = self.meta.lock();
            match &outcome {
                Ok(()) => {
                    meta.update(&job.id, |m| {
                        m.last_error = None;
                        m.max_progress_bytes = 0;
                        m.queued = m.paused_by.is_none();
                        m.sorted_into = None;
                        m.sort_fallback = false;
                    });
                }
                Err(e) => {
                    meta.update(&job.id, |m| {
                        m.last_error = Some(ErrorInfo {
                            code: e.code,
                            message: e.message.clone(),
                        });
                        m.queued = false;
                    });
                }
            }
        }
        self.save_meta();
        match outcome {
            Ok(()) => {
                // The files are in the new folder: take their size and time again.
                if let Some(h) = self.find(job.hash) {
                    self.refresh_file_snapshot(&job.id, &h);
                }
            }
            Err(e) => warn!("move failed: {e}"),
        }
        // The MOVING marker is removed when the guard drops, after the outcome is saved.
    }

    /// Moves the torrent's files and re-adds it at the new folder: pause, rename each file (copy and remove across
    /// volumes), forget and re-add, then check. A failure moves the files back. `tick_lock` is held only around
    /// the initial pause and the session delete/re-add swap — never across the blocking copy or rollback — so
    /// rule changes keep reaching other torrents right away.
    async fn do_move(&self, job: &MoveJob) -> Result<(), EngineError> {
        let old = job.old_folder.to_string_lossy().into_owned();
        let new = job.new_folder.to_string_lossy().into_owned();
        {
            let _tick = self.tick_lock.lock().await;
            // The user-visible state (paused_by, queued) stays in the metadata; only the handle is stopped.
            // A Recheck between the start of the move and this lock replaces the handle, so pause the one
            // the session holds now, not the one saved when the move started.
            match self.find(job.hash) {
                Some(h) => self.ensure_paused(&h).await,
                None => return Err(EngineError::not_found()),
            }
        }
        let only_files = job.only_files.clone();

        let done = match execute_moves(&job.moves, &job.progress) {
            Ok(done) => done,
            Err(fail) => {
                warn!("move stopped: {}", fail.error);
                let (code, message) = move_error(&fail.error);
                rollback(&fail.done);
                remove_empty_dirs(&job.new_folder, &job.rels, job.own_folder);
                return Err(EngineError::new(code, message));
            }
        };

        // Same path as Recheck: forget the torrent, then add it back at the new folder.
        let swap_err = {
            let _tick = self.tick_lock.lock().await;
            match self.session.delete(TorrentIdOrHash::Hash(job.hash), false).await {
                Err(e) => {
                    let (code, message) = classify_runtime_error(&format!("{e:#}"));
                    Some((true, EngineError::new(code, message)))
                }
                Ok(()) => match self
                    .readd_at(&job.id, job.torrent_bytes.clone(), only_files.clone(), new)
                    .await
                {
                    Ok(()) => None,
                    Err(e) => Some((false, e)),
                },
            }
        };
        if let Some((delete_failed, err)) = swap_err {
            rollback(&done);
            remove_empty_dirs(&job.new_folder, &job.rels, job.own_folder);
            if delete_failed {
                return Err(err);
            }
            {
                let _tick = self.tick_lock.lock().await;
                if let Err(back) = self
                    .readd_at(&job.id, job.torrent_bytes.clone(), only_files, old)
                    .await
                {
                    warn!("could not add the torrent back after a failed move: {back}");
                }
            }
            let (code, message) = match err.code {
                ErrorCode::DiskFull | ErrorCode::Permission => (err.code, err.message),
                _ => (
                    ErrorCode::Internal,
                    "Couldn't move the files. Try again.".to_string(),
                ),
            };
            return Err(EngineError::new(code, message));
        }
        // The files are at the new folder and the torrent points there. Tidy up the old one.
        remove_empty_dirs(&job.old_folder, &job.rels, job.own_folder);
        Ok(())
    }
}
