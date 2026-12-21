//! The engine's side of the debrid jobs: the `Host` the job store calls, and the engine methods the JNI exports reach.
//!
//! Kept out of `engine.rs` so that file does not grow further. Every method here is a thin step: it validates input,
//! calls one function of `DebridJobs` or `SignIn`, and shapes the answer as JSON.

use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{json, Value};

use super::client::BoxFut;
use super::errors::{DebridCode, DebridError};
use super::jobs::{engine_error, now_ms, AddOptions, ChildState, DebridJobs, Host};
use super::signin::{plan_name, Polled};
use super::tokens::Token;
use super::{AccountInfo, Cached, Service};
use crate::engine::MaglevEngine;
use crate::error::{EngineError, ErrorCode};
use crate::http_dl::machine::{DlError, State};
use crate::http_dl::Downloads;

/// Parts per link download for a debrid file. TorBox advises at most 4 connections; AllDebrid uses 4 until a phone
/// test shows more is fine.
const PARTS: u32 = 4;

pub struct EngineHost {
    pub downloads: Arc<Downloads>,
    pub engine: OnceLock<Weak<MaglevEngine>>,
}

impl EngineHost {
    pub fn new(downloads: Arc<Downloads>) -> EngineHost {
        EngineHost { downloads, engine: OnceLock::new() }
    }
}

impl Host for EngineHost {
    fn start_child(&self, url: &str, job_id: &str, file_key: &str, name: &str, folder: &str, service: &str) -> Result<String, EngineError> {
        let opts = json!({
            "name": name,
            "folder": folder,
            "segments": PARTS,
            "secret_link": true,
            "debrid_job_id": job_id,
            "file_key": file_key,
            // Named now, so a job forgotten before the download finishes still counts under its service.
            "stats": { "via": "debrid", "site": service },
        });
        self.downloads.add(url, &opts.to_string()).map(|a| a.id)
    }

    fn refresh_child<'a>(&'a self, download_id: &'a str, url: &'a str) -> BoxFut<'a, Result<(), EngineError>> {
        Box::pin(async move { self.downloads.refresh_url(download_id, url, "{}").await })
    }

    fn child_state(&self, id: &str) -> ChildState {
        match self.downloads.child_state(id) {
            None | Some(State::Gone) => ChildState::Gone,
            Some(State::Finished) => ChildState::Finished,
            Some(State::NeedsLink) => ChildState::NeedsLink,
            // An error is not "running": a dead link needs a fresh one, a network error one more try, and the rest
            // (disk, folder, a file that changed) ends the job with the reason.
            Some(State::Error(e)) => match e {
                DlError::HttpStatus => ChildState::LinkDead,
                DlError::Network | DlError::Stalled => ChildState::Retryable,
                other => ChildState::Broken(other.as_str()),
            },
            Some(_) => ChildState::Running,
        }
    }

    fn children_of(&self, job_id: &str) -> Vec<(String, String)> {
        self.downloads.children_of_job(job_id)
    }

    fn retry_child(&self, download_id: &str) {
        let _ = self.downloads.retry(download_id);
    }

    fn expire_child(&self, download_id: &str) -> bool {
        self.downloads.expire_link(download_id)
    }

    fn remove_child(&self, download_id: &str, delete_files: bool) {
        let _ = self.downloads.remove(download_id, delete_files);
    }

    fn hold_child(&self, download_id: &str) {
        let _ = self.downloads.pause(download_id);
    }

    fn release_children(&self, keep: &dyn Fn(&str) -> bool) {
        self.downloads.release_debrid_children(keep);
    }

    fn add_torrent(&self, source: &str, folder: &str) -> Result<String, EngineError> {
        let engine = self.engine.get().and_then(Weak::upgrade).ok_or_else(EngineError::not_initialized)?;
        let opts = json!({ "output_folder": folder }).to_string();
        engine.add_torrent_unchecked(source, &opts).map(|r| r.id)
    }
}

/// `add_torrent` guard: a magnet whose hash a debrid job that is not over already fetches is a duplicate.
pub(crate) fn refuse_if_debrid_owns(debrid: &DebridJobs, source: &str) -> Result<(), EngineError> {
    if let Ok(crate::source::Source::Magnet(m)) = crate::source::parse_source(source) {
        if debrid.has_hash(&m.info_hash) {
            return Err(EngineError::duplicate_in_debrid(m.info_hash.to_ascii_lowercase()));
        }
    }
    Ok(())
}

/// `debrid_add` guard: a magnet already in Maglev's own engine is not sent to a service as well.
pub(crate) fn refuse_if_in_maglev(source: &str, is_known: impl Fn(&str) -> bool) -> Result<(), EngineError> {
    if let Ok(crate::source::Source::Magnet(m)) = crate::source::parse_source(source) {
        let id = m.info_hash.to_ascii_lowercase();
        if is_known(&id) {
            return Err(EngineError::duplicate_in_maglev(id));
        }
    }
    Ok(())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct AddArgs {
    service: String,
    only_files: Option<Vec<String>>,
    folder: Option<String>,
    approved: bool,
}

fn service_of(s: &str) -> Result<Service, EngineError> {
    Service::parse(s).ok_or_else(|| EngineError::new(ErrorCode::InvalidArgument, "Unknown debrid service"))
}

fn account_json(a: &AccountInfo) -> Value {
    json!({
        "account_id": a.account_id,
        "name": a.name,
        "plan": plan_name(a.plan),
        "premium_until": a.premium_until,
        "is_trial": a.is_trial,
    })
}

impl MaglevEngine {
    fn debrid_call<T>(&self, secs: u64, fut: impl std::future::Future<Output = Result<T, DebridError>>) -> Result<T, EngineError> {
        self.run(Duration::from_secs(secs), fut)?.map_err(|e| engine_error(&e))
    }

    pub fn debrid_jobs(&self) -> &Arc<DebridJobs> {
        &self.debrid
    }

    /// `nativeSetDebridToken` once the engine runs: the key and the service's jobs change in one locked call.
    pub fn debrid_set_token(&self, svc: Service, key: &str) {
        self.debrid.set_token(svc, key);
    }

    pub fn debrid_add(&self, source: &str, options_json: &str) -> Result<Value, EngineError> {
        let a: AddArgs = serde_json::from_str(options_json).map_err(|_| EngineError::new(ErrorCode::InvalidArgument, "Those options aren't valid"))?;
        let svc = service_of(&a.service)?;
        refuse_if_in_maglev(source, |id| Self::parse_id(id).map(|(_, h)| self.is_known(id, h)).unwrap_or(false))?;
        let id = self.debrid.add(
            source,
            svc,
            AddOptions { only_files: a.only_files, folder: a.folder, approved: a.approved },
            now_ms() / 1000,
        )?;
        Ok(json!({ "job_id": id }))
    }

    /// `magnet` answers `{ magnet }`, which is the only place a hash leaves Rust for the screen; the others answer `{}`.
    pub fn debrid_job_action(&self, id: &str, action: &str) -> Result<Value, EngineError> {
        match action {
            "fetch" => self.debrid.approve(id)?,
            "retry" => self.debrid.retry(id)?,
            "cancel" => self.debrid.cancel(id)?,
            "resend" => self.debrid.resend(id)?,
            "forget" => self.debrid.forget(id)?,
            "magnet" => return Ok(json!({ "magnet": self.debrid.magnet(id)? })),
            _ => return Err(EngineError::new(ErrorCode::InvalidArgument, "Unknown action")),
        }
        Ok(json!({}))
    }

    /// `files_json` is `"all"` or a list of file keys.
    pub fn debrid_choose_files(&self, id: &str, files_json: &str) -> Result<(), EngineError> {
        let keys = match serde_json::from_str::<Value>(files_json) {
            Ok(Value::String(s)) if s == "all" => None,
            Ok(Value::Array(a)) => Some(a.into_iter().filter_map(|v| v.as_str().map(str::to_string)).collect()),
            _ => return Err(EngineError::new(ErrorCode::InvalidArgument, "Those files aren't valid")),
        };
        self.debrid.choose_files(id, keys)
    }

    pub fn debrid_to_torrent(&self, id: &str) -> Result<Value, EngineError> {
        Ok(json!({ "torrent_id": self.debrid.hand_to_torrent(id)? }))
    }

    pub fn debrid_refresh_link(&self, id: &str) -> Result<(), EngineError> {
        self.run(Duration::from_secs(60), self.debrid.refresh_link(id, now_ms()))?
    }

    /// "Does the service have it?" with no add. Only TorBox can say without adding; the others answer `unknown` with no call.
    pub fn debrid_check(&self, service: &str, source: &str) -> Result<Value, EngineError> {
        let svc = service_of(service)?;
        let tok = self.debrid_token(svc)?;
        let hash = match crate::source::parse_source(source)? {
            crate::source::Source::Magnet(m) => m.info_hash,
            _ => return Ok(json!({ "cached": "unknown", "files": Value::Null })),
        };
        let looked = self.run(Duration::from_secs(40), self.debrid.client().look(svc, &tok, &hash))?;
        let (cached, files) = match looked {
            Ok(v) => v,
            Err(e) => {
                // A revoked key seen here flips the jobs and the bad mark, like it does at the account call.
                if e.code == DebridCode::SignIn {
                    self.debrid.on_error("", e.clone(), now_ms(), Some(&tok));
                }
                return Err(engine_error(&e));
            }
        };
        let cached = match cached {
            Cached::Yes => "yes",
            Cached::No => "no",
            Cached::Unknown => "unknown",
        };
        let files = files.map(|f| f.into_iter().map(|f| json!({ "path": f.path, "size": f.size })).collect::<Vec<_>>());
        Ok(json!({ "cached": cached, "files": files }))
    }

    fn debrid_token(&self, svc: Service) -> Result<Token, EngineError> {
        super::tokens::TOKENS
            .get(svc)
            .ok_or_else(|| engine_error(&DebridError::new(svc, DebridCode::SignIn, None, None)))
    }

    // ---- sign-in (Kotlin only) -------------------------------------------------------------------------------

    pub fn debrid_signin_start(&self, service: &str) -> Result<Value, EngineError> {
        let svc = service_of(service)?;
        let s = self.debrid_call(40, self.debrid_signin.start(svc))?;
        Ok(json!({
            "user_code": s.user_code,
            "verify_url": s.verify_url,
            "expires_in_sec": s.expires_in_sec,
            "interval_sec": s.interval_sec,
        }))
    }

    /// The only answer that holds a key. Kotlin saves it and never forwards it.
    pub fn debrid_signin_poll(&self, service: &str) -> Result<Value, EngineError> {
        let svc = service_of(service)?;
        Ok(match self.debrid_call(40, self.debrid_signin.poll(svc))? {
            Polled::Waiting => json!({ "state": "waiting" }),
            Polled::Expired => json!({ "state": "expired" }),
            Polled::Connected { key, account } => {
                self.debrid.note_account(svc, &account.account_id);
                // Filed under the new key: it applies once the app saves that key, and never to the one held now.
                self.debrid.note_plan(svc, &key, account.plan);
                let mut v = account_json(&account);
                v["state"] = json!("connected");
                v["key"] = json!(key);
                v
            }
        })
    }

    pub fn debrid_signin_cancel(&self, service: &str) -> Result<(), EngineError> {
        self.debrid_signin.cancel(service_of(service)?);
        Ok(())
    }

    /// A pasted key. Not saved here; the answer holds no key.
    pub fn debrid_check_key(&self, service: &str, key: &str) -> Result<Value, EngineError> {
        let svc = service_of(service)?;
        let a = self.debrid_call(40, self.debrid_signin.check_key(svc, key))?;
        // The key is saved right after by the app; the plan it reported is what the next add is judged by, and only
        // while that key is the one held.
        self.debrid.note_plan(svc, key, a.plan);
        Ok(account_json(&a))
    }

    /// The saved key's account, for the Settings page.
    pub fn debrid_account(&self, service: &str) -> Result<Value, EngineError> {
        let svc = service_of(service)?;
        let tok = self.debrid_token(svc)?;
        match self.run(Duration::from_secs(40), self.debrid.client().account(svc, &tok))? {
            Ok(a) => {
                self.debrid.note_account_for(svc, &tok, &a.account_id);
                // Filed under the key the call used: a reply that comes back after a new sign-in can't set the new
                // account's plan.
                self.debrid.note_plan(svc, tok.expose(), a.plan);
                Ok(account_json(&a))
            }
            Err(e) => {
                if e.code == DebridCode::SignIn {
                    self.debrid.on_error("", e.clone(), now_ms(), Some(&tok));
                }
                Err(engine_error(&e))
            }
        }
    }
}
