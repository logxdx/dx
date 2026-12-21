//! Continue from another app's files: the take-over run for a torrent held for them. Kotlin opens and deletes the
//! files through the folder the user allowed (`ProviderIo`); everything else, the copy, the hashing, the journal and the
//! rename, is here. See `crate::takeover` for the rules each step follows.

use super::*;
use crate::takeover::{
    claim, copy_and_hash, journal_path, put_aside, recover_journal, rename_no_replace, run_tag, temp_path, unchanged,
    Entry, Journal, Layout, Source, Stamp, Step, TakeoverFailed, SPACE_MARGIN,
};
pub use crate::takeover::ProviderIo;
use std::sync::atomic::AtomicU64;

/// A take-over in progress: its Cancel and how far it has read (a torrent offset, for the checking page).
#[derive(Default)]
pub(crate) struct TakeoverRun {
    cancel: AtomicBool,
    at: AtomicU64,
}

/// How a take-over run ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "end")]
pub enum TakeoverEnd {
    /// Every file that matched is Maglev's now; the torrent is being added. `different` files wait for an answer.
    Done { taken: u32, different: u32 },
    /// Cancel: back to Needs your choice, the originals untouched.
    Cancelled,
    /// Stopped; nothing already taken over is undone.
    Failed(TakeoverFailed),
}

/// Torrent-order facts of a held torrent's files: which are included, which are another app's.
struct Plan {
    layout: Layout,
    dir: PathBuf,
    /// Included, non-padding file indices.
    included: Vec<usize>,
}

impl MaglevEngine {
    fn takeover_plan(&self, pending: &PendingAdd) -> Result<Plan, EngineError> {
        let bad = || EngineError::internal("This torrent's info couldn't be read. Remove it and add it again.");
        let bytes = std::fs::read(&pending.source).map_err(|_| bad())?;
        let layout = Layout::from_torrent(&bytes).ok_or_else(bad)?;
        let (_, _, files) = torrent_files(&bytes, pending)?;
        let wanted: HashSet<String> = files.into_iter().map(|(p, _)| p).collect();
        let included = layout
            .files
            .iter()
            .enumerate()
            .filter(|(_, f)| !f.padding && wanted.contains(&f.rel))
            .map(|(i, _)| i)
            .collect();
        let dir = PathBuf::from(pending.output_folder.clone().ok_or_else(bad)?);
        Ok(Plan { layout, dir, included })
    }

    /// Ids whose take-over was under way when Maglev last stopped: Kotlin runs them again once the engine is up.
    /// A saved record counts as well as a run in progress: a run that ended with entries left (storage out of sight)
    /// clears `takeover` but keeps its record, and the next run is what puts that record straight.
    pub fn take_overs_waiting(&self) -> Vec<String> {
        let journals = crate::takeover::journal_ids(&self.session_dir);
        let meta = self.meta.lock();
        let mut ids: Vec<String> = meta
            .data
            .torrents
            .iter()
            .filter(|(id, m)| {
                !m.takeover.is_empty()
                    || (journals.contains(id) && m.health.as_deref() == Some(HEALTH_FILES_FOREIGN))
            })
            .map(|(id, _)| id.clone())
            .collect();
        ids.sort();
        ids
    }

    /// The torrent is being removed: a take-over in progress is cancelled and cleans up after itself; otherwise its
    /// record and temporary copies go now.
    pub(super) fn forget_take_over(&self, id: &str) {
        if let Some(run) = self.takeovers.lock().get(id) {
            run.cancel.store(true, Ordering::SeqCst);
            return;
        }
        crate::takeover::forget(&self.session_dir, id);
    }

    /// Cancel for a take-over in progress. The copy in flight is dropped; a swap past its delete finishes first.
    pub fn cancel_take_over(&self, id: &str) -> Result<(), EngineError> {
        let (id, _) = Self::parse_id(id)?;
        match self.takeovers.lock().get(&id) {
            Some(run) => {
                run.cancel.store(true, Ordering::SeqCst);
                Ok(())
            }
            None => Err(EngineError::new(ErrorCode::InvalidState, "Nothing here is being checked.")),
        }
    }

    /// How far a take-over has read, for the checking page.
    pub(super) fn take_over_at(&self, id: &str) -> u64 {
        self.takeovers.lock().get(id).map(|r| r.at.load(Ordering::Relaxed)).unwrap_or(0)
    }

    /// Continue: takes over another app's files in a held torrent's folder, then adds the torrent there. Blocking; run
    /// from a Kotlin IO thread. Only a torrent held for another app's files can be taken over.
    pub fn take_over(self: &Arc<Self>, id: &str, io: &mut dyn ProviderIo) -> Result<TakeoverEnd, EngineError> {
        let (id, _) = Self::parse_id(id)?;
        self.refuse_folder_change_if_debrid_owns(&id)?;
        let pending = {
            let meta = self.meta.lock();
            let m = meta.get(&id).ok_or_else(EngineError::not_found)?;
            if m.health.as_deref() != Some(HEALTH_FILES_FOREIGN) {
                return Err(EngineError::new(ErrorCode::InvalidState, "Nothing here is waiting for a choice."));
            }
            m.pending.clone().ok_or_else(EngineError::not_found)?
        };
        let run = Arc::new(TakeoverRun::default());
        {
            let mut runs = self.takeovers.lock();
            if runs.contains_key(&id) {
                return Err(EngineError::new(ErrorCode::InvalidState, "These files are already being checked."));
            }
            runs.insert(id.clone(), run.clone());
        }
        let out = self.take_over_inner(&id, &pending, io, &run);
        self.takeovers.lock().remove(&id);
        // Removed while it ran: what it left is cleaned up now, and nothing is added.
        if self.meta.lock().get(&id).is_none() {
            crate::takeover::forget(&self.session_dir, &id);
            return Err(EngineError::not_found());
        }
        // Always clear `m.takeover` before propagating an error so a failed run never leaves the torrent stuck in Checking.
        self.meta.lock().update(&id, |m| {
            m.takeover.clear();
            m.takeover_failed = match &out {
                Ok(TakeoverEnd::Failed(f)) => Some(f.clone()),
                _ => None,
            };
        });
        self.save_meta();
        let end = out?;
        if let TakeoverEnd::Done { .. } = end {
            self.add_after_take_over(&id, pending)?;
        }
        Ok(end)
    }

    fn take_over_inner(
        &self,
        id: &str,
        pending: &PendingAdd,
        io: &mut dyn ProviderIo,
        run: &TakeoverRun,
    ) -> Result<TakeoverEnd, EngineError> {
        let plan = self.takeover_plan(pending)?;
        let jpath = journal_path(&self.session_dir, id);
        let mut journal = Journal::load(&jpath);
        let save = |j: &Journal| j.save(&jpath).map_err(|_| EngineError::internal("Maglev couldn't save its place. Try again."));
        if !plan.dir.is_dir() {
            return Ok(TakeoverEnd::Failed(TakeoverFailed::new("removed", 0)));
        }
        // A run before this one may have stopped past a delete. Its copy is the only one of that file: it goes into
        // place (or beside a file that came back at the name) before anything here is copied.
        let tag = run_tag(id);
        self.keep_aside(id, recover_journal(&mut journal, &tag));
        save(&journal)?;
        // Drops every copy not yet swapped: the originals still hold the bytes.
        let drop_copies = |j: &mut Journal| {
            j.files.retain(|_, e| {
                if matches!(e.step, Step::Copying | Step::Copied) {
                    let _ = std::fs::remove_file(temp_path(Path::new(&e.path), &tag));
                    false
                } else {
                    true
                }
            });
            let _ = j.save(&jpath);
        };
        // Each file's source, in torrent order. Another app's files are opened through the provider now, so a piece
        // reaching into a later file can be read before that file is copied.
        let mut sources: Vec<Source> = Vec::with_capacity(plan.layout.files.len());
        let mut foreign: Vec<usize> = Vec::new();
        let mut different: Vec<u32> = Vec::new();
        for (i, f) in plan.layout.files.iter().enumerate() {
            let path = plan.dir.join(&f.rel);
            let src = if f.padding {
                Source::Zeros
            } else if !plan.included.contains(&i) {
                Source::Missing
            } else if journal.files.get(&(i as u32)).is_some_and(|e| matches!(e.step, Step::Deleting | Step::Gone)) {
                // Its copy is the only one and couldn't be moved yet: never copied over, moved on the next start.
                if path.symlink_metadata().is_ok() {
                    different.push(i as u32);
                }
                Source::Missing
            } else if journal.files.get(&(i as u32)).is_some_and(|e| e.step == Step::Copied) {
                // Copied before Android closed Maglev: the copy is complete, and the original is opened only to be
                // looked at again before it is deleted.
                foreign.push(i);
                Source::Own(temp_path(&path, &tag))
            } else {
                match std::fs::metadata(&path) {
                    Ok(m) if m.is_file() && m.len() > 0 => {
                        if m.len() > f.len {
                            // librqbit would cut it; never read as the torrent's file.
                            different.push(i as u32);
                            Source::Missing
                        } else if can_open_for_write(&path) {
                            Source::Own(path)
                        } else {
                            match io.open(&path.to_string_lossy()) {
                                Some(fd) => {
                                    foreign.push(i);
                                    Source::Fd(fd)
                                }
                                None => {
                                    // Copies an earlier run left are dropped too: their originals are still there.
                                    drop_copies(&mut journal);
                                    return Ok(TakeoverEnd::Failed(TakeoverFailed::new("access", 0)));
                                }
                            }
                        }
                    }
                    _ => Source::Missing,
                }
            };
            sources.push(src);
        }
        // Another torrent, or a file link, may be taking over one of these very files: one run per file, or each
        // would delete what the other still needs.
        let paths: Vec<String> = foreign.iter().map(|i| crate::takeover::claim_key(&plan.dir.join(&plan.layout.files[*i].rel))).collect();
        let Some(_claim) = claim(paths) else {
            return Err(EngineError::new(ErrorCode::InvalidState, "These files are already being checked."));
        };
        self.meta.lock().update(id, |m| {
            m.takeover = foreign.iter().map(|i| *i as u32).collect();
            m.takeover_failed = None;
        });
        self.save_meta();
        // Copy and hash, then swap. A file the other app changed between its copy and its delete is read again, a few
        // times at most; one that keeps changing is left as it is and asked about.
        let result = (|| -> Result<TakeoverEnd, EngineError> {
            let mut taken = 0u32;
            let mut todo: Vec<usize> = foreign.clone();
            for attempt in 0..3 {
                if todo.is_empty() {
                    break;
                }
                for &i in &todo {
                    let key = i as u32;
                    if journal.files.get(&key).is_some_and(|e| e.step == Step::Copied) {
                        continue;
                    }
                    if run.cancel.load(Ordering::SeqCst) {
                        drop_copies(&mut journal);
                        return Ok(TakeoverEnd::Cancelled);
                    }
                    let real = plan.dir.join(&plan.layout.files[i].rel);
                    let temp = temp_path(&real, &tag);
                    let Source::Fd(fd) = &sources[i] else { continue };
                    let stamp = Stamp::of(fd).map_err(|_| EngineError::internal("Couldn't read one of the files."))?;
                    let free = crate::http_dl::driver::free_space(&plan.dir).unwrap_or(u64::MAX);
                    if free < stamp.size.saturating_add(SPACE_MARGIN) {
                        drop_copies(&mut journal);
                        return Ok(TakeoverEnd::Failed(TakeoverFailed::new("space", stamp.size + SPACE_MARGIN - free)));
                    }
                    if temp.symlink_metadata().is_ok() {
                        // A copy no entry lists: it may hold the only bytes of some file, so it is never written over.
                        drop_copies(&mut journal);
                        return Ok(TakeoverEnd::Failed(TakeoverFailed::new("access", 0)));
                    }
                    journal.files.insert(key, Entry { path: real.to_string_lossy().into_owned(), step: Step::Copying, stamp });
                    save(&journal)?;
                    let progress = |at: u64| run.at.store(at, Ordering::Relaxed);
                    match copy_and_hash(&plan.layout, &sources, i, &temp, &run.cancel, &progress) {
                        Ok(Some(r)) if r.is_match() => {
                            if let Some(e) = journal.files.get_mut(&key) {
                                e.step = Step::Copied;
                            }
                            save(&journal)?;
                        }
                        // Too little in it matched, or nothing in it could be checked on its own: it stays as it is, asked
                        // about.
                        Ok(Some(_)) => {
                            let _ = std::fs::remove_file(&temp);
                            journal.files.remove(&key);
                            save(&journal)?;
                            different.push(key);
                        }
                        Ok(None) => {
                            drop_copies(&mut journal);
                            return Ok(TakeoverEnd::Cancelled);
                        }
                        Err(_) => {
                            drop_copies(&mut journal);
                            let reason = if plan.dir.is_dir() { "access" } else { "removed" };
                            return Ok(TakeoverEnd::Failed(TakeoverFailed::new(reason, 0)));
                        }
                    }
                }
                // Swap each complete copy in. A swap past its delete always ends with its rename before Cancel is looked at.
                let mut again: Vec<usize> = Vec::new();
                let copied: Vec<u32> = journal.files.iter().filter(|(_, e)| e.step == Step::Copied).map(|(k, _)| *k).collect();
                for key in copied {
                    if run.cancel.load(Ordering::SeqCst) {
                        drop_copies(&mut journal);
                        return Ok(TakeoverEnd::Cancelled);
                    }
                    let Some(entry) = journal.files.get(&key).cloned() else { continue };
                    let real = PathBuf::from(&entry.path);
                    let temp = temp_path(&real, &tag);
                    if real.symlink_metadata().is_ok() {
                        // `deleting` is saved before the look, so the look and the delete follow each other with no save
                        // between. Android closing Maglev anywhere here leaves `deleting` with the original there, which
                        // start-up turns back into `copied`: the original is looked at again before any delete.
                        if let Some(e) = journal.files.get_mut(&key) {
                            e.step = Step::Deleting;
                        }
                        save(&journal)?;
                        // Looked at again: the other app may have changed it since the copy started.
                        // Not opened: the folder grant is gone or the provider failed. That says nothing about the file, so
                        // it is never called different; the run stops as "No access" and the copies go.
                        let Some(fresh) = io.open(&entry.path) else {
                            if let Some(e) = journal.files.get_mut(&key) {
                                e.step = Step::Copied;
                            }
                            drop_copies(&mut journal);
                            return Ok(TakeoverEnd::Failed(TakeoverFailed::new("access", 0)));
                        };
                        if !unchanged(&entry.stamp, &fresh, &temp) {
                            let _ = std::fs::remove_file(&temp);
                            journal.files.remove(&key);
                            save(&journal)?;
                            if attempt < 2 {
                                sources[key as usize] = Source::Fd(fresh);
                                again.push(key as usize);
                            } else {
                                different.push(key);
                            }
                            continue;
                        }
                        // The provider's answer alone isn't trusted (it says yes for a file it couldn't find): the name is
                        // looked at again. The copy is dropped only while the file there still is the one it copied; a
                        // different file there means the original went and another came back, and the copy is the only one.
                        let _ = io.delete(&entry.path);
                        let still_there = real.symlink_metadata().is_ok()
                            && io.open(&entry.path).is_some_and(|f| unchanged(&entry.stamp, &f, &temp));
                        if still_there {
                            journal.files.remove(&key);
                            let _ = std::fs::remove_file(&temp);
                            drop_copies(&mut journal);
                            return Ok(TakeoverEnd::Failed(TakeoverFailed::new("access", 0)));
                        }
                    }
                    if let Some(e) = journal.files.get_mut(&key) {
                        e.step = Step::Gone;
                    }
                    save(&journal)?;
                    match rename_no_replace(&temp, &real) {
                        Ok(()) => {
                            journal.files.remove(&key);
                            save(&journal)?;
                            // Read from its real name from now on, for pieces it shares with a file copied later.
                            sources[key as usize] = Source::Own(real);
                            taken += 1;
                        }
                        // A file came back at the name: the copy, now the only one of the file just deleted, goes beside it
                        // under a free name, and the file at the name is asked about.
                        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                            if let Ok(to) = put_aside(&temp, &real) {
                                journal.files.remove(&key);
                                save(&journal)?;
                                self.keep_aside(id, vec![to.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()]);
                            }
                            different.push(key);
                        }
                        // Not renamed: the entry stays `gone`, so the next start puts the copy in place.
                        Err(_) => different.push(key),
                    }
                }
                todo = again;
            }
            different.sort_unstable();
            different.dedup();
            self.meta.lock().update(id, |m| {
                if let Some(p) = m.pending.as_mut() {
                    p.foreign_left = different.clone();
                }
            });
            Ok(TakeoverEnd::Done { taken, different: different.len() as u32 })
        })();
        if result.is_err() {
            // Drop unswapped copies (`Copying`/`Copied`) while keeping `Deleting`/`Gone` entries intact for recovery.
            drop_copies(&mut journal);
        }
        result
    }

    /// Copies put beside a file that came back at their name: listed until the question about that file is answered.
    pub(super) fn keep_aside(&self, id: &str, names: Vec<String>) {
        if names.is_empty() {
            return;
        }
        self.meta.lock().update(id, |m| m.kept_aside.extend(names));
        self.save_meta();
    }

    /// After a take-over the folder holds only Maglev's files, plus any of the other app's that match nothing: those
    /// are kept out of the torrent and asked about once librqbit's own check of the rest has ended.
    fn add_after_take_over(self: &Arc<Self>, id: &str, pending: PendingAdd) -> Result<(), EngineError> {
        let source = pending.source.clone();
        let mut next = None;
        self.meta.lock().update(id, |m| {
            let still_held = m.health.as_deref() == Some(HEALTH_FILES_FOREIGN)
                && m.pending.as_ref().is_some_and(|p| p.source == source);
            if !still_held {
                return;
            }
            let mut p = m.pending.clone().unwrap_or(pending.clone());
            p.folder_exact = true;
            p.error = None;
            next = Some(p.clone());
            m.pending = Some(p);
            m.health = None;
            m.hold_reason = None;
            m.existing = None;
            if m.paused_by.as_deref() == Some(HEALTH_FILES_FOREIGN) {
                m.paused_by = None;
            }
            m.queued = true;
        });
        let Some(next) = next else {
            return Err(EngineError::new(ErrorCode::InvalidState, "This torrent already has a folder."));
        };
        self.save_meta();
        self.spawn_pending(id.to_string(), next);
        Ok(())
    }
}
