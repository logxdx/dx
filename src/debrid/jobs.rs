//! The job store: every debrid job, one lock, saved before a locked function returns.
//!
//! Each public function that changes a job is one step of the model (`specs/debrid/Debrid.tla`): it takes the store's
//! lock, applies one `machine::Event`, saves `maglev-debrid.json` and releases the lock. A network call is made
//! outside the lock; its answer comes back through one of the `on_*` functions below. A late answer for a job that has
//! moved on is ignored by the machine's phase guards.
//!
//! The poller (`tick`) is the only caller of the service. It never holds the lock across a call, never calls with a
//! key Rust does not hold, and stops calling a service for good after one "bad token" answer (the key is forgotten
//! and the job waits for "Sign in again").
//!
//! Lock order. `inner` is taken after any engine lock is released and before the small leaf locks of this file
//! (`settings`, `bad`, `confirmed`, `accounts`, `service_until`, `busy`, `next_poll`, `last_refresh`, `delayed`) and
//! the key registry; a leaf lock is never held while `inner` is taken. While `inner` is held nothing calls the `Host`
//! (the link downloads or the torrent engine): what a host call needs is copied out, the lock is dropped, the call is
//! made, and the lock is taken again with the job's phase checked anew. The engine, for its part, never calls into
//! this store while it holds `meta` or any other engine lock (`list` builds the debrid part of the snapshot first).
//! Engine → `Host` → engine locks and engine → `inner` therefore never nest the other way round.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::{json, Value};

use super::client::{AddOutcome, BoxFut, Client, Link, Source, Status};
use super::errors::{DebridCode, DebridError};
use super::http::retry_delay;
use super::machine::{starts_with_lookup, Child, Event, Found, Job, JobError, JobFile, Phase, Policy};
use super::tokens::{Token, Tokens};
use super::{store, Cached, Plan, Service, ServiceFile};
use crate::error::{EngineError, ErrorCode};
use crate::source::{parse_source, Source as Parsed};

/// What a link download is doing, as the job needs to know it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChildState {
    Running,
    Finished,
    /// Waiting for a fresh link (`needs_link`).
    NeedsLink,
    /// The server stopped answering for this link (404, 410 or another bad status): only a fresh link helps.
    LinkDead,
    /// A network or stall error the link may survive: retrying the same link is worth one try.
    Retryable,
    /// A problem that no link fixes (the disk, the folder, the file changed). The code says which.
    Broken(&'static str),
    /// The user removed it from Transfers.
    Gone,
}

/// What the job store needs from the engine. The engine implements it over `Downloads` and the torrent session; the
/// tests implement it with a fake.
pub trait Host: Send + Sync {
    /// Start a link download for one file, marked secret. Returns the download's id.
    fn start_child(&self, url: &str, job_id: &str, file_key: &str, name: &str, folder: &str, service: &str) -> Result<String, EngineError>;
    fn refresh_child<'a>(&'a self, download_id: &'a str, url: &'a str) -> BoxFut<'a, Result<(), EngineError>>;
    fn child_state(&self, download_id: &str) -> ChildState;
    /// Run a child that stopped on a network or stall error again, on the same link.
    fn retry_child(&self, download_id: &str);
    /// A child that ended on a bad status waits for a fresh link, bytes kept. False when it cannot (not in that state).
    fn expire_child(&self, download_id: &str) -> bool;
    /// The downloads that carry this job's id, as `(download id, file key)`. A start that the app's death cut off
    /// before the job saved it is found this way.
    fn children_of(&self, job_id: &str) -> Vec<(String, String)>;
    fn remove_child(&self, download_id: &str, delete_files: bool);
    /// Stop a child without removing it: its bytes stay and the user can resume it from Transfers.
    fn hold_child(&self, download_id: &str);
    /// Unties every download whose job id `keep` rejects, so it is an ordinary link download again ("Paste new link"
    /// works) instead of waiting for a link from a job that no longer exists.
    fn release_children(&self, keep: &dyn Fn(&str) -> bool);
    /// Start the torrent engine on the same source. Returns the torrent's id.
    fn add_torrent(&self, source: &str, folder: &str) -> Result<String, EngineError>;
}

/// "If the service doesn't have it".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotCached {
    Ask,
    Fetch,
    Maglev,
}

impl NotCached {
    pub fn parse(s: &str) -> Option<NotCached> {
        match s {
            "ask" => Some(NotCached::Ask),
            "fetch" => Some(NotCached::Fetch),
            "maglev" => Some(NotCached::Maglev),
            _ => None,
        }
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            NotCached::Ask => "ask",
            NotCached::Fetch => "fetch",
            NotCached::Maglev => "maglev",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    pub not_cached: NotCached,
    pub remove_done: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { not_cached: NotCached::Ask, remove_done: true }
    }
}

impl Settings {
    fn policy(&self) -> Policy {
        Policy { always_wait: self.not_cached == NotCached::Fetch, remove_done: self.remove_done }
    }
}

/// The options of `addDebridTorrent`.
#[derive(Debug, Clone, Default)]
pub struct AddOptions {
    pub only_files: Option<Vec<String>>,
    pub folder: Option<String>,
    pub approved: bool,
}

#[derive(Default)]
struct Inner {
    jobs: BTreeMap<String, Job>,
    /// Job entries of the file this version could not read, written back unchanged on every save.
    kept: Vec<Value>,
}

/// A call to a service may not start for this long after a tick began without any key: Kotlin hands the keys over just
/// after the engine starts, and a job must not be sent to "Sign in again" before they arrive.
const NO_KEY_GRACE_MS: i64 = 20_000;
/// Removal answers that are not a "no": the copy comes off after this many tries, or the job says it stays.
const REMOVE_TRIES: u32 = 5;
/// A job waiting on the service with no progress for this long fails, and a copy Maglev added comes off. A status
/// word Maglev doesn't know, a magnet nobody shares or a finished torrent the service never lists links for would
/// otherwise be polled forever. Two days matches how long the closed-app checks keep going without progress.
const STALL_MS: i64 = 48 * 3600 * 1000;
/// The error a Real-Debrid copy the user added waits with: its files are theirs to pick on the service.
const CHOOSE_ON_SERVICE: &str = "DEBRID_CHOOSE_ON_SERVICE";

pub struct DebridJobs {
    dir: PathBuf,
    default_folder: PathBuf,
    inner: Mutex<Inner>,
    client: Arc<Client>,
    host: Arc<dyn Host>,
    tokens: &'static Tokens,
    settings: Mutex<Settings>,
    /// The key a service rejected, kept only to ignore the same key handed over again.
    bad: Mutex<HashMap<Service, Token>>,
    /// Services whose first `AUTH_BLOCKED` was shown. A repeat means the network itself is refused.
    confirmed: Mutex<HashSet<Service>>,
    /// A service that said "busy" or did not answer is not called again before this time (ms), by any job.
    service_until: Mutex<HashMap<Service, i64>>,
    /// Jobs a step is working on. A second step for the same job waits for the next tick.
    busy: Mutex<HashSet<String>>,
    /// The account each service's current key belongs to, as last seen.
    accounts: Mutex<HashMap<Service, String>>,
    /// The plans services reported, each with the key it was read with. Only the entry for the current key counts, so a
    /// reply that comes back after the user switched accounts never speaks for the new one. A leaf lock. Not kept
    /// across a restart: the app's saved copy is what the screens read, and the first plan-type refusal or account read
    /// fills this again.
    plans: Mutex<HashMap<Service, Vec<(Token, Plan)>>>,
    first_tick_ms: AtomicI64,
    next_poll: Mutex<HashMap<String, i64>>,
    last_refresh: Mutex<HashMap<String, i64>>,
    delayed: Mutex<HashMap<String, String>>,
    viewed_ms: AtomicI64,
    counter: AtomicU64,
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn job_error(e: &DebridError) -> JobError {
    JobError {
        code: e.code.as_str().unwrap_or("DEBRID_UNKNOWN").to_string(),
        message: e.message.clone(),
        http_status: e.http_status,
        service_code: e.service_code.clone(),
    }
}

/// The error a bridge call answers with.
pub fn engine_error(e: &DebridError) -> EngineError {
    let code = match e.code {
        DebridCode::InvalidSource => ErrorCode::InvalidSource,
        c => ErrorCode::Debrid(c),
    };
    let mut out = EngineError::new(code, e.message.clone());
    out.http_status = e.http_status;
    out
}

fn sign_in_error(service: Service) -> EngineError {
    engine_error(&DebridError::new(service, DebridCode::SignIn, None, None))
}

/// One folder or file name that any file system takes: no separators, no control characters, none of the characters
/// Android's shared storage refuses, and at most 255 bytes.
fn clean_segment(s: &str) -> String {
    let mut out: String = s
        .chars()
        .map(|c| if c.is_control() || matches!(c, ':' | '<' | '>' | '"' | '|' | '?' | '*' | '\\' | '/') { '_' } else { c })
        .collect();
    let out_trim = out.trim_end_matches(['.', ' ']).to_string();
    out = if out_trim.is_empty() { "_".to_string() } else { out_trim };
    while out.len() > 255 {
        out.pop();
    }
    out
}

/// File path segments safe to use as folders: no `..`, no empty parts, no leading slash.
fn safe_segments(path: &str) -> Vec<String> {
    path.split(['/', '\\']).filter(|s| !s.is_empty() && *s != "." && *s != "..").map(clean_segment).collect()
}

/// Turns the paths the user picked on the add screen (the service's `checkcached` list, or a .torrent's own list) into
/// the file keys of the service's own list. A pick matches a file by its exact path. Assumption, not yet seen on a real
/// account: the two lists may differ only by the torrent's folder in front, so a pick with no exact match takes the one
/// file whose path ends with it (or that it ends with) after a "/".
///
/// `None` when any pick fits no file or more than one (`a.mkv` against `a.mkv` and `extras/a.mkv`): the job then asks
/// the user to choose, because downloading only the picks that matched would silently leave files out.
pub(crate) fn keys_for_picks(files: &[JobFile], picks: &[String]) -> Option<Vec<String>> {
    let tail = |long: &str, short: &str| long.strip_suffix(short).map_or(false, |head| head.ends_with('/'));
    let mut keys: Vec<String> = Vec::new();
    for pick in picks {
        let exact: Vec<&JobFile> = files.iter().filter(|f| &f.path == pick).collect();
        let found = if exact.is_empty() {
            files.iter().filter(|f| tail(&f.path, pick) || tail(pick, &f.path)).collect::<Vec<_>>()
        } else {
            exact
        };
        let [one] = found.as_slice() else { return None };
        if !keys.contains(&one.key) {
            keys.push(one.key.clone());
        }
    }
    (!keys.is_empty()).then_some(keys)
}

impl DebridJobs {
    pub fn load(
        dir: &Path,
        default_folder: &Path,
        host: Arc<dyn Host>,
        client: Arc<Client>,
        tokens: &'static Tokens,
        settings: Settings,
        now_secs: i64,
    ) -> Arc<DebridJobs> {
        let pol = settings.policy();
        let mut jobs = BTreeMap::new();
        let (loaded, kept) = store::load(dir, now_secs);
        for mut j in loaded {
            // MaglevStarts: a running file lost its link with the process and waits for a fresh one.
            j.apply(Event::Loaded, &pol);
            // GetLink is two saves (the download, then the job). A download the job never wrote down is adopted, so the
            // file is not started a second time.
            if !j.phase.is_over() {
                for (did, key) in host.children_of(&j.id) {
                    if !key.is_empty() && !j.children.iter().any(|c| c.download_id == did) {
                        j.children.retain(|c| c.file_key != key);
                        j.children.push(Child { file_key: key, download_id: did });
                    }
                }
            }
            // Kotlin handed this service's key before the engine started: a job that waited for sign-in goes on.
            if tokens.has(j.service) {
                j.apply(Event::Connected, &pol);
            }
            jobs.insert(j.id.clone(), j);
        }
        // A job removed with its downloads still in the list (the app died between the two steps, or an older version
        // forgot the job first) leaves them waiting on nothing: they become ordinary link downloads.
        {
            let ids: HashSet<String> = jobs.keys().cloned().collect();
            host.release_children(&|j| ids.contains(j));
        }
        let me = Arc::new(DebridJobs {
            dir: dir.to_path_buf(),
            default_folder: default_folder.to_path_buf(),
            inner: Mutex::new(Inner { jobs, kept }),
            client,
            host,
            tokens,
            settings: Mutex::new(settings),
            bad: Mutex::new(HashMap::new()),
            confirmed: Mutex::new(HashSet::new()),
            service_until: Mutex::new(HashMap::new()),
            busy: Mutex::new(HashSet::new()),
            accounts: Mutex::new(HashMap::new()),
            plans: Mutex::new(HashMap::new()),
            first_tick_ms: AtomicI64::new(0),
            next_poll: Mutex::new(HashMap::new()),
            last_refresh: Mutex::new(HashMap::new()),
            delayed: Mutex::new(HashMap::new()),
            viewed_ms: AtomicI64::new(0),
            counter: AtomicU64::new(0),
        });
        let inner = me.inner.lock();
        me.save_locked(&inner);
        drop(inner);
        me
    }

    pub fn set_settings(&self, s: Settings) {
        *self.settings.lock() = s;
    }

    fn policy(&self) -> Policy {
        self.settings.lock().policy()
    }

    fn try_save(&self, inner: &Inner) -> std::io::Result<()> {
        let jobs: Vec<&Job> = inner.jobs.values().collect();
        store::save(&self.dir, &jobs, &inner.kept)
    }

    fn save_locked(&self, inner: &Inner) {
        if let Err(e) = self.try_save(inner) {
            tracing::warn!("could not save the debrid jobs: {e}");
        }
    }

    /// Change one job under the lock and save before returning. A step that changed nothing writes nothing, so the poller
    /// does not rewrite and sync the file every few seconds.
    fn with<R>(&self, id: &str, f: impl FnOnce(&mut Job, &Policy) -> R) -> Option<R> {
        let pol = self.policy();
        let mut inner = self.inner.lock();
        let job = inner.jobs.get_mut(id)?;
        let before = job.clone();
        let r = f(job, &pol);
        if job.phase.is_over() && job.finished_at == 0 {
            job.finished_at = now_ms() / 1000;
        }
        // A new phase is progress: the no-progress clock starts again at the poller's next look.
        if job.phase != before.phase {
            job.waiting_since_ms = 0;
        }
        if *job != before {
            self.save_locked(&inner);
        }
        Some(r)
    }

    fn apply(&self, id: &str, ev: Event) -> bool {
        self.with(id, |j, pol| j.apply(ev, pol)).unwrap_or(false)
    }

    fn get(&self, id: &str) -> Option<Job> {
        self.inner.lock().jobs.get(id).cloned()
    }

    fn token(&self, svc: Service) -> Option<Token> {
        self.tokens.get(svc)
    }

    pub fn has_token(&self, svc: Service) -> bool {
        self.tokens.has(svc)
    }

    /// Services whose key a call rejected. Kotlin saves the mark, so a restart does not hand the key back.
    pub fn bad_services(&self) -> Vec<Service> {
        self.bad.lock().keys().copied().collect()
    }

    fn new_id(&self) -> String {
        let n = self.counter.fetch_add(1, Ordering::Relaxed);
        format!("dj_{:x}{:x}", now_ms(), n)
    }

    // ---- YouConnect, YouDisconnect ---------------------------------------------------------------------------

    /// Kotlin hands over a key (at every start, or after sign-in), or an empty one to forget it. One locked call:
    /// a new key moves the service's jobs stopped on "Sign in again" back to the start; an empty key cancels the
    /// service's jobs, and what is already on the service stays there (the key to remove it is gone).
    pub fn set_token(&self, svc: Service, key: &str) {
        let key = key.trim();
        let pol = self.policy();
        // Real-Debrid access tokens made from the old sign-in must not outlive it. Taken before `inner`: the token map
        // is a leaf lock.
        if svc == Service::RealDebrid {
            self.client.rd_forget_except(key);
        }
        let mut inner = self.inner.lock();
        if key.is_empty() {
            self.tokens.set(svc, "");
            self.plans.lock().remove(&svc);
            self.bad.lock().remove(&svc);
            self.confirmed.lock().remove(&svc);
            for j in inner.jobs.values_mut().filter(|j| j.service == svc) {
                j.apply(Event::Disconnect, &pol);
                if j.phase.is_over() && j.finished_at == 0 {
                    j.finished_at = now_ms() / 1000;
                }
            }
        } else {
            // The same key that was just rejected is not a new sign-in.
            if self.bad.lock().get(&svc).map(|t| t.expose() == key).unwrap_or(false) {
                return;
            }
            self.bad.lock().remove(&svc);
            self.confirmed.lock().remove(&svc);
            self.tokens.set(svc, key);
            // A plan read for another key says nothing about this one. One read for this very key (the sign-in or
            // the key check just before it is saved) stays.
            if let Some(v) = self.plans.lock().get_mut(&svc) {
                v.retain(|(k, _)| k.expose() == key);
            }
            for j in inner.jobs.values_mut().filter(|j| j.service == svc) {
                j.apply(Event::Connected, &pol);
            }
        }
        self.save_locked(&inner);
    }

    // ---- YouAddViaDebrid ------------------------------------------------------------------------------------

    /// Offered only while a key is held. One torrent is one job: the same hash twice answers `DUPLICATE`.
    pub fn add(&self, source: &str, svc: Service, opts: AddOptions, now_secs: i64) -> Result<String, EngineError> {
        if !self.tokens.has(svc) {
            return Err(sign_in_error(svc));
        }
        if self.no_apps(svc) {
            return Err(engine_error(&DebridError::new(svc, DebridCode::PlanNoApps, None, None)));
        }
        let hash = match parse_source(source)? {
            Parsed::Magnet(m) => m.info_hash,
            // A web address or a .torrent file's hash needs the torrent engine; a later part reads it. Until then
            // only magnets go through a service.
            _ => return Err(EngineError::new(ErrorCode::Unsupported, format!("{} only takes magnet links for now", svc.display()))),
        };
        let mut inner = self.inner.lock();
        if let Some(existing) = inner.jobs.values().find(|j| j.infohash == hash && !j.phase.is_over()) {
            return Err(EngineError::duplicate(existing.id.clone()));
        }
        let id = self.new_id();
        let mut job = Job::new(id.clone(), svc, source.trim().to_string(), hash, now_secs);
        job.approved = opts.approved;
        job.account_id = self.accounts.lock().get(&svc).cloned();
        job.only_files = opts.only_files;
        job.folder = opts
            .folder
            .filter(|f| !f.trim().is_empty())
            .unwrap_or_else(|| self.default_folder.to_string_lossy().into_owned());
        inner.jobs.insert(id.clone(), job);
        self.save_locked(&inner);
        Ok(id)
    }

    // ---- the user's taps --------------------------------------------------------------------------------------

    fn user_event(&self, id: &str, ev: Event) -> Result<(), EngineError> {
        let me = self.get(id).ok_or_else(EngineError::not_found)?;
        // Without a key the job would go to "adding" and wait there for nothing: ask for the sign-in instead.
        if matches!(ev, Event::Approve | Event::TryAgain) && !self.tokens.has(me.service) {
            return Err(sign_in_error(me.service));
        }
        if self.apply(id, ev) {
            Ok(())
        } else {
            Err(EngineError::new(ErrorCode::InvalidState, "This transfer can't do that right now"))
        }
    }

    pub fn approve(&self, id: &str) -> Result<(), EngineError> {
        self.user_event(id, Event::Approve)
    }

    pub fn retry(&self, id: &str) -> Result<(), EngineError> {
        self.user_event(id, Event::TryAgain)
    }

    /// YouCancel. Removes the link downloads that are not finished; the copy comes off the service in the poller.
    pub fn cancel(&self, id: &str) -> Result<(), EngineError> {
        // The cancel and the copy of the children are one lock section. A link download that a late service reply
        // starts meanwhile is either registered before it (so it is in this list and removed below) or registers after
        // it, sees the job cancelled and removes itself (`get_link`). A list read before the cancel would miss it.
        let taken = self
            .with(id, |j, pol| j.apply(Event::Cancel, pol).then(|| j.children.clone()))
            .ok_or_else(EngineError::not_found)?
            .ok_or_else(|| EngineError::new(ErrorCode::InvalidState, "This transfer can't do that right now"))?;
        let mut finished: HashSet<String> = HashSet::new();
        for c in &taken {
            if self.host.child_state(&c.download_id) == ChildState::Finished {
                finished.insert(c.download_id.clone());
            } else {
                self.host.remove_child(&c.download_id, true);
            }
        }
        // The states were read above, outside the lock: no host call is made while `inner` is held.
        self.with(id, |j, _| j.children.retain(|c| finished.contains(&c.download_id)));
        Ok(())
    }

    /// YouUseMaglevInstead: the job goes to `cancelling` and the torrent engine starts on the same source. If the
    /// engine refuses, nothing changes.
    ///
    /// The engine takes its own locks to add the torrent, so the add runs with `inner` released (see the lock order
    /// above). The phase is checked again afterwards: if the job moved on meanwhile (the service finished, say), it is
    /// cancelled instead, because the torrent now downloads the same files and the job must not download them twice.
    pub fn hand_to_torrent(&self, id: &str) -> Result<String, EngineError> {
        // The poller leaves the job alone meanwhile (it skips a busy job), so the job cannot start its own downloads
        // between the add and the step to `cancelling`. When the poller itself hands over (the "Use Maglev" setting),
        // the job is already marked busy by it.
        let claimed = self.busy.lock().insert(id.to_string());
        let out = self.hand_over(id);
        if claimed {
            self.busy.lock().remove(id);
        }
        out
    }

    fn hand_over(&self, id: &str) -> Result<String, EngineError> {
        let (source, folder) = {
            let inner = self.inner.lock();
            let job = inner.jobs.get(id).ok_or_else(EngineError::not_found)?;
            if !(job.phase.is_stopped() || job.phase == Phase::Cloud) {
                return Err(EngineError::new(ErrorCode::InvalidState, "This transfer can't do that right now"));
            }
            (job.source.clone(), job.folder.clone())
        };
        let torrent = self.host.add_torrent(&source, &folder)?;
        let pol = self.policy();
        let children: Vec<Child> = {
            let mut inner = self.inner.lock();
            let mut taken = Vec::new();
            if let Some(job) = inner.jobs.get_mut(id) {
                if job.apply(Event::UseMaglev, &pol) || job.apply(Event::Cancel, &pol) {
                    taken = std::mem::take(&mut job.children);
                }
            }
            self.save_locked(&inner);
            taken
        };
        for c in children {
            self.host.remove_child(&c.download_id, true);
        }
        Ok(torrent)
    }

    /// "Get a fresh link": for a download that waits for one. The job moves to `ready` and fetches it at once.
    pub async fn refresh_link(&self, id: &str, now_ms: i64) -> Result<(), EngineError> {
        let job = self.get(id).ok_or_else(EngineError::not_found)?;
        if !matches!(job.phase, Phase::Downloading | Phase::Ready) {
            return Err(EngineError::new(ErrorCode::InvalidState, "This transfer can't do that right now"));
        }
        for c in &job.children {
            self.last_refresh.lock().remove(&c.download_id);
        }
        self.advance(id, now_ms).await;
        self.advance(id, now_ms).await;
        Ok(())
    }

    /// "Remove" on a job that is over: the row leaves the list and nothing else changes (the files are the app's to
    /// keep or delete). Housekeeping like `prune`, so it is not an action of the model.
    ///
    /// The job's downloads are untied from it right after (outside the lock), so none is left waiting for a link from a
    /// job that is gone. If the app dies in between, `load` unties them at the next start.
    pub fn forget(&self, id: &str) -> Result<(), EngineError> {
        {
            let mut inner = self.inner.lock();
            match inner.jobs.get(id) {
                None => return Err(EngineError::not_found()),
                Some(j) if !j.phase.is_over() => {
                    return Err(EngineError::new(ErrorCode::InvalidState, "This transfer can't do that right now"))
                }
                Some(_) => {
                    inner.jobs.remove(id);
                    self.save_locked(&inner);
                }
            }
        }
        self.host.release_children(&|j| j != id);
        Ok(())
    }

    /// The magnet link of a job, for "Copy magnet link".
    pub fn magnet(&self, id: &str) -> Result<String, EngineError> {
        let j = self.get(id).ok_or_else(EngineError::not_found)?;
        if j.source.trim_start().to_ascii_lowercase().starts_with("magnet:") {
            Ok(j.source)
        } else {
            Err(EngineError::new(ErrorCode::Unsupported, "This transfer has no magnet link"))
        }
    }

    /// "Send again" on a job whose copy is gone from the service: the same as adding the torrent anew.
    pub fn resend(&self, id: &str) -> Result<(), EngineError> {
        let ok = self
            .with(id, |j, _| {
                let gone = j.phase == Phase::Failed
                    && j.error.as_ref().map(|e| e.code == "DEBRID_GONE" || e.code == "DEBRID_OTHER_ACCOUNT").unwrap_or(false);
                if gone {
                    let (id, service, source, hash, at) = (j.id.clone(), j.service, j.source.clone(), j.infohash.clone(), j.added_at);
                    let (folder, only) = (j.folder.clone(), j.only_files.clone());
                    // Files that were already coming down keep their downloads: the new copy's links refresh them, and
                    // a second download of the same file never starts beside a half-finished one.
                    let (children, account) = (std::mem::take(&mut j.children), j.account_id.clone());
                    *j = Job::new(id, service, source, hash, at);
                    j.folder = folder;
                    j.only_files = only;
                    j.children = children;
                    j.account_id = account;
                }
                gone
            })
            .ok_or_else(EngineError::not_found)?;
        if ok {
            Ok(())
        } else {
            Err(EngineError::new(ErrorCode::InvalidState, "This transfer can't do that right now"))
        }
    }

    /// "Choose files": by key, or `None` for all of them. A guard on `GetLink`; it changes no rule.
    pub fn choose_files(&self, id: &str, keys: Option<Vec<String>>) -> Result<(), EngineError> {
        self.with(id, |j, _| {
            let all: Vec<String> = j.files.iter().map(|f| f.key.clone()).collect();
            let chosen = match keys {
                Some(k) => k.into_iter().filter(|k| all.contains(k)).collect::<Vec<_>>(),
                None => all,
            };
            if chosen.is_empty() {
                return Err(EngineError::new(ErrorCode::InvalidArgument, "Pick at least one file"));
            }
            j.chosen = Some(chosen);
            Ok(())
        })
        .ok_or_else(EngineError::not_found)?
    }

    // ---- answers (one step each) -----------------------------------------------------------------------------

    /// LookupAnswers.
    pub fn on_lookup(&self, id: &str, cached: Cached) -> bool {
        self.apply(id, Event::Looked(cached))
    }

    /// Add, step one: save `sent` before the request leaves, so a lost answer is looked up before another add.
    /// `None` when the job can't send an add now, or when `sent` could not be written: an add never leaves without its
    /// record on disk, or a restart would add a second copy.
    pub fn begin_add(&self, id: &str) -> Option<Job> {
        let mut inner = self.inner.lock();
        let job = inner.jobs.get_mut(id)?;
        if !(job.phase == Phase::Adding && job.service_id.is_none() && !job.sent) {
            return None;
        }
        job.sent = true;
        let sent = job.clone();
        if let Err(e) = self.try_save(&inner) {
            tracing::warn!("could not save the debrid jobs, so no add was sent: {e}");
            if let Some(j) = inner.jobs.get_mut(id) {
                j.sent = false;
            }
            return None;
        }
        Some(sent)
    }

    /// Add, step two: the answer came back with the service's id. `ours` is false when the answer says the torrent was
    /// already on the account.
    pub fn on_added(&self, id: &str, copy: super::client::Copy, ours: bool) -> bool {
        let name = copy.name.clone();
        let size = copy.size;
        let ready = copy.ready;
        self.with(id, |j, pol| {
            if j.name.is_empty() && !name.is_empty() {
                j.name = name;
            }
            if size > 0 && j.total_size.is_none() {
                j.total_size = Some(size);
            }
            j.apply(Event::Added { service_id: copy.id, ready, ours }, pol)
        })
        .unwrap_or(false)
    }

    pub fn on_add_not_cached(&self, id: &str) -> bool {
        self.apply(id, Event::AddNotCached)
    }

    /// LookUpCopy.
    pub fn on_found(&self, id: &str, found: Option<Found>) -> bool {
        self.apply(id, Event::CopyFound(found))
    }

    /// CloudFinishes: the service has the files. Saves them with the job; one file is chosen by itself.
    pub fn on_cloud_ready(&self, id: &str, files: Vec<ServiceFile>, name: &str, size: u64) -> bool {
        self.with(id, |j, pol| {
            Self::set_files(j, files, name, size);
            Self::clear_choose_note(j);
            j.apply(Event::CloudReady, pol)
        })
        .unwrap_or(false)
    }

    fn clear_choose_note(j: &mut Job) {
        if j.error.as_ref().map(|e| e.code == CHOOSE_ON_SERVICE).unwrap_or(false) {
            j.error = None;
        }
    }

    fn set_files(j: &mut Job, files: Vec<ServiceFile>, name: &str, size: u64) {
        if j.name.is_empty() && !name.is_empty() {
            j.name = name.to_string();
        }
        // A service that gives no sizes (Offcloud's plain link list) sends 0s: that is "not known", not an empty torrent.
        let total: u64 = files.iter().map(|f| f.size).sum();
        let t = if size > 0 { size } else { total };
        j.total_size = (t > 0).then_some(t);
        j.files = files
            .into_iter()
            .map(|f| JobFile { key: f.path.clone(), path: f.path, size: f.size, service_id: f.id })
            .collect();
        if let Some(only) = &j.only_files {
            j.chosen = keys_for_picks(&j.files, only);
        }
    }

    /// Any failed call. A "bad token" answer stops every job of the service and forgets the key, unless the call was made
    /// with a key that has been replaced since (`used`): that answer is about the old key. A busy service waits; a full
    /// account or a refused network is a question; everything else is the job's reason to stop. `sent` is never touched
    /// here: only the add itself can prove that nothing was added (`on_add_error`).
    pub fn on_error(&self, id: &str, e: DebridError, now_ms: i64, used: Option<&Token>) {
        let svc = e.service;
        let pol = self.policy();
        let mut je = job_error(&e);
        match e.code {
            DebridCode::SignIn => {
                let current = self.tokens.get(svc);
                if let (Some(u), Some(c)) = (used, &current) {
                    if u.expose() != c.expose() {
                        return;
                    }
                }
                if let Some(t) = current.or_else(|| used.cloned()) {
                    self.bad.lock().insert(svc, t);
                }
                self.tokens.set(svc, "");
                if svc == Service::RealDebrid {
                    self.client.rd_forget();
                }
                let mut inner = self.inner.lock();
                for j in inner.jobs.values_mut().filter(|j| j.service == svc) {
                    j.apply(Event::BadToken(je.clone()), &pol);
                }
                self.save_locked(&inner);
            }
            DebridCode::Unavailable => self.transient(id, &e, now_ms),
            DebridCode::Confirm | DebridCode::NetworkRefused | DebridCode::Limit | DebridCode::Quota => {
                if e.code == DebridCode::Confirm && self.confirmed.lock().insert(svc) {
                    // First time: confirm the new place by email.
                } else if e.code == DebridCode::Confirm {
                    // A repeat: the network itself is refused.
                    let n = DebridError::new(svc, DebridCode::NetworkRefused, e.http_status, e.service_code.clone());
                    je = job_error(&n);
                }
                self.with(id, |j, pol| {
                    if !j.apply(Event::Refused(je.clone()), pol) {
                        // A job with a copy (polling), or one whose add may be on its way, just tries again later.
                        j.failures += 1;
                        j.retry_at_ms = Some(now_ms + 60_000);
                    }
                });
            }
            _ => {
                self.with(id, |j, pol| {
                    j.apply(Event::Fail(je), pol);
                });
            }
        }
    }

    /// An error from the add request itself. Only a definite refusal proves nothing was added and clears `sent`; a
    /// reply that could not be read, or no reply, leaves it, and the next step looks the copy up by hash.
    fn on_add_error(&self, id: &str, e: DebridError, now_ms: i64, tok: &Token) {
        // A refusal says nothing was added. Real-Debrid's add can also refuse after its copy was made (picking the
        // files of a torrent too big for the plan); the client takes that copy off before it reports the refusal.
        if e.refuses_add() {
            self.with(id, |j, _| j.sent = false);
        } else if e.code == DebridCode::Unknown {
            self.with(id, |j, _| {
                j.failures += 1;
                j.retry_at_ms = Some(now_ms + 60_000);
            });
            return;
        }
        self.on_error(id, e, now_ms, Some(tok));
    }

    /// The service did not answer, or said it is busy: keep the phase and try again after a growing wait. No job calls
    /// that service before then.
    fn transient(&self, id: &str, e: &DebridError, now_ms: i64) {
        let mut until = 0;
        self.with(id, |j, _| {
            j.failures += 1;
            let jitter = (now_ms % 1000) as f64 / 1000.0;
            let d = retry_delay(j.failures - 1, e.retry_after, jitter);
            until = now_ms + d.as_millis() as i64;
            j.retry_at_ms = Some(until);
            if j.failures >= 2 {
                j.error = Some(job_error(e));
            }
        });
        if until > 0 {
            let mut m = self.service_until.lock();
            let slot = m.entry(e.service).or_insert(0);
            *slot = (*slot).max(until);
        }
    }

    fn ok_call(&self, id: &str) {
        self.with(id, |j, _| {
            j.failures = 0;
            j.retry_at_ms = None;
            if j.error.as_ref().map(|e| e.code == "DEBRID_UNAVAILABLE").unwrap_or(false) {
                j.error = None;
            }
        });
    }

    // ---- the poller --------------------------------------------------------------------------------------------

    /// One round: advance every job one step. Network rules (Wi-Fi only, VPN only) hold the file downloads, not these
    /// small service calls. The services run side by side, so one that hangs does not hold up the others.
    pub async fn tick(&self, now_ms: i64) {
        let _ = self.first_tick_ms.compare_exchange(0, now_ms, Ordering::SeqCst, Ordering::SeqCst);
        let [t, a, r, o]: [Vec<String>; 4] = {
            let inner = self.inner.lock();
            let mut by: [Vec<String>; 4] = Default::default();
            for j in inner.jobs.values() {
                let slot = Service::ALL.iter().position(|s| *s == j.service).unwrap_or(0);
                by[slot].push(j.id.clone());
            }
            by
        };
        tokio::join!(
            self.advance_all(t, now_ms),
            self.advance_all(a, now_ms),
            self.advance_all(r, now_ms),
            self.advance_all(o, now_ms)
        );
        self.prune(now_ms / 1000);
    }

    async fn advance_all(&self, ids: Vec<String>, now_ms: i64) {
        for id in ids {
            self.advance(&id, now_ms).await;
        }
    }

    /// True while some job waits on the service. The wait worker runs only then.
    pub fn is_waiting(&self) -> bool {
        self.inner.lock().jobs.values().any(|j| j.phase == Phase::Cloud)
    }

    /// True while any job still needs the poller.
    pub fn has_work(&self) -> bool {
        self.inner.lock().jobs.values().any(|j| j.phase.is_active() || j.phase.is_removing())
    }

    /// An ended job stays a week from the moment it ended. One that still has an unfinished file, or a copy left on
    /// the service, stays until that is dealt with.
    fn prune(&self, now_secs: i64) {
        // The children of ended jobs, read first: their states come from the host, which is never called under `inner`.
        let ended_children: Vec<String> = {
            let inner = self.inner.lock();
            inner.jobs.values().filter(|j| j.phase.is_over()).flat_map(|j| j.children.iter().map(|c| c.download_id.clone())).collect()
        };
        let open: HashSet<String> = ended_children
            .into_iter()
            .filter(|d| !matches!(self.host.child_state(d), ChildState::Finished | ChildState::Gone))
            .collect();
        let mut inner = self.inner.lock();
        let before = inner.jobs.len();
        inner.jobs.retain(|_, j| {
            if !j.phase.is_over() || j.still_on_service {
                return true;
            }
            let open_file = j.children.iter().any(|c| open.contains(&c.download_id));
            let ended = if j.finished_at > 0 { j.finished_at } else { j.added_at.max(now_secs) };
            open_file || now_secs - ended <= 7 * 86_400
        });
        let changed = inner.jobs.len() != before;
        for j in inner.jobs.values_mut() {
            if j.phase.is_over() && j.finished_at == 0 {
                j.finished_at = now_secs;
            }
        }
        if changed {
            self.save_locked(&inner);
            let ids: HashSet<String> = inner.jobs.keys().cloned().collect();
            drop(inner);
            self.host.release_children(&|j| ids.contains(j));
        }
    }

    pub async fn advance(&self, id: &str, now_ms: i64) {
        // One step per job at a time: "Get a fresh link" and the poller never start two downloads for one file.
        struct Busy<'a>(&'a Mutex<HashSet<String>>, String);
        impl Drop for Busy<'_> {
            fn drop(&mut self) {
                self.0.lock().remove(&self.1);
            }
        }
        if !self.busy.lock().insert(id.to_string()) {
            return;
        }
        let _busy = Busy(&self.busy, id.to_string());
        let Some(job) = self.get(id) else { return };
        if job.retry_at_ms.map(|t| t > now_ms).unwrap_or(false) {
            return;
        }
        // No key and none marked bad (it was lost, or could not be opened): the job asks the user to sign in again.
        if matches!(job.phase, Phase::Checking | Phase::Adding | Phase::Ask | Phase::Limit | Phase::Cloud | Phase::Ready)
            && self.token(job.service).is_none()
            && now_ms - self.first_tick_ms.load(Ordering::SeqCst) >= NO_KEY_GRACE_MS
        {
            let e = job_error(&DebridError::new(job.service, DebridCode::SignIn, None, None));
            self.apply(id, Event::BadToken(e));
            return;
        }
        let calls_service = matches!(job.phase, Phase::Checking | Phase::Adding | Phase::Cloud | Phase::Ready | Phase::Dropping | Phase::Cancelling | Phase::Cleaning);
        if calls_service && self.service_until.lock().get(&job.service).map(|t| *t > now_ms).unwrap_or(false) {
            return;
        }
        match job.phase {
            Phase::Ask if self.settings.lock().not_cached == NotCached::Maglev => {
                let _ = self.hand_to_torrent(id);
            }
            Phase::Checking => self.step_check(&job, now_ms).await,
            Phase::Adding => self.step_add(&job, now_ms).await,
            Phase::Cloud => self.step_cloud(&job, now_ms).await,
            Phase::Ready => self.step_links(&job, now_ms).await,
            Phase::Downloading => self.step_children(&job),
            Phase::Dropping | Phase::Cancelling | Phase::Cleaning => self.step_remove(&job, now_ms).await,
            _ => {}
        }
        // A plan-type refusal may mean the plan changed (a paid plan that ran out, or a Free one that was upgraded):
        // read it again so the gate follows the account from then on.
        if job.service == Service::TorBox {
            let plan_error = |j: &Job| {
                j.error.as_ref().map(|e| matches!(e.code.as_str(), "DEBRID_PLAN" | "DEBRID_PLAN_NO_APPS" | "DEBRID_TOO_LARGE")).unwrap_or(false)
            };
            let fresh = self.get(id).map(|j| plan_error(&j)).unwrap_or(false);
            if fresh && !plan_error(&job) {
                if let Some(tok) = self.token(job.service) {
                    self.refresh_plan(job.service, &tok).await;
                }
            }
        }
    }

    /// The plan the service last reported for the key now held, when known. A plan read with any other key is
    /// unknown here, so the add path reads it again before sending anything.
    pub fn plan_of(&self, svc: Service) -> Option<Plan> {
        // The key registry and the plans are both leaf locks: one is let go before the other is taken.
        let cur = self.tokens.get(svc)?;
        self.plans.lock().get(&svc)?.iter().find(|(k, _)| *k == cur).map(|(_, p)| *p)
    }

    /// Remember what an account call made with `key` said about the plan. An unknown plan clears the note for that
    /// key. The key may not be the current one yet (a sign-in or a pasted key is saved by the app right after) or no
    /// longer (a slow reply that lost the race with a new sign-in): either way the note is filed under its own key,
    /// so it never stands for another account's.
    pub fn note_plan(&self, svc: Service, key: &str, plan: Plan) {
        let key = key.trim();
        if key.is_empty() {
            return;
        }
        let cur = self.tokens.get(svc);
        let mut m = self.plans.lock();
        let v = m.entry(svc).or_default();
        v.retain(|(k, _)| k.expose() != key);
        if plan != Plan::Unknown {
            v.push((Token::new(key), plan));
        }
        // Keep the current key's note and the newest few others (a sign-in in progress); older ones are replies
        // nobody will ask about again.
        while v.len() > 3 {
            match v.iter().position(|(k, _)| Some(k) != cur.as_ref()) {
                Some(i) => {
                    v.remove(i);
                }
                None => break,
            }
        }
    }

    /// True when the service is TorBox and its plan is Free: the account works for lookups only.
    fn no_apps(&self, svc: Service) -> bool {
        svc == Service::TorBox && self.plan_of(svc) == Some(Plan::Free)
    }

    /// Ask the service for the account again and keep the plan. An answer that did not come changes nothing; a refused
    /// key is left to the next call that uses it.
    async fn refresh_plan(&self, svc: Service, tok: &Token) {
        if let Ok(a) = self.client.account(svc, tok).await {
            self.note_plan(svc, tok.expose(), a.plan);
        }
    }

    async fn step_check(&self, job: &Job, now: i64) {
        let Some(tok) = self.token(job.service) else { return };
        match self.client.look(job.service, &tok, &job.infohash).await {
            Ok((c, _files)) => {
                self.ok_call(&job.id);
                self.on_lookup(&job.id, c);
            }
            Err(e) => self.on_error(&job.id, e, now, Some(&tok)),
        }
    }

    async fn step_add(&self, job: &Job, now: i64) {
        let Some(tok) = self.token(job.service) else { return };
        let svc = job.service;
        // A job that sent an add without saving the answer, one that comes back from "Sign in again" with an id, and
        // a job that has not looked yet: look the copy up by hash first.
        if job.sent || job.service_id.is_some() || !job.looked_up {
            match self.client.find_copy(svc, &tok, &job.infohash).await {
                Ok(found) => {
                    self.ok_call(&job.id);
                    self.on_found(&job.id, found.map(|c| Found { service_id: c.id, ready: c.ready }));
                }
                Err(e) => self.on_error(&job.id, e, now, Some(&tok)),
            }
            return;
        }
        // A Free TorBox plan is refused every app call, so nothing is sent for it. The plan is read again first: an
        // upgrade lifts the gate, and a plan Maglev has not read yet is read before the first add.
        if svc == Service::TorBox && self.plan_of(svc) != Some(Plan::Paid) {
            self.refresh_plan(svc, &tok).await;
            if self.no_apps(svc) {
                return self.on_add_error(&job.id, DebridError::new(svc, DebridCode::PlanNoApps, None, None), now, &tok);
            }
        }
        let Some(j) = self.begin_add(&job.id) else { return };
        let source = match self.read_source(&j) {
            Ok(s) => s,
            // Nothing left the phone, so the add was not sent.
            Err(e) => return self.on_add_error(&job.id, e, now, &tok),
        };
        let only_if_cached = starts_with_lookup(svc) && !(j.approved || self.policy().always_wait);
        match self.client.add(svc, &tok, &source, &j.infohash, only_if_cached).await {
            Ok(AddOutcome::Added(c)) => {
                self.ok_call(&job.id);
                self.on_added(&job.id, c, true);
            }
            Ok(AddOutcome::Existing(c)) => {
                self.ok_call(&job.id);
                self.on_added(&job.id, c, false);
            }
            Ok(AddOutcome::NotCached) => {
                self.ok_call(&job.id);
                self.with(&job.id, |j, _| j.sent = false);
                self.on_add_not_cached(&job.id);
            }
            // The answer may be lost with the add already made: `sent` stays unless the service refused outright.
            Err(e) => self.on_add_error(&job.id, e, now, &tok),
        }
    }

    fn read_source(&self, j: &Job) -> Result<Source, DebridError> {
        if j.source.to_ascii_lowercase().starts_with("magnet:") || !j.source.starts_with('/') {
            return Ok(Source::Magnet(j.source.clone()));
        }
        let bytes = std::fs::read(&j.source).map_err(|_| DebridError::new(j.service, DebridCode::InvalidSource, None, None))?;
        let name = Path::new(&j.source).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "a.torrent".into());
        Ok(Source::File { name, bytes })
    }

    fn poll_every(&self, job: &Job, now_ms: i64) -> i64 {
        let viewed = now_ms - self.viewed_ms.load(Ordering::Relaxed) < 30_000;
        if viewed {
            15_000
        } else if now_ms / 1000 - job.added_at > 3600 {
            300_000
        } else {
            60_000
        }
    }

    async fn step_cloud(&self, job: &Job, now: i64) {
        if self.next_poll.lock().get(&job.id).map(|t| *t > now).unwrap_or(false) {
            return;
        }
        let (Some(tok), Some(sid)) = (self.token(job.service), job.service_id.clone()) else { return };
        if self.gave_up_waiting(job, &tok, &sid, now).await {
            return;
        }
        self.next_poll.lock().insert(job.id.clone(), now + self.poll_every(job, now));
        match self.client.status(job.service, &tok, &sid).await {
            Ok(Status::Ready { files, name, size, .. }) => {
                self.ok_call(&job.id);
                self.on_cloud_ready(&job.id, files, &name, size);
            }
            Ok(Status::Working { progress, no_peers, name, size }) => {
                self.ok_call(&job.id);
                self.with(&job.id, |j, _| {
                    if progress.is_some() && progress != j.cloud_progress {
                        j.waiting_since_ms = now;
                    }
                    j.cloud_progress = progress;
                    j.no_peers = no_peers;
                    Self::clear_choose_note(j);
                    if j.name.is_empty() && !name.is_empty() {
                        j.name = name;
                    }
                    if size > 0 {
                        j.total_size = Some(size);
                    }
                });
            }
            // Real-Debrid waits for a file choice. Maglev picks every file of a copy it added; a copy the user already
            // had is theirs, so the job waits and says where to pick.
            Ok(Status::NeedsSelection { name, size }) if job.added_by_maglev => {
                self.ok_call(&job.id);
                match self.client.select_all(job.service, &tok, &sid).await {
                    Ok(()) => {
                        self.with(&job.id, |j, _| {
                            if j.name.is_empty() && !name.is_empty() {
                                j.name = name;
                            }
                            if size > 0 {
                                j.total_size = Some(size);
                            }
                        });
                    }
                    Err(e) => self.on_error(&job.id, e, now, Some(&tok)),
                }
            }
            Ok(Status::NeedsSelection { .. }) => {
                self.ok_call(&job.id);
                let svc = job.service;
                self.with(&job.id, |j, _| {
                    j.error = Some(JobError {
                        code: CHOOSE_ON_SERVICE.to_string(),
                        message: format!("Choose the files on {} first", svc.display()),
                        http_status: None,
                        service_code: None,
                    });
                });
            }
            Ok(Status::Failed(code)) => {
                self.ok_call(&job.id);
                self.on_error(&job.id, DebridError::new(job.service, code, None, None), now, Some(&tok));
            }
            Err(e) => self.on_error(&job.id, e, now, Some(&tok)),
        }
    }

    /// The no-progress cap for a job that waits on the service. The first look starts the clock; after `STALL_MS`
    /// with no progress the job fails, and a copy Maglev added is taken off first (one try: if it stays, the job
    /// says so). True when the job gave up.
    async fn gave_up_waiting(&self, job: &Job, tok: &Token, copy_id: &str, now: i64) -> bool {
        if job.waiting_since_ms == 0 {
            self.with(&job.id, |j, _| {
                if j.waiting_since_ms == 0 {
                    j.waiting_since_ms = now;
                }
            });
            return false;
        }
        if now - job.waiting_since_ms < STALL_MS {
            return false;
        }
        let svc = job.service;
        let ours = job.added_by_maglev;
        let removed = ours && self.client.remove(svc, tok, copy_id).await.is_ok();
        let e = job_error(&DebridError::new(svc, DebridCode::Failed, None, None));
        self.with(&job.id, |j, pol| {
            if j.apply(Event::Fail(e), pol) {
                if removed {
                    j.service_id = None;
                } else if ours {
                    j.still_on_service = true;
                }
            }
        });
        true
    }

    /// Drops children the user removed from Transfers. A job with none left is cancelled.
    fn reap_gone(&self, job: &Job) -> Job {
        let gone: Vec<String> = job
            .children
            .iter()
            .filter(|c| self.host.child_state(&c.download_id) == ChildState::Gone)
            .map(|c| c.file_key.clone())
            .collect();
        if gone.is_empty() {
            return job.clone();
        }
        self.with(&job.id, |j, _| {
            j.children.retain(|c| !gone.contains(&c.file_key));
            // A one-file torrent has no choice made: its only file is the chosen one, so removing it empties the choice.
            if j.chosen.is_none() && j.files.len() == 1 {
                j.chosen = Some(j.files.iter().map(|f| f.key.clone()).collect());
            }
            if let Some(ch) = j.chosen.as_mut() {
                ch.retain(|k| !gone.contains(k));
            }
        });
        let now = self.get(&job.id).unwrap_or_else(|| job.clone());
        if now.children.is_empty() && now.chosen.as_ref().map(|c| c.is_empty()).unwrap_or(false) {
            let _ = self.cancel(&job.id);
        }
        self.get(&job.id).unwrap_or(now)
    }

    /// GetLink: one file at a time, a fresh link for a child that needs one, a new link download for a file that has
    /// none. Every chosen file running or finished moves the job to `downloading`.
    async fn step_links(&self, job: &Job, now: i64) {
        let job = self.reap_gone(job);
        if job.phase != Phase::Ready {
            return;
        }
        let (Some(tok), Some(copy_id)) = (self.token(job.service), job.service_id.clone()) else { return };
        if job.files.is_empty() {
            // The service said "ready" but listed no files yet: ask again at the cloud poll's pace, not every tick.
            if self.next_poll.lock().get(&job.id).map(|t| *t > now).unwrap_or(false) {
                return;
            }
            if self.gave_up_waiting(&job, &tok, &copy_id, now).await {
                return;
            }
            self.next_poll.lock().insert(job.id.clone(), now + self.poll_every(&job, now));
            match self.client.status(job.service, &tok, &copy_id).await {
                Ok(Status::Ready { files, name, size, .. }) => {
                    self.ok_call(&job.id);
                    self.with(&job.id, |j, _| Self::set_files(j, files, &name, size));
                }
                Ok(Status::Working { .. }) | Ok(Status::NeedsSelection { .. }) => {}
                Ok(Status::Failed(code)) => self.on_error(&job.id, DebridError::new(job.service, code, None, None), now, Some(&tok)),
                Err(e) => self.on_error(&job.id, e, now, Some(&tok)),
            }
            return;
        }
        if job.needs_choice() {
            return;
        }
        for f in job.wanted_files() {
            let child = job.children.iter().find(|c| c.file_key == f.key);
            let state = child.map(|c| self.host.child_state(&c.download_id));
            match state {
                Some(ChildState::Running) | Some(ChildState::Finished) => continue,
                Some(ChildState::NeedsLink) => {
                    let did = child.map(|c| c.download_id.clone()).unwrap_or_default();
                    if self.last_refresh.lock().get(&did).map(|t| now - *t < 600_000).unwrap_or(false) {
                        continue;
                    }
                    self.get_link(&job, f, Some(did), &tok, &copy_id, now).await;
                    return self.finish_links(&job.id);
                }
                // A network or stall error: the same link gets one more try, no more than every ten minutes.
                Some(ChildState::Retryable) => {
                    let did = child.map(|c| c.download_id.clone()).unwrap_or_default();
                    if self.last_refresh.lock().get(&did).map(|t| now - *t < 600_000).unwrap_or(false) {
                        continue;
                    }
                    // The job was read before this step began; a cancel or disconnect may have landed since.
                    if !self.still_takes(&job.id, &tok) {
                        return;
                    }
                    self.last_refresh.lock().insert(did.clone(), now);
                    self.host.retry_child(&did);
                    if !self.settle_restart(&job.id, &did) {
                        return;
                    }
                    return self.finish_links(&job.id);
                }
                // The server says the file is not at this link (404, 410, ...). The download waits for a fresh link
                // and keeps its bytes. Three in a row stop the job. A fresh link that works resets the count only
                // when the download then carries on, so the count survives the refresh below.
                Some(ChildState::LinkDead) => {
                    let did = child.map(|c| c.download_id.clone()).unwrap_or_default();
                    if !self.still_takes(&job.id, &tok) {
                        return;
                    }
                    let n = self
                        .with(&job.id, |j, _| {
                            j.link_refusals += 1;
                            j.link_refusals
                        })
                        .unwrap_or(0);
                    if n >= 3 {
                        let e = DebridError::new(job.service, DebridCode::Refused, None, None);
                        self.apply(&job.id, Event::Fail(job_error(&e)));
                        return;
                    }
                    if self.host.expire_child(&did) {
                        self.last_refresh.lock().remove(&did);
                        self.get_link(&job, f, Some(did), &tok, &copy_id, now).await;
                        self.with(&job.id, |j, _| j.link_refusals = j.link_refusals.max(n));
                    } else {
                        // Not a download that can wait for a link: start the file again.
                        self.host.remove_child(&did, true);
                        self.with(&job.id, |j, _| j.children.retain(|c| c.download_id != did));
                        self.get_link(&job, f, None, &tok, &copy_id, now).await;
                    }
                    return self.finish_links(&job.id);
                }
                Some(ChildState::Broken(code)) => {
                    let je = JobError {
                        code: code.to_string(),
                        message: "A file of this transfer stopped and can't carry on. Open it to see why.".to_string(),
                        http_status: None,
                        service_code: None,
                    };
                    self.apply(&job.id, Event::Fail(je));
                    return;
                }
                _ => {
                    self.get_link(&job, f, None, &tok, &copy_id, now).await;
                    return self.finish_links(&job.id);
                }
            }
        }
        self.apply(&job.id, Event::LinkGot);
    }

    /// After one link was got: when every chosen file now runs or is finished, the job moves on at once.
    fn finish_links(&self, id: &str) {
        let Some(job) = self.get(id) else { return };
        if job.phase != Phase::Ready || job.needs_choice() {
            return;
        }
        let linked = job.wanted_files().iter().all(|f| {
            job.children
                .iter()
                .find(|c| c.file_key == f.key)
                .map(|c| matches!(self.host.child_state(&c.download_id), ChildState::Running | ChildState::Finished))
                .unwrap_or(false)
        });
        if linked {
            self.apply(id, Event::LinkGot);
        }
    }

    /// Whether a link got with `tok` may still start or refresh a download of this job: the job gets or uses links
    /// (not cancelled, taking its copy off, failed or done) and the service's key is still the one the link was got
    /// with. Called with `inner` held; the key registry is a leaf lock, so taking it here keeps the lock order.
    fn takes_links(&self, j: &Job, tok: &Token) -> bool {
        matches!(j.phase, Phase::Ready | Phase::Downloading) && self.tokens.get(j.service).as_ref() == Some(tok)
    }

    /// `takes_links` on the job as it is now.
    fn still_takes(&self, id: &str, tok: &Token) -> bool {
        self.inner.lock().jobs.get(id).map(|j| self.takes_links(j, tok)).unwrap_or(false)
    }

    /// After a host call set an existing child going again (a fresh link, or one more try on the same link): confirm,
    /// under `inner`, that the job still wants it. The host call cannot run under the lock, so a cancel or disconnect
    /// can land while it runs, and then nothing else would ever stop the download. A child the job no longer lists
    /// (a cancel or the hand-over took it) is removed, as that step would have done. A child the job still lists while
    /// the job is over (a disconnect, a failure) is held, not deleted: a disconnect keeps the files, and this one was
    /// waiting, not running, when it landed. A new key alone keeps it running: the link it took is still good.
    /// True when the child may run.
    fn settle_restart(&self, id: &str, did: &str) -> bool {
        enum Late {
            Keep,
            Hold,
            Remove,
        }
        let late = {
            let inner = self.inner.lock();
            match inner.jobs.get(id) {
                Some(j) if !j.children.iter().any(|c| c.download_id == did) => Late::Remove,
                Some(j) if matches!(j.phase, Phase::Ready | Phase::Downloading) => Late::Keep,
                _ => Late::Hold,
            }
        };
        match late {
            Late::Keep => true,
            Late::Hold => {
                self.host.hold_child(did);
                false
            }
            Late::Remove => {
                self.host.remove_child(did, true);
                false
            }
        }
    }

    async fn get_link(&self, job: &Job, f: &JobFile, child: Option<String>, tok: &Token, copy_id: &str, now: i64) {
        let sf = ServiceFile { id: f.service_id.clone(), path: f.path.clone(), size: f.size };
        let key = format!("{}\0{}", job.id, f.key);
        let delayed = self.delayed.lock().get(&key).cloned();
        let link = match delayed {
            Some(d) => match self.client.link_delayed(tok, &d).await {
                Ok(Some(u)) => {
                    self.delayed.lock().remove(&key);
                    Ok(Link::Url(u))
                }
                Ok(None) => return,
                Err(e) => {
                    self.delayed.lock().remove(&key);
                    Err(e)
                }
            },
            None => self.client.link(job.service, tok, copy_id, &sf).await,
        };
        let url = match link {
            Ok(Link::Url(u)) => u,
            Ok(Link::Delayed(d)) => {
                self.delayed.lock().insert(key, d);
                return;
            }
            Err(e) => return self.on_error(&job.id, e, now, Some(tok)),
        };
        // The reply may come after the user cancelled the job, disconnected the account or signed in with another
        // key. The link is then dropped: nothing would ever remove a download started for a job that is over.
        if !self.still_takes(&job.id, tok) {
            return;
        }
        self.ok_call(&job.id);
        match child {
            Some(did) => {
                self.last_refresh.lock().insert(did.clone(), now);
                match self.host.refresh_child(&did, &url).await {
                    // The refresh itself awaited (the host checks the new link first): confirm before counting it.
                    Ok(()) => {
                        if self.settle_restart(&job.id, &did) {
                            self.with(&job.id, |j, _| j.link_refusals = 0);
                        }
                    }
                    Err(e) if e.code == ErrorCode::FileChanged => {
                        let je = JobError {
                            code: "FILE_CHANGED".into(),
                            message: format!("{}'s copy of this file changed", job.service.display()),
                            http_status: None,
                            service_code: None,
                        };
                        self.apply(&job.id, Event::Fail(je));
                    }
                    // Wi-Fi only, a bad signal or a timeout say nothing about the link: try again at the next
                    // chance. Only the server turning the link down counts, three times in a row.
                    Err(e) if matches!(e.code, ErrorCode::Blocked | ErrorCode::Network) => {
                        self.last_refresh.lock().remove(&did);
                    }
                    Err(e) if e.http_status.is_none() && !matches!(e.code, ErrorCode::AuthRequired | ErrorCode::LinkRefused) => {
                        self.last_refresh.lock().remove(&did);
                    }
                    Err(_) => {
                        let n = self.with(&job.id, |j, _| {
                            j.link_refusals += 1;
                            j.link_refusals
                        });
                        if n.unwrap_or(0) >= 3 {
                            let e = DebridError::new(job.service, DebridCode::Refused, None, None);
                            self.apply(&job.id, Event::Fail(job_error(&e)));
                        }
                    }
                }
            }
            None => {
                let parts = safe_segments(&f.path);
                let name = parts.last().cloned().unwrap_or_else(|| "download".to_string());
                let mut folder = PathBuf::from(&job.folder);
                if job.files.len() > 1 {
                    for s in safe_segments(&job.name) {
                        folder.push(s);
                    }
                }
                for s in parts.iter().take(parts.len().saturating_sub(1)) {
                    folder.push(s);
                }
                // Reserve, start, confirm: the host call cannot run under `inner`, so the job is checked again in the
                // same lock section that registers the download. A cancel or disconnect that landed during the start
                // is seen here, and the download is removed rather than left running for a job that is over.
                match self.host.start_child(&url, &job.id, &f.key, &name, &folder.to_string_lossy(), job.service.display()) {
                    Ok(did) => {
                        let registered = self
                            .with(&job.id, |j, _| {
                                if !self.takes_links(j, tok) {
                                    return false;
                                }
                                j.children.retain(|c| c.file_key != f.key);
                                j.children.push(Child { file_key: f.key.clone(), download_id: did.clone() });
                                true
                            })
                            .unwrap_or(false);
                        if !registered {
                            self.host.remove_child(&did, true);
                        }
                    }
                    Err(e) => {
                        let je = JobError { code: e.code.as_str().to_string(), message: e.message, http_status: e.http_status, service_code: None };
                        self.apply(&job.id, Event::Fail(je));
                    }
                }
            }
        }
    }

    /// BytesArrive and Finishes happen in the link downloader. Here the job learns that every chosen file is in, or
    /// that a link stopped.
    fn step_children(&self, job: &Job) {
        let job = self.reap_gone(job);
        if job.phase != Phase::Downloading {
            return;
        }
        let wanted: Vec<&JobFile> = job.wanted_files();
        let states: Vec<ChildState> = wanted
            .iter()
            .map(|f| {
                job.children
                    .iter()
                    .find(|c| c.file_key == f.key)
                    .map(|c| self.host.child_state(&c.download_id))
                    .unwrap_or(ChildState::Gone)
            })
            .collect();
        if states.iter().any(|s| !matches!(s, ChildState::Running | ChildState::Finished)) {
            self.apply(&job.id, Event::LinkStopped);
        } else if !states.is_empty() && states.iter().all(|s| *s == ChildState::Finished) {
            self.apply(&job.id, Event::ChildrenFinished);
        }
    }

    /// RemoveCopy. A copy Maglev did not add stays. Without a usable key nothing is sent.
    async fn step_remove(&self, job: &Job, now: i64) {
        if job.phase == Phase::Cancelling {
            for c in &job.children {
                if self.host.child_state(&c.download_id) != ChildState::Finished {
                    self.host.remove_child(&c.download_id, true);
                }
            }
        }
        let Some(tok) = self.token(job.service) else {
            self.apply(&job.id, Event::RemoveSkipped);
            return;
        };
        let svc = job.service;
        let mut copy = job.service_id.clone();
        if copy.is_none() && job.sent {
            // An add went out without its answer saved: find the copy by hash first.
            match self.client.find_copy(svc, &tok, &job.infohash).await {
                Ok(Some(c)) => copy = Some(c.id),
                Ok(None) => {}
                Err(e) => return self.on_remove_error(job, e, now, &tok),
            }
        }
        let Some(copy_id) = copy.filter(|_| job.added_by_maglev || job.sent) else {
            self.apply(&job.id, Event::Removed);
            return;
        };
        match self.client.remove(svc, &tok, &copy_id).await {
            Ok(()) => {
                self.ok_call(&job.id);
                self.apply(&job.id, Event::Removed);
            }
            Err(e) => self.on_remove_error(job, e, now, &tok),
        }
    }

    /// A removal that failed. A rejected key or a busy service is handled like any other call. Anything else (an email
    /// confirmation, a refused network, a page that is not the service's) is tried again with a growing wait: a copy
    /// taken only to look is never asked about while it is still on the service, and a copy that stays after
    /// `REMOVE_TRIES` is recorded so the app can say so.
    fn on_remove_error(&self, job: &Job, e: DebridError, now: i64, tok: &Token) {
        match e.code {
            DebridCode::SignIn | DebridCode::Unavailable => self.on_error(&job.id, e, now, Some(tok)),
            _ => {
                self.with(&job.id, |j, pol| {
                    j.failures += 1;
                    if j.failures >= REMOVE_TRIES && j.phase != Phase::Dropping {
                        j.apply(Event::Removed, pol);
                        j.still_on_service = true;
                    } else {
                        j.retry_at_ms = Some(now + i64::from(j.failures.min(5)) * 60_000);
                    }
                });
            }
        }
    }

    /// The key now signed in belongs to `account_id`. Jobs sent with another account end ("sent with another account");
    /// jobs with no account yet are stamped with this one.
    pub fn note_account(&self, svc: Service, account_id: &str) {
        self.note_account_inner(svc, account_id, None);
    }

    /// `note_account` for an answer read with `key`. A slow answer for a key the user has since replaced is dropped:
    /// it would end the new account's jobs as "sent with another account". The key is compared under `inner`, the
    /// lock `set_token` changes keys under, so a new sign-in can't slip between the check and the note.
    pub fn note_account_for(&self, svc: Service, key: &Token, account_id: &str) {
        self.note_account_inner(svc, account_id, Some(key));
    }

    fn note_account_inner(&self, svc: Service, account_id: &str, key: Option<&Token>) {
        if account_id.is_empty() {
            return;
        }
        let pol = self.policy();
        let mut inner = self.inner.lock();
        if key.is_some_and(|k| self.tokens.get(svc).as_ref() != Some(k)) {
            return;
        }
        self.accounts.lock().insert(svc, account_id.to_string());
        let before: Vec<Job> = inner.jobs.values().cloned().collect();
        for j in inner.jobs.values_mut().filter(|j| j.service == svc && !j.phase.is_over()) {
            match &j.account_id {
                None => j.account_id = Some(account_id.to_string()),
                Some(a) if a != account_id => {
                    let e = job_error(&DebridError::new(svc, DebridCode::OtherAccount, None, None));
                    j.apply(Event::OtherAccount(e), &pol);
                }
                _ => {}
            }
        }
        if inner.jobs.values().zip(before.iter()).any(|(a, b)| a != b) {
            self.save_locked(&inner);
        }
    }

    /// True when a job that is not over already holds this torrent.
    pub fn has_hash(&self, hash: &str) -> bool {
        self.inner.lock().jobs.values().any(|j| j.infohash == hash.to_ascii_lowercase() && !j.phase.is_over())
    }

    /// True when a job still fetches this torrent itself: not over, and not `cancelling`. A job that handed the
    /// torrent to the torrent engine is `cancelling` until its copy is off the service; the torrent is the
    /// engine's from the hand-over on, so it doesn't count here.
    pub fn owns_hash(&self, hash: &str) -> bool {
        let hash = hash.to_ascii_lowercase();
        self.inner
            .lock()
            .jobs
            .values()
            .any(|j| j.infohash == hash && !j.phase.is_over() && j.phase != Phase::Cancelling)
    }

    // ---- what the app sees -----------------------------------------------------------------------------------

    /// `debridJobs` of the snapshot. Reading it marks the screen as watched, so the poller speeds up for a while.
    pub fn snapshots(&self, now_ms: i64) -> Vec<Value> {
        self.viewed_ms.store(now_ms, Ordering::Relaxed);
        let inner = self.inner.lock();
        let mut jobs: Vec<&Job> = inner.jobs.values().collect();
        jobs.sort_by(|a, b| a.added_at.cmp(&b.added_at).then_with(|| a.id.cmp(&b.id)));
        jobs.into_iter()
            .map(|j| {
                let phase = if j.phase == Phase::Cancelled { "cancelled" } else { j.phase_name() };
                let files: Vec<Value> = j
                    .files
                    .iter()
                    .map(|f| {
                        let chosen = match &j.chosen {
                            Some(k) => k.contains(&f.key),
                            None => j.files.len() == 1,
                        };
                        let download_id = j.children.iter().find(|c| c.file_key == f.key).map(|c| c.download_id.clone());
                        json!({ "key": f.key, "path": f.path, "size": f.size, "chosen": chosen, "download_id": download_id })
                    })
                    .collect();
                json!({
                    "id": j.id,
                    "service": j.service.as_str(),
                    "name": j.name,
                    "phase": phase,
                    "cloud_progress": j.cloud_progress,
                    "no_peers": j.no_peers,
                    "files": files,
                    "total_size": j.total_size,
                    "error": j.error.as_ref().map(|e| json!({ "code": e.code, "message": e.message })),
                    "retry_at_ms": j.retry_at_ms,
                    "still_on_service": j.still_on_service,
                    "added_by_maglev": j.added_by_maglev,
                    "added_at": j.added_at,
                })
            })
            .collect()
    }

    /// `debridAccounts` of the snapshot: Kotlin learns about a bad key here and saves the mark. `unfinished` counts the
    /// service's files still coming down, so the Disconnect question can say how many stay; `still_on_service` counts
    /// the copies left on the account.
    pub fn account_states(&self) -> Vec<Value> {
        // Copied out first: `bad` is a leaf lock (never held while `inner` is taken), and the children's states come
        // from the host, which is never called under `inner`.
        let bad: HashSet<Service> = self.bad.lock().keys().copied().collect();
        let per_service: Vec<(Service, Vec<String>, usize)> = {
            let inner = self.inner.lock();
            Service::ALL
                .into_iter()
                .map(|s| {
                    let jobs: Vec<&Job> = inner.jobs.values().filter(|j| j.service == s).collect();
                    let kids = jobs.iter().flat_map(|j| j.children.iter().map(|c| c.download_id.clone())).collect();
                    (s, kids, jobs.iter().filter(|j| j.still_on_service).count())
                })
                .collect()
        };
        per_service
            .into_iter()
            .filter_map(|(s, kids, left)| {
                let unfinished = kids
                    .iter()
                    .filter(|d| !matches!(self.host.child_state(d), ChildState::Finished | ChildState::Gone))
                    .count();
                if !(self.tokens.has(s) || bad.contains(&s) || unfinished > 0 || left > 0) {
                    return None;
                }
                let state = if bad.contains(&s) {
                    "sign_in"
                } else if self.tokens.has(s) {
                    "ok"
                } else {
                    "disconnected"
                };
                let mut v = json!({ "service": s.as_str(), "state": state, "unfinished": unfinished, "still_on_service": left });
                // What Rust learned about the plan after a refusal: Kotlin keeps its saved copy in step with it.
                if let Some(p) = self.plan_of(s) {
                    v["plan"] = json!(super::signin::plan_name(p));
                }
                Some(v)
            })
            .collect()
    }

    pub fn client(&self) -> &Arc<Client> {
        &self.client
    }

    /// Puts a job in the store as it is, for the engine's tests.
    #[cfg(test)]
    pub(crate) fn insert_for_test(&self, job: Job) {
        let mut inner = self.inner.lock();
        inner.jobs.insert(job.id.clone(), job);
        self.save_locked(&inner);
    }

    pub fn retry_wait(attempt: u32) -> Duration {
        retry_delay(attempt, None, 0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::super::client::fake::Fake;
    use super::*;

    const HASH: &str = "0123456789abcdef0123456789abcdef01234567";
    const MAGNET: &str = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567";
    const KEY: &str = "fixture-key-not-real";
    const LINK: &str = "https://cdn.example.test/dl/secret-link-123";

    #[derive(Default)]
    struct FakeHost {
        children: Mutex<HashMap<String, ChildState>>,
        started: Mutex<Vec<(String, String, String)>>,
        refreshed: Mutex<Vec<String>>,
        removed: Mutex<Vec<String>>,
        torrents: Mutex<Vec<String>>,
        retried: Mutex<Vec<String>>,
        expired: Mutex<Vec<String>>,
        orphans: Mutex<Vec<(String, String, String)>>,
        refresh_error: Mutex<Option<ErrorCode>>,
        /// Job ids of downloads, as the downloads list holds them: `release_children` clears the ones it rejects.
        owners: Mutex<HashMap<String, String>>,
        /// Called inside `add_torrent`, standing in for the engine's own locks.
        on_add_torrent: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
        /// Called inside `start_child` once the download exists: a tap that lands while the download is being made.
        on_start_child: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
        /// Called inside `refresh_child` and `retry_child` once the download runs again: a tap that lands while the
        /// host is still busy with it.
        on_restart_child: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
        held: Mutex<Vec<String>>,
    }

    impl FakeHost {
        fn restarted(&self) {
            if let Some(f) = self.on_restart_child.lock().as_ref() {
                f();
            }
        }
    }

    impl Host for FakeHost {
        fn start_child(&self, url: &str, job_id: &str, file_key: &str, _name: &str, _folder: &str, _service: &str) -> Result<String, EngineError> {
            let id = format!("dl_{}", self.children.lock().len() + 1);
            self.children.lock().insert(id.clone(), ChildState::Running);
            self.started.lock().push((url.to_string(), job_id.to_string(), file_key.to_string()));
            if let Some(f) = self.on_start_child.lock().as_ref() {
                f();
            }
            Ok(id)
        }
        fn refresh_child<'a>(&'a self, download_id: &'a str, _url: &'a str) -> BoxFut<'a, Result<(), EngineError>> {
            self.refreshed.lock().push(download_id.to_string());
            let fail = *self.refresh_error.lock();
            if fail.is_none() {
                self.children.lock().insert(download_id.to_string(), ChildState::Running);
                self.restarted();
            }
            Box::pin(async move {
                match fail {
                    Some(code) => Err(EngineError::new(code, "refused")),
                    None => Ok(()),
                }
            })
        }
        fn child_state(&self, id: &str) -> ChildState {
            self.children.lock().get(id).copied().unwrap_or(ChildState::Gone)
        }
        fn remove_child(&self, id: &str, _delete: bool) {
            self.children.lock().remove(id);
            self.removed.lock().push(id.to_string());
        }
        fn add_torrent(&self, source: &str, _folder: &str) -> Result<String, EngineError> {
            if let Some(f) = self.on_add_torrent.lock().as_ref() {
                f();
            }
            self.torrents.lock().push(source.to_string());
            Ok("t1".into())
        }
        fn release_children(&self, keep: &dyn Fn(&str) -> bool) {
            self.owners.lock().retain(|_, job| keep(job));
        }
        fn children_of(&self, job_id: &str) -> Vec<(String, String)> {
            self.orphans.lock().iter().filter(|o| o.0 == job_id).map(|o| (o.1.clone(), o.2.clone())).collect()
        }
        fn retry_child(&self, id: &str) {
            self.children.lock().insert(id.to_string(), ChildState::Running);
            self.retried.lock().push(id.to_string());
            self.restarted();
        }
        fn hold_child(&self, id: &str) {
            self.held.lock().push(id.to_string());
        }
        fn expire_child(&self, id: &str) -> bool {
            let mut c = self.children.lock();
            if c.get(id) == Some(&ChildState::LinkDead) {
                c.insert(id.to_string(), ChildState::NeedsLink);
                self.expired.lock().push(id.to_string());
                true
            } else {
                false
            }
        }
    }

    struct Rig {
        jobs: Arc<DebridJobs>,
        net: Arc<Fake>,
        host: Arc<FakeHost>,
        dir: PathBuf,
        tokens: &'static Tokens,
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("maglev-debrid-jobs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn rig_in(dir: PathBuf, settings: Settings) -> Rig {
        let net = Arc::new(Fake::default());
        let host = Arc::new(FakeHost::default());
        let tokens: &'static Tokens = Box::leak(Box::new(Tokens::default()));
        let jobs = DebridJobs::load(&dir, &dir.join("dl"), host.clone(), Arc::new(Client::new(net.clone())), tokens, settings, 100);
        Rig { jobs, net, host, dir, tokens }
    }

    fn rig(name: &str) -> Rig {
        rig_in(tmp(name), Settings::default())
    }

    fn only_job(r: &Rig) -> Job {
        r.jobs.inner.lock().jobs.values().next().cloned().unwrap()
    }

    const TB_NOT_FOUND_LIST: &str = r#"{"success":true,"detail":"x","data":[]}"#;
    const TB_CACHED: &str = r#"{"success":true,"detail":"x","data":[{"hash":"0123456789abcdef0123456789abcdef01234567","name":"n","size":10}]}"#;
    const TB_CREATED: &str = r#"{"success":true,"detail":"Added","data":{"hash":"x","torrent_id":42,"name":"n"}}"#;
    const TB_READY_ONE: &str = r#"{"success":true,"detail":"x","data":{"id":42,"hash":"0123456789abcdef0123456789abcdef01234567","name":"movie","size":10,"progress":1,"download_state":"cached","download_present":true,"files":[{"id":0,"name":"movie/a.mkv","size":10}]}}"#;
    const TB_LINK: &str = r#"{"success":true,"detail":"x","data":"https://cdn.example.test/dl/secret-link-123"}"#;
    const TB_OK: &str = r#"{"success":true,"detail":"x","data":null}"#;
    const BAD_TOKEN: &str = r#"{"success":false,"error":"BAD_TOKEN","detail":"x","data":null}"#;
    const AD_EMPTY: &str = r#"{"status":"success","data":{"magnets":[]}}"#;
    const AD_UP_NOT_READY: &str = r#"{"status":"success","data":{"magnets":[{"hash":"0123456789abcdef0123456789abcdef01234567","name":"n","size":5,"ready":false,"id":77}]}}"#;
    const AD_UP_READY: &str = r#"{"status":"success","data":{"magnets":[{"hash":"0123456789abcdef0123456789abcdef01234567","name":"n","size":5,"ready":true,"id":77}]}}"#;
    const AD_OK: &str = r#"{"status":"success","data":{"message":"Magnet was successfully deleted"}}"#;

    async fn ticks(r: &Rig, n: usize) {
        static CLOCK: AtomicI64 = AtomicI64::new(1_000_000);
        for _ in 0..n {
            r.jobs.tick(CLOCK.fetch_add(700_000, Ordering::SeqCst)).await;
        }
    }

    #[tokio::test]
    async fn torbox_cached_torrent_goes_all_the_way_and_removes_its_copy() {
        let r = rig("torbox-happy");
        r.jobs.set_token(Service::TorBox, KEY);
        let id = r.jobs.add(MAGNET, Service::TorBox, AddOptions::default(), 100).unwrap();
        r.net.on("torbox.checkcached", TB_CACHED);
        r.net.on("torbox.mylist", TB_NOT_FOUND_LIST);
        r.net.on("torbox.createtorrent", TB_CREATED);
        r.net.on("torbox.mylist", TB_READY_ONE);
        r.net.on("torbox.requestdl", TB_LINK);
        r.net.on("torbox.controltorrent", TB_OK);
        // checking, find copy, add, status, link, then the file arrives, then cleaning.
        ticks(&r, 5).await;
        let j = only_job(&r);
        assert_eq!(j.phase, Phase::Downloading, "{:?}", r.net.log.lock());
        assert_eq!(r.host.started.lock()[0].0, LINK);
        // The link is in memory and the child only; the job file never holds it.
        let saved = std::fs::read_to_string(store::path_in(&r.dir)).unwrap();
        assert!(!saved.contains("secret-link") && !saved.contains(KEY));
        // KeepUntilDone: nothing was removed while the file downloads.
        assert_eq!(r.net.count("torbox.controltorrent"), 0);
        r.host.children.lock().insert("dl_1".into(), ChildState::Finished);
        ticks(&r, 2).await;
        assert_eq!(only_job(&r).phase, Phase::Done);
        assert_eq!(r.net.count("torbox.controltorrent"), 1);
        assert_eq!(r.jobs.snapshots(1)[0]["id"], id);
    }

    const TB_ME_FREE: &str = r#"{"success":true,"detail":"x","data":{"auth_id":"u1","email":"a@b.test","plan":0}}"#;
    const TB_ME_PAID: &str = r#"{"success":true,"detail":"x","data":{"auth_id":"u1","email":"a@b.test","plan":1}}"#;
    const TB_NO_APPS: &str = r#"{"success":false,"error":"PLAN_RESTRICTED_FEATURE","detail":"x","data":null}"#;

    #[tokio::test]
    async fn a_free_torbox_plan_is_refused_at_the_add_and_never_reaches_createtorrent() {
        let r = rig("torbox-free-add");
        r.jobs.set_token(Service::TorBox, KEY);
        r.jobs.note_plan(Service::TorBox, KEY, Plan::Free);
        let e = r.jobs.add(MAGNET, Service::TorBox, AddOptions::default(), 100).unwrap_err();
        assert_eq!(e.code.as_str(), "DEBRID_PLAN_NO_APPS");
        // Other services keep their own rules, and an upgrade lifts the gate on the next account read.
        r.jobs.note_plan(Service::TorBox, KEY, Plan::Paid);
        assert!(r.jobs.add(MAGNET, Service::TorBox, AddOptions::default(), 100).is_ok());
        assert_eq!(r.net.count("torbox.createtorrent"), 0);
    }

    #[tokio::test]
    async fn a_free_plan_read_before_the_add_stops_the_job_without_adding() {
        let r = rig("torbox-free-step");
        r.jobs.set_token(Service::TorBox, KEY);
        r.jobs.add(MAGNET, Service::TorBox, AddOptions::default(), 100).unwrap();
        r.net.on("torbox.checkcached", TB_CACHED);
        r.net.on("torbox.mylist", TB_NOT_FOUND_LIST);
        r.net.on("torbox.user_me", TB_ME_FREE);
        ticks(&r, 4).await;
        let j = only_job(&r);
        assert_eq!(j.phase, Phase::Failed, "{:?}", r.net.log.lock());
        assert_eq!(j.error.unwrap().code, "DEBRID_PLAN_NO_APPS");
        assert_eq!(r.net.count("torbox.createtorrent"), 0);
        assert_eq!(r.jobs.plan_of(Service::TorBox), Some(Plan::Free));
    }

    #[tokio::test]
    async fn a_plan_refusal_makes_the_plan_read_again() {
        let r = rig("torbox-lapsed");
        r.jobs.set_token(Service::TorBox, KEY);
        r.jobs.add(MAGNET, Service::TorBox, AddOptions::default(), 100).unwrap();
        r.net.on("torbox.checkcached", TB_CACHED);
        r.net.on("torbox.mylist", TB_NOT_FOUND_LIST);
        // Paid when the add starts, Free by the time the refusal comes.
        r.net.on("torbox.user_me", TB_ME_PAID);
        r.net.on("torbox.createtorrent", TB_NO_APPS);
        r.net.on("torbox.user_me", TB_ME_FREE);
        ticks(&r, 4).await;
        let j = only_job(&r);
        assert_eq!(j.phase, Phase::Failed, "{:?}", r.net.log.lock());
        assert_eq!(j.error.unwrap().code, "DEBRID_PLAN_NO_APPS");
        assert_eq!(r.jobs.plan_of(Service::TorBox), Some(Plan::Free));
        // The account list tells the app, which saves it for the screens.
        let states = r.jobs.account_states();
        assert_eq!(states[0]["plan"], "free");
    }

    const RD_INFO_READY: &str = r#"{"id":"RDID1","filename":"movie","hash":"0123456789abcdef0123456789abcdef01234567","bytes":10,"progress":100,"status":"downloaded","files":[{"id":1,"path":"/movie/a.mkv","bytes":10,"selected":1}],"links":["https://real-debrid.com/d/HOSTLINK"]}"#;

    fn rd_reply(r: &Rig, endpoint: &'static str, status: u16, body: &str) {
        r.net.script.lock().entry(endpoint).or_default().push_back(Ok(super::super::http::HttpReply { status, retry_after: None, body: body.to_string() }));
    }

    // Real-Debrid has no "is it cached" call: the add picks every file and reads the status, and a cached torrent goes
    // straight on to the download.
    #[tokio::test]
    async fn realdebrid_cached_torrent_is_found_by_the_add_and_downloads() {
        let r = rig("rd-happy");
        r.jobs.set_token(Service::RealDebrid, KEY);
        r.jobs.add(MAGNET, Service::RealDebrid, AddOptions::default(), 100).unwrap();
        rd_reply(&r, "realdebrid.torrents", 204, "");
        rd_reply(&r, "realdebrid.add_magnet", 201, r#"{"id":"RDID1","uri":"https://api.real-debrid.com/rest/1.0/torrents/info/RDID1"}"#);
        r.net.on("realdebrid.info", r#"{"id":"RDID1","filename":"movie","hash":"0123456789abcdef0123456789abcdef01234567","bytes":10,"status":"waiting_files_selection","files":[{"id":1,"path":"/movie/a.mkv","bytes":10,"selected":0}],"links":[]}"#);
        rd_reply(&r, "realdebrid.select_files", 204, "");
        r.net.on("realdebrid.info", RD_INFO_READY);
        r.net.on("realdebrid.info", RD_INFO_READY);
        r.net.on("realdebrid.unrestrict", r#"{"id":"U1","filename":"a.mkv","filesize":10,"download":"https://cdn.example.test/dl/secret-link-123"}"#);
        ticks(&r, 5).await;
        let j = only_job(&r);
        assert_eq!(j.phase, Phase::Downloading, "{:?}", r.net.log.lock());
        assert_eq!(r.host.started.lock()[0].0, LINK);
        assert_eq!(r.net.count("realdebrid.add_magnet"), 1);
        let saved = std::fs::read_to_string(store::path_in(&r.dir)).unwrap();
        assert!(!saved.contains("secret-link") && !saved.contains(KEY));
    }

    // A device-flow sign-in is stored as the refresh half. An access token the service refuses is fetched again once,
    // and the job carries on instead of asking the user to sign in.
    #[tokio::test]
    async fn realdebrid_refreshes_a_refused_access_token_once() {
        let r = rig("rd-refresh");
        r.jobs.set_token(Service::RealDebrid, "rdoauth1:CID-FIXTURE:SECRET-FIXTURE:REFRESH-FIXTURE");
        r.jobs.add(MAGNET, Service::RealDebrid, AddOptions::default(), 100).unwrap();
        r.net.on("realdebrid.token", r#"{"access_token":"ACCESS-1","expires_in":3600,"refresh_token":"REFRESH-FIXTURE"}"#);
        rd_reply(&r, "realdebrid.torrents", 401, r#"{"error":"bad_token","error_code":8}"#);
        r.net.on("realdebrid.token", r#"{"access_token":"ACCESS-2","expires_in":3600,"refresh_token":"REFRESH-FIXTURE"}"#);
        r.net.on("realdebrid.torrents", "[]");
        ticks(&r, 1).await;
        assert_eq!((r.net.count("realdebrid.token"), r.net.count("realdebrid.torrents")), (2, 2));
        assert_ne!(only_job(&r).phase, Phase::SignIn);
        assert!(r.tokens.has(Service::RealDebrid));
        // A refresh the service refuses is a real sign-out.
        let r2 = rig("rd-revoked");
        r2.jobs.set_token(Service::RealDebrid, "rdoauth1:CID-FIXTURE:SECRET-FIXTURE:REFRESH-FIXTURE");
        r2.jobs.add(MAGNET, Service::RealDebrid, AddOptions::default(), 100).unwrap();
        rd_reply(&r2, "realdebrid.token", 400, r#"{"error":"invalid_grant"}"#);
        ticks(&r2, 1).await;
        assert_eq!(only_job(&r2).phase, Phase::SignIn);
    }

    #[tokio::test]
    async fn offcloud_cached_magnet_downloads_from_the_explored_link() {
        let r = rig("oc-happy");
        let url = "https://fx1.offcloud.com/cloud/download/5f1a2b/movie/a.mkv";
        r.jobs.set_token(Service::Offcloud, KEY);
        r.jobs.add(MAGNET, Service::Offcloud, AddOptions::default(), 100).unwrap();
        r.net.on("offcloud.history", "[]");
        r.net.on("offcloud.history", "[]");
        r.net.on("offcloud.cloud", &format!(r#"{{"requestId":"5f1a2b","fileName":"movie","status":"downloaded","originalLink":"{MAGNET}"}}"#));
        r.net.on("offcloud.history", &format!(r#"[{{"requestId":"5f1a2b","fileName":"movie","status":"downloaded","originalLink":"{MAGNET}"}}]"#));
        r.net.on("offcloud.explore", &format!(r#"["{url}"]"#));
        // The link is read again when the download starts: the job keeps only the file's path.
        r.net.on("offcloud.explore", &format!(r#"["{url}"]"#));
        ticks(&r, 5).await;
        let j = only_job(&r);
        assert_eq!(j.phase, Phase::Downloading, "{:?}", r.net.log.lock());
        assert_eq!(r.host.started.lock()[0].0, url);
        assert_eq!(r.net.count("offcloud.cloud"), 1);
        assert_eq!(r.net.count("offcloud.explore"), 2);
        assert_eq!(j.files[0].service_id, "movie/a.mkv");
        // Offcloud's plain list gives no sizes: the size is unknown, not 0 bytes.
        assert_eq!(j.total_size, None);
        let saved = std::fs::read_to_string(store::path_in(&r.dir)).unwrap();
        assert!(!saved.contains("offcloud.com/cloud/download") && !saved.contains(KEY));
    }

    // Real-Debrid often says `magnet_conversion` right after the add. The add asks again instead of reading that as
    // "not cached", which would delete the copy and ask the user.
    #[tokio::test]
    async fn realdebrid_reading_the_magnet_is_not_taken_for_not_cached() {
        let r = rig("rd-convert");
        r.jobs.set_token(Service::RealDebrid, KEY);
        r.jobs.add(MAGNET, Service::RealDebrid, AddOptions::default(), 100).unwrap();
        rd_reply(&r, "realdebrid.torrents", 204, "");
        rd_reply(&r, "realdebrid.add_magnet", 201, r#"{"id":"RDID1"}"#);
        r.net.on("realdebrid.info", r#"{"id":"RDID1","status":"magnet_conversion","files":[],"links":[]}"#);
        r.net.on("realdebrid.info", r#"{"id":"RDID1","filename":"movie","status":"waiting_files_selection","files":[{"id":1,"path":"/movie/a.mkv","bytes":10,"selected":0}],"links":[]}"#);
        rd_reply(&r, "realdebrid.select_files", 204, "");
        r.net.on("realdebrid.info", RD_INFO_READY);
        ticks(&r, 2).await;
        let j = only_job(&r);
        assert_eq!((j.phase, j.cached), (Phase::Ready, super::super::machine::Seen::Yes), "{:?}", r.net.log.lock());
        assert_eq!(j.service_id.as_deref(), Some("RDID1"));
        assert_eq!(r.net.count("realdebrid.delete"), 0);
    }

    // A pick refused for good (too big for the plan) takes the new copy off, so "Try again" never piles up copies.
    #[tokio::test]
    async fn realdebrid_a_refused_pick_takes_the_new_copy_off() {
        let r = rig("rd-refused-pick");
        r.jobs.set_token(Service::RealDebrid, KEY);
        r.jobs.add(MAGNET, Service::RealDebrid, AddOptions::default(), 100).unwrap();
        rd_reply(&r, "realdebrid.torrents", 204, "");
        rd_reply(&r, "realdebrid.add_magnet", 201, r#"{"id":"RDID1"}"#);
        r.net.on("realdebrid.info", r#"{"id":"RDID1","status":"waiting_files_selection","files":[],"links":[]}"#);
        rd_reply(&r, "realdebrid.select_files", 403, r#"{"error":"too_big","error_code":29}"#);
        rd_reply(&r, "realdebrid.delete", 204, "");
        ticks(&r, 2).await;
        let j = only_job(&r);
        assert_eq!(j.phase, Phase::Failed, "{:?}", r.net.log.lock());
        assert_eq!(j.error.unwrap().code, "DEBRID_PLAN");
        assert_eq!((r.net.count("realdebrid.add_magnet"), r.net.count("realdebrid.delete")), (1, 1));
        assert!(!j.sent && j.service_id.is_none());
    }

    // No answer after the add: the job keeps the copy's id and polls it, and never adds a second one.
    #[tokio::test]
    async fn realdebrid_a_lost_probe_keeps_the_copy() {
        let r = rig("rd-lost-probe");
        r.jobs.set_token(Service::RealDebrid, KEY);
        r.jobs.add(MAGNET, Service::RealDebrid, AddOptions { approved: true, ..AddOptions::default() }, 100).unwrap();
        rd_reply(&r, "realdebrid.torrents", 204, "");
        rd_reply(&r, "realdebrid.add_magnet", 201, r#"{"id":"RDID1"}"#);
        // No `info` answer at all: every probe call is lost.
        ticks(&r, 2).await;
        let j = only_job(&r);
        assert_eq!(j.phase, Phase::Cloud, "{:?}", r.net.log.lock());
        assert_eq!(j.service_id.as_deref(), Some("RDID1"));
        assert!(j.added_by_maglev && !j.sent);
        assert_eq!((r.net.count("realdebrid.add_magnet"), r.net.count("realdebrid.delete")), (1, 0));
    }

    // A torrent the user already had on Real-Debrid, waiting for a file pick: theirs to pick, so Maglev doesn't.
    #[tokio::test]
    async fn realdebrid_never_picks_the_files_of_the_users_own_copy() {
        let r = rig("rd-theirs");
        r.jobs.set_token(Service::RealDebrid, KEY);
        r.jobs.add(MAGNET, Service::RealDebrid, AddOptions::default(), 100).unwrap();
        r.net.on("realdebrid.torrents", &format!(r#"[{{"id":"OLD1","filename":"movie","hash":"{HASH}","bytes":10,"status":"waiting_files_selection"}}]"#));
        r.net.on("realdebrid.info", r#"{"id":"OLD1","filename":"movie","status":"waiting_files_selection","files":[],"links":[]}"#);
        ticks(&r, 2).await;
        let j = only_job(&r);
        assert_eq!(j.phase, Phase::Cloud, "{:?}", r.net.log.lock());
        assert!(!j.added_by_maglev);
        assert_eq!(r.net.count("realdebrid.select_files"), 0);
        assert_eq!(j.error.unwrap().code, CHOOSE_ON_SERVICE);
    }

    // Signing out, or a refused sign-in, drops the access tokens kept in memory.
    #[tokio::test]
    async fn realdebrid_access_tokens_go_with_the_sign_in() {
        let r = rig("rd-forget");
        let stored = "rdoauth1:CID-FIXTURE:SECRET-FIXTURE:REFRESH-FIXTURE";
        r.jobs.set_token(Service::RealDebrid, stored);
        r.jobs.client().rd_remember("REFRESH-FIXTURE", "ACCESS-1", 3600);
        // Handing over the same sign-in again (every start) keeps its token.
        r.jobs.set_token(Service::RealDebrid, stored);
        assert_eq!(r.jobs.client().rd_tokens_held(), 1);
        r.jobs.set_token(Service::RealDebrid, "");
        assert_eq!(r.jobs.client().rd_tokens_held(), 0);
        r.jobs.set_token(Service::RealDebrid, stored);
        r.jobs.client().rd_remember("REFRESH-FIXTURE", "ACCESS-2", 3600);
        r.jobs.on_error("", DebridError::new(Service::RealDebrid, DebridCode::SignIn, Some(401), None), 1, None);
        assert_eq!(r.jobs.client().rd_tokens_held(), 0);
    }

    // A job the service never finishes (here a status word nobody knows) fails after two days without progress, and
    // the copy Maglev added comes off.
    #[tokio::test]
    async fn a_job_with_no_progress_for_two_days_fails_and_removes_its_copy() {
        let r = rig("stall");
        r.jobs.set_token(Service::Offcloud, KEY);
        r.jobs.add(MAGNET, Service::Offcloud, AddOptions { approved: true, ..AddOptions::default() }, 100).unwrap();
        let req = |status: &str| format!(r#"[{{"requestId":"5f1a2b","fileName":"movie","status":"{status}","originalLink":"{MAGNET}"}}]"#);
        r.net.on("offcloud.history", "[]");
        r.net.on("offcloud.history", "[]");
        r.net.on("offcloud.cloud", &format!(r#"{{"requestId":"5f1a2b","fileName":"movie","status":"created","originalLink":"{MAGNET}"}}"#));
        r.net.on("offcloud.history", &req("stuckword"));
        r.net.on("offcloud.history", &req("stuckword"));
        r.net.on("offcloud.remove", "");
        let t0 = 1_000_000;
        for t in [t0, t0 + 1_000, t0 + 2_000] {
            r.jobs.tick(t).await;
        }
        let j = only_job(&r);
        assert_eq!(j.phase, Phase::Cloud, "{:?}", r.net.log.lock());
        assert_eq!(j.waiting_since_ms, t0 + 2_000);
        // Just short of two days: still waiting.
        r.jobs.tick(t0 + 2_000 + STALL_MS - 1).await;
        assert_eq!(only_job(&r).phase, Phase::Cloud);
        r.jobs.tick(t0 + 2_000 + STALL_MS + 600_000).await;
        let j = only_job(&r);
        assert_eq!(j.phase, Phase::Failed);
        assert_eq!(j.error.unwrap().code, "DEBRID_FAILED");
        assert_eq!(r.net.count("offcloud.remove"), 1);
        assert!(j.service_id.is_none() && !j.still_on_service);
    }

    #[tokio::test]
    async fn offcloud_out_of_links_stops_on_a_full_account() {
        let r = rig("oc-full");
        r.jobs.set_token(Service::Offcloud, KEY);
        r.jobs.add(MAGNET, Service::Offcloud, AddOptions { approved: true, ..AddOptions::default() }, 100).unwrap();
        r.net.on("offcloud.history", "[]");
        r.net.on("offcloud.history", "[]");
        r.net.on("offcloud.cloud", r#"{"not_available":"links"}"#);
        ticks(&r, 2).await;
        let j = only_job(&r);
        assert_eq!(j.phase, Phase::Limit, "{:?}", r.net.log.lock());
        assert_eq!(j.error.unwrap().code, "DEBRID_LIMIT");
    }

    #[tokio::test]
    async fn torbox_not_cached_asks_without_adding_anything() {
        let r = rig("torbox-ask");
        r.jobs.set_token(Service::TorBox, KEY);
        r.jobs.add(MAGNET, Service::TorBox, AddOptions::default(), 100).unwrap();
        r.net.on("torbox.checkcached", r#"{"success":true,"detail":"x","data":[]}"#);
        ticks(&r, 2).await;
        assert_eq!(only_job(&r).phase, Phase::Ask);
        assert_eq!(r.net.count("torbox.createtorrent"), 0);
        // NoSlotWithoutTap: the setting "Fetch it there" is the other way past the question.
        r.jobs.approve(&only_job(&r).id).unwrap();
        assert_eq!(only_job(&r).phase, Phase::Adding);
    }

    // AskLeavesNothing: AllDebrid adds to look, and the copy is deleted before the question.
    #[tokio::test]
    async fn alldebrid_look_only_copy_is_deleted_before_asking() {
        let r = rig("ad-ask");
        r.jobs.set_token(Service::AllDebrid, KEY);
        r.jobs.add(MAGNET, Service::AllDebrid, AddOptions::default(), 100).unwrap();
        r.net.on("alldebrid.magnet_status", AD_EMPTY);
        r.net.on("alldebrid.magnet_status", AD_EMPTY);
        r.net.on("alldebrid.magnet_upload", AD_UP_NOT_READY);
        r.net.on("alldebrid.magnet_delete", AD_OK);
        ticks(&r, 4).await;
        let j = only_job(&r);
        assert_eq!(j.phase, Phase::Ask);
        assert!(j.service_id.is_none());
        assert_eq!(r.net.count("alldebrid.magnet_delete"), 1);
    }

    // OneCopy: a lost answer is looked up by hash and never added a second time.
    #[tokio::test]
    async fn a_lost_add_answer_never_adds_twice() {
        let r = rig("ad-lost");
        r.jobs.set_token(Service::AllDebrid, KEY);
        r.jobs.add(MAGNET, Service::AllDebrid, AddOptions { approved: true, ..AddOptions::default() }, 100).unwrap();
        r.net.on("alldebrid.magnet_status", AD_EMPTY);
        r.net.on("alldebrid.magnet_status", AD_EMPTY);
        r.net.fail("alldebrid.magnet_upload", DebridError::unreachable(Service::AllDebrid));
        ticks(&r, 2).await;
        let j = only_job(&r);
        assert!(j.sent, "sent is saved before the request goes out");
        // The restart: the job comes back from disk with `sent` still set.
        let saved = store::load(&r.dir, 1).0;
        assert!(saved[0].sent);
        // The service did make its copy. The next step finds it by hash (the list holds it now).
        r.net.on(
            "alldebrid.magnet_status",
            r#"{"status":"success","data":{"magnets":[{"id":77,"statusCode":4,"hash":"0123456789abcdef0123456789abcdef01234567"}]}}"#,
        );
        ticks(&r, 2).await;
        assert_eq!(r.net.count("alldebrid.magnet_upload"), 1);
        assert_eq!(only_job(&r).service_id.as_deref(), Some("77"));
        assert!(!only_job(&r).sent);
    }

    // RevokedNeverLoops: one "bad token" answer, no more calls, and the same key handed over again changes nothing.
    #[tokio::test]
    async fn a_bad_token_answers_once_then_the_job_waits_for_sign_in() {
        let r = rig("bad-token");
        r.jobs.set_token(Service::TorBox, KEY);
        r.jobs.add(MAGNET, Service::TorBox, AddOptions::default(), 100).unwrap();
        r.net.on("torbox.checkcached", BAD_TOKEN);
        ticks(&r, 3).await;
        assert_eq!(only_job(&r).phase, Phase::SignIn);
        assert_eq!(r.net.log.lock().len(), 1);
        assert!(!r.tokens.has(Service::TorBox));
        assert_eq!(r.jobs.account_states()[0]["state"], "sign_in");
        // A restart hands the same key back: still signed out.
        r.jobs.set_token(Service::TorBox, KEY);
        assert_eq!(only_job(&r).phase, Phase::SignIn);
        // A new key starts the job again from the beginning.
        r.jobs.set_token(Service::TorBox, "another-fixture-key");
        assert_eq!(only_job(&r).phase, Phase::Checking);
    }

    // DisconnectForgets: no key is left and no job runs on the account.
    #[tokio::test]
    async fn disconnect_cancels_jobs_and_forgets_the_key() {
        let r = rig("disconnect");
        r.jobs.set_token(Service::TorBox, KEY);
        r.jobs.add(MAGNET, Service::TorBox, AddOptions::default(), 100).unwrap();
        r.jobs.set_token(Service::TorBox, "");
        assert_eq!(only_job(&r).phase, Phase::Cancelled);
        assert!(!r.tokens.has(Service::TorBox));
        ticks(&r, 2).await;
        assert!(r.net.log.lock().is_empty());
        // OnlyConnectedService: with no key, adding answers "sign in".
        let e = r.jobs.add(MAGNET, Service::TorBox, AddOptions::default(), 100).unwrap_err();
        assert_eq!(e.code.as_str(), "DEBRID_SIGN_IN");
    }

    /// A TorBox job with one cached file, scripted up to its link: the next five ticks get it to the link request.
    fn torbox_job_up_to_the_link(name: &str) -> (Rig, String) {
        let r = rig(name);
        r.jobs.set_token(Service::TorBox, KEY);
        let id = r.jobs.add(MAGNET, Service::TorBox, AddOptions::default(), 100).unwrap();
        r.net.on("torbox.checkcached", TB_CACHED);
        r.net.on("torbox.mylist", TB_NOT_FOUND_LIST);
        r.net.on("torbox.createtorrent", TB_CREATED);
        r.net.on("torbox.mylist", TB_READY_ONE);
        r.net.on("torbox.requestdl", TB_LINK);
        (r, id)
    }

    // A cancel while the link request is on the wire: the late link starts nothing.
    #[tokio::test]
    async fn a_link_that_arrives_after_cancel_starts_no_download() {
        let (r, id) = torbox_job_up_to_the_link("late-link-cancel");
        let jobs = r.jobs.clone();
        r.net.during.lock().insert("torbox.requestdl", Box::new(move || jobs.cancel(&id).unwrap()));
        ticks(&r, 5).await;
        assert_eq!(r.net.count("torbox.requestdl"), 1, "{:?}", r.net.log.lock());
        assert!(r.host.started.lock().is_empty());
        let j = only_job(&r);
        assert!(j.children.is_empty());
        assert!(matches!(j.phase, Phase::Cancelling | Phase::Cancelled), "{:?}", j.phase);
    }

    // A disconnect while the link request is on the wire: the job is cancelled and the late link starts nothing.
    #[tokio::test]
    async fn a_link_that_arrives_after_disconnect_starts_no_download() {
        let (r, _) = torbox_job_up_to_the_link("late-link-disconnect");
        let jobs = r.jobs.clone();
        r.net.during.lock().insert("torbox.requestdl", Box::new(move || jobs.set_token(Service::TorBox, "")));
        ticks(&r, 5).await;
        assert_eq!(r.net.count("torbox.requestdl"), 1, "{:?}", r.net.log.lock());
        assert!(r.host.started.lock().is_empty());
        assert_eq!(only_job(&r).phase, Phase::Cancelled);
        assert!(only_job(&r).children.is_empty());
    }

    // A new sign-in while the link request is on the wire: the link got with the old key is dropped, and the job gets
    // a fresh one with the new key.
    #[tokio::test]
    async fn a_link_got_with_a_replaced_key_is_dropped() {
        let (r, _) = torbox_job_up_to_the_link("late-link-new-key");
        let jobs = r.jobs.clone();
        r.net.during.lock().insert("torbox.requestdl", Box::new(move || jobs.set_token(Service::TorBox, "another-fixture-key")));
        ticks(&r, 5).await;
        assert!(r.host.started.lock().is_empty());
        r.net.during.lock().clear();
        r.net.on("torbox.requestdl", TB_LINK);
        ticks(&r, 1).await;
        assert_eq!(r.host.started.lock().len(), 1);
        assert_eq!(only_job(&r).children.len(), 1);
    }

    // A cancel while the download is being made (after the job was checked, before it is registered): the download
    // is removed, so nothing is left running for a cancelled job.
    #[tokio::test]
    async fn a_cancel_during_the_start_removes_the_new_download() {
        let (r, id) = torbox_job_up_to_the_link("cancel-during-start");
        let jobs = r.jobs.clone();
        *r.host.on_start_child.lock() = Some(Box::new(move || jobs.cancel(&id).unwrap()));
        ticks(&r, 5).await;
        assert_eq!(r.host.started.lock().len(), 1);
        assert_eq!(*r.host.removed.lock(), vec!["dl_1".to_string()]);
        assert!(r.host.children.lock().is_empty());
        let j = only_job(&r);
        assert!(j.children.is_empty());
        assert!(matches!(j.phase, Phase::Cancelling | Phase::Cancelled), "{:?}", j.phase);
    }

    const PAID_KEY: &str = "paid-fixture-key";

    // A plan read for a Free key comes back after the user signed in with a paid one: the late Free is filed under the
    // old key and the paid account keeps adding.
    #[tokio::test]
    async fn a_late_free_plan_for_a_replaced_key_is_ignored() {
        let r = rig("plan-late-free");
        r.jobs.set_token(Service::TorBox, KEY);
        let free_key = r.tokens.get(Service::TorBox).unwrap();
        let jobs = r.jobs.clone();
        r.net.during.lock().insert(
            "torbox.user_me",
            Box::new(move || {
                jobs.note_plan(Service::TorBox, PAID_KEY, Plan::Paid);
                jobs.set_token(Service::TorBox, PAID_KEY);
            }),
        );
        r.net.on("torbox.user_me", TB_ME_FREE);
        r.jobs.refresh_plan(Service::TorBox, &free_key).await;
        assert_eq!(r.net.count("torbox.user_me"), 1);
        assert_eq!(r.jobs.plan_of(Service::TorBox), Some(Plan::Paid));
        assert!(r.jobs.add(MAGNET, Service::TorBox, AddOptions::default(), 100).is_ok());
        assert_eq!(r.jobs.account_states()[0]["plan"], "paid");
    }

    // A reply for the key held now is the plan from then on.
    #[tokio::test]
    async fn a_plan_read_with_the_current_key_is_kept() {
        let r = rig("plan-current");
        r.jobs.set_token(Service::TorBox, KEY);
        let tok = r.tokens.get(Service::TorBox).unwrap();
        r.net.on("torbox.user_me", TB_ME_FREE);
        r.jobs.refresh_plan(Service::TorBox, &tok).await;
        assert_eq!(r.jobs.plan_of(Service::TorBox), Some(Plan::Free));
        let e = r.jobs.add(MAGNET, Service::TorBox, AddOptions::default(), 100).unwrap_err();
        assert_eq!(e.code.as_str(), "DEBRID_PLAN_NO_APPS");
    }

    // A sign-in reads the plan before the app saves its key: the note applies once that key is held, and a plan read
    // for one key never stands for the next one (unknown, so the add path reads it again).
    #[tokio::test]
    async fn a_plan_belongs_to_the_key_it_was_read_with() {
        let r = rig("plan-per-key");
        r.jobs.set_token(Service::TorBox, KEY);
        r.jobs.note_plan(Service::TorBox, KEY, Plan::Free);
        r.jobs.note_plan(Service::TorBox, PAID_KEY, Plan::Paid);
        assert_eq!(r.jobs.plan_of(Service::TorBox), Some(Plan::Free));
        r.jobs.set_token(Service::TorBox, PAID_KEY);
        assert_eq!(r.jobs.plan_of(Service::TorBox), Some(Plan::Paid));
        r.jobs.set_token(Service::TorBox, "third-fixture-key");
        assert_eq!(r.jobs.plan_of(Service::TorBox), None);
        // Switching back does not bring an old note back either: the next add reads the plan again.
        r.jobs.set_token(Service::TorBox, KEY);
        assert_eq!(r.jobs.plan_of(Service::TorBox), None);
        r.jobs.set_token(Service::TorBox, "");
        assert_eq!(r.jobs.plan_of(Service::TorBox), None);
    }

    // An account read for a key the user has since replaced does not end the new account's jobs.
    #[tokio::test]
    async fn a_late_account_for_a_replaced_key_is_ignored() {
        let r = rig("account-late");
        r.jobs.set_token(Service::TorBox, KEY);
        let old = r.tokens.get(Service::TorBox).unwrap();
        r.jobs.set_token(Service::TorBox, PAID_KEY);
        r.jobs.note_account(Service::TorBox, "user-2");
        r.jobs.add(MAGNET, Service::TorBox, AddOptions::default(), 100).unwrap();
        r.jobs.note_account_for(Service::TorBox, &old, "user-1");
        assert_eq!(only_job(&r).phase, Phase::Checking);
        let cur = r.tokens.get(Service::TorBox).unwrap();
        r.jobs.note_account_for(Service::TorBox, &cur, "user-3");
        assert_eq!(only_job(&r).phase, Phase::Failed);
    }

    /// A TorBox job downloading one file whose download waits for a fresh link, with the link scripted.
    fn torbox_job_waiting_for_a_fresh_link(name: &str) -> (Rig, String) {
        let r = rig(name);
        r.jobs.set_token(Service::TorBox, KEY);
        let id = r.jobs.add(MAGNET, Service::TorBox, AddOptions::default(), 100).unwrap();
        set_downloading(&r, &id, &["a.mkv"], &[("a.mkv", "dl_9")]);
        r.jobs.with(&id, |j, _| j.phase = Phase::Ready);
        r.host.children.lock().insert("dl_9".into(), ChildState::NeedsLink);
        r.net.on("torbox.requestdl", TB_LINK);
        (r, id)
    }

    // A disconnect while the fresh link is being asked for: the download keeps waiting with its bytes, and nothing
    // gives it the late link.
    #[tokio::test]
    async fn a_disconnect_while_a_fresh_link_is_asked_for_refreshes_nothing() {
        let (r, _) = torbox_job_waiting_for_a_fresh_link("refresh-link-disconnect");
        let jobs = r.jobs.clone();
        r.net.during.lock().insert("torbox.requestdl", Box::new(move || jobs.set_token(Service::TorBox, "")));
        ticks(&r, 1).await;
        assert_eq!(r.net.count("torbox.requestdl"), 1, "{:?}", r.net.log.lock());
        assert!(r.host.refreshed.lock().is_empty());
        assert_eq!(r.host.children.lock().get("dl_9"), Some(&ChildState::NeedsLink));
        assert!(r.host.removed.lock().is_empty());
        assert_eq!(only_job(&r).phase, Phase::Cancelled);
    }

    // A disconnect while the host is giving the download its fresh link: the download is held, bytes kept, rather
    // than left running for a job that is over.
    #[tokio::test]
    async fn a_disconnect_during_the_refresh_holds_the_download() {
        let (r, _) = torbox_job_waiting_for_a_fresh_link("refresh-disconnect");
        let jobs = r.jobs.clone();
        *r.host.on_restart_child.lock() = Some(Box::new(move || jobs.set_token(Service::TorBox, "")));
        ticks(&r, 1).await;
        assert_eq!(r.host.refreshed.lock().as_slice(), ["dl_9"]);
        assert_eq!(r.host.held.lock().as_slice(), ["dl_9"]);
        assert!(r.host.removed.lock().is_empty());
        let j = only_job(&r);
        assert_eq!(j.phase, Phase::Cancelled);
        assert_eq!(j.children.len(), 1);
    }

    // A cancel while the host is giving the download its fresh link: the download is removed like the cancel's own.
    #[tokio::test]
    async fn a_cancel_during_the_refresh_removes_the_download() {
        let (r, id) = torbox_job_waiting_for_a_fresh_link("refresh-cancel");
        let jobs = r.jobs.clone();
        *r.host.on_restart_child.lock() = Some(Box::new(move || jobs.cancel(&id).unwrap()));
        ticks(&r, 1).await;
        assert_eq!(r.host.refreshed.lock().as_slice(), ["dl_9"]);
        assert!(r.host.children.lock().get("dl_9").is_none());
        assert!(!r.host.removed.lock().is_empty());
        assert!(r.host.removed.lock().iter().all(|d| d == "dl_9"));
        assert!(r.host.held.lock().is_empty());
        let j = only_job(&r);
        assert!(j.children.is_empty());
        assert!(matches!(j.phase, Phase::Cancelling | Phase::Cancelled), "{:?}", j.phase);
    }

    // A dead link: the download waits for a fresh one, and a disconnect while the host applies it holds it.
    #[tokio::test]
    async fn a_disconnect_during_a_dead_link_refresh_holds_the_download() {
        let (r, _) = torbox_job_waiting_for_a_fresh_link("dead-link-disconnect");
        r.host.children.lock().insert("dl_9".into(), ChildState::LinkDead);
        let jobs = r.jobs.clone();
        *r.host.on_restart_child.lock() = Some(Box::new(move || jobs.set_token(Service::TorBox, "")));
        ticks(&r, 1).await;
        assert_eq!(r.host.expired.lock().as_slice(), ["dl_9"]);
        assert_eq!(r.host.held.lock().as_slice(), ["dl_9"]);
        assert!(r.host.removed.lock().is_empty() && r.host.started.lock().is_empty());
        assert_eq!(only_job(&r).phase, Phase::Cancelled);
    }

    // One more try on the same link, with a disconnect landing while the host starts it: held, not left running.
    #[tokio::test]
    async fn a_disconnect_during_a_retry_holds_the_download() {
        let (r, _) = torbox_job_waiting_for_a_fresh_link("retry-disconnect");
        r.host.children.lock().insert("dl_9".into(), ChildState::Retryable);
        let jobs = r.jobs.clone();
        *r.host.on_restart_child.lock() = Some(Box::new(move || jobs.set_token(Service::TorBox, "")));
        ticks(&r, 1).await;
        assert_eq!(r.host.retried.lock().as_slice(), ["dl_9"]);
        assert_eq!(r.host.held.lock().as_slice(), ["dl_9"]);
        assert_eq!(only_job(&r).phase, Phase::Cancelled);
        // A job read before a disconnect tries nothing once the disconnect has landed.
        let (r, _) = torbox_job_waiting_for_a_fresh_link("retry-after-disconnect");
        r.host.children.lock().insert("dl_9".into(), ChildState::Retryable);
        let job = only_job(&r);
        r.jobs.set_token(Service::TorBox, "");
        r.jobs.step_links(&job, 5_000_000).await;
        assert!(r.host.retried.lock().is_empty());
    }

    // A new sign-in alone while the host applies the link keeps the download running: the link it took still works.
    #[tokio::test]
    async fn a_new_key_during_the_refresh_keeps_the_download() {
        let (r, _) = torbox_job_waiting_for_a_fresh_link("refresh-new-key");
        let jobs = r.jobs.clone();
        *r.host.on_restart_child.lock() = Some(Box::new(move || jobs.set_token(Service::TorBox, PAID_KEY)));
        ticks(&r, 1).await;
        assert!(r.host.held.lock().is_empty() && r.host.removed.lock().is_empty());
        assert_eq!(r.host.children.lock().get("dl_9"), Some(&ChildState::Running));
    }

    // MaglevStarts: a file that was downloading waits for a fresh link, and its job record is read from disk.
    #[tokio::test]
    async fn restart_turns_downloading_into_ready_and_refreshes_the_link() {
        let r = rig("restart");
        r.jobs.set_token(Service::TorBox, KEY);
        r.jobs.add(MAGNET, Service::TorBox, AddOptions::default(), 100).unwrap();
        let id = only_job(&r).id;
        r.jobs.with(&id, |j, _| {
            j.phase = Phase::Downloading;
            j.service_id = Some("42".into());
            j.added_by_maglev = true;
            j.files = vec![JobFile { key: "movie/a.mkv".into(), path: "movie/a.mkv".into(), size: 10, service_id: "0".into() }];
            j.children = vec![Child { file_key: "movie/a.mkv".into(), download_id: "dl_9".into() }];
        });
        let dir = r.dir.clone();
        let r2 = rig_in(dir, Settings::default());
        assert_eq!(only_job(&r2).phase, Phase::Ready);
        r2.jobs.set_token(Service::TorBox, KEY);
        // The child lost its link with the process (it waits in needs_link).
        r2.host.children.lock().insert("dl_9".into(), ChildState::NeedsLink);
        r2.net.on("torbox.requestdl", TB_LINK);
        ticks(&r2, 2).await;
        assert_eq!(r2.host.refreshed.lock().as_slice(), ["dl_9"]);
        assert_eq!(only_job(&r2).phase, Phase::Downloading);
        // ResumeNotRestart: a fresh link never made a new download.
        assert!(r2.host.started.lock().is_empty());
    }

    #[tokio::test]
    async fn a_repeat_alldebrid_confirm_becomes_network_refused() {
        let r = rig("confirm");
        r.jobs.set_token(Service::AllDebrid, KEY);
        let blocked = r#"{"status":"error","error":{"code":"AUTH_BLOCKED","message":"m"}}"#;
        r.jobs.add(MAGNET, Service::AllDebrid, AddOptions::default(), 100).unwrap();
        r.net.on("alldebrid.magnet_status", blocked);
        ticks(&r, 1).await;
        assert_eq!(only_job(&r).phase, Phase::Limit);
        assert_eq!(only_job(&r).error.unwrap().code, "DEBRID_CONFIRM");
        r.jobs.retry(&only_job(&r).id).unwrap();
        r.net.on("alldebrid.magnet_status", blocked);
        ticks(&r, 1).await;
        assert_eq!(only_job(&r).error.unwrap().code, "DEBRID_NETWORK_REFUSED");
    }

    #[tokio::test]
    async fn a_busy_service_backs_off_and_keeps_the_phase() {
        let r = rig("busy");
        r.jobs.set_token(Service::TorBox, KEY);
        r.jobs.add(MAGNET, Service::TorBox, AddOptions::default(), 100).unwrap();
        r.net.fail("torbox.checkcached", DebridError::unreachable(Service::TorBox));
        r.jobs.tick(1_000_000).await;
        let j = only_job(&r);
        assert_eq!(j.phase, Phase::Checking);
        assert!(j.retry_at_ms.unwrap() >= 1_005_000);
        // Not yet: the job waits.
        r.jobs.tick(1_001_000).await;
        assert_eq!(r.net.log.lock().len(), 1);
    }

    // NoDoubleDownload: handing a stopped job to the torrent engine removes the copy and the job ends.
    #[tokio::test]
    async fn use_maglev_instead_starts_the_torrent_and_removes_the_copy() {
        let r = rig("use-maglev");
        r.jobs.set_token(Service::AllDebrid, KEY);
        r.jobs.add(MAGNET, Service::AllDebrid, AddOptions::default(), 100).unwrap();
        r.net.on("alldebrid.magnet_status", AD_EMPTY);
        r.net.on("alldebrid.magnet_status", AD_EMPTY);
        r.net.on("alldebrid.magnet_upload", AD_UP_NOT_READY);
        r.net.on("alldebrid.magnet_delete", AD_OK);
        ticks(&r, 4).await;
        assert_eq!(only_job(&r).phase, Phase::Ask);
        let t = r.jobs.hand_to_torrent(&only_job(&r).id).unwrap();
        assert_eq!(t, "t1");
        assert_eq!(only_job(&r).phase, Phase::Cancelling);
        ticks(&r, 1).await;
        assert_eq!(only_job(&r).phase, Phase::Cancelled);
        assert_eq!(r.host.torrents.lock().len(), 1);
    }

    #[tokio::test]
    async fn the_not_cached_setting_maglev_hands_over_by_itself() {
        let r = rig_in(tmp("auto-maglev"), Settings { not_cached: NotCached::Maglev, remove_done: true });
        r.jobs.set_token(Service::TorBox, KEY);
        r.jobs.add(MAGNET, Service::TorBox, AddOptions::default(), 100).unwrap();
        r.net.on("torbox.checkcached", r#"{"success":true,"detail":"x","data":[]}"#);
        ticks(&r, 4).await;
        assert_eq!(only_job(&r).phase, Phase::Cancelled);
        assert_eq!(r.host.torrents.lock().len(), 1);
        assert_eq!(r.net.count("torbox.createtorrent"), 0);
    }

    #[tokio::test]
    async fn a_copy_already_on_the_account_is_used_and_never_removed() {
        let r = rig("existing");
        r.jobs.set_token(Service::AllDebrid, KEY);
        r.jobs.add(MAGNET, Service::AllDebrid, AddOptions::default(), 100).unwrap();
        r.net.on(
            "alldebrid.magnet_status",
            r#"{"status":"success","data":{"magnets":[{"id":5,"statusCode":4,"hash":"0123456789abcdef0123456789abcdef01234567"}]}}"#,
        );
        ticks(&r, 1).await;
        let j = only_job(&r);
        assert_eq!((j.phase, j.added_by_maglev), (Phase::Ready, false));
        r.jobs.with(&j.id, |j, _| j.phase = Phase::Cleaning);
        ticks(&r, 1).await;
        assert_eq!(only_job(&r).phase, Phase::Done);
        assert_eq!(r.net.count("alldebrid.magnet_delete"), 0);
        let _ = AD_UP_READY;
    }

    #[tokio::test]
    async fn a_second_add_of_the_same_torrent_is_a_duplicate() {
        let r = rig("dup");
        r.jobs.set_token(Service::TorBox, KEY);
        let id = r.jobs.add(MAGNET, Service::TorBox, AddOptions::default(), 100).unwrap();
        let e = r.jobs.add(MAGNET, Service::TorBox, AddOptions::default(), 100).unwrap_err();
        assert_eq!((e.code, e.id.as_deref()), (ErrorCode::Duplicate, Some(id.as_str())));
        let _ = HASH;
    }

    const TB_LIST_ONE: &str = r#"{"success":true,"detail":"x","data":[{"id":42,"hash":"0123456789abcdef0123456789abcdef01234567","name":"movie","size":10,"progress":1,"download_state":"cached","download_present":true,"files":[{"id":0,"name":"movie/a.mkv","size":10}]}]}"#;
    const TB_DUPLICATE: &str = r#"{"success":false,"error":"DUPLICATE_ITEM","detail":"x","data":null}"#;
    const AD_ERR_BLOCKED: &str = r#"{"status":"error","error":{"code":"AUTH_BLOCKED","message":"m"}}"#;
    const AD_ERR_ACTIVE: &str = r#"{"status":"error","error":{"code":"MAGNET_TOO_MANY_ACTIVE","message":"m"}}"#;

    fn set_downloading(r: &Rig, id: &str, file_keys: &[&str], with_children: &[(&str, &str)]) {
        r.jobs.with(id, |j, _| {
            j.phase = Phase::Downloading;
            j.service_id = Some("42".into());
            j.added_by_maglev = true;
            j.files = file_keys
                .iter()
                .map(|k| JobFile { key: (*k).into(), path: (*k).into(), size: 10, service_id: "0".into() })
                .collect();
            j.children = with_children.iter().map(|(k, d)| Child { file_key: (*k).into(), download_id: (*d).into() }).collect();
        });
    }

    // H1: a copy the user already had is still not Maglev's after "Sign in again" sends the job back to look it up.
    #[tokio::test]
    async fn a_copy_the_user_had_survives_a_sign_in_round_trip() {
        let r = rig("h1-roundtrip");
        r.jobs.set_token(Service::AllDebrid, KEY);
        let id = r.jobs.add(MAGNET, Service::AllDebrid, AddOptions::default(), 100).unwrap();
        let listed = r#"{"status":"success","data":{"magnets":[{"id":5,"statusCode":4,"hash":"0123456789abcdef0123456789abcdef01234567"}]}}"#;
        r.net.on("alldebrid.magnet_status", listed);
        ticks(&r, 1).await;
        assert!(!only_job(&r).added_by_maglev);
        let stale = r.tokens.get(Service::AllDebrid);
        r.jobs.on_error(&id, DebridError::new(Service::AllDebrid, DebridCode::SignIn, None, None), 0, stale.as_ref());
        assert_eq!(only_job(&r).phase, Phase::SignIn);
        r.jobs.set_token(Service::AllDebrid, "a-new-fixture-key");
        r.net.on("alldebrid.magnet_status", listed);
        ticks(&r, 1).await;
        let j = only_job(&r);
        assert_eq!((j.phase, j.added_by_maglev), (Phase::Ready, false));
        r.jobs.with(&id, |j, _| j.phase = Phase::Cleaning);
        ticks(&r, 1).await;
        assert_eq!(only_job(&r).phase, Phase::Done);
        assert_eq!(r.net.count("alldebrid.magnet_delete"), 0);
    }

    // H1: TorBox answering DUPLICATE_ITEM means the torrent was already there.
    #[tokio::test]
    async fn a_duplicate_item_answer_is_not_ours_to_remove() {
        let r = rig("h1-duplicate");
        r.jobs.set_token(Service::TorBox, KEY);
        r.jobs.add(MAGNET, Service::TorBox, AddOptions { approved: true, ..AddOptions::default() }, 100).unwrap();
        r.net.on("torbox.checkcached", TB_NOT_FOUND_LIST);
        r.net.on("torbox.mylist", TB_NOT_FOUND_LIST);
        r.net.on("torbox.createtorrent", TB_DUPLICATE);
        r.net.on("torbox.mylist", TB_LIST_ONE);
        ticks(&r, 3).await;
        let j = only_job(&r);
        assert_eq!((j.service_id.as_deref(), j.added_by_maglev), (Some("42"), false), "{:?}", r.net.log.lock());
        r.jobs.with(&j.id, |j, _| j.phase = Phase::Cleaning);
        ticks(&r, 1).await;
        assert_eq!(only_job(&r).phase, Phase::Done);
        assert_eq!(r.net.count("torbox.controltorrent"), 0);
    }

    // H1: an AllDebrid upload that answers with an id the list already held is the user's copy.
    #[tokio::test]
    async fn an_upload_that_returns_an_id_already_listed_is_not_ours() {
        let r = rig("h1-upload");
        r.jobs.set_token(Service::AllDebrid, KEY);
        r.jobs.add(MAGNET, Service::AllDebrid, AddOptions { approved: true, ..AddOptions::default() }, 100).unwrap();
        // The list shows the magnet without its hash, so the lookup by hash misses it.
        let no_hash = r#"{"status":"success","data":{"magnets":[{"id":77,"statusCode":4}]}}"#;
        r.net.on("alldebrid.magnet_status", no_hash);
        r.net.on("alldebrid.magnet_status", no_hash);
        r.net.on("alldebrid.magnet_upload", AD_UP_READY);
        ticks(&r, 2).await;
        let j = only_job(&r);
        assert_eq!((j.service_id.as_deref(), j.added_by_maglev), (Some("77"), false));
    }

    // H4: removing the only file of a one-file torrent from Transfers ends the job; it does not start the file again.
    #[tokio::test]
    async fn removing_the_only_file_cancels_the_job() {
        let r = rig("h4");
        r.jobs.set_token(Service::TorBox, KEY);
        let id = r.jobs.add(MAGNET, Service::TorBox, AddOptions::default(), 100).unwrap();
        set_downloading(&r, &id, &["movie/a.mkv"], &[("movie/a.mkv", "dl_9")]);
        // The child is not in the host: the user removed it.
        r.net.on("torbox.controltorrent", TB_OK);
        ticks(&r, 3).await;
        assert!(matches!(only_job(&r).phase, Phase::Cancelling | Phase::Cancelled), "{:?}", only_job(&r).phase);
        assert!(r.host.started.lock().is_empty());
    }

    // H5: a job waiting on a question goes to "Sign in again" when the key is gone, and a tap without a key says so.
    #[tokio::test]
    async fn a_lost_key_moves_a_waiting_job_to_sign_in() {
        let r = rig("h5");
        r.jobs.set_token(Service::TorBox, KEY);
        let id = r.jobs.add(MAGNET, Service::TorBox, AddOptions::default(), 100).unwrap();
        r.net.on("torbox.checkcached", TB_NOT_FOUND_LIST);
        ticks(&r, 1).await;
        assert_eq!(only_job(&r).phase, Phase::Ask);
        r.tokens.set(Service::TorBox, "");
        assert_eq!(r.jobs.approve(&id).unwrap_err().code.as_str(), "DEBRID_SIGN_IN");
        ticks(&r, 2).await;
        assert_eq!(only_job(&r).phase, Phase::SignIn);
        // The new key starts it again.
        r.jobs.set_token(Service::TorBox, "another-fixture-key");
        assert_eq!(only_job(&r).phase, Phase::Checking);
    }

    // H6: an add whose answer can't be read leaves `sent` set; a refusal clears it.
    #[tokio::test]
    async fn only_a_definite_refusal_clears_sent() {
        let r = rig("h6-unreadable");
        r.jobs.set_token(Service::AllDebrid, KEY);
        r.jobs.add(MAGNET, Service::AllDebrid, AddOptions { approved: true, ..AddOptions::default() }, 100).unwrap();
        r.net.on("alldebrid.magnet_status", AD_EMPTY);
        r.net.on("alldebrid.magnet_status", AD_EMPTY);
        r.net.on("alldebrid.magnet_upload", "<html>gateway</html>");
        ticks(&r, 2).await;
        let j = only_job(&r);
        assert_eq!(j.phase, Phase::Adding);
        assert!(j.sent && j.retry_at_ms.is_some());

        let r = rig("h6-refused");
        r.jobs.set_token(Service::AllDebrid, KEY);
        r.jobs.add(MAGNET, Service::AllDebrid, AddOptions { approved: true, ..AddOptions::default() }, 100).unwrap();
        r.net.on("alldebrid.magnet_status", AD_EMPTY);
        r.net.on("alldebrid.magnet_status", AD_EMPTY);
        r.net.on("alldebrid.magnet_upload", AD_ERR_ACTIVE);
        ticks(&r, 2).await;
        let j = only_job(&r);
        assert_eq!((j.phase, j.sent), (Phase::Limit, false));
    }

    // H6: a lookup that is refused while an add may be on its way must not clear `sent`.
    #[tokio::test]
    async fn a_refused_lookup_does_not_clear_sent() {
        let r = rig("h6-lookup");
        r.jobs.set_token(Service::AllDebrid, KEY);
        let id = r.jobs.add(MAGNET, Service::AllDebrid, AddOptions { approved: true, ..AddOptions::default() }, 100).unwrap();
        r.jobs.with(&id, |j, _| {
            j.looked_up = true;
            j.sent = true;
        });
        r.net.on("alldebrid.magnet_status", AD_ERR_BLOCKED);
        ticks(&r, 1).await;
        let j = only_job(&r);
        assert!(j.sent);
        assert_eq!(j.phase, Phase::Adding);
    }

    // H6: when `sent` can't be written the add does not go out.
    #[tokio::test]
    async fn no_add_goes_out_when_sent_cannot_be_saved() {
        let r = rig("h6-save");
        r.jobs.set_token(Service::AllDebrid, KEY);
        let id = r.jobs.add(MAGNET, Service::AllDebrid, AddOptions { approved: true, ..AddOptions::default() }, 100).unwrap();
        r.jobs.with(&id, |j, _| j.looked_up = true);
        // A folder where the file belongs: the atomic write cannot replace it.
        let file = store::path_in(&r.dir);
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        r.net.on("alldebrid.magnet_status", AD_EMPTY);
        r.net.on("alldebrid.magnet_upload", AD_UP_NOT_READY);
        ticks(&r, 2).await;
        assert_eq!(r.net.count("alldebrid.magnet_upload"), 0);
        assert!(!only_job(&r).sent);
    }

    // H7: a child in an error is not "running".
    #[tokio::test]
    async fn a_dead_link_gets_a_fresh_link_keeping_its_bytes_and_a_broken_child_stops_the_job() {
        let r = rig("h7");
        r.jobs.set_token(Service::TorBox, KEY);
        let id = r.jobs.add(MAGNET, Service::TorBox, AddOptions::default(), 100).unwrap();
        set_downloading(&r, &id, &["a.mkv"], &[("a.mkv", "dl_9")]);
        r.host.children.lock().insert("dl_9".into(), ChildState::LinkDead);
        r.net.on("torbox.requestdl", TB_LINK);
        ticks(&r, 3).await;
        assert_eq!(only_job(&r).phase, Phase::Downloading);
        // The same download takes the new link: nothing removed, nothing started.
        assert_eq!(r.host.expired.lock().as_slice(), ["dl_9"]);
        assert_eq!(r.host.refreshed.lock().as_slice(), ["dl_9"]);
        assert!(r.host.removed.lock().is_empty());
        assert!(r.host.started.lock().is_empty());

        let r = rig("h7-broken");
        r.jobs.set_token(Service::TorBox, KEY);
        let id = r.jobs.add(MAGNET, Service::TorBox, AddOptions::default(), 100).unwrap();
        set_downloading(&r, &id, &["a.mkv"], &[("a.mkv", "dl_9")]);
        r.host.children.lock().insert("dl_9".into(), ChildState::Broken("PERMISSION"));
        ticks(&r, 3).await;
        let j = only_job(&r);
        assert_eq!(j.phase, Phase::Failed);
        assert_eq!(j.error.unwrap().code, "PERMISSION");
    }

    // M1: a removal that fails for another reason is tried again, and the question waits for a verified removal.
    #[tokio::test]
    async fn a_removal_that_keeps_failing_ends_with_the_copy_recorded() {
        let r = rig("m1");
        r.jobs.set_token(Service::AllDebrid, KEY);
        let id = r.jobs.add(MAGNET, Service::AllDebrid, AddOptions::default(), 100).unwrap();
        r.jobs.with(&id, |j, _| {
            j.phase = Phase::Cleaning;
            j.service_id = Some("77".into());
            j.added_by_maglev = true;
        });
        for _ in 0..REMOVE_TRIES {
            r.net.on("alldebrid.magnet_delete", AD_ERR_BLOCKED);
        }
        ticks(&r, 1).await;
        assert_eq!(only_job(&r).phase, Phase::Cleaning);
        ticks(&r, REMOVE_TRIES as usize).await;
        let j = only_job(&r);
        assert_eq!(j.phase, Phase::Done);
        assert!(j.still_on_service);
    }

    #[tokio::test]
    async fn a_look_only_copy_that_cannot_be_removed_never_asks() {
        let r = rig("m1-dropping");
        r.jobs.set_token(Service::AllDebrid, KEY);
        let id = r.jobs.add(MAGNET, Service::AllDebrid, AddOptions::default(), 100).unwrap();
        r.jobs.with(&id, |j, _| {
            j.phase = Phase::Dropping;
            j.service_id = Some("77".into());
            j.added_by_maglev = true;
        });
        for _ in 0..8 {
            r.net.on("alldebrid.magnet_delete", AD_ERR_BLOCKED);
        }
        ticks(&r, 8).await;
        assert_eq!(only_job(&r).phase, Phase::Dropping);
    }

    // M4: Disconnect records what stays on the service, and counts the files still coming down.
    #[tokio::test]
    async fn disconnect_records_the_copy_and_counts_unfinished_files() {
        let r = rig("m4");
        r.jobs.set_token(Service::TorBox, KEY);
        let id = r.jobs.add(MAGNET, Service::TorBox, AddOptions::default(), 100).unwrap();
        set_downloading(&r, &id, &["a.mkv"], &[("a.mkv", "dl_9")]);
        r.host.children.lock().insert("dl_9".into(), ChildState::Running);
        r.jobs.set_token(Service::TorBox, "");
        let j = only_job(&r);
        assert_eq!(j.phase, Phase::Cancelled);
        assert!(j.still_on_service);
        let a = &r.jobs.account_states()[0];
        assert_eq!((a["service"].as_str(), a["unfinished"].as_u64(), a["still_on_service"].as_u64()), (Some("torbox"), Some(1), Some(1)));
        // The record outlives the week while the file is not finished.
        r.jobs.prune(100 + 30 * 86_400);
        assert_eq!(r.jobs.snapshots(1).len(), 1);
    }

    // M5: Wi-Fi only and a bad signal are not a refused link.
    #[tokio::test]
    async fn a_blocked_or_failed_refresh_does_not_count_as_a_refusal() {
        let r = rig("m5");
        r.jobs.set_token(Service::TorBox, KEY);
        let id = r.jobs.add(MAGNET, Service::TorBox, AddOptions::default(), 100).unwrap();
        set_downloading(&r, &id, &["a.mkv"], &[("a.mkv", "dl_9")]);
        r.jobs.with(&id, |j, _| j.phase = Phase::Ready);
        r.host.children.lock().insert("dl_9".into(), ChildState::NeedsLink);
        *r.host.refresh_error.lock() = Some(ErrorCode::Blocked);
        for _ in 0..4 {
            r.net.on("torbox.requestdl", TB_LINK);
        }
        ticks(&r, 4).await;
        let j = only_job(&r);
        assert_eq!((j.phase, j.link_refusals), (Phase::Ready, 0));
        // The same call refused by the server three times stops the job.
        *r.host.refresh_error.lock() = Some(ErrorCode::LinkRefused);
        for _ in 0..3 {
            r.net.on("torbox.requestdl", TB_LINK);
        }
        ticks(&r, 3).await;
        assert_eq!(only_job(&r).phase, Phase::Failed);
    }

    // M7: an answer for a key that was replaced since says nothing about the new key.
    #[tokio::test]
    async fn a_late_bad_token_for_an_old_key_is_ignored() {
        let r = rig("m7");
        r.jobs.set_token(Service::TorBox, KEY);
        let id = r.jobs.add(MAGNET, Service::TorBox, AddOptions::default(), 100).unwrap();
        let old = r.tokens.get(Service::TorBox).unwrap();
        r.jobs.set_token(Service::TorBox, "the-new-fixture-key");
        r.jobs.on_error(&id, DebridError::new(Service::TorBox, DebridCode::SignIn, None, None), 0, Some(&old));
        assert!(r.tokens.has(Service::TorBox));
        assert_eq!(only_job(&r).phase, Phase::Checking);
    }

    // M9: "Send again" keeps the files that were already coming down.
    #[tokio::test]
    async fn resend_keeps_the_children() {
        let r = rig("m9");
        r.jobs.set_token(Service::TorBox, KEY);
        let id = r.jobs.add(MAGNET, Service::TorBox, AddOptions::default(), 100).unwrap();
        set_downloading(&r, &id, &["a.mkv"], &[("a.mkv", "dl_9")]);
        r.jobs.with(&id, |j, _| {
            j.phase = Phase::Failed;
            j.error = Some(JobError { code: "DEBRID_GONE".into(), message: "m".into(), http_status: None, service_code: None });
        });
        r.jobs.resend(&id).unwrap();
        let j = only_job(&r);
        assert_eq!(j.children.len(), 1);
        assert_eq!(j.phase, Phase::Checking);
    }

    // GetLink after a kill: a download the job never wrote down is adopted at load, not started twice.
    #[tokio::test]
    async fn a_download_the_job_never_saved_is_adopted_at_load() {
        let r = rig("adopt");
        r.jobs.set_token(Service::TorBox, KEY);
        let id = r.jobs.add(MAGNET, Service::TorBox, AddOptions::default(), 100).unwrap();
        set_downloading(&r, &id, &["a.mkv"], &[]);
        r.jobs.with(&id, |j, _| j.phase = Phase::Ready);
        let (net, host) = (Arc::new(Fake::default()), Arc::new(FakeHost::default()));
        host.orphans.lock().push((id.clone(), "dl_7".into(), "a.mkv".into()));
        host.children.lock().insert("dl_7".into(), ChildState::NeedsLink);
        let tokens: &'static Tokens = Box::leak(Box::new(Tokens::default()));
        let jobs = DebridJobs::load(&r.dir, &r.dir.join("dl"), host.clone(), Arc::new(Client::new(net)), tokens, Settings::default(), 100);
        let j = jobs.get(&id).unwrap();
        assert_eq!(j.children, vec![Child { file_key: "a.mkv".into(), download_id: "dl_7".into() }]);
        assert!(host.started.lock().is_empty());
    }

    // L2: a key for another account ends the jobs sent with the first one.
    #[tokio::test]
    async fn a_different_account_ends_the_jobs_of_the_first() {
        let r = rig("l2");
        r.jobs.set_token(Service::TorBox, KEY);
        r.jobs.note_account(Service::TorBox, "user-1");
        let id = r.jobs.add(MAGNET, Service::TorBox, AddOptions::default(), 100).unwrap();
        assert_eq!(only_job(&r).account_id.as_deref(), Some("user-1"));
        r.jobs.note_account(Service::TorBox, "user-1");
        assert_eq!(only_job(&r).phase, Phase::Checking);
        r.jobs.note_account(Service::TorBox, "user-2");
        let j = only_job(&r);
        assert_eq!((j.id.as_str(), j.phase), (id.as_str(), Phase::Failed));
        assert_eq!(j.error.unwrap().code, "DEBRID_OTHER_ACCOUNT");
    }

    // L4: an ended job stays a week from when it ended.
    #[tokio::test]
    async fn an_ended_job_is_pruned_a_week_after_it_ended() {
        let r = rig("l4");
        r.jobs.set_token(Service::TorBox, KEY);
        let id = r.jobs.add(MAGNET, Service::TorBox, AddOptions::default(), 100).unwrap();
        r.jobs.with(&id, |j, _| {
            j.phase = Phase::Done;
            j.finished_at = 20 * 86_400;
        });
        r.jobs.prune(20 * 86_400 + 86_400);
        assert_eq!(r.jobs.snapshots(1).len(), 1);
        r.jobs.prune(28 * 86_400);
        assert!(r.jobs.snapshots(1).is_empty());
    }

    // L3: a job entry this version can't read is written back, not dropped.
    #[tokio::test]
    async fn an_unreadable_entry_survives_a_save() {
        let d = tmp("l3");
        std::fs::write(store::path_in(&d), r#"{"version":1,"jobs":[{"id":"dj_new","service":"somewhere-else","sent":true}]}"#).unwrap();
        let r = rig_in(d, Settings::default());
        r.jobs.set_token(Service::TorBox, KEY);
        r.jobs.add(MAGNET, Service::TorBox, AddOptions::default(), 100).unwrap();
        assert!(std::fs::read_to_string(store::path_in(&r.dir)).unwrap().contains("dj_new"));
    }

    fn file(path: &str) -> JobFile {
        JobFile { key: path.into(), path: path.into(), size: 1, service_id: "0".into() }
    }

    #[test]
    fn picks_map_to_the_service_keys_by_path() {
        let files = [file("movie/a.mkv"), file("movie/b.srt"), file("movie/extras/a.mkv")];
        let picks = |p: &[&str]| keys_for_picks(&files, &p.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(picks(&["movie/b.srt", "movie/a.mkv"]).unwrap(), ["movie/b.srt", "movie/a.mkv"]);
        // The other list had no folder in front: one file ends with it, so that is the one.
        assert_eq!(picks(&["b.srt"]).unwrap(), ["movie/b.srt"]);
        // Two files end with it: no guess.
        assert_eq!(picks(&["a.mkv"]), None);
        // An exact path wins over a longer one that merely ends with it.
        assert_eq!(picks(&["movie/a.mkv"]).unwrap(), ["movie/a.mkv"]);
        assert_eq!(picks(&["nothing.txt"]), None);
    }

    // One pick that fits two files, or none, sends the whole choice back to the user: never a silent subset.
    #[test]
    fn one_unclear_pick_drops_the_whole_choice() {
        let files = [file("movie/a.mkv"), file("movie/b.srt"), file("movie/extras/a.mkv")];
        let picks = |p: &[&str]| keys_for_picks(&files, &p.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(picks(&["b.srt", "a.mkv"]), None);
        assert_eq!(picks(&["movie/b.srt", "gone.nfo"]), None);
        assert_eq!(picks(&[]), None);

        let mut j = Job::new("dj_1".into(), Service::TorBox, MAGNET.into(), HASH.into(), 100);
        j.only_files = Some(vec!["b.srt".into(), "a.mkv".into()]);
        let sf = |p: &str| ServiceFile { id: "0".into(), path: p.into(), size: 1 };
        DebridJobs::set_files(&mut j, vec![sf("movie/a.mkv"), sf("movie/b.srt"), sf("movie/extras/a.mkv")], "movie", 3);
        assert_eq!(j.chosen, None);
        assert!(j.needs_choice(), "the job stops at Choose files");
        j.only_files = Some(vec!["b.srt".into()]);
        DebridJobs::set_files(&mut j, vec![sf("movie/a.mkv"), sf("movie/b.srt"), sf("movie/extras/a.mkv")], "movie", 3);
        assert_eq!(j.chosen, Some(vec!["movie/b.srt".to_string()]));
    }

    // Ticking every file on the add screen is a choice: it sends every path, and the job goes on without asking again.
    // A job added with no pick at all still waits at Choose files.
    #[test]
    fn an_all_files_pick_is_a_choice() {
        let sf = |p: &str| ServiceFile { id: "0".into(), path: p.into(), size: 1 };
        let list = || vec![sf("movie/a.mkv"), sf("movie/b.srt")];
        let mut asked = Job::new("dj_1".into(), Service::TorBox, MAGNET.into(), HASH.into(), 100);
        DebridJobs::set_files(&mut asked, list(), "movie", 2);
        assert!(asked.needs_choice(), "no pick: the job asks");

        let mut all = Job::new("dj_2".into(), Service::TorBox, MAGNET.into(), HASH.into(), 100);
        all.only_files = Some(vec!["movie/a.mkv".into(), "movie/b.srt".into()]);
        DebridJobs::set_files(&mut all, list(), "movie", 2);
        assert_eq!(all.chosen, Some(vec!["movie/a.mkv".to_string(), "movie/b.srt".to_string()]));
        assert!(!all.needs_choice(), "every file picked: no second question");
    }

    // A job that is forgotten unties its downloads at once; one forgotten by a run that died before that is untied at
    // the next start.
    #[tokio::test]
    async fn forgetting_a_job_unties_its_downloads() {
        let d = tmp("forget_children");
        let r = rig_in(d.clone(), Settings::default());
        r.jobs.set_token(Service::TorBox, KEY);
        let id = r.jobs.add(MAGNET, Service::TorBox, AddOptions::default(), 100).unwrap();
        r.host.owners.lock().insert("dl_1".into(), id.clone());
        r.host.owners.lock().insert("dl_9".into(), "dj_other".into());
        r.jobs.with(&id, |j, _| j.phase = Phase::Done);
        r.jobs.forget(&id).unwrap();
        assert!(!r.host.owners.lock().contains_key("dl_1"));

        // At load: "dj_other" is not in the store, so its download is untied too.
        let host = Arc::new(FakeHost::default());
        host.owners.lock().insert("dl_9".into(), "dj_other".into());
        let tokens: &'static Tokens = Box::leak(Box::new(Tokens::default()));
        let net = Arc::new(Fake::default());
        let _jobs = DebridJobs::load(&d, &d.join("dl"), host.clone(), Arc::new(Client::new(net)), tokens, Settings::default(), 100);
        assert!(host.owners.lock().is_empty());
    }

    // The torrent engine's add takes the engine's locks, and the engine's snapshot reads the jobs: the add must run
    // with the job store unlocked, or the two deadlock. A snapshot taken from inside the add proves it.
    #[tokio::test]
    async fn handing_to_the_torrent_engine_holds_no_job_lock() {
        let r = rig("hand_unlocked");
        r.jobs.set_token(Service::TorBox, KEY);
        let id = r.jobs.add(MAGNET, Service::TorBox, AddOptions::default(), 100).unwrap();
        r.jobs.with(&id, |j, _| j.phase = Phase::Ask);
        let jobs = Arc::downgrade(&r.jobs);
        *r.host.on_add_torrent.lock() = Some(Box::new(move || {
            let j = jobs.upgrade().unwrap();
            assert!(j.inner.try_lock().is_some(), "add_torrent ran with the job store locked");
            let _ = j.snapshots(1);
            let _ = j.account_states();
        }));
        r.jobs.hand_to_torrent(&id).unwrap();
        assert_eq!(only_job(&r).phase, Phase::Cancelling);
    }

    // The job moved on while the torrent engine added the torrent: the job is cancelled, so the files never come down
    // twice.
    #[tokio::test]
    async fn a_job_that_moved_on_during_the_hand_over_is_cancelled() {
        let r = rig("hand_moved");
        r.jobs.set_token(Service::TorBox, KEY);
        let id = r.jobs.add(MAGNET, Service::TorBox, AddOptions::default(), 100).unwrap();
        r.jobs.with(&id, |j, _| j.phase = Phase::Cloud);
        let jobs = Arc::downgrade(&r.jobs);
        let jid = id.clone();
        *r.host.on_add_torrent.lock() = Some(Box::new(move || {
            jobs.upgrade().unwrap().with(&jid, |j, _| j.phase = Phase::Ready);
        }));
        r.jobs.hand_to_torrent(&id).unwrap();
        assert_eq!(only_job(&r).phase, Phase::Cancelling);
    }

    #[tokio::test]
    async fn forget_removes_only_a_job_that_is_over_and_magnet_reads_the_source() {
        let r = rig("forget");
        r.jobs.set_token(Service::TorBox, KEY);
        let id = r.jobs.add(MAGNET, Service::TorBox, AddOptions::default(), 100).unwrap();
        assert_eq!(r.jobs.magnet(&id).unwrap(), MAGNET);
        assert_eq!(r.jobs.forget(&id).unwrap_err().code, ErrorCode::InvalidState);
        r.jobs.with(&id, |j, _| j.phase = Phase::Done);
        r.jobs.forget(&id).unwrap();
        assert!(r.jobs.snapshots(1).is_empty());
        assert_eq!(r.jobs.forget(&id).unwrap_err().code, ErrorCode::NotFound);
    }

    #[test]
    fn folder_names_are_made_safe() {
        assert_eq!(safe_segments("a:b/c?d.mkv"), ["a_b", "c_d.mkv"]);
        assert_eq!(safe_segments("../x/./y"), ["x", "y"]);
        assert!(clean_segment(&"é".repeat(200)).len() <= 255);
        assert_eq!(clean_segment("..."), "_");
    }

    // NoDoubleDownload at the entry: the torrent engine refuses a hash a debrid job holds, and the other way round.
    #[tokio::test]
    async fn add_torrent_is_refused_while_a_debrid_job_holds_the_hash() {
        let r = rig("no-double-1");
        r.jobs.set_token(Service::TorBox, KEY);
        r.jobs.add(MAGNET, Service::TorBox, AddOptions::default(), 100).unwrap();
        let e = crate::debrid::host::refuse_if_debrid_owns(&r.jobs, MAGNET).unwrap_err();
        assert_eq!(e.code, ErrorCode::Duplicate);
        // A different torrent is not affected.
        let other = "magnet:?xt=urn:btih:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        assert!(crate::debrid::host::refuse_if_debrid_owns(&r.jobs, other).is_ok());
    }

    #[tokio::test]
    async fn add_torrent_is_allowed_once_the_debrid_job_is_over() {
        let r = rig("no-double-2");
        r.jobs.set_token(Service::TorBox, KEY);
        let id = r.jobs.add(MAGNET, Service::TorBox, AddOptions::default(), 100).unwrap();
        r.jobs.with(&id, |j, _| j.phase = Phase::Cancelled);
        assert!(only_job(&r).phase.is_over());
        assert!(crate::debrid::host::refuse_if_debrid_owns(&r.jobs, MAGNET).is_ok());
    }

    #[test]
    fn debrid_add_is_refused_when_maglev_already_has_the_torrent() {
        let known = "0123456789abcdef0123456789abcdef01234567";
        let e = crate::debrid::host::refuse_if_in_maglev(MAGNET, |id| id == known).unwrap_err();
        assert_eq!(e.code, ErrorCode::Duplicate);
        assert_eq!(e.message, "This torrent is already in Maglev.");
        assert!(crate::debrid::host::refuse_if_in_maglev(MAGNET, |_| false).is_ok());
    }

    // The hand-off goes through the unchecked add, so the hash the job still holds does not refuse it.
    #[tokio::test]
    async fn hand_off_is_not_refused_by_the_job_that_holds_the_hash() {
        let r = rig("no-double-3");
        r.jobs.set_token(Service::AllDebrid, KEY);
        r.jobs.add(MAGNET, Service::AllDebrid, AddOptions::default(), 100).unwrap();
        r.net.on("alldebrid.magnet_status", AD_EMPTY);
        r.net.on("alldebrid.magnet_status", AD_EMPTY);
        r.net.on("alldebrid.magnet_upload", AD_UP_NOT_READY);
        r.net.on("alldebrid.magnet_delete", AD_OK);
        ticks(&r, 4).await;
        assert!(r.jobs.has_hash("0123456789abcdef0123456789abcdef01234567"));
        assert!(r.jobs.hand_to_torrent(&only_job(&r).id).is_ok());
    }

    // A link that dies three times in a row, even right after each fresh one, stops the job.
    #[tokio::test]
    async fn three_dead_links_in_a_row_stop_the_job() {
        let r = rig("dead-three");
        r.jobs.set_token(Service::TorBox, KEY);
        let id = r.jobs.add(MAGNET, Service::TorBox, AddOptions::default(), 100).unwrap();
        set_downloading(&r, &id, &["a.mkv"], &[("a.mkv", "dl_9")]);
        for _ in 0..3 {
            r.net.on("torbox.requestdl", TB_LINK);
        }
        for round in 1..=3 {
            r.host.children.lock().insert("dl_9".into(), ChildState::LinkDead);
            ticks(&r, 3).await;
            if round < 3 {
                assert_eq!(only_job(&r).phase, Phase::Downloading, "round {round}");
                assert_eq!(only_job(&r).link_refusals, round, "round {round}");
            }
        }
        let j = only_job(&r);
        assert_eq!(j.phase, Phase::Failed);
        assert_eq!(r.host.expired.lock().len(), 2);
        assert!(r.host.removed.lock().is_empty());
    }
}
