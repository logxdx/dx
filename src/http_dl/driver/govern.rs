//! Governance passes: Wi-Fi only, VPN, offline and storage tags pause and release downloads.

use super::*;

impl Downloads {
    // ---- governance ---------------------------------------------------------------------------------------------------

    pub fn set_blocked(self: &Arc<Self>, blocked: &[String]) {
        *self.blocked.lock() = download_tags(blocked);
        self.govern();
    }

    /// Starts queued downloads when a slot is free.
    pub fn pump(self: &Arc<Self>) {
        self.govern();
    }

    /// One governance pass: block or clear by the engine's reasons, restart dead tasks, fill free slots.
    pub fn govern(self: &Arc<Self>) {
        let blocked = self.blocked.lock().clone();

        // Snapshot the facts, then act without holding the lock.
        struct Fact {
            id: String,
            state: State,
            tag: Option<String>,
            dead: bool,
            added_at: i64,
            folder: String,
            size: Option<u64>,
            held: u64,
            allowed: bool,
        }
        let facts: Vec<Fact> = {
            let inner = self.inner.lock();
            inner
                .records
                .values()
                .map(|r| Fact {
                    id: r.id.clone(),
                    state: r.state,
                    tag: r.paused_tag.clone(),
                    dead: r.state == State::Downloading
                        && inner
                            .live
                            .get(&r.id)
                            .map(|l| l.task.as_ref().map(|t| t.is_finished()).unwrap_or(true))
                            .unwrap_or(true),
                    added_at: r.added_at,
                    folder: r.folder.clone(),
                    size: r.size,
                    held: r.held,
                    allowed: r.allowed_anyway,
                })
                .collect()
        };

        // Downloads whose rule (other than storage) no longer applies, with the reason they were paused for.
        let mut lifted: Vec<(&Fact, PauseReason)> = Vec::new();
        for f in &facts {
            match f.state {
                State::Downloading => {
                    if f.dead {
                        // The task ended without a state change (a panic). Do not leave the download spinning.
                        self.dispatch(&f.id, Event::Transient { attempts: MAX_ATTEMPTS });
                    }
                }
                State::Paused(r) if r != PauseReason::User && r != PauseReason::Storage => {
                    let mine = effective_blocked(f.allowed, &blocked);
                    let still = f.tag.as_ref().map(|t| mine.contains(t)).unwrap_or(false);
                    // The startup hold never takes over a rule's own tag, as `scheduler::plan` does for torrents: a
                    // download Wi-Fi only held when the app closed keeps `wifi_only` while the hold is on top, so the
                    // lift that later lets it go is a rule's lift, which is admitted below. Cleared here, the second
                    // pass would pause it again as `startup`, and the hold's lift starts it with no check of the room.
                    let startup_keeps = f.tag.as_deref().is_some_and(|t| t != crate::engine::STARTUP_HOLD)
                        && top_block(&mine).map(String::as_str) == Some(crate::engine::STARTUP_HOLD);
                    if !still && !startup_keeps {
                        lifted.push((f, r));
                    }
                }
                _ => {}
            }
        }

        // Storage pauses clear on their own once the governance tag is gone and the space is back: the same room a
        // resume asks for (`resume_fits_space`), not the engine's 200 MB floor, or the download would write into the
        // band under the reserve until the guard paused it again. Under the resume admission's lock, counting the
        // transfers writing now or next, so a resume can't take the same room meanwhile. Each download let go is
        // counted with the writers before the next check, so one pass can't let several go that only fit one at a
        // time.
        //
        // A rule other than storage lifting (Wi-Fi is back, the schedule opens) lets a download write again with no tap,
        // so it is admitted the same way, under the same lock, before it is let go: without the room it goes to
        // Paused(Storage) and comes back by the clear below, like a resume that found no room. The engine's startup
        // hold is left out: its lift puts back what was running before the engine started, not a new writer.
        let tagged = blocked.iter().any(|t| reason_for_tag(t) == PauseReason::Storage);
        let storage_held: Vec<&Fact> =
            facts.iter().filter(|f| f.state == State::Paused(PauseReason::Storage)).collect();
        let clears = !tagged && !storage_held.is_empty();
        if !lifted.is_empty() || clears {
            let _admission = self.admission();
            // The torrents are read once for the pass (each torrent's stats and each folder's stat cost something);
            // the link downloads are read again after each one let go, so it counts only when it takes a slot free
            // now, the way `writer_rows` counts the queue: one that waits past the slot limit writes nothing yet.
            let torrents = self.torrent_rows();
            let rows = |s: &Self| {
                let mut w = s.writer_rows(None);
                w.extend(torrents.iter().cloned());
                w
            };
            let mut writers = rows(self);
            // The startup hold's lifts first, then oldest first, as the queue starts them. Those put back what was
            // running before the engine started, with no check, so each lift checked below must count them: let go
            // after a newer checked lift, one would start next to it with no room counted for it.
            let startup_last = |f: &Fact| f.tag.as_deref() != Some(crate::engine::STARTUP_HOLD);
            lifted.sort_by(|a, b| (startup_last(a.0), a.0.added_at, &a.0.id).cmp(&(startup_last(b.0), b.0.added_at, &b.0.id)));
            for (f, r) in lifted {
                let folder = Path::new(&f.folder);
                // Checked only when the lift lets it write: not the startup hold, and no other rule still holding it
                // (cleared here, the second pass below pauses it again for that rule, and it writes nothing).
                let checked = f.tag.as_deref() != Some(crate::engine::STARTUP_HOLD) && self.gov_allows_for(&f.id);
                let others = need_on_volume(&writers, folder);
                if checked && !resume_fits_space(f.size, f.held, others, self.admission_space(folder), tagged) {
                    self.dispatch_if(&f.id, Some(crate::scheduler::TAG_STORAGE_FULL), None, |rec, _| {
                        (rec.state == State::Paused(r)).then_some(Event::UserResumeBlocked(PauseReason::Storage))
                    });
                    continue;
                }
                let (next, _) = self.dispatch(&f.id, Event::GovClear(r));
                if next == State::Queued {
                    writers = rows(self);
                }
            }
            for f in storage_held.into_iter().filter(|_| clears) {
                // Not while the startup hold is on: cleared here, the second pass below pauses it again as `startup`,
                // and the hold's lift then starts it with no check of the room. Held as Storage full, it is checked
                // by this clear after the hold lifts.
                if self.blocked_for(&f.id).iter().any(|t| t == crate::engine::STARTUP_HOLD) {
                    continue;
                }
                let folder = Path::new(&f.folder);
                let others = need_on_volume(&writers, folder);
                if self.state_of(&f.id) == Some(State::Paused(PauseReason::Storage))
                    && resume_fits_space(f.size, f.held, others, self.admission_space(folder), false)
                {
                    self.dispatch(&f.id, Event::GovClear(PauseReason::Storage));
                    writers = rows(self);
                }
            }
        }

        // Second pass, on the states the first pass left: a download that is working, waiting or probing while a tag
        // still blocks is paused for the top tag. This catches a download that a cleared reason just put back in
        // the queue while another reason still applies, and one that `resume` just woke up.
        if !blocked.is_empty() {
            let ids: Vec<String> = facts.iter().map(|f| f.id.clone()).collect();
            for id in ids {
                let Some(state) = self.state_of(&id) else { continue };
                if let Some((ev, tag)) = gov_event(state, &self.blocked_for(&id)) {
                    self.dispatch_blocked(&id, ev, Event::UserPause, Some(tag.as_str()));
                }
            }
        }

        // Queued downloads start in `added_at` order while slots are free and nothing blocks.
        {
            let mut queued: Vec<(i64, String)> = facts
                .iter()
                .filter(|f| matches!(f.state, State::Queued) || self.state_of(&f.id) == Some(State::Queued))
                .filter(|f| self.gov_allows_for(&f.id))
                .map(|f| (f.added_at, f.id.clone()))
                .collect();
            queued.sort();
            queued.dedup();
            for (_, id) in queued {
                // Check the slot and take it under one lock, so a probe finishing now can't pass the cap too.
                let _start = self.start_lock.lock();
                if !self.has_free_slot(&self.inner.lock()) {
                    break;
                }
                if self.state_of(&id) == Some(State::Queued) {
                    self.dispatch(&id, Event::SlotFree { gov_allows: true });
                }
            }
        }
    }
}
