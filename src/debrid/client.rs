//! One place that runs a service call: it passes the rate limiter, sends through a `Transport`, and parses the answer
//! with the service's own parser (`torbox`, `alldebrid`, `realdebrid`, `offcloud`). Jobs and sign-in sessions use only
//! this. Real-Debrid's short-lived access token is fetched and kept here, in memory, so the rest never sees it.
//!
//! The transport is a trait so the tests can answer from JSON fixtures: no test touches a network or a real account.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use super::errors::{DebridCode, DebridError};
use super::http::{self, HttpReply, Limiter, RequestSpec};
use super::tokens::Token;
use super::{alldebrid, offcloud, realdebrid, torbox, AccountInfo, Cached, Service, ServiceFile};

pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// How long a call waits for Maglev's own rate limit before giving up. Every window is a minute or less, so this
/// covers a busy burst; past it the call backs off like a busy service.
const MAX_PACE_WAIT_MS: u64 = 30_000;

/// Real-Debrid reads a magnet's file list (`magnet_conversion`) before it can say whether it has the torrent. For a
/// cached torrent that takes a moment, so the add asks again this many times, a second apart, before deciding.
const RD_CONVERT_TRIES: u32 = 10;

/// Polls of a `downloaded` torrent whose links neither match its files nor make one archive, before the job fails.
/// Real-Debrid may still be listing the links.
const RD_MISMATCH_POLLS: u32 = 6;

fn rd_gap() -> Duration {
    Duration::from_millis(if cfg!(test) { 1 } else { 1000 })
}

/// Sends one request. The real one is `http::send`; tests answer from fixtures.
pub trait Transport: Send + Sync {
    fn send<'a>(&'a self, spec: &'a RequestSpec) -> BoxFut<'a, Result<HttpReply, DebridError>>;
}

pub struct ReqwestTransport {
    client: reqwest::Client,
}

impl ReqwestTransport {
    pub fn new() -> Result<Self, String> {
        Ok(ReqwestTransport { client: http::build_client()? })
    }
}

impl Transport for ReqwestTransport {
    fn send<'a>(&'a self, spec: &'a RequestSpec) -> BoxFut<'a, Result<HttpReply, DebridError>> {
        Box::pin(http::send(&self.client, spec))
    }
}

/// What a torrent is as a source: a magnet link, or a .torrent file Maglev copied into the session folder.
pub enum Source {
    Magnet(String),
    File { name: String, bytes: Vec<u8> },
}

/// A copy of the torrent on the account.
#[derive(Debug, Clone, PartialEq)]
pub struct Copy {
    pub id: String,
    pub ready: bool,
    pub name: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AddOutcome {
    /// The add made this copy.
    Added(Copy),
    /// The service said the torrent was already on the account (TorBox `DUPLICATE_ITEM`, Real-Debrid "torrent already
    /// active", or an AllDebrid or Offcloud id that was in the list before the add). The copy is the user's: it is used and never taken off.
    Existing(Copy),
    /// TorBox, with `add_only_if_cached`: it does not have the torrent, and nothing was added.
    NotCached,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    Working { progress: Option<f64>, no_peers: bool, name: String, size: u64 },
    /// The service has the files and can hand out a link for each.
    Ready { files: Vec<ServiceFile>, name: String, size: u64, held_back: u32 },
    /// Real-Debrid waits for someone to pick the files. Maglev picks for a copy it added (`select_all`); a copy the user
    /// had is theirs to pick.
    NeedsSelection { name: String, size: u64 },
    Failed(DebridCode),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    /// A direct link. A secret: memory only.
    Url(String),
    /// AllDebrid is preparing it; poll `link_delayed` with this id.
    Delayed(String),
}

pub struct Client {
    transport: Arc<dyn Transport>,
    limiters: Mutex<HashMap<Service, Limiter>>,
    adds: Mutex<Limiter>,
    started: Instant,
    /// Real-Debrid access tokens by refresh token, with the time (ms on this client's clock) they stop working. A leaf
    /// lock: never held across a call.
    rd_access: Mutex<HashMap<String, (String, u64)>>,
    /// One token refresh at a time. Held across the refresh call, and nothing else is ever taken while it is held, so
    /// it can't be part of a lock cycle.
    rd_refresh: tokio::sync::Mutex<()>,
    /// Real-Debrid copies whose links did not match their files, with the number of polls that saw it. A leaf lock.
    rd_mismatch: Mutex<HashMap<String, u32>>,
    /// The Offcloud server answered 401 to the header and took the key as `?key=`: this client sends it that way.
    oc_query_key: AtomicBool,
}

impl Client {
    pub fn new(transport: Arc<dyn Transport>) -> Client {
        let mut m = HashMap::new();
        m.insert(Service::TorBox, Limiter::torbox_calls());
        m.insert(Service::AllDebrid, Limiter::alldebrid_calls());
        m.insert(Service::RealDebrid, Limiter::realdebrid_calls());
        m.insert(Service::Offcloud, Limiter::offcloud_calls());
        Client {
            transport,
            limiters: Mutex::new(m),
            adds: Mutex::new(Limiter::torbox_adds()),
            started: Instant::now(),
            rd_access: Mutex::new(HashMap::new()),
            rd_refresh: tokio::sync::Mutex::new(()),
            rd_mismatch: Mutex::new(HashMap::new()),
            oc_query_key: AtomicBool::new(false),
        }
    }

    fn now_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    /// One call through the limiter. A full bucket means Maglev itself is going too fast, not that the service is
    /// down, so the call waits for a free slot. Only a wait past `MAX_PACE_WAIT_MS` answers `DEBRID_UNAVAILABLE`,
    /// with the wait as `retry_after`, so the job backs off the same way it does for a 429.
    pub async fn call(&self, spec: &RequestSpec) -> Result<HttpReply, DebridError> {
        let mut waited = 0u64;
        loop {
            let wait = {
                let now = self.now_ms();
                let mut l = self.limiters.lock();
                let mut r = l.get_mut(&spec.service).map(|l| l.acquire(now)).unwrap_or(Ok(()));
                if r.is_ok() && spec.endpoint == "torbox.createtorrent" {
                    r = self.adds.lock().acquire(now);
                }
                r.err()
            };
            let Some(ms) = wait else { break };
            if waited + ms > MAX_PACE_WAIT_MS {
                let mut e = DebridError::unreachable(spec.service).with_retry_after(Some(Duration::from_millis(ms)));
                e.message = format!("Maglev is spacing out its calls to {}", spec.service.display());
                return Err(e);
            }
            tokio::time::sleep(Duration::from_millis(ms)).await;
            waited += ms;
        }
        self.transport.send(spec).await
    }

    // ---- Real-Debrid access tokens -------------------------------------------------------------------------

    fn rd_cached(&self, refresh_token: &str) -> Option<String> {
        let now = self.now_ms();
        self.rd_access.lock().get(refresh_token).filter(|(_, until)| *until > now + 60_000).map(|(a, _)| a.clone())
    }

    /// The Bearer for a Real-Debrid key: a pasted private token as it is, or an access token for a device-flow sign-in,
    /// fetched with the refresh token when none is held or it is about to run out. Calls that need a refresh at the
    /// same time wait for the first one and use its token, so the service sees one refresh, not one per job.
    async fn rd_bearer(&self, key: &Token) -> Result<String, DebridError> {
        let Some(o) = realdebrid::OAuthKey::decode(key.expose()) else { return Ok(key.expose().to_string()) };
        if let Some(a) = self.rd_cached(&o.refresh_token) {
            return Ok(a);
        }
        let _one = self.rd_refresh.lock().await;
        if let Some(a) = self.rd_cached(&o.refresh_token) {
            return Ok(a);
        }
        let t = realdebrid::parse_token(&self.call(&realdebrid::token(&o.client_id, &o.client_secret, &o.refresh_token)).await?)?;
        self.rd_remember(&o.refresh_token, &t.access_token, t.expires_in_sec);
        Ok(t.access_token)
    }

    /// Keep an access token the sign-in just got, so the first account call does not fetch another.
    pub fn rd_remember(&self, refresh_token: &str, access_token: &str, expires_in_sec: u64) {
        let until = self.now_ms() + expires_in_sec.saturating_mul(1000);
        self.rd_access.lock().insert(refresh_token.to_string(), (access_token.to_string(), until));
    }

    /// Drop the access token a call was refused with, unless another call already put a newer one in its place.
    fn rd_drop(&self, refresh_token: &str, access_token: &str) {
        let mut m = self.rd_access.lock();
        if m.get(refresh_token).map(|(a, _)| a == access_token).unwrap_or(false) {
            m.remove(refresh_token);
        }
    }

    /// Forget every Real-Debrid access token: the user signed out, or the service refused the sign-in. A token kept
    /// after that would still reach the account until it runs out.
    pub fn rd_forget(&self) {
        self.rd_forget_except("");
    }

    /// Forget the access tokens of every sign-in but `key` (the stored text now in use), so the one a new sign-in just
    /// got is kept.
    pub fn rd_forget_except(&self, key: &str) {
        let keep = realdebrid::OAuthKey::decode(key).map(|o| o.refresh_token);
        self.rd_access.lock().retain(|refresh, _| Some(refresh) == keep.as_ref());
        self.rd_mismatch.lock().clear();
    }

    #[cfg(test)]
    pub fn rd_tokens_held(&self) -> usize {
        self.rd_access.lock().len()
    }

    // ---- Offcloud's key ------------------------------------------------------------------------------------

    /// One Offcloud call. The key goes as a header; a 401 is tried once more with the old `?key=` form, and if that
    /// works this client keeps using it.
    async fn oc_call(&self, spec: RequestSpec, key: &Token) -> Result<HttpReply, DebridError> {
        if self.oc_query_key.load(Ordering::Relaxed) {
            return self.call(&offcloud::with_query_key(spec, key.expose())).await;
        }
        let r = self.call(&spec).await?;
        if r.status != 401 {
            return Ok(r);
        }
        let again = self.call(&offcloud::with_query_key(spec, key.expose())).await?;
        if again.status != 401 {
            self.oc_query_key.store(true, Ordering::Relaxed);
        }
        Ok(again)
    }

    /// The files of a finished Offcloud request, with their direct links. A single file has no folder to explore: its
    /// own link, from the request, is the file. `req` saves a history call when the caller already read it.
    async fn oc_files(&self, key: &Token, id: &str, req: Option<offcloud::Request>) -> Result<Vec<offcloud::OcFile>, DebridError> {
        let explored = self.oc_call(offcloud::explore(key.expose(), id), key).await.and_then(|x| offcloud::parse_explore(&x, id));
        match explored {
            Ok(f) if !f.is_empty() => Ok(f),
            Ok(_) | Err(DebridError { code: DebridCode::Unknown | DebridCode::Gone | DebridCode::Failed, .. }) => {
                let r = match req {
                    Some(r) => r,
                    None => {
                        let list = offcloud::parse_history(&self.oc_call(offcloud::history(key.expose()), key).await?)?;
                        offcloud::find_by_id(&list, id).cloned().ok_or_else(|| DebridError::new(Service::Offcloud, DebridCode::Gone, None, None))?
                    }
                };
                offcloud::single_file(&r).map(|f| vec![f]).ok_or_else(|| DebridError::unreadable(Service::Offcloud, None))
            }
            Err(e) => Err(e),
        }
    }

    /// One Real-Debrid call. An access token the service refuses is dropped and fetched again once: it may have run out
    /// early. A private token that is refused is the user's to fix.
    async fn rd<T>(
        &self,
        key: &Token,
        build: impl Fn(&str) -> RequestSpec,
        parse: impl Fn(&HttpReply) -> Result<T, DebridError>,
    ) -> Result<T, DebridError> {
        let bearer = self.rd_bearer(key).await?;
        match self.call(&build(&bearer)).await.and_then(|r| parse(&r)) {
            Err(e) if e.code == DebridCode::SignIn => match realdebrid::OAuthKey::decode(key.expose()) {
                Some(o) => {
                    self.rd_drop(&o.refresh_token, &bearer);
                    let bearer = self.rd_bearer(key).await?;
                    self.call(&build(&bearer)).await.and_then(|r| parse(&r))
                }
                None => Err(e),
            },
            other => other,
        }
    }

    /// Real-Debrid's cache check after an add: pick every file, then read the status. A cached torrent is
    /// `downloaded` at once. Right after the add Real-Debrid is often still reading the magnet (`magnet_conversion`),
    /// which says nothing either way, so the status is read again for a few seconds before deciding. A call that got
    /// no answer is tried again in the same way.
    async fn rd_probe(&self, key: &Token, id: &str) -> Result<realdebrid::Torrent, DebridError> {
        let mut tries = 0;
        let t = loop {
            match self.rd(key, |b| realdebrid::info(b, id), realdebrid::parse_info).await {
                Ok(t) if t.status == "magnet_conversion" && tries < RD_CONVERT_TRIES => {}
                Ok(t) => break t,
                Err(e) if e.code == DebridCode::Unavailable && e.retry_after.is_none() && tries < RD_CONVERT_TRIES => {}
                Err(e) => return Err(e),
            }
            tries += 1;
            tokio::time::sleep(rd_gap()).await;
        };
        if realdebrid::phase_of(&t.status) != realdebrid::Phase::NeedsSelection {
            return Ok(t);
        }
        self.rd(key, |b| realdebrid::select_all(b, id), realdebrid::parse_selected).await?;
        self.rd(key, |b| realdebrid::info(b, id), realdebrid::parse_info).await
    }

    // ---- sign-in and account ------------------------------------------------------------------------------

    pub async fn account(&self, svc: Service, key: &Token) -> Result<AccountInfo, DebridError> {
        match svc {
            Service::TorBox => torbox::parse_account(&self.call(&torbox::account(key.expose())).await?),
            Service::AllDebrid => alldebrid::parse_account(&self.call(&alldebrid::account(key.expose())).await?),
            Service::RealDebrid => self.rd(key, realdebrid::account, realdebrid::parse_account).await,
            Service::Offcloud => offcloud::parse_account(&self.oc_call(offcloud::account(key.expose()), key).await?),
        }
    }

    // ---- looking ------------------------------------------------------------------------------------------

    /// "Do you have it?" TorBox answers without adding anything. The others cannot (AllDebrid and Real-Debrid have no
    /// such call any more; Offcloud's is not documented well enough to trust): `Unknown`, and no call is made.
    pub async fn look(&self, svc: Service, key: &Token, hash: &str) -> Result<(Cached, Option<Vec<ServiceFile>>), DebridError> {
        match svc {
            Service::TorBox => torbox::parse_check_cached(&self.call(&torbox::check_cached(key.expose(), hash)).await?, hash),
            Service::AllDebrid | Service::RealDebrid | Service::Offcloud => Ok((Cached::Unknown, None)),
        }
    }

    /// Find a copy by hash in the account's list.
    pub async fn find_copy(&self, svc: Service, key: &Token, hash: &str) -> Result<Option<Copy>, DebridError> {
        match svc {
            Service::TorBox => {
                const PAGE: u32 = 1000;
                let mut offset = 0;
                loop {
                    let list = torbox::parse_torrent_list(&self.call(&torbox::my_list_page(key.expose(), offset, PAGE)).await?)?;
                    if let Some(t) = torbox::find_by_hash(&list, hash) {
                        return Ok(Some(Copy { id: t.id.to_string(), ready: t.ready, name: t.name.clone(), size: t.size }));
                    }
                    if (list.len() as u32) < PAGE || offset > 20 * PAGE {
                        return Ok(None);
                    }
                    offset += PAGE;
                }
            }
            Service::AllDebrid => {
                let list = alldebrid::parse_status_all(&self.call(&alldebrid::status_all(key.expose())).await?)?;
                Ok(alldebrid::find_by_hash(&list, hash).map(|m| Copy {
                    id: m.id.to_string(),
                    ready: matches!(m.phase, alldebrid::MagnetPhase::Ready),
                    name: m.name.clone(),
                    size: m.size,
                }))
            }
            Service::RealDebrid => {
                // The list is newest first, and a copy Maglev looks for was added moments or days ago: three pages of a
                // hundred cover that without walking an account of thousands at every lookup.
                const PAGE: u32 = 100;
                for page in 1..=3 {
                    let list = self.rd(key, |b| realdebrid::torrents_page(b, page, PAGE), realdebrid::parse_list).await?;
                    if let Some(t) = list.iter().find(|t| t.hash.eq_ignore_ascii_case(hash)) {
                        let ready = realdebrid::phase_of(&t.status) == realdebrid::Phase::Ready;
                        return Ok(Some(Copy { id: t.id.clone(), ready, name: t.name.clone(), size: t.size }));
                    }
                    if (list.len() as u32) < PAGE {
                        break;
                    }
                }
                Ok(None)
            }
            Service::Offcloud => {
                let list = offcloud::parse_history(&self.oc_call(offcloud::history(key.expose()), key).await?)?;
                Ok(offcloud::find_by_hash(&list, hash).map(|r| Copy {
                    id: r.id.clone(),
                    ready: offcloud::phase_of(&r.status) == offcloud::Phase::Ready,
                    name: r.name.clone(),
                    size: 0,
                }))
            }
        }
    }

    // ---- adding -------------------------------------------------------------------------------------------

    /// Send the add. `only_if_cached` is TorBox's `add_only_if_cached`, so a lookup never takes an active slot.
    /// `DUPLICATE_ITEM` (the torrent is already there) is answered by finding it, never as an error.
    pub async fn add(&self, svc: Service, key: &Token, source: &Source, hash: &str, only_if_cached: bool) -> Result<AddOutcome, DebridError> {
        match svc {
            Service::TorBox => {
                let src = match source {
                    Source::Magnet(m) => torbox::AddSource::Magnet(m),
                    Source::File { name, bytes } => torbox::AddSource::TorrentFile { file_name: name, bytes },
                };
                let reply = self.call(&torbox::create_torrent(key.expose(), src, only_if_cached)).await;
                match reply.and_then(|r| torbox::parse_created(&r)) {
                    Ok(c) => match c.torrent_id {
                        Some(id) => Ok(AddOutcome::Added(Copy { id: id.to_string(), ready: false, name: String::new(), size: 0 })),
                        // TorBox queued it: the id shows up in the list later, so treat the answer as lost.
                        None => Err(DebridError::unreachable(svc)),
                    },
                    Err(e) if e.code == DebridCode::NotCached => Ok(AddOutcome::NotCached),
                    Err(e) if e.code == DebridCode::AlreadyOnService => match self.find_copy(svc, key, hash).await? {
                        Some(c) => Ok(AddOutcome::Existing(c)),
                        None => Err(DebridError::unreadable(svc, e.http_status)),
                    },
                    Err(e) => Err(e),
                }
            }
            Service::AllDebrid => {
                // The ids on the account before the upload: AllDebrid answers an upload of a magnet it already holds
                // with that magnet's id, and its list may not show hashes, so the id is what proves the copy was there.
                let before: Vec<i64> = alldebrid::parse_status_all(&self.call(&alldebrid::status_all(key.expose())).await?)?
                    .iter()
                    .map(|m| m.id)
                    .collect();
                let spec = match source {
                    Source::Magnet(m) => alldebrid::upload_magnet(key.expose(), m),
                    Source::File { name, bytes } => alldebrid::upload_torrent_file(key.expose(), name, bytes),
                };
                let up = alldebrid::parse_upload(&self.call(&spec).await?)?;
                let copy = Copy { id: up.id.to_string(), ready: up.ready, name: up.name, size: up.size };
                Ok(if before.contains(&up.id) { AddOutcome::Existing(copy) } else { AddOutcome::Added(copy) })
            }
            Service::RealDebrid => {
                let added = self
                    .rd(
                        key,
                        |b| match source {
                            Source::Magnet(m) => realdebrid::add_magnet(b, m),
                            Source::File { bytes, .. } => realdebrid::add_torrent(b, bytes),
                        },
                        realdebrid::parse_added,
                    )
                    .await;
                let id = match added {
                    Ok(id) => id,
                    Err(e) if e.code == DebridCode::AlreadyOnService => {
                        return match self.find_copy(svc, key, hash).await? {
                            Some(c) => Ok(AddOutcome::Existing(c)),
                            None => Err(DebridError::unreadable(svc, e.http_status)),
                        };
                    }
                    Err(e) => return Err(e),
                };
                // The add is made, so the copy exists from here on and an error must not lose its id.
                match self.rd_probe(key, &id).await {
                    Ok(t) => {
                        let ready = realdebrid::phase_of(&t.status) == realdebrid::Phase::Ready;
                        Ok(AddOutcome::Added(Copy { id, ready, name: t.name, size: t.size }))
                    }
                    // A definite no (too big for the plan, a full account, a torrent it won't take): the copy is no use,
                    // so it comes off before the refusal is reported. Left there, every "Try again" would add another.
                    Err(e) if e.refuses_add() => {
                        let _ = self.rd(key, |b| realdebrid::delete(b, &id), realdebrid::parse_ok).await;
                        Err(e)
                    }
                    // Anything else (no answer, a rejected token): the job keeps the copy's id and carries on from it.
                    Err(_) => Ok(AddOutcome::Added(Copy { id, ready: false, name: String::new(), size: 0 })),
                }
            }
            Service::Offcloud => {
                let magnet = match source {
                    Source::Magnet(m) => m.clone(),
                    Source::File { bytes, .. } => offcloud::magnet_for_torrent(hash, bytes)?,
                };
                // Offcloud may answer a repeat add with the request it already has, so the ids before the add tell a new
                // copy from one the user had.
                let before: Vec<String> =
                    offcloud::parse_history(&self.oc_call(offcloud::history(key.expose()), key).await?)?.into_iter().map(|r| r.id).collect();
                let r = offcloud::parse_added(&self.oc_call(offcloud::add(key.expose(), &magnet), key).await?)?;
                let copy = Copy { id: r.id.clone(), ready: offcloud::phase_of(&r.status) == offcloud::Phase::Ready, name: r.name, size: 0 };
                Ok(if before.contains(&r.id) { AddOutcome::Existing(copy) } else { AddOutcome::Added(copy) })
            }
        }
    }

    // ---- status and files ---------------------------------------------------------------------------------

    pub async fn status(&self, svc: Service, key: &Token, id: &str) -> Result<Status, DebridError> {
        let bad_id = || DebridError::new(svc, DebridCode::Gone, None, None);
        match svc {
            Service::TorBox => {
                let n: i64 = id.parse().map_err(|_| bad_id())?;
                let t = torbox::parse_torrent_one(&self.call(&torbox::my_list_one(key.expose(), n)).await?)?;
                if t.ready {
                    let files = t
                        .files
                        .iter()
                        .map(|f| ServiceFile { id: f.id.to_string(), path: f.path.clone(), size: f.size })
                        .collect();
                    return Ok(Status::Ready { files, name: t.name, size: t.size, held_back: t.held_back });
                }
                let s = t.state.to_ascii_lowercase();
                if s.contains("error") || s.contains("failed") {
                    return Ok(Status::Failed(DebridCode::Failed));
                }
                Ok(Status::Working { progress: t.progress, no_peers: s.contains("stalled") && t.seeds == 0, name: t.name, size: t.size })
            }
            Service::AllDebrid => {
                let n: i64 = id.parse().map_err(|_| bad_id())?;
                let m = alldebrid::parse_status_one(&self.call(&alldebrid::status_one(key.expose(), n)).await?)?;
                match m.phase {
                    alldebrid::MagnetPhase::Failed(c) => Ok(Status::Failed(c)),
                    alldebrid::MagnetPhase::Working => Ok(Status::Working {
                        progress: m.progress,
                        no_peers: m.status_code <= 1 && m.seeders == 0,
                        name: m.name,
                        size: m.size,
                    }),
                    alldebrid::MagnetPhase::Ready => {
                        let f = alldebrid::parse_files(&self.call(&alldebrid::magnet_files(key.expose(), n)).await?)?;
                        if f.missing_links > 0 && f.files.is_empty() {
                            return Ok(Status::Working { progress: m.progress, no_peers: false, name: m.name, size: m.size });
                        }
                        Ok(Status::Ready { files: f.files, name: m.name, size: m.size, held_back: f.missing_links })
                    }
                }
            }
            Service::RealDebrid => {
                let t = self.rd(key, |b| realdebrid::info(b, id), realdebrid::parse_info).await?;
                let working = |t: realdebrid::Torrent| Status::Working { progress: t.progress, no_peers: false, name: t.name, size: t.size };
                match realdebrid::phase_of(&t.status) {
                    realdebrid::Phase::Failed(c) => Ok(Status::Failed(c)),
                    realdebrid::Phase::NeedsSelection => Ok(Status::NeedsSelection { name: t.name, size: t.size }),
                    realdebrid::Phase::Working => Ok(Status::Working {
                        progress: t.progress,
                        no_peers: t.status == "downloading" && t.seeders == Some(0),
                        name: t.name,
                        size: t.size,
                    }),
                    realdebrid::Phase::Ready => match realdebrid::ready_files(&t) {
                        realdebrid::ReadyFiles::Files(files) if files.is_empty() => Ok(working(t)),
                        realdebrid::ReadyFiles::Files(files) => {
                            self.rd_mismatch.lock().remove(id);
                            Ok(Status::Ready { files, name: t.name, size: t.size, held_back: 0 })
                        }
                        realdebrid::ReadyFiles::Archive { link } => {
                            self.rd_mismatch.lock().remove(id);
                            // The archive's own name and size: the torrent's would claim the size of the files inside.
                            let (path, size) = match self.rd(key, |b| realdebrid::unrestrict(b, &link), realdebrid::parse_unrestrict).await {
                                Ok(u) if !u.filename.is_empty() => (u.filename, u.filesize),
                                Ok(u) => (realdebrid::archive_name(&t.name), u.filesize),
                                Err(e) if matches!(e.code, DebridCode::SignIn | DebridCode::Unavailable) => return Err(e),
                                Err(_) => (realdebrid::archive_name(&t.name), 0),
                            };
                            Ok(Status::Ready { files: vec![ServiceFile { id: link, path, size }], name: t.name, size, held_back: 0 })
                        }
                        realdebrid::ReadyFiles::Mismatch => {
                            let seen = {
                                let mut m = self.rd_mismatch.lock();
                                let n = m.entry(id.to_string()).or_insert(0);
                                *n += 1;
                                *n
                            };
                            if seen < RD_MISMATCH_POLLS {
                                return Ok(working(t));
                            }
                            self.rd_mismatch.lock().remove(id);
                            Ok(Status::Failed(DebridCode::Failed))
                        }
                    },
                }
            }
            Service::Offcloud => {
                let list = offcloud::parse_history(&self.oc_call(offcloud::history(key.expose()), key).await?)?;
                let r = offcloud::find_by_id(&list, id).cloned().ok_or_else(bad_id)?;
                match offcloud::phase_of(&r.status) {
                    offcloud::Phase::Failed => Ok(Status::Failed(DebridCode::Failed)),
                    offcloud::Phase::Working => Ok(Status::Working { progress: None, no_peers: false, name: r.name, size: 0 }),
                    offcloud::Phase::Ready => {
                        let name = r.name.clone();
                        let files = self.oc_files(key, id, Some(r)).await?.iter().map(offcloud::OcFile::to_service_file).collect();
                        Ok(Status::Ready { files, name, size: 0, held_back: 0 })
                    }
                }
            }
        }
    }

    /// Real-Debrid: pick every file of a copy Maglev added, so it starts. The other services need no pick.
    pub async fn select_all(&self, svc: Service, key: &Token, id: &str) -> Result<(), DebridError> {
        match svc {
            Service::RealDebrid => self.rd(key, |b| realdebrid::select_all(b, id), realdebrid::parse_selected).await,
            _ => Ok(()),
        }
    }

    // ---- links and removal --------------------------------------------------------------------------------

    pub async fn link(&self, svc: Service, key: &Token, copy_id: &str, file: &ServiceFile) -> Result<Link, DebridError> {
        match svc {
            Service::TorBox => {
                let (t, f): (i64, i64) = match (copy_id.parse(), file.id.parse()) {
                    (Ok(t), Ok(f)) => (t, f),
                    _ => return Err(DebridError::new(svc, DebridCode::Gone, None, None)),
                };
                let r = self.call(&torbox::request_download(key.expose(), t, f)).await?;
                Ok(Link::Url(torbox::parse_download_link(&r)?))
            }
            Service::AllDebrid => match alldebrid::parse_unlock(&self.call(&alldebrid::unlock(key.expose(), &file.id)).await?)? {
                alldebrid::Unlocked::Link(u) => Ok(Link::Url(u)),
                alldebrid::Unlocked::Delayed(d) => Ok(Link::Delayed(d)),
            },
            Service::RealDebrid => {
                Ok(Link::Url(self.rd(key, |b| realdebrid::unrestrict(b, &file.id), realdebrid::parse_unrestrict).await?.download))
            }
            // Offcloud's file list holds the direct links. The job keeps only the file's path, so the list is read
            // again here and the link is never older than this call.
            Service::Offcloud => self
                .oc_files(key, copy_id, None)
                .await?
                .into_iter()
                .find(|f| f.path == file.id)
                .map(|f| Link::Url(f.url))
                .ok_or_else(|| DebridError::new(svc, DebridCode::Gone, None, None)),
        }
    }

    /// AllDebrid only: has the delayed link arrived?
    pub async fn link_delayed(&self, key: &Token, delayed_id: &str) -> Result<Option<String>, DebridError> {
        match alldebrid::parse_delayed(&self.call(&alldebrid::delayed(key.expose(), delayed_id)).await?)? {
            alldebrid::DelayedState::Working => Ok(None),
            alldebrid::DelayedState::Link(u) => Ok(Some(u)),
            alldebrid::DelayedState::Failed => Err(DebridError::new(Service::AllDebrid, DebridCode::Failed, None, None)),
        }
    }

    /// Take the copy off the account. A copy that is already gone counts as removed.
    pub async fn remove(&self, svc: Service, key: &Token, copy_id: &str) -> Result<(), DebridError> {
        let num = || copy_id.parse::<i64>().map_err(|_| DebridError::new(svc, DebridCode::Gone, None, None));
        let r = match svc {
            Service::TorBox => {
                let n = num()?;
                self.call(&torbox::delete_torrent(key.expose(), n)).await.and_then(|r| torbox::parse_ok(&r))
            }
            Service::AllDebrid => {
                let n = num()?;
                self.call(&alldebrid::delete_magnet(key.expose(), n)).await.and_then(|r| alldebrid::parse_ok(&r))
            }
            Service::RealDebrid => self.rd(key, |b| realdebrid::delete(b, copy_id), realdebrid::parse_ok).await,
            Service::Offcloud => self.oc_call(offcloud::remove(key.expose(), copy_id), key).await.and_then(|r| offcloud::parse_ok(&r)),
        };
        match r {
            Err(e) if e.code == DebridCode::Gone => Ok(()),
            other => other,
        }
    }
}

#[cfg(test)]
pub mod fake {
    //! A transport that answers from a script of JSON fixtures, in order of the endpoint label.
    use super::*;
    use std::collections::VecDeque;

    #[derive(Default)]
    pub struct Fake {
        pub script: Mutex<HashMap<&'static str, VecDeque<Result<HttpReply, DebridError>>>>,
        pub log: Mutex<Vec<&'static str>>,
        /// Whether each call carried its key in the URL, in call order.
        pub key_in_url: Mutex<Vec<bool>>,
        /// Run while a call to this endpoint is on the wire, after the caller let go of the turn: something the user
        /// does while the service has not answered yet.
        pub during: Mutex<HashMap<&'static str, Box<dyn Fn() + Send + Sync>>>,
    }

    impl Fake {
        pub fn on(&self, endpoint: &'static str, body: &str) {
            self.script.lock().entry(endpoint).or_default().push_back(Ok(HttpReply { status: 200, retry_after: None, body: body.to_string() }));
        }
        pub fn fail(&self, endpoint: &'static str, e: DebridError) {
            self.script.lock().entry(endpoint).or_default().push_back(Err(e));
        }
        pub fn count(&self, endpoint: &str) -> usize {
            self.log.lock().iter().filter(|e| **e == endpoint).count()
        }
    }

    impl Transport for Fake {
        fn send<'a>(&'a self, spec: &'a RequestSpec) -> BoxFut<'a, Result<HttpReply, DebridError>> {
            self.log.lock().push(spec.endpoint);
            self.key_in_url.lock().push(spec.query.iter().any(|(k, _)| k == "key"));
            let next = self.script.lock().get_mut(spec.endpoint).and_then(|q| q.pop_front());
            Box::pin(async move {
                // Hand the turn to other tasks, as a real network call would, so calls made at the same time overlap.
                tokio::task::yield_now().await;
                if let Some(f) = self.during.lock().get(spec.endpoint) {
                    f();
                }
                next.unwrap_or_else(|| Err(DebridError::unreachable(spec.service)))
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::Fake;
    use super::*;

    fn reply(status: u16, body: &str) -> Result<HttpReply, DebridError> {
        Ok(HttpReply { status, retry_after: None, body: body.to_string() })
    }

    // The key goes as a header. A server that refuses the header gets `?key=` once, and the client keeps that form.
    #[tokio::test]
    async fn offcloud_falls_back_to_the_query_key_once_and_remembers() {
        let net = Arc::new(Fake::default());
        let c = Client::new(net.clone());
        let key = Token::new("KEY-FIXTURE");
        net.script.lock().entry("offcloud.account").or_default().extend([
            reply(401, r#"{"error":"NOAUTH"}"#),
            reply(200, r#"{"user_id":"u1","is_premium":true}"#),
            reply(200, r#"{"user_id":"u1","is_premium":true}"#),
        ]);
        assert_eq!(c.account(Service::Offcloud, &key).await.unwrap().account_id, "u1");
        assert_eq!(c.account(Service::Offcloud, &key).await.unwrap().account_id, "u1");
        assert_eq!(*net.key_in_url.lock(), vec![false, true, true]);

        // A key both forms refuse is a bad key, and the header stays the way in.
        let net = Arc::new(Fake::default());
        let c = Client::new(net.clone());
        net.script.lock().entry("offcloud.account").or_default().extend([reply(401, ""), reply(401, ""), reply(401, "")]);
        assert_eq!(c.account(Service::Offcloud, &key).await.unwrap_err().code, DebridCode::SignIn);
        let _ = c.account(Service::Offcloud, &key).await;
        assert_eq!(net.key_in_url.lock()[..3], [false, true, false]);
    }

    // Two calls that both need a fresh Real-Debrid token share one refresh.
    #[tokio::test]
    async fn realdebrid_refreshes_once_for_calls_at_the_same_time() {
        let net = Arc::new(Fake::default());
        let c = Client::new(net.clone());
        let key = Token::new("rdoauth1:CID:SECRET:REFRESH");
        net.on("realdebrid.token", r#"{"access_token":"ACCESS","expires_in":3600,"refresh_token":"REFRESH"}"#);
        net.on("realdebrid.user", r#"{"id":1,"username":"a","type":"premium"}"#);
        net.on("realdebrid.user", r#"{"id":1,"username":"a","type":"premium"}"#);
        let (a, b) = tokio::join!(c.account(Service::RealDebrid, &key), c.account(Service::RealDebrid, &key));
        assert!(a.is_ok() && b.is_ok());
        assert_eq!(net.count("realdebrid.token"), 1);
        assert_eq!(c.rd_tokens_held(), 1);
        c.rd_forget();
        assert_eq!(c.rd_tokens_held(), 0);
    }

    // A torrent Real-Debrid is still reading is asked about again, so a cached one is not taken for missing.
    #[tokio::test]
    async fn realdebrid_add_waits_out_magnet_conversion() {
        let net = Arc::new(Fake::default());
        let c = Client::new(net.clone());
        let key = Token::new("PRIVATE");
        net.script.lock().entry("realdebrid.add_magnet").or_default().push_back(reply(201, r#"{"id":"RDID1"}"#));
        net.on("realdebrid.info", r#"{"id":"RDID1","status":"magnet_conversion","files":[],"links":[]}"#);
        net.on("realdebrid.info", r#"{"id":"RDID1","status":"magnet_conversion","files":[],"links":[]}"#);
        net.on("realdebrid.info", r#"{"id":"RDID1","filename":"m","status":"waiting_files_selection","files":[{"id":1,"path":"/m.mkv","bytes":5,"selected":0}],"links":[]}"#);
        net.script.lock().entry("realdebrid.select_files").or_default().push_back(reply(204, ""));
        net.on("realdebrid.info", r#"{"id":"RDID1","filename":"m","bytes":5,"status":"downloaded","files":[{"id":1,"path":"/m.mkv","bytes":5,"selected":1}],"links":["https://real-debrid.com/d/A"]}"#);
        let out = c.add(Service::RealDebrid, &key, &Source::Magnet("magnet:?xt=urn:btih:abc".into()), "abc", false).await.unwrap();
        assert_eq!(out, AddOutcome::Added(Copy { id: "RDID1".into(), ready: true, name: "m".into(), size: 5 }));
        assert_eq!(net.count("realdebrid.info"), 4);
    }
}
