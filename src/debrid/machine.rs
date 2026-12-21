//! The debrid job state machine: pure, one arm per action of `specs/debrid/Debrid.tla`.
//!
//! `Job::apply(event, policy)` changes a job record and nothing else: no network, no disk, no clock. The store
//! (`jobs.rs`) calls it under its one lock and saves the record before the lock is released; a network call happens
//! outside the lock and its answer comes back here as an event. An event that does not fit the job's phase is
//! ignored (a late answer for a job the user already cancelled), and `apply` says so by returning `false`.
//!
//! Model action to code, one line each (the same table is in the pull request):
//!
//! | Model action | Event | Function that applies it |
//! |---|---|---|
//! | YouConnect | `Connected` | `DebridJobs::set_token` |
//! | YouDisconnect | `Disconnect` | `DebridJobs::set_token` with an empty key |
//! | (the "bad token" branch of `Call`) | `BadToken` | `DebridJobs::on_error` |
//! | MaglevStarts | `Loaded` | `DebridJobs::load` |
//! | YouAddViaDebrid | `Job::new` | `DebridJobs::add` |
//! | LookupAnswers | `Looked` | `DebridJobs::on_lookup` |
//! | Add | `Added` (after `begin_add` saved `sent`) | `DebridJobs::begin_add`, `DebridJobs::on_added` |
//! | AddRefused | `Refused`, `AddNotCached` | `DebridJobs::on_error`, `DebridJobs::on_add_not_cached` |
//! | LookUpCopy | `CopyFound` | `DebridJobs::on_found` |
//! | YouApprove | `Approve` | `DebridJobs::approve` |
//! | YouTryAgain | `TryAgain` | `DebridJobs::retry` |
//! | CloudFinishes, CloudFails | `CloudReady`, `Fail` | `DebridJobs::on_status` |
//! | GetLink | `LinkGot` | `DebridJobs::on_links` |
//! | BytesArrive, Finishes | `ChildrenFinished` | `DebridJobs::on_children` |
//! | LinkStops | `LinkStopped` | `DebridJobs::on_children` |
//! | RemoveCopy | `Removed`, `RemoveSkipped` | `DebridJobs::on_removed` |
//! | YouUseMaglevInstead | `UseMaglev` | `DebridJobs::hand_to_torrent` |
//! | YouCancel | `Cancel` | `DebridJobs::cancel` |

use serde::{Deserialize, Serialize};

use super::{Cached, Service};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Checking,
    Adding,
    Ask,
    Limit,
    Cloud,
    Failed,
    Ready,
    Downloading,
    SignIn,
    /// Taking a copy that was added only to look off the service, then asking.
    Dropping,
    /// Taking the copy off after a cancel.
    Cancelling,
    /// Taking the copy off after the file arrived.
    Cleaning,
    Done,
    Cancelled,
}

impl Phase {
    /// Something is moving: the service or the link downloader works on the torrent.
    pub fn is_active(self) -> bool {
        matches!(self, Phase::Checking | Phase::Adding | Phase::Cloud | Phase::Ready | Phase::Downloading)
    }
    /// Stopped on a question for the user. Nothing downloads.
    pub fn is_stopped(self) -> bool {
        matches!(self, Phase::Ask | Phase::Limit | Phase::Failed | Phase::SignIn)
    }
    pub fn is_removing(self) -> bool {
        matches!(self, Phase::Dropping | Phase::Cancelling | Phase::Cleaning)
    }
    pub fn is_over(self) -> bool {
        matches!(self, Phase::Done | Phase::Cancelled)
    }
    /// Where a removing phase goes once the copy is off the service.
    pub fn after_removing(self) -> Phase {
        match self {
            Phase::Dropping => Phase::Ask,
            Phase::Cancelling => Phase::Cancelled,
            _ => Phase::Done,
        }
    }
}

/// What the user chose, and what the service has, for the cache question.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Seen {
    #[default]
    Unknown,
    Yes,
    No,
}

impl From<Cached> for Seen {
    fn from(c: Cached) -> Seen {
        match c {
            Cached::Yes => Seen::Yes,
            Cached::No => Seen::No,
            Cached::Unknown => Seen::Unknown,
        }
    }
}

/// A file the service holds. `service_id` is TorBox's file id, the AllDebrid or Real-Debrid link to unlock, or the
/// file's path in an Offcloud request. Never a direct link: this record is saved to disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobFile {
    pub key: String,
    pub path: String,
    pub size: u64,
    pub service_id: String,
}

/// A link download the job started for one file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Child {
    pub file_key: String,
    pub download_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobError {
    pub code: String,
    pub message: String,
    pub http_status: Option<u16>,
    pub service_code: Option<String>,
}

/// One torrent sent to one service. Never holds a token, a direct link or a `requestdl` URL.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Job {
    pub id: String,
    pub service: Service,
    /// Magnet text, or the path of a copied .torrent file in the session folder.
    pub source: String,
    pub infohash: String,
    pub name: String,
    pub phase: Phase,
    /// An add was sent and its answer is not saved yet.
    pub sent: bool,
    /// The service's id for its copy.
    pub service_id: Option<String>,
    /// Maglev made the copy, so Maglev takes it off. False when the lookup found it already on the account.
    pub added_by_maglev: bool,
    /// The user tapped "Fetch it on <service>" for this torrent.
    pub approved: bool,
    pub cached: Seen,
    /// The by-hash lookup before the first add has run.
    pub looked_up: bool,
    pub only_files: Option<Vec<String>>,
    pub folder: String,
    pub files: Vec<JobFile>,
    /// Chosen file keys. `None` until chosen (one file is chosen by itself).
    pub chosen: Option<Vec<String>>,
    pub children: Vec<Child>,
    pub error: Option<JobError>,
    pub retry_at_ms: Option<i64>,
    pub failures: u32,
    pub added_at: i64,
    pub cloud_progress: Option<f64>,
    pub no_peers: bool,
    pub total_size: Option<u64>,
    /// A copy Maglev could not take off the service.
    pub still_on_service: bool,
    /// Link refusals in a row, per job. Three stop the job.
    pub link_refusals: u32,
    /// The service's id for the account that was signed in when the job was sent. A different account can't use the
    /// job's copy, so it ends as "sent with another account". `None` until the account is known.
    pub account_id: Option<String>,
    /// When the job ended (seconds). The list keeps an ended job for a week from this moment, not from when it was added.
    pub finished_at: i64,
    /// The poller's clock (ms) at the last sign of progress while the job waits on the service (`cloud`, or `ready`
    /// with no files listed yet): the phase changed or the service's percentage moved. 0 until the poller first looks.
    pub waiting_since_ms: i64,
}

impl Default for Job {
    fn default() -> Self {
        Job {
            id: String::new(),
            service: Service::TorBox,
            source: String::new(),
            infohash: String::new(),
            name: String::new(),
            phase: Phase::Checking,
            sent: false,
            service_id: None,
            added_by_maglev: false,
            approved: false,
            cached: Seen::Unknown,
            looked_up: false,
            only_files: None,
            folder: String::new(),
            files: Vec::new(),
            chosen: None,
            children: Vec::new(),
            error: None,
            retry_at_ms: None,
            failures: 0,
            added_at: 0,
            cloud_progress: None,
            no_peers: false,
            total_size: None,
            still_on_service: false,
            link_refusals: 0,
            account_id: None,
            finished_at: 0,
            waiting_since_ms: 0,
        }
    }
}

/// The two settings the machine reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    /// "If the service doesn't have it: Fetch it there".
    pub always_wait: bool,
    /// "Remove from the service after download".
    pub remove_done: bool,
}

/// How a service answers "do you have it": TorBox looks without adding; the others must add and read `ready`.
pub fn starts_with_lookup(service: Service) -> bool {
    matches!(service, Service::TorBox)
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Connected,
    Disconnect,
    BadToken(JobError),
    Loaded,
    Looked(Cached),
    /// `ours`: the add's own answer says Maglev made this copy. False when the service said the torrent was already on
    /// the account (TorBox `DUPLICATE_ITEM`, an AllDebrid id the list already held): such a copy is never taken off.
    Added { service_id: String, ready: bool, ours: bool },
    /// The service refused the call for a reason the user can fix by waiting or freeing a slot: the job stops on a card
    /// with "Try again". Used for the add (the model's AddRefused) and for the same refusal at a lookup or a link.
    Refused(JobError),
    /// The service refused or gave up for good: the job stops with the reason and "Download with Maglev".
    Fail(JobError),
    AddNotCached,
    /// `None`: not on the account. A copy found after Maglev sent an add (`sent`) is Maglev's; one found with no add
    /// sent was the user's and stays.
    CopyFound(Option<Found>),
    /// The key now signed in belongs to another account than the one the job was sent with.
    OtherAccount(JobError),
    Approve,
    TryAgain,
    CloudReady,
    LinkGot,
    ChildrenFinished,
    LinkStopped,
    Removed,
    RemoveSkipped,
    UseMaglev,
    Cancel,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub service_id: String,
    pub ready: bool,
}

impl Job {
    /// A job as `YouAddViaDebrid` leaves it: TorBox looks first, the others go straight to adding.
    pub fn new(id: String, service: Service, source: String, infohash: String, now_secs: i64) -> Job {
        Job {
            id,
            service,
            source,
            infohash: infohash.to_ascii_lowercase(),
            phase: if starts_with_lookup(service) { Phase::Checking } else { Phase::Adding },
            added_at: now_secs,
            ..Job::default()
        }
    }

    /// Where a job goes once the service has its copy and the job holds the id. Ready if the service has the files.
    /// A copy that was already on the account is never removed, so it waits there. Otherwise wait on the service only
    /// with the user's tap or the "Fetch it there" setting; a copy added only to look comes off before the question.
    fn after_add(&self, pol: &Policy) -> Phase {
        if self.cached == Seen::Yes {
            Phase::Ready
        } else if !self.added_by_maglev || self.approved || pol.always_wait {
            Phase::Cloud
        } else {
            Phase::Dropping
        }
    }

    /// Apply one event. `true` when it fit the phase and the record changed.
    pub fn apply(&mut self, ev: Event, pol: &Policy) -> bool {
        use Phase::*;
        let p = self.phase;
        match ev {
            // YouConnect: a job stopped on "Sign in again" goes back to the start. One that already sent an add
            // looks its copy up before anything else.
            Event::Connected if p == SignIn => {
                self.error = None;
                self.failures = 0;
                self.retry_at_ms = None;
                self.phase = if starts_with_lookup(self.service) && !self.sent && self.service_id.is_none() {
                    Checking
                } else {
                    Adding
                };
                true
            }
            // YouDisconnect: the token is gone, so the job stops. The copy stays on the service.
            // What is on the service stays there and is recorded, so the app can say so.
            Event::Disconnect if p.is_active() || p.is_stopped() || p.is_removing() => {
                self.phase = Cancelled;
                self.retry_at_ms = None;
                self.still_on_service = self.service_id.is_some() || self.sent;
                true
            }
            // OtherAccount: the copy lives on an account this key can't reach. The job ends and says so.
            Event::OtherAccount(e) if p.is_active() || p.is_stopped() => {
                self.phase = Failed;
                self.error = Some(e);
                self.retry_at_ms = None;
                self.still_on_service = self.service_id.is_some() || self.sent;
                true
            }
            // A "bad token" answer: the job waits for "Sign in again". One that is already taking its copy off just ends.
            Event::BadToken(e) if matches!(p, Checking | Adding | Ask | Limit | Cloud | Ready | Dropping | Cancelling | Cleaning) => {
                if matches!(p, Cancelling | Cleaning) {
                    self.phase = p.after_removing();
                    self.still_on_service = self.service_id.is_some() || self.sent;
                } else {
                    self.phase = SignIn;
                    self.error = Some(e);
                }
                self.retry_at_ms = None;
                true
            }
            // MaglevStarts: a running file lost its link with the process and waits for a fresh one.
            Event::Loaded if p == Downloading => {
                self.phase = Ready;
                true
            }
            // LookupAnswers: add now if the service has the files or the user already agreed to wait, else ask.
            Event::Looked(c) if p == Checking => {
                self.cached = c.into();
                self.phase = if c == Cached::Yes || self.approved || pol.always_wait { Adding } else { Ask };
                self.failures = 0;
                true
            }
            // Add: the service made its copy and the answer came back with the id.
            Event::Added { service_id, ready, ours } if p == Adding && self.service_id.is_none() => {
                self.service_id = Some(service_id);
                self.sent = false;
                // Only the add's own answer decides. A copy the service already had is never marked as Maglev's.
                self.added_by_maglev = self.added_by_maglev || ours;
                if ready {
                    self.cached = Seen::Yes;
                } else if self.cached == Seen::Unknown {
                    self.cached = Seen::No;
                }
                self.phase = self.after_add(pol);
                self.failures = 0;
                true
            }
            // AddRefused: every active slot is in use, or the plan's adds are spent. Nothing is added.
            Event::Refused(e) if (p == Adding && self.service_id.is_none() && !self.sent) || p == Checking || p == Ready => {
                self.phase = Limit;
                self.error = Some(e);
                true
            }
            // The service gave up, or refused for good (CloudFails, and the same answers at the other calls).
            Event::Fail(e) if matches!(p, Checking | Adding | Cloud | Ready) => {
                self.phase = Failed;
                self.error = Some(e);
                true
            }
            // A TorBox add made with `add_only_if_cached` for a torrent it does not have: nothing was added.
            Event::AddNotCached if p == Adding && self.service_id.is_none() && !self.sent => {
                self.cached = Seen::No;
                self.phase = if self.approved || pol.always_wait { Adding } else { Ask };
                true
            }
            // LookUpCopy: found, keep its id and go on; not there, forget the id so the next add is safe.
            Event::CopyFound(found) if p == Adding => {
                self.looked_up = true;
                match found {
                    Some(f) => {
                        self.service_id = Some(f.service_id);
                        // After a sent add the copy is Maglev's (the lookup before the first add found none). A copy
                        // met any other time was there already, or is the one this job already had.
                        self.added_by_maglev = self.added_by_maglev || self.sent;
                        self.sent = false;
                        if f.ready {
                            self.cached = Seen::Yes;
                        }
                        self.phase = self.after_add(pol);
                    }
                    None => {
                        self.service_id = None;
                        self.sent = false;
                    }
                }
                self.failures = 0;
                true
            }
            Event::Approve if p == Ask => {
                self.approved = true;
                self.phase = Adding;
                true
            }
            Event::TryAgain if p == Limit => {
                self.error = None;
                self.failures = 0;
                self.phase = if starts_with_lookup(self.service) && !self.sent && self.service_id.is_none() {
                    Checking
                } else {
                    Adding
                };
                true
            }
            Event::CloudReady if p == Cloud => {
                self.cached = Seen::Yes;
                self.phase = Ready;
                self.failures = 0;
                true
            }
            Event::LinkGot if p == Ready && self.service_id.is_some() => {
                self.phase = Downloading;
                self.failures = 0;
                true
            }
            Event::ChildrenFinished if p == Downloading => {
                self.phase = if pol.remove_done && self.added_by_maglev { Cleaning } else { Done };
                true
            }
            Event::LinkStopped if p == Downloading => {
                self.phase = Ready;
                true
            }
            // RemoveCopy: the copy is off the service (or was never there).
            Event::Removed if p.is_removing() => {
                self.service_id = None;
                self.sent = false;
                self.still_on_service = false;
                self.phase = p.after_removing();
                self.failures = 0;
                true
            }
            // No usable token: a look-only copy waits for "Sign in again"; the others end and leave the copy.
            Event::RemoveSkipped if p.is_removing() => {
                if p == Dropping {
                    self.phase = SignIn;
                } else {
                    self.still_on_service = self.service_id.is_some() || self.sent;
                    self.phase = p.after_removing();
                }
                true
            }
            Event::UseMaglev if p.is_stopped() || p == Cloud => {
                self.phase = Cancelling;
                true
            }
            Event::Cancel if p.is_active() || p.is_stopped() => {
                self.phase = Cancelling;
                true
            }
            _ => false,
        }
    }

    /// The snapshot phase name, with `choose` for a ready job that waits for a file choice.
    pub fn phase_name(&self) -> &'static str {
        match self.phase {
            Phase::Ready if self.needs_choice() => "choose",
            Phase::Checking => "checking",
            Phase::Adding => "adding",
            Phase::Ask => "ask",
            Phase::Limit => "limit",
            Phase::Cloud => "cloud",
            Phase::Ready => "ready",
            Phase::Downloading => "downloading",
            Phase::SignIn => "sign_in",
            Phase::Failed => "failed",
            Phase::Dropping | Phase::Cancelling | Phase::Cleaning => "removing",
            Phase::Done => "done",
            Phase::Cancelled => "done",
        }
    }

    /// More than one file and none chosen: `GetLink` waits for "Choose files".
    pub fn needs_choice(&self) -> bool {
        self.chosen.is_none() && self.files.len() > 1
    }

    /// The files a job downloads: the chosen ones, or the only one.
    pub fn wanted_files(&self) -> Vec<&JobFile> {
        match &self.chosen {
            Some(keys) => self.files.iter().filter(|f| keys.contains(&f.key)).collect(),
            None if self.files.len() == 1 => self.files.iter().collect(),
            None => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const POL: Policy = Policy { always_wait: false, remove_done: true };
    const WAIT: Policy = Policy { always_wait: true, remove_done: true };

    fn job(service: Service) -> Job {
        Job::new("dj_1".into(), service, "magnet:?xt=urn:btih:abc".into(), "ABC".into(), 1)
    }

    fn err(code: &str) -> JobError {
        JobError { code: code.into(), message: "m".into(), http_status: None, service_code: None }
    }

    #[test]
    fn torbox_looks_first_and_alldebrid_adds() {
        assert_eq!(job(Service::TorBox).phase, Phase::Checking);
        assert_eq!(job(Service::AllDebrid).phase, Phase::Adding);
    }

    #[test]
    fn lookup_not_cached_asks_unless_approved_or_always_wait() {
        let mut j = job(Service::TorBox);
        assert!(j.apply(Event::Looked(Cached::No), &POL));
        assert_eq!(j.phase, Phase::Ask);
        let mut j = job(Service::TorBox);
        j.apply(Event::Looked(Cached::No), &WAIT);
        assert_eq!(j.phase, Phase::Adding);
        let mut j = job(Service::TorBox);
        j.apply(Event::Looked(Cached::Yes), &POL);
        assert_eq!(j.phase, Phase::Adding);
    }

    #[test]
    fn added_ready_goes_to_ready() {
        let mut j = job(Service::AllDebrid);
        j.sent = true;
        assert!(j.apply(Event::Added { service_id: "7".into(), ready: true, ours: true }, &POL));
        assert_eq!(j.phase, Phase::Ready);
        assert!(!j.sent && j.added_by_maglev && j.service_id.as_deref() == Some("7"));
    }

    // AskLeavesNothing: a look-only copy comes off (Dropping) before the question.
    #[test]
    fn added_only_to_look_is_dropped_then_asks() {
        let mut j = job(Service::AllDebrid);
        j.apply(Event::Added { service_id: "7".into(), ready: false, ours: true }, &POL);
        assert_eq!(j.phase, Phase::Dropping);
        assert!(j.apply(Event::Removed, &POL));
        assert_eq!(j.phase, Phase::Ask);
        assert!(j.service_id.is_none());
    }

    // NoSlotWithoutTap: the service waits on a torrent only after approval or the setting.
    #[test]
    fn cloud_only_with_a_tap_or_the_setting() {
        let mut j = job(Service::AllDebrid);
        j.apply(Event::Added { service_id: "7".into(), ready: false, ours: true }, &WAIT);
        assert_eq!(j.phase, Phase::Cloud);
        let mut j = job(Service::AllDebrid);
        j.approved = true;
        j.apply(Event::Added { service_id: "7".into(), ready: false, ours: true }, &POL);
        assert_eq!(j.phase, Phase::Cloud);
    }

    #[test]
    fn a_copy_that_was_already_there_waits_and_is_never_removed() {
        let mut j = job(Service::AllDebrid);
        let found = Found { service_id: "9".into(), ready: false };
        assert!(j.apply(Event::CopyFound(Some(found)), &POL));
        assert_eq!(j.phase, Phase::Cloud);
        assert!(!j.added_by_maglev);
        j.apply(Event::CloudReady, &POL);
        j.apply(Event::LinkGot, &POL);
        j.apply(Event::ChildrenFinished, &POL);
        assert_eq!(j.phase, Phase::Done);
    }

    // OneCopy: a lost answer keeps `sent`, so the next step looks the copy up and never adds again.
    #[test]
    fn a_second_added_event_is_ignored_and_not_found_forgets_the_id() {
        let mut j = job(Service::AllDebrid);
        j.sent = true;
        assert!(j.apply(Event::CopyFound(None), &POL));
        assert!(!j.sent && j.service_id.is_none() && j.phase == Phase::Adding);
        j.apply(Event::Added { service_id: "1".into(), ready: true, ours: true }, &POL);
        assert!(!j.apply(Event::Added { service_id: "2".into(), ready: true, ours: true }, &POL));
        assert_eq!(j.service_id.as_deref(), Some("1"));
    }

    #[test]
    fn lost_answer_then_found_continues_with_the_copy() {
        let mut j = job(Service::AllDebrid);
        j.sent = true;
        let found = Found { service_id: "5".into(), ready: true };
        j.apply(Event::CopyFound(Some(found)), &POL);
        assert_eq!(j.phase, Phase::Ready);
        assert!(j.added_by_maglev);
    }

    // H1: a copy the user already had is never claimed, however many times the job looks it up.
    #[test]
    fn a_copy_met_again_after_sign_in_is_still_not_ours() {
        let mut j = job(Service::TorBox);
        j.phase = Phase::Adding;
        j.apply(Event::CopyFound(Some(Found { service_id: "9".into(), ready: true })), &POL);
        assert!(!j.added_by_maglev);
        j.apply(Event::BadToken(err("DEBRID_SIGN_IN")), &POL);
        j.apply(Event::Connected, &POL);
        assert_eq!(j.phase, Phase::Adding);
        j.apply(Event::CopyFound(Some(Found { service_id: "9".into(), ready: true })), &POL);
        assert!(!j.added_by_maglev);
        j.apply(Event::LinkGot, &POL);
        j.apply(Event::ChildrenFinished, &POL);
        assert_eq!(j.phase, Phase::Done);
    }

    #[test]
    fn an_add_the_service_called_a_duplicate_is_not_ours() {
        let mut j = job(Service::TorBox);
        j.phase = Phase::Adding;
        j.apply(Event::Added { service_id: "9".into(), ready: true, ours: false }, &POL);
        assert!(!j.added_by_maglev);
        j.apply(Event::LinkGot, &POL);
        j.apply(Event::ChildrenFinished, &POL);
        assert_eq!(j.phase, Phase::Done);
    }

    #[test]
    fn disconnect_records_the_copy_and_a_lost_key_reaches_a_waiting_question() {
        let mut j = job(Service::TorBox);
        j.phase = Phase::Cloud;
        j.service_id = Some("9".into());
        j.apply(Event::Disconnect, &POL);
        assert_eq!(j.phase, Phase::Cancelled);
        assert!(j.still_on_service);
        for ph in [Phase::Ask, Phase::Limit] {
            let mut k = job(Service::TorBox);
            k.phase = ph;
            assert!(k.apply(Event::BadToken(err("DEBRID_SIGN_IN")), &POL));
            assert_eq!(k.phase, Phase::SignIn);
        }
    }

    #[test]
    fn refused_add_is_limit_and_try_again_goes_back() {
        let mut j = job(Service::TorBox);
        j.phase = Phase::Adding;
        assert!(j.apply(Event::Refused(err("DEBRID_LIMIT")), &POL));
        assert_eq!(j.phase, Phase::Limit);
        j.apply(Event::TryAgain, &POL);
        assert_eq!(j.phase, Phase::Checking);
        let mut a = job(Service::AllDebrid);
        a.apply(Event::Refused(err("DEBRID_LIMIT")), &POL);
        a.apply(Event::TryAgain, &POL);
        assert_eq!(a.phase, Phase::Adding);
    }

    #[test]
    fn not_cached_add_asks_and_approve_adds_again() {
        let mut j = job(Service::TorBox);
        j.phase = Phase::Adding;
        j.apply(Event::AddNotCached, &POL);
        assert_eq!(j.phase, Phase::Ask);
        j.apply(Event::Approve, &POL);
        assert_eq!((j.phase, j.approved), (Phase::Adding, true));
    }

    // RevokedNeverLoops: one bad answer, then the job waits for sign-in; connecting again restarts it.
    #[test]
    fn bad_token_stops_the_job_and_connecting_resumes_it() {
        let mut j = job(Service::TorBox);
        assert!(j.apply(Event::BadToken(err("DEBRID_SIGN_IN")), &POL));
        assert_eq!(j.phase, Phase::SignIn);
        assert!(!j.apply(Event::BadToken(err("DEBRID_SIGN_IN")), &POL));
        j.apply(Event::Connected, &POL);
        assert_eq!(j.phase, Phase::Checking);
        // A job that already sent an add looks its copy up first (adding).
        let mut j = job(Service::TorBox);
        j.phase = Phase::Adding;
        j.sent = true;
        j.apply(Event::BadToken(err("DEBRID_SIGN_IN")), &POL);
        j.apply(Event::Connected, &POL);
        assert_eq!(j.phase, Phase::Adding);
    }

    #[test]
    fn bad_token_while_removing_just_ends() {
        let mut j = job(Service::TorBox);
        j.phase = Phase::Cancelling;
        j.service_id = Some("1".into());
        j.apply(Event::BadToken(err("DEBRID_SIGN_IN")), &POL);
        assert_eq!(j.phase, Phase::Cancelled);
        assert!(j.still_on_service);
        let mut j = job(Service::TorBox);
        j.phase = Phase::Dropping;
        j.apply(Event::BadToken(err("DEBRID_SIGN_IN")), &POL);
        assert_eq!(j.phase, Phase::SignIn);
    }

    #[test]
    fn dropping_without_a_token_waits_for_sign_in_others_end() {
        let mut j = job(Service::AllDebrid);
        j.phase = Phase::Dropping;
        j.service_id = Some("1".into());
        j.apply(Event::RemoveSkipped, &POL);
        assert_eq!(j.phase, Phase::SignIn);
        let mut j = job(Service::AllDebrid);
        j.phase = Phase::Cleaning;
        j.service_id = Some("1".into());
        j.apply(Event::RemoveSkipped, &POL);
        assert_eq!(j.phase, Phase::Done);
        assert!(j.still_on_service);
    }

    // KeepUntilDone: the copy comes off only after the last byte (Finishes), never at the first link.
    #[test]
    fn copy_is_kept_until_the_file_is_done() {
        let mut j = job(Service::TorBox);
        j.phase = Phase::Ready;
        j.service_id = Some("1".into());
        j.added_by_maglev = true;
        j.apply(Event::LinkGot, &POL);
        assert_eq!(j.phase, Phase::Downloading);
        assert_eq!(j.service_id.as_deref(), Some("1"));
        j.apply(Event::LinkStopped, &POL);
        assert_eq!(j.phase, Phase::Ready);
        j.apply(Event::LinkGot, &POL);
        j.apply(Event::ChildrenFinished, &POL);
        assert_eq!(j.phase, Phase::Cleaning);
        j.apply(Event::Removed, &POL);
        assert_eq!(j.phase, Phase::Done);
    }

    #[test]
    fn remove_done_off_goes_straight_to_done() {
        let mut j = job(Service::TorBox);
        j.phase = Phase::Downloading;
        j.added_by_maglev = true;
        j.apply(Event::ChildrenFinished, &Policy { always_wait: false, remove_done: false });
        assert_eq!(j.phase, Phase::Done);
    }

    // DisconnectForgets: every non-final job on the account is cancelled.
    #[test]
    fn disconnect_cancels_everything_not_over() {
        for p in [Phase::Checking, Phase::Ask, Phase::Cloud, Phase::Downloading, Phase::SignIn, Phase::Cleaning] {
            let mut j = job(Service::TorBox);
            j.phase = p;
            assert!(j.apply(Event::Disconnect, &POL), "{p:?}");
            assert_eq!(j.phase, Phase::Cancelled);
        }
        let mut j = job(Service::TorBox);
        j.phase = Phase::Done;
        assert!(!j.apply(Event::Disconnect, &POL));
        assert_eq!(j.phase, Phase::Done);
    }

    #[test]
    fn android_restart_makes_a_running_file_wait_for_a_fresh_link() {
        let mut j = job(Service::TorBox);
        j.phase = Phase::Downloading;
        j.apply(Event::Loaded, &POL);
        assert_eq!(j.phase, Phase::Ready);
        let mut j = job(Service::TorBox);
        j.phase = Phase::Cloud;
        assert!(!j.apply(Event::Loaded, &POL));
    }

    // NoDoubleDownload: UseMaglev and Cancel both go through removal, and only from the phases the model allows.
    #[test]
    fn use_maglev_and_cancel_remove_the_copy() {
        let mut j = job(Service::TorBox);
        j.phase = Phase::Ask;
        assert!(j.apply(Event::UseMaglev, &POL));
        assert_eq!(j.phase, Phase::Cancelling);
        let mut j = job(Service::TorBox);
        j.phase = Phase::Downloading;
        assert!(!j.apply(Event::UseMaglev, &POL));
        assert!(j.apply(Event::Cancel, &POL));
        assert_eq!(j.phase, Phase::Cancelling);
        j.apply(Event::Removed, &POL);
        assert_eq!(j.phase, Phase::Cancelled);
    }

    #[test]
    fn cloud_finish_and_failure() {
        let mut j = job(Service::TorBox);
        j.phase = Phase::Cloud;
        j.apply(Event::CloudReady, &POL);
        assert_eq!((j.phase, j.cached), (Phase::Ready, Seen::Yes));
        let mut j = job(Service::TorBox);
        j.phase = Phase::Cloud;
        j.apply(Event::Fail(err("DEBRID_FAILED")), &POL);
        assert_eq!(j.phase, Phase::Failed);
    }

    #[test]
    fn a_late_answer_for_the_wrong_phase_is_ignored() {
        let mut j = job(Service::TorBox);
        j.phase = Phase::Cancelling;
        assert!(!j.apply(Event::Looked(Cached::Yes), &POL));
        assert!(!j.apply(Event::CloudReady, &POL));
        assert_eq!(j.phase, Phase::Cancelling);
    }

    #[test]
    fn choice_is_needed_for_several_files_only() {
        let mut j = job(Service::TorBox);
        let f = |k: &str| JobFile { key: k.into(), path: k.into(), size: 1, service_id: k.into() };
        j.files = vec![f("a")];
        assert!(!j.needs_choice());
        assert_eq!(j.wanted_files().len(), 1);
        j.files = vec![f("a"), f("b")];
        j.phase = Phase::Ready;
        assert!(j.needs_choice());
        assert_eq!(j.phase_name(), "choose");
        j.chosen = Some(vec!["b".into()]);
        assert_eq!(j.wanted_files()[0].key, "b");
    }
}
