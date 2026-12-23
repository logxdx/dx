//! What the app asks for: add, pause, resume, retry, remove, limits, a new link, the list.

use super::*;

impl Downloads {
    // ---- public API (called from the engine) ------------------------------------------------------------------------

    /// Starts a download. Returns at once; the probe runs on the runtime.
    pub fn add(self: &Arc<Self>, url: &str, options_json: &str) -> Result<AddedDownload, EngineError> {
        let mut opts = parse_options(options_json)?;
        let convert_ext = convert_ext(opts.audio_format.as_deref());
        let (clean, auth) = parse_http_url(url)?;
        // Video and audio from a video site run as a stream of two plain files.
        let two_files = opts.parts.take();
        // The sound of a stream is taken out of its one saved track, so a stream may extract. Two plain files may not:
        // they are joined, which is a different post-step.
        if opts.extract_audio && two_files.is_some() {
            return Err(EngineError::new(ErrorCode::InvalidArgument, "Those download options aren't valid"));
        }
        if let Some(p) = two_files.as_ref() {
            if opts.stream.is_some() {
                return Err(EngineError::new(ErrorCode::InvalidArgument, "Those download options aren't valid"));
            }
            parse_http_url(&p.audio.url)?;
            opts.stream = Some(StreamSpec { kind: StreamKind::Parts, variant_id: "parts".to_string(), audio_id: None, segment_query: None, key_query: None, playlist_query: None });
        }
        let base_folder = opts
            .folder
            .clone()
            .filter(|f| !f.trim().is_empty())
            .unwrap_or_else(|| self.default_dir.to_string_lossy().into_owned());
        let requested_name = opts
            .name
            .as_deref()
            .map(sanitize_filename)
            .map(|n| if let Some(ext) = convert_ext { with_extension(&n, ext) } else { n });
        let should_sort = opts.sort.unwrap_or_else(|| self.sort_config.lock().enabled);
        // A playlist or album's own folder. A sorted download puts it inside the type folder once that is known (after the
        // probe); an unsorted one has it now, below the download folder.
        let subfolder = opts.subfolder.as_deref().map(crate::config::clean_folder_name).filter(|s| !s.is_empty());
        let (folder, stored_base, sort_pending, sort_category, sorted_into, sort_fallback) = if should_sort {
            (base_folder.clone(), Some(base_folder.clone()), true, opts.category.clone(), None, false)
        } else if let Some(sub) = subfolder.as_deref() {
            // A folder that can't be made (or a full disk, which the first write reports again) leaves the file in the download folder.
            match crate::relocate::resolve_type_subfolder(Path::new(&base_folder), sub) {
                Ok((dir, into, fell_back)) => (dir.to_string_lossy().into_owned(), None, false, None, into, fell_back),
                Err(_) => (base_folder.clone(), None, false, None, None, false),
            }
        } else {
            (base_folder.clone(), None, false, None, None, false)
        };
        let sort_folders = should_sort.then(|| self.sort_config.lock().folders.clone());
        let url_str = clean.to_string();
        // A playlist skips a video whose file is already there, without asking. Only where the file's place is known
        // now: a sorted add picks its type folder after the probe, which then answers for it (`auto_keep_if_skipped`).
        if let (Some(v), Some(n), false) = (opts.video.as_ref(), requested_name.as_deref(), should_sort) {
            if v.skip_existing && final_path(Path::new(&folder), n).is_file() {
                let mut e = EngineError::duplicate(String::new());
                e.message = "Already here".to_string();
                return Err(e);
            }
        }
        let block = self.first_block();
        let id = {
            let mut inner = self.inner.lock();
            let want_stream = opts.stream.as_ref().map(|s| (s.variant_id.clone(), s.audio_id.clone()));
            let same_stream = |r: &DlRecord| {
                r.stream.as_ref().map(|s| (s.variant_id.clone(), s.audio_id.clone())) == want_stream
            };
            if let Some(existing) = inner.records.values().find(|r| {
                (same_link(r, &url_str, &folder)
                    || (sort_pending
                        && r.base_folder.as_deref() == Some(base_folder.as_str())
                        && same_link(r, &url_str, &r.folder)))
                    && same_stream(r)
                    && r.extract_audio == opts.extract_audio
                    && r.audio_convert.as_ref().map(|c| c.format.as_str()) == opts.audio_format.as_deref().filter(|_| convert_ext.is_some())
            }) {
                let mut e = EngineError::duplicate(existing.id.clone());
                e.message = "This link is already in your downloads".to_string();
                return Err(e);
            }
            let id = self.new_id(&inner);
            // Governance blocks: the record is created paused and nothing touches the network until it clears.
            let (reason, tag) = match &block {
                Some(tag) => {
                    let r = if opts.paused { PauseReason::User } else { reason_for_tag(tag) };
                    (Some(r), Some(tag.clone()))
                }
                None => (None, None),
            };
            let (state, _) = match reason {
                Some(r) => step(State::None, Event::AddBlocked(r)),
                None => step(State::None, Event::Add { url_ok: true }),
            };
            let paused_tag = match reason {
                Some(PauseReason::User) => Some("user".to_string()),
                Some(PauseReason::Storage) => Some(storage_pause_tag(tag.as_deref(), None)),
                Some(_) => tag,
                None => None,
            };
            let rec = DlRecord {
                paused_tag,
                id: id.clone(),
                url: url_str,
                state,
                folder,
                requested_name,
                keep_name: opts.keep_name,
                base_folder: stored_base,
                sort_pending,
                sorted_into,
                sort_fallback,
                subfolder: if sort_pending { subfolder.clone() } else { None },
                sort_category,
                sort_folders,
                video: opts.video.clone().filter(|v| !v.origin.is_empty()),
                added_at: now_secs(),
                down_limit_bps: opts.down_limit_bps.unwrap_or(0),
                segments: opts.segments.unwrap_or(1),
                start_paused: opts.paused && block.is_none(),
                allow_lan: opts.allow_lan,
                page_url: clean_page_url(opts.page_url.as_deref()),
                // Only meaningful with a page to read again; without one there is nothing to mark.
                from_read: opts.from_read && clean_page_url(opts.page_url.as_deref()).is_some(),
                origin: Some(clip_text(opts.origin.as_deref(), 200)).filter(|o| !o.is_empty()),
                sound: opts.sound,
                stats: opts.stats.clone().and_then(StatsTag::cleaned),
                extract_audio: opts.extract_audio,
                secret_link: opts.secret_link,
                debrid_job_id: opts.debrid_job_id.clone(),
                file_key: opts.file_key.clone(),
                audio_convert: convert_ext.map(|ext| AudioConvert {
                    format: ext.to_string(),
                    // Opus keeps the site's packets, so there is no bit rate to record.
                    kbps: if ext == "mp3" { opts.mp3_bitrate.unwrap_or(0) } else { 0 },
                    title: clip_text(opts.audio_title.as_deref(), 200),
                    artist: clip_text(opts.audio_artist.as_deref(), 200),
                    cover_path: opts.audio_cover_path.clone().unwrap_or_default(),
                    album: clip_text(opts.audio_album.as_deref(), 200),
                    track: opts.audio_track.unwrap_or(0).min(u16::MAX as u32),
                    // A size smaller than the place is wrong, and a size with no place says nothing: both are dropped.
                    track_total: match opts.audio_track.unwrap_or(0) {
                        0 => 0,
                        t => opts.audio_track_total.filter(|n| *n >= t).unwrap_or(0).min(u16::MAX as u32),
                    },
                    as_is: opts.audio_as_is,
                }),
                timing: Timing::new(),
                stream: opts.stream.as_ref().map(|s| StreamRec {
                    kind: s.kind,
                    variant_id: s.variant_id.clone(),
                    audio_id: s.audio_id.clone(),
                    segment_query: s.segment_query.clone(),
                    key_query: s.key_query.clone(),
                    playlist_query: s.playlist_query.clone(),
                    segments_done: 0,
                    segments_total: 0,
                    chunks: opts.stream_chunks.unwrap_or(super::stream::DEFAULT_IN_FLIGHT as u32),
                }),
                ..DlRecord::default()
            };
            let h = opts.headers.clone().unwrap_or_default();
            let mut rec = rec;
            let host_cookies = h.host_cookies();
            // Sign-in details stay in memory. Only the fact that they are needed is saved.
            rec.needs_login = auth.is_some()
                || h.cookie.is_some()
                || !host_cookies.is_empty()
                || has_secret_query(&rec.url)
                || rec.secret_link;
            rec.link_login = auth.is_some();
            rec.keep_link = keeps_whole_link(&rec, auth.is_some() || h.cookie.is_some() || !host_cookies.is_empty());
            inner.live.insert(
                id.clone(),
                Live {
                    auth,
                    extra: h.extra_pairs(),
                    cookie: h.cookie,
                    referer: h.referer,
                    user_agent: h.user_agent,
                    origin: h.origin,
                    retry_origin: h.retry_origin,
                    host_cookies,
                    two_files,
                    ..Live::default()
                },
            );
            inner.records.insert(id.clone(), rec);
            id
        };
        self.save();
        if block.is_some() {
            // Paused by governance: the probe runs when the transfer starts (`transfer` probes an unnamed record).
            return Ok(AddedDownload { id, refresh_link: false });
        }
        // Persist and Probe are the effects of the `Add` row.
        // The handle is stored while the list is locked, so a fast probe that starts the transfer can't have its
        // transfer handle overwritten by this one afterwards.
        {
            let mut inner = self.inner.lock();
            self.start_task(inner.live.entry(id.clone()).or_default(), &id, true);
        }
        Ok(AddedDownload { id, refresh_link: false })
    }

    pub fn pause(self: &Arc<Self>, id: &str) -> Result<(), EngineError> {
        self.state_of(id).ok_or_else(EngineError::not_found)?;
        let mut marked = false;
        // What it is now and what the pause does to it are decided in one lock, so a link taken meanwhile can't leave a
        // wait unmarked and the download running behind an Ok.
        self.dispatch_if(id, None, None, |r, _| match r.state {
            // Nothing runs while it waits for its link, so the pause is a saved mark (`resume_paused`): the link it
            // takes next leaves it paused, as for one you paused before a restart. Pause all and Stop Maglev reach the
            // rows waiting for their link this way, whose page the app reads again as soon as it opens.
            State::NeedsLink => {
                marked = !std::mem::replace(&mut r.resume_paused, true);
                None
            }
            // A probing download, and one that governance paused, can be held by the user too (Pause all). The hold
            // ends and the pause begins in the same lock, so nothing can find it queued in between.
            State::Downloading | State::Queued | State::Resolving => Some(Self::user_pause(r)),
            State::Paused(p) if p != PauseReason::User => Some(Self::user_pause(r)),
            _ => None,
        });
        if marked {
            self.save();
        }
        Ok(())
    }

    /// The user's pause of a download that runs, waits in the queue or is held by a rule: it ends a held start and an
    /// earlier Resume anyway.
    fn user_pause(r: &mut DlRecord) -> Event {
        r.start_paused = false;
        r.allowed_anyway = false;
        Event::UserPause
    }

    /// "Resume anyway": exempt the download from the rule tags, then resume it.
    /// `held` when the resume admission held it as Storage full for room.
    pub fn resume_anyway(self: &Arc<Self>, id: &str) -> Result<Admitted, EngineError> {
        self.state_of(id).ok_or_else(EngineError::not_found)?;
        self.update(id, |r, _| r.allowed_anyway = true);
        let held = self.resume(id)?;
        // A download that is already queued or running only needs a governance pass.
        self.pump();
        Ok(held)
    }

    /// `held` when the resume admission held it as Storage full for room, so the app can say why it didn't start.
    pub fn resume(self: &Arc<Self>, id: &str) -> Result<Admitted, EngineError> {
        self.state_of(id).ok_or_else(EngineError::not_found)?;
        // A wait for its link that keeps a pause (`resume_paused`, from Pause all, Stop Maglev or a pause before the
        // restart that lost its link): Resume takes the mark away and saves that, so the link it takes next runs it.
        // Nothing runs before that link. Under the lock `refresh_url` reads the mark in, so a link either finds it or not.
        if self.update(id, |r, _| r.state == State::NeedsLink && std::mem::take(&mut r.resume_paused)) == Some(true) {
            self.save();
            return Ok(Admitted::GO);
        }
        // A file already in the folder needs its answer first (`resolve_existing`); a resume must not skip it.
        if self.is_held(id) {
            return Ok(Admitted::GO);
        }
        {
            // Added with `paused: true` and its first link check not yet through: the check pauses it when it ends. The
            // check ends under this same lock, so either it already paused the download (handled below) or it finds
            // the hold gone and starts the download as any other.
            let _start = self.start_lock.lock();
            if matches!(self.state_of(id), Some(State::Resolving | State::Queued)) {
                self.update(id, |r, _| r.start_paused = false);
                return Ok(Admitted::GO);
            }
        }
        // The check and the step it allows run under the admission lock: another resume or a storage clear can't take
        // the same room in between. Let go before the governance pass, which takes it itself.
        let admission = self.admission();
        if matches!(self.state_of(id), Some(State::Paused(_))) {
            let room = self.resume_admission(id);
            if !room.held {
                self.dispatch(id, Event::UserResume);
                drop(admission);
                self.pump();
            } else {
                // No room above the storage reserve: it stays paused, now as Storage full, and writes nothing. It goes on
                // by itself once the governance pass finds that room (`govern`), like any storage pause.
                self.dispatch_tagged(
                    id,
                    Event::UserResumeBlocked(PauseReason::Storage),
                    Some(crate::scheduler::TAG_STORAGE_FULL),
                );
                return Ok(room);
            }
        }
        Ok(Admitted::GO)
    }

    /// Retry from an error. After `FILE_CHANGED` it is a restart: the old bytes belong to a different file. `held` when
    /// the resume admission held it as Storage full for room, so the app can say why it didn't start.
    pub fn retry(self: &Arc<Self>, id: &str) -> Result<Admitted, EngineError> {
        self.retry_as(id, false)
    }

    /// The retry Maglev schedules itself, with nobody tapping. It is the same as `retry` except for a download added
    /// to wait for you: without room that one stays paused by you, because no one asked it to start.
    pub fn retry_auto(self: &Arc<Self>, id: &str) -> Result<Admitted, EngineError> {
        self.retry_as(id, true)
    }

    /// A tap on Try again is the person's own start, so a queued add that has no room is held as Storage full and goes
    /// by itself once the room is back (Kotlin has already cleared its Not started mark and won't resume it again
    /// after a `held` answer). An automatic retry leaves it paused by you: it never started on its own.
    fn retry_as(self: &Arc<Self>, id: &str, auto: bool) -> Result<Admitted, EngineError> {
        let s = self.state_of(id).ok_or_else(EngineError::not_found)?;
        if s == State::Finished {
            return self.redownload(id).map(|_| Admitted::GO);
        }
        // Start over on a download waiting for a new link, from 0 on the link it has, as FILE_CHANGED's Start over
        // does: only when that link sent the file whole with nothing to prove it and is saved whole
        // (`starts_over_in_place`). Any other wait is refused as before: its bytes stay, and a new link is the way on.
        if s == State::NeedsLink && self.update(id, |r, _| starts_over_in_place(r)).unwrap_or(false) {
            return self.start_over_with(id, None, None).map(|_| Admitted::GO);
        }
        let State::Error(e) = s else {
            return Err(EngineError::new(ErrorCode::InvalidState, "Only a failed download can be retried"));
        };
        // A failed join runs the join again; nothing is fetched.
        if e == DlError::MuxFailed {
            self.dispatch(id, Event::RetryMux);
            return Ok(Admitted::GO);
        }
        if matches!(e, DlError::FileChanged | DlError::ChangedWhileDownloading | DlError::ChecksumMismatch) {
            let changed = e != DlError::ChecksumMismatch;
            self.update_side(id, |rec, live| {
                delete_partial(rec);
                rec.held = 0;
                // A different file: the time, finish and bytes counted so far belong to the old one.
                if changed {
                    rec.timing.reset();
                    live.acct = Some(0);
                }
                rec.validator = None;
                rec.size = None;
                rec.resumable = false;
                // A different file: splitting may be tried again after the new probe.
                rec.split_off = false;
                rec.boost_off = false;
            });
        }
        // Wi-Fi-only, VPN-only, offline and the other reasons gate the request here too.
        if let Some(tag) = top_block(&self.blocked_for(id)).cloned() {
            self.dispatch_blocked(
                id,
                Event::UserRetryBlocked(reason_for_tag(&tag)),
                Event::UserRetryBlocked(PauseReason::User),
                Some(tag.as_str()),
            );
            return Ok(Admitted::GO);
        }
        // A retry lets the download write again, so it is admitted like a resume, under the same lock, and held as
        // Storage full without the room; the governance pass lets it go once the room is back. Auto-retry's too: a
        // retry scheduled again for a download that had given up (auto-retry turned back on, Keep trying turned on)
        // was counted by no one while it failed, so others may have taken its room.
        let _admission = self.admission();
        if !matches!(self.state_of(id), Some(State::Error(_))) {
            return Ok(Admitted::GO);
        }
        let room = self.resume_admission(id);
        if room.held {
            self.dispatch_blocked(
                id,
                Event::UserRetryBlocked(PauseReason::Storage),
                Event::UserRetryBlocked(if auto { PauseReason::User } else { PauseReason::Storage }),
                Some(crate::scheduler::TAG_STORAGE_FULL),
            );
            return Ok(room);
        }
        self.dispatch(id, Event::UserRetry);
        Ok(Admitted::GO)
    }

    /// Download again: a finished download whose file was deleted outside Maglev. Kotlin looked at the file before
    /// calling (it also checks the copy in a custom folder, which Rust can't see). Every byte the record held belongs
    /// to the deleted file, so the download starts from 0. The name stays: the old file is gone, so the finish takes
    /// the same name, and only a file that came back meanwhile makes it pick a free one.
    fn redownload(self: &Arc<Self>, id: &str) -> Result<(), EngineError> {
        let present = self
            .update(id, |r, _| !r.name.is_empty() && final_path(Path::new(&r.folder), &r.name).exists())
            .ok_or_else(EngineError::not_found)?;
        if present {
            return Err(EngineError::new(ErrorCode::InvalidState, "The file is still there"));
        }
        self.update_side(id, |rec, live| {
            delete_partial(rec);
            rec.held = 0;
            rec.timing.reset();
            live.acct = Some(0);
            rec.validator = None;
            rec.size = None;
            rec.resumable = false;
            rec.split_off = false;
            rec.boost_off = false;
            rec.mux_needed = false;
            rec.mux_progress = None;
            rec.notice = None;
            rec.status = None;
            if let Some(s) = rec.stream.as_mut() {
                s.segments_done = 0;
                s.segments_total = 0;
            }
        });
        if let Some(tag) = top_block(&self.blocked_for(id)).cloned() {
            self.dispatch_tagged(id, Event::UserRedownloadBlocked(reason_for_tag(&tag)), Some(tag.as_str()));
            return Ok(());
        }
        self.dispatch(id, Event::UserRedownload);
        Ok(())
    }

    pub fn remove(self: &Arc<Self>, id: &str, delete_files: bool) -> Result<(), EngineError> {
        if self.state_of(id).is_none() {
            return Err(EngineError::not_found());
        }
        self.dispatch(id, Event::Remove { delete_files });
        Ok(())
    }

    /// Cancel on a download's own notification: removes it with its unfinished file, and refuses one that has finished,
    /// whose file is the user's now. A notification can still offer Cancel a moment after the finish, so the check and
    /// the removal run under the one lock a finish also takes: nothing can finish between them.
    pub fn cancel_unfinished(self: &Arc<Self>, id: &str) -> Result<(), EngineError> {
        let mut finished = false;
        let done = self.dispatch_if(id, None, None, |rec, _| {
            finished = rec.state == State::Finished;
            (!finished).then_some(Event::Remove { delete_files: true })
        });
        if finished {
            return Err(EngineError::new(ErrorCode::InvalidState, "This download has finished"));
        }
        done.map(|_| ()).ok_or_else(EngineError::not_found)
    }

    pub fn set_limits(&self, id: &str, json: &str) -> Result<(), EngineError> {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct L {
            down_limit_bps: Option<u64>,
        }
        let l: L = serde_json::from_str(json)
            .map_err(|_| EngineError::new(ErrorCode::InvalidArgument, "Those limits aren't valid"))?;
        let v = l.down_limit_bps.unwrap_or(0);
        self.update(id, |rec, _| rec.down_limit_bps = v).ok_or_else(EngineError::not_found)?;
        self.save();
        Ok(())
    }

    /// Probes a link for the add sheet. Nothing is stored.
    pub async fn probe_url(&self, url: &str, options_json: &str) -> Result<ProbeResult, EngineError> {
        let opts = parse_options(options_json)?;
        let (clean, auth) = parse_http_url(url)?;
        if self.network_blocked() {
            return Err(EngineError::new(ErrorCode::Blocked, BLOCKED_MSG));
        }
        let (client, _) = self.scoped_client(clean.as_str(), opts.allow_lan).await?;
        let h = opts.headers.unwrap_or_default();
        let hdrs = LinkHeaders::from_options(&h);
        match probe_any(&client, clean.as_str(), auth.as_ref(), &hdrs).await {
            Ok((r, _)) => Ok(ProbeResult {
                content_type: r.content_type.clone(),
                name: {
                    let n = opts.name.as_deref().map(sanitize_filename).unwrap_or(r.name);
                    match convert_ext(opts.audio_format.as_deref()) { Some(ext) => with_extension(&n, ext), None => n }
                },
                size: r.info.size,
                resumable: r.info.resumable,
                splittable: r.ranges_ok && r.info.resumable && r.info.validator.as_deref().is_some_and(|v| !v.trim().is_empty()),
                url_display: display_url(&r.final_url),
            }),
            Err(f) => Err(probe_error(f)),
        }
    }

    /// Gives a download a new link. A `NeedsLink` download takes a link to the same file and goes back in the queue;
    /// another file is `FILE_CHANGED`, as it always was. A paused plain-file download takes a link to the same file
    /// (`paused_link_fit`) and stays paused (the app resumes it when it was the one that paused it). Another file, a
    /// server that can't continue, or a record that never knew its size and ETag changes nothing and answers
    /// `FILE_CHANGED`; the app then offers "Start over with this link", which is `options.restart`. A link read from
    /// another video than the one a `NeedsLink` download holds bytes of (`another_video`) is `FILE_CHANGED` too, and
    /// changes nothing. Only a paused download starts over through a pasted link (`options.restart`): a `NeedsLink` one
    /// refuses it with `INVALID_STATE`. Pasting the same link again starts a `NeedsLink` download over when that link
    /// sent the file whole with nothing to prove it (`unproven_whole`).
    pub async fn refresh_url(self: &Arc<Self>, id: &str, url: &str, options_json: &str) -> Result<(), EngineError> {
        let opts = parse_options(options_json)?;
        let (clean, auth) = parse_http_url(url)?;
        let (state, size, validator, is_stream, old_url, old_lan, old_pinned, other_video, unproven) = self
            .update(id, |r, _| {
                let other = r.held > 0 && another_video(r, &opts);
                (
                    r.state,
                    r.size,
                    r.validator.clone(),
                    r.stream.is_some(),
                    r.url.clone(),
                    r.allow_lan,
                    r.lan_pinned.clone(),
                    other,
                    r.unproven_whole,
                )
            })
            .ok_or_else(EngineError::not_found)?;
        let paused = matches!(state, State::Paused(_));
        if state != State::NeedsLink && !paused {
            let msg = if matches!(state, State::Downloading | State::Queued | State::Resolving) {
                "Pause the download first, then give it a new link"
            } else {
                "This download doesn't need a new link"
            };
            return Err(EngineError::new(ErrorCode::InvalidState, msg));
        }
        if opts.restart && !paused {
            return Err(EngineError::new(ErrorCode::InvalidState, "Only a paused download can start over with a new link"));
        }
        // A kept link given back late (the Keystore failed for a moment at the start): only to the wait it was kept for,
        // and only for the saved path, so a link left from an older link of this download never points it elsewhere.
        if opts.kept_link
            && !self.update(id, |r, _| lost_kept_link(r) && safe_url(clean.as_str()) == r.url).unwrap_or(false)
        {
            return Err(EngineError::new(ErrorCode::InvalidState, "This download doesn't wait for that link"));
        }
        if opts.restart && is_stream {
            // A stream's segments are proven one by one, so it never starts over; it takes a fresh link, as `retry`.
            return Err(EngineError::new(ErrorCode::InvalidState, "A video stream takes a new link; it doesn't start over"));
        }
        if self.network_blocked() {
            return Err(EngineError::new(ErrorCode::Blocked, BLOCKED_MSG));
        }
        if is_stream {
            // A stream's segment list can't be compared while paused; it takes a new link when it needs one.
            if paused {
                return Err(EngineError::new(ErrorCode::InvalidState, "A video stream takes a new link only when it needs one"));
            }
            return self.refresh_stream_url(id, clean, auth, opts).await;
        }
        if state == State::NeedsLink && other_video && !opts.restart {
            // `link_matches` takes any link for a record that never knew its size or ETag, so a link read from another
            // video is refused here, as a stream refuses it: nothing changes, the bytes and the page included, and the
            // download still waits for a link to its own video.
            return Err(EngineError::new(ErrorCode::FileChanged, FILE_CHANGED_MSG));
        }
        // A device on the user's network they allowed once stays allowed for a new link to the same host (or one of
        // its pinned addresses), with the addresses it was pinned to; the app never sends the permission again.
        let new_host = host_of(clean.as_str());
        let same_host = old_lan && new_host == host_of(&old_url);
        let carry = old_lan && (same_host || old_pinned.contains(&new_host));
        let allow_lan = opts.allow_lan || carry;
        let (client, pinned) = if same_host && !old_pinned.is_empty() {
            (self.client_for(clean.as_str(), true, &old_pinned)?, old_pinned)
        } else {
            self.scoped_client(clean.as_str(), allow_lan).await?
        };
        let h = opts.headers.clone().unwrap_or_default();
        let (reply, found) = probe_any(&client, clean.as_str(), auth.as_ref(), &LinkHeaders::from_options(&h))
            .await
            .map_err(probe_error)?;
        // The overlap slices of a share link go to the file's address it was just read to, never to its page.
        let (slice_url, slice_hdrs) = match &found {
            Some(d) => (d.url.clone(), LinkHeaders::from_options(&h).for_direct(d)),
            None => (clean.to_string(), LinkHeaders::from_options(&h)),
        };
        let bind = NewLinkBind { clean: &clean, final_url: &reply.final_url, auth, opts: &opts, allow_lan, pinned };

        if opts.restart {
            return self.start_over(id, &bind, &reply);
        }
        if state == State::NeedsLink {
            // As it always was: the old comparison, the record's facts untouched.
            let same = link_matches(size, validator.as_deref(), &reply.info);
            if same && unproven && clean.as_str() == old_url {
                // The same link that sent the file whole with nothing to prove it: resuming would only meet the same
                // answer and wait again, so it starts over from 0 on it. A link that sent a real page keeps the bytes.
                // Checked again under the lock that deletes the bytes: the wait must still hold this same link, unproven.
                // A download you paused before the restart (`resume_paused`) starts over paused by you, unless this is
                // the link added again as a plain Download (`start`). Added again with Add to queue (`paused`), it
                // starts over paused by you whether or not it was marked.
                return self.start_over_with(id, Some((&bind, &reply)), Some((clean.as_str(), !opts.start)));
            }
            // The link and the step under one lock, and only while it still waits: a Start over or a Remove that came
            // while the link was probed has moved it on, and this link must not re-point what runs now.
            // The same link added again with Add to queue (`paused`) takes the link and stays paused: the hold goes on
            // with the link and comes off with the pause (`hold_after_link`), both under `start_lock`, which the queue
            // takes to start a download, so nothing starts it in between, and a list saved in between restores it paused.
            let _start = self.start_lock.lock();
            let mut waited = false;
            let mut held = false;
            self.dispatch_if(id, None, None, |rec, live| {
                if rec.state != State::NeedsLink {
                    return None;
                }
                // A kept link given back is checked again in the step that takes it: the wait it was kept for and the
                // saved path, so a link pasted while it was probed is never overwritten by the stored one.
                if opts.kept_link && !(lost_kept_link(rec) && safe_url(clean.as_str()) == rec.url) {
                    return None;
                }
                if same {
                    bind.apply(rec, live);
                    // The hold is set in the same locked step that gives the link and saves it, so a list saved before
                    // the pause below restores the download paused. Add to queue keeps it. A download you paused before
                    // the restart that lost its link (`resume_paused`) takes it too, unless this is the link added again
                    // as a plain Download (`start`), which is you starting it. A plain Download takes a leftover one away.
                    // The mark itself goes in this step whatever the answer (`dispatch.rs`, leaving `needs_link`).
                    rec.start_paused = opts.paused || (rec.resume_paused && !opts.start);
                    held = rec.start_paused;
                }
                waited = true;
                Some(Event::NewLink { matches: same })
            });
            if !waited {
                return Err(if self.state_of(id).is_none() {
                    EngineError::not_found()
                } else {
                    EngineError::new(ErrorCode::InvalidState, CHANGED_MEANWHILE_MSG)
                });
            }
            if same {
                self.hold_after_link(id, held);
                drop(_start);
                self.pump();
                return Ok(());
            }
            return Err(EngineError::new(ErrorCode::FileChanged, FILE_CHANGED_MSG));
        }

        // Same size but no ETag or date to vouch for it (another host's mirror rarely repeats them): the paused
        // download has stopped writing, so slices of the new link are compared with the bytes on disk, off the lock.
        let plan = self.update(id, |rec, live| OverlapPlan::take(rec, live, &reply.info)).flatten();
        let overlap = match &plan {
            Some(p) => Some(overlap_matches(&client, &slice_url, if found.is_some() { None } else { bind.auth.as_ref() }, &slice_hdrs, p).await),
            None => None,
        };
        // The checks took a while. Under one lock: still paused (it may have been resumed), still the same file and
        // bytes as the record holds now, then the link and the transition together.
        let mut refusal: Option<EngineError> = None;
        let stepped = self.dispatch_if(id, None, None, |rec, live| {
            if !matches!(rec.state, State::Paused(_)) || plan.as_ref().is_some_and(|p| !p.still_holds(rec)) {
                refusal = Some(EngineError::new(ErrorCode::InvalidState, CHANGED_MEANWHILE_MSG));
                return None;
            }
            if let Err(msg) = paused_link_fit(rec.size, rec.validator.as_deref(), rec.held, &reply.info, overlap) {
                refusal = Some(EngineError::new(ErrorCode::FileChanged, msg));
                return None;
            }
            bind.apply(rec, live);
            // The file's facts as this link states them: the same size and ETag, and its own resume support.
            rec.size = reply.info.size;
            rec.validator = reply.info.validator.clone();
            // Equal bytes vouch for a link with no ETag or date: it resumes with a plain Range (no validator).
            rec.resumable = reply.info.resumable || (overlap == Some(true) && link_can_continue(&reply.info));
            rec.parts_ok = reply.ranges_ok;
            if let Some(p) = plan.as_ref().filter(|_| overlap == Some(true)) {
                // A resume trusts the record on disk only when its validator is the link's own (or both have none), so
                // the bytes the overlap vouched for are recorded under the new validator, split layout and all.
                let folder = PathBuf::from(&rec.folder);
                let mut sc = Sidecar::new(&reply.final_url, &rec.name, rec.size, rec.validator.clone()).with_origin(sidecar_origin(rec));
                sc.segments = p.segments.clone();
                let _ = sc.save(&sidecar_path(&folder, &rec.name));
            }
            Some(Event::NewLink { matches: true })
        });
        match (stepped, refusal) {
            (_, Some(e)) => Err(e),
            (Some(_), None) => Ok(()),
            (None, None) => Err(EngineError::not_found()),
        }
    }

    /// "Start over with this link": the bytes so far belong to the old file, so they go with its name, size and ETag
    /// (a name the user typed stays). The link is bound and the download probes it, or stays paused for a rule that
    /// holds it; a transfer that later finds no name probes before it writes. All of it, the transition included,
    /// happens under one lock and only while the download is still paused (or still waiting for a link with bytes
    /// held), so no transfer is writing and a Resume can't slip in between.
    pub(super) fn start_over(self: &Arc<Self>, id: &str, bind: &NewLinkBind<'_>, reply: &ProbeReply) -> Result<(), EngineError> {
        self.start_over_with(id, Some((bind, reply)), None)
    }

    /// Start over, with a new link and what its probe found, or on the link the download has (`None`: Start over on
    /// a download waiting for a new link, whose bytes no link can prove). A new link is taken while paused, or, with
    /// `same_link` set, by a wait for a link that holds bytes and still has that very link marked `unproven_whole`
    /// (all checked under the deleting lock; a wait that moved on meanwhile is `INVALID_STATE`). The probe that
    /// follows reads the file's facts again. With `same_link`'s flag set, a wait you had paused before the restart
    /// (`resume_paused`) starts over paused by you instead, in the same step, so the page read never starts it. The
    /// same link added again with Add to queue (the link's `paused`) always starts over paused by you: never a start.
    fn start_over_with(
        self: &Arc<Self>,
        id: &str,
        link: Option<(&NewLinkBind<'_>, &ProbeReply)>,
        same_link: Option<(&str, bool)>,
    ) -> Result<(), EngineError> {
        // A user pause is lifted by Start over; a rule that holds the download still holds it.
        let tag = top_block(&self.blocked_for(id)).cloned();
        let ev = match tag.as_deref() {
            Some(t) => Event::UserStartOverBlocked(reason_for_tag(t)),
            None => Event::UserStartOver,
        };
        let mut moved_on = false;
        let in_place = link.is_none();
        let queued = link.is_some_and(|(bind, _)| bind.opts.paused);
        let stepped = self.dispatch_if(id, tag.as_deref(), None, |rec, live| {
            // With a new link (already probed): paused, or the same-link case of a wait with bytes held that is still
            // unproven on that link. On the link it has: only what `starts_over_in_place` allows. Checked here, since
            // the bytes go in this same step.
            let may = if in_place {
                starts_over_in_place(rec)
            } else if let Some((u, _)) = same_link {
                rec.state == State::NeedsLink && rec.held > 0 && rec.unproven_whole && rec.url == u
            } else {
                matches!(rec.state, State::Paused(_))
            };
            if !may {
                return None;
            }
            delete_partial(rec);
            rec.held = 0;
            rec.timing.reset();
            live.acct = Some(0);
            rec.split_off = false;
            rec.boost_off = false;
            rec.notice = None;
            rec.name = String::new();
            rec.page_on_resume = false;
            rec.unproven_whole = false;
            rec.error = None;
            match link {
                Some((bind, reply)) => {
                    bind.apply(rec, live);
                    rec.size = reply.info.size;
                    rec.validator = reply.info.validator.clone();
                    rec.resumable = reply.info.resumable;
                    rec.parts_ok = reply.ranges_ok;
                }
                None => {
                    // The old file's facts go with its bytes; the probe reads the link's own.
                    rec.size = None;
                    rec.validator = None;
                    rec.resumable = false;
                }
            }
            moved_on = true;
            if same_link.is_some_and(|(_, keep)| (keep && rec.resume_paused) || queued) {
                return Some(Event::UserStartOverBlocked(PauseReason::User));
            }
            Some(ev)
        });
        match stepped {
            Some(_) if moved_on => Ok(()),
            Some(_) | None if self.state_of(id).is_none() => Err(EngineError::not_found()),
            _ => Err(EngineError::new(ErrorCode::InvalidState, CHANGED_MEANWHILE_MSG)),
        }
    }

    /// A download that took its new link while it holds `start_paused`, set in the step that gave the link: the link
    /// added again with Add to queue, or a download you had paused before the restart that lost its link
    /// (`resume_paused`). The hold ends and the pause by you begins in one lock, as at the end of a first check. The
    /// caller holds `start_lock` from the step that gave the link, so the queue can't start it in between.
    /// `held` is false for a plain Download of the same link: it already took the hold away with the link, in the same
    /// step, and starts, so a row that waited for its link never ends up paused with no Not started mark.
    pub(super) fn hold_after_link(self: &Arc<Self>, id: &str, held: bool) {
        if !held {
            return;
        }
        self.dispatch_if(id, None, None, |r, _| {
            if !(r.start_paused && r.state == State::Queued) {
                return None;
            }
            r.start_paused = false;
            Some(Event::UserPause)
        });
    }

    /// The engine's network word: metered or not. Only splits bytes; never pauses anything.
    pub fn set_metered(&self, metered: bool) {
        self.metered.store(metered, Ordering::Relaxed);
    }

    /// The default network changed from one live network to another. A socket opened on the
    /// old network is dead, but nothing tells the transfer until a read timeout. Every working or probing download
    /// (streams included) gets its task aborted and started again at once: the transfer resumes from the written
    /// position (sidecar, Range) on the new network. No state change, no `paused_by`, no attempt counted.
    pub fn network_changed(self: &Arc<Self>) {
        let mut guard = self.inner.lock();
        let inner = &mut *guard;
        for (id, rec) in inner.records.iter() {
            let resolving = match rec.state {
                State::Downloading => false,
                State::Resolving => true,
                _ => continue,
            };
            self.start_task(inner.live.entry(id.clone()).or_default(), id, resolving);
        }
    }

    /// The one-second timing pass, called from the engine's governance tick. `elapsed` is the wall time
    /// since the previous pass. Time counts for a download in `Downloading` or `Verifying` (the join), bytes only in
    /// `Downloading`; the list is written at most every `TIMING_SAVE_EVERY` while something is timed, so a kill
    /// loses no more than that.
    pub fn account(&self, elapsed: Duration, metered: bool) {
        self.metered.store(metered, Ordering::Relaxed);
        let mut any = false;
        {
            let mut guard = self.inner.lock();
            let inner = &mut *guard;
            for (id, rec) in inner.records.iter_mut() {
                let live = inner.live.entry(id.clone()).or_default();
                any |= account_one(rec, live, elapsed, metered);
            }
        }
        if any && self.last_save.lock().elapsed() >= TIMING_SAVE_EVERY {
            self.save();
        }
    }

    pub fn snapshots(&self) -> Vec<Value> {
        let inner = self.inner.lock();
        let mut recs: Vec<&DlRecord> = inner.records.values().collect();
        recs.sort_by(|a, b| a.added_at.cmp(&b.added_at).then_with(|| a.id.cmp(&b.id)));
        recs.into_iter()
            .map(|r| {
                let bps = inner.live.get(&r.id).map(|l| l.bps).unwrap_or(0);
                let stalled = r.state == State::Downloading && inner.live.get(&r.id).map(|l| l.stalled).unwrap_or(false);
                let eta: i64 = match (r.size, r.state) {
                    (Some(total), State::Downloading) if bps > 0 => (total.saturating_sub(r.held) / bps) as i64,
                    _ => -1,
                };
                let name = if !r.name.is_empty() {
                    r.name.clone()
                } else {
                    r.requested_name
                        .clone()
                        .or_else(|| super::content_disposition::filename_from_url(&r.url).map(|n| sanitize_filename(&n)))
                        .unwrap_or_else(|| "Download".to_string())
                };
                json!({
                    "id": r.id,
                    "url_display": if r.secret_link { origin_only(&r.url).trim_end_matches('/').to_string() } else { display_url(&r.url) },
                    "name": name,
                    "state": state_name(r.state),
                    "paused_by": if matches!(r.state, State::Paused(_)) { r.paused_tag.clone() } else { None },
                    "allowed_anyway": r.allowed_anyway,
                    "page_url": r.page_url,
                    "from_read": r.from_read,
                    "origin": r.origin,
                    "sound": r.sound,
                    "stats": r.stats,
                    "size": r.size,
                    "downloaded": r.held,
                    "down_bps": bps,
                    "stalled": stalled,
                    "eta": eta,
                    "segments_active": if r.state == State::Downloading {
                        inner.live.get(&r.id).and_then(|l| l.parts.as_ref()).map(|p| p.active()).unwrap_or(1)
                    } else {
                        0
                    },
                    "down_limit_bps": r.down_limit_bps,
                    "resumable": r.resumable || r.stream.is_some(),
                    "stream": r.stream.as_ref().map(|s| json!({
                        "kind": s.kind,
                        "segments_done": s.segments_done,
                        "segments_total": s.segments_total,
                    })),
                    "mux_needed": r.mux_needed && r.state == State::Verifying,
                    "remux_to_mp4": r.remux_to_mp4,
                    "extract_audio": r.extract_audio,
                    "audio_convert": r.audio_convert,
                    "mux_progress": if r.mux_needed && r.state == State::Verifying { r.mux_progress } else { None },
                    "folder": r.folder,
                    "existing": r.existing,
                    "kept_existing": r.kept_existing,
                    "debrid_job_id": r.debrid_job_id,
                    "secret_link": r.secret_link,
                    "unproven_whole": starts_over_in_place(r),
                    // You paused it before the restart that lost its link: the link it takes leaves it paused.
                    "keeps_pause": r.state == State::NeedsLink && r.resume_paused,
                    // A restart couldn't give back the whole link of a link whose only secret was its query.
                    "link_not_kept": lost_kept_link(r),
                    "file_key": r.file_key,
                    "sorted_into": r.sorted_into,
                    "sort_fallback": r.sort_fallback,
                    "added_at": r.added_at,
                    "error": r.error,
                    "notice": r.notice,
                    "active_secs": r.timing.active_secs(),
                    "finished_at": r.timing.finished_at,
                    "session_bytes": r.timing.session_bytes,
                    "bytes_wifi": r.timing.bytes_wifi,
                    "bytes_mobile": r.timing.bytes_mobile,
                    "boost_mobile_bytes": r.timing.boost_mobile_bytes,
                    "segments_mobile": if r.state == State::Downloading {
                        inner.live.get(&r.id).map(|l| l.parts.as_ref().map(|p| p.mobile_active()).unwrap_or(l.stream_mobile)).unwrap_or(0)
                    } else {
                        0
                    },
                    "boost_off": r.boost_off || inner.live.get(&r.id).map(|l| boost_skips(r, l)).unwrap_or_else(|| boost_skips(r, &Live::default())),
                })
            })
            .collect()
    }

    /// Flushes every sidecar and stops every task. Called from the engine's shutdown.
    pub fn shutdown(self: &Arc<Self>) {
        let ids: Vec<String> = self.inner.lock().records.keys().cloned().collect();
        for id in ids {
            let working = matches!(self.state_of(&id), Some(State::Downloading));
            if working {
                // The state stays `Downloading` on disk, and `Restore` turns it into `Queued` at the next start.
                // A periodic write the aborted task staged before this one is dropped, not put over it.
                self.update_side(&id, |rec, live| {
                    if let Some(t) = live.task.take() {
                        t.abort();
                    }
                    write_record_sidecar(rec, live);
                });
            } else {
                self.update(&id, |_, live| {
                    if let Some(t) = live.task.take() {
                        t.abort();
                    }
                });
            }
        }
        self.save();
    }
}

/// Start over on the link a download waiting for a new link already has (Retry, the app's Start over on Link expired).
/// Only when that link sent the file whole with nothing to prove it (`unproven_whole`): it answers, so the probe that
/// follows the dropped bytes can work. Never for a link the record may hold only in part or that may have run out: a
/// stream (its segments are proven one by one), a sign-in, cookie or secret query (`needs_login`: after a restart the
/// saved link has lost them), a debrid link (`secret_link`) or a video-site read's link (`from_read`, signed for the
/// read). Those keep their bytes and wait for a new link. The snapshot's `unproven_whole` is this, so the app offers
/// Start over exactly when the engine takes it.
pub(super) fn starts_over_in_place(r: &DlRecord) -> bool {
    r.state == State::NeedsLink
        && r.held > 0
        && r.unproven_whole
        && r.stream.is_none()
        && !r.needs_login
        && !r.secret_link
        && !r.from_read
}
