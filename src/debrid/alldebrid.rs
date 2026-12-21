//! AllDebrid: request builders and answer parsers, all pure. `http::send` runs the requests.
//!
//! Read in AllDebrid's own reference, https://docs.alldebrid.com/ : envelope `{status, data}` or
//! `{status:"error", error:{code, message}}` (also on HTTP 200, since AllDebrid dropped 400 and 401);
//! `Authorization: Bearer <apikey>`; 12 calls a second and 600 a minute; endpoints `v4.1/pin/get`, `v4/pin/check`,
//! `v4/user`, `v4/magnet/upload`, `v4/magnet/upload/file` (multipart `files[]`), `v4.1/magnet/status`,
//! `v4/magnet/files`, `v4/magnet/delete`, `v4/link/unlock`, `v4/link/delayed`. `agent` is no longer required, but
//! Maglev still sends `agent=Maglev` so AllDebrid can tell which app called.
//!
//! Not in the reference, so parsed leniently and still to be proved on a real account: whether `magnet/status` lists
//! a `hash`, whether a status asked for by `id` is a list or one object, what `magnet/upload` answers for a magnet
//! already on the account, link life and Range support.

use serde_json::Value;

use super::errors::{code_from_status, DebridCode, DebridError};
use super::http::{Body, HttpReply, Method, MultipartBuilder, RequestSpec, UPLOAD_TIMEOUT};
use super::{AccountInfo, Plan, Service, ServiceFile};

pub const BASE_V4: &str = "https://api.alldebrid.com/v4";
pub const BASE_V41: &str = "https://api.alldebrid.com/v4.1";
const S: Service = Service::AllDebrid;
const AGENT: &str = "Maglev";
const BOUNDARY: &str = "----MaglevAllDebridBoundary3b8e61d0f7a2";

fn form(pairs: &[(&str, &str)]) -> Body {
    Body::Form(pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect())
}

// ---- request builders ------------------------------------------------------------------------------------------

pub fn pin_get() -> RequestSpec {
    RequestSpec::new(S, "alldebrid.pin_get", Method::Get, format!("{BASE_V41}/pin/get")).query("agent", AGENT)
}

/// `check` and `pin` come from `pin_get`. Both stay in Rust; `check` is a secret until the PIN is approved.
pub fn pin_check(check: &str, pin: &str) -> RequestSpec {
    RequestSpec::new(S, "alldebrid.pin_check", Method::Post, format!("{BASE_V4}/pin/check"))
        .body(form(&[("agent", AGENT), ("check", check), ("pin", pin)]))
}

pub fn account(key: &str) -> RequestSpec {
    RequestSpec::new(S, "alldebrid.user", Method::Get, format!("{BASE_V4}/user")).query("agent", AGENT).bearer(key)
}

pub fn upload_magnet(key: &str, magnet: &str) -> RequestSpec {
    RequestSpec::new(S, "alldebrid.magnet_upload", Method::Post, format!("{BASE_V4}/magnet/upload"))
        .bearer(key)
        .body(form(&[("agent", AGENT), ("magnets[]", magnet)]))
}

pub fn upload_torrent_file(key: &str, file_name: &str, bytes: &[u8]) -> RequestSpec {
    let body = MultipartBuilder::new(BOUNDARY)
        .text("agent", AGENT)
        .file("files[]", file_name, "application/x-bittorrent", bytes)
        .finish();
    RequestSpec::new(S, "alldebrid.magnet_upload_file", Method::Post, format!("{BASE_V4}/magnet/upload/file"))
        .bearer(key)
        .body(body)
        .timeout(UPLOAD_TIMEOUT)
}

/// One magnet's status.
pub fn status_one(key: &str, magnet_id: i64) -> RequestSpec {
    RequestSpec::new(S, "alldebrid.magnet_status", Method::Post, format!("{BASE_V41}/magnet/status"))
        .bearer(key)
        .body(form(&[("agent", AGENT), ("id", &magnet_id.to_string())]))
}

/// Every magnet on the account, to find a copy by hash.
pub fn status_all(key: &str) -> RequestSpec {
    RequestSpec::new(S, "alldebrid.magnet_status", Method::Post, format!("{BASE_V41}/magnet/status"))
        .bearer(key)
        .body(form(&[("agent", AGENT)]))
}

pub fn magnet_files(key: &str, magnet_id: i64) -> RequestSpec {
    RequestSpec::new(S, "alldebrid.magnet_files", Method::Post, format!("{BASE_V4}/magnet/files"))
        .bearer(key)
        .body(form(&[("agent", AGENT), ("id[]", &magnet_id.to_string())]))
}

pub fn delete_magnet(key: &str, magnet_id: i64) -> RequestSpec {
    RequestSpec::new(S, "alldebrid.magnet_delete", Method::Post, format!("{BASE_V4}/magnet/delete"))
        .bearer(key)
        .body(form(&[("agent", AGENT), ("id", &magnet_id.to_string())]))
}

/// Turn a file's `l` link into a direct link.
pub fn unlock(key: &str, link: &str) -> RequestSpec {
    RequestSpec::new(S, "alldebrid.link_unlock", Method::Post, format!("{BASE_V4}/link/unlock"))
        .bearer(key)
        .body(form(&[("agent", AGENT), ("link", link)]))
}

pub fn delayed(key: &str, delayed_id: &str) -> RequestSpec {
    RequestSpec::new(S, "alldebrid.link_delayed", Method::Post, format!("{BASE_V4}/link/delayed"))
        .bearer(key)
        .body(form(&[("agent", AGENT), ("id", delayed_id)]))
}

// ---- answers ---------------------------------------------------------------------------------------------------

/// Map an AllDebrid error code and the HTTP status.
pub fn map_error(status: u16, code: Option<&str>) -> DebridError {
    let c = match code {
        Some("AUTH_BAD_APIKEY") | Some("AUTH_MISSING_APIKEY") | Some("ACCOUNT_INVALID") => DebridCode::SignIn,
        // The first time it means "confirm this place by email". The job layer turns a repeat into NetworkRefused.
        Some("AUTH_BLOCKED") => DebridCode::Confirm,
        Some("AUTH_USER_BANNED") => DebridCode::AccountClosed,
        Some("MAGNET_MUST_BE_PREMIUM") | Some("MUST_BE_PREMIUM") | Some("FREE_TRIAL_LIMIT_REACHED") | Some("MAGNET_TOO_LARGE") => {
            DebridCode::Plan
        }
        Some("MAGNET_MAGNET_TOO_BIG") => DebridCode::Plan,
        // 30 active magnets, or 1000 on the account.
        Some("MAGNET_TOO_MANY_ACTIVE") | Some("MAGNET_TOO_MANY") => DebridCode::Limit,
        Some("MAGNET_INVALID_URI") | Some("MAGNET_NO_URI") | Some("MAGNET_INVALID_FILE") => DebridCode::InvalidSource,
        Some("MAGNET_UPLOAD_FAILED")
        | Some("MAGNET_FILE_UPLOAD_FAILED")
        | Some("MAGNET_INTERNAL_ERROR")
        | Some("MAGNET_CANT_BOOTSTRAP")
        | Some("MAGNET_TOOK_TOO_LONG")
        | Some("MAGNET_LINKS_REMOVED")
        | Some("MAGNET_PROCESSING_FAILED")
        | Some("LINK_HOST_NOT_SUPPORTED")
        | Some("LINK_NOT_SUPPORTED")
        | Some("LINK_PASS_PROTECTED") => DebridCode::Failed,
        Some("MAGNET_NO_SERVER") | Some("NO_SERVER") => DebridCode::NetworkRefused,
        Some("MAINTENANCE")
        | Some("LINK_TEMPORARY_UNAVAILABLE")
        | Some("LINK_HOST_UNAVAILABLE")
        | Some("LINK_TOO_MANY_DOWNLOADS")
        | Some("LINK_HOST_FULL") => DebridCode::Unavailable,
        Some("LINK_HOST_LIMIT_REACHED") => DebridCode::Quota,
        Some("LINK_DOWN") | Some("LINK_ERROR") => DebridCode::Failed,
        Some("MAGNET_INVALID_ID") | Some("DELAYED_INVALID_ID") => DebridCode::Gone,
        _ => code_from_status(status),
    };
    DebridError::new(S, c, Some(status), code.map(|e| e.to_string()))
}

/// Read the envelope and return `data` on success.
pub fn envelope(reply: &HttpReply) -> Result<Value, DebridError> {
    let v: Value = match serde_json::from_str(&reply.body) {
        Ok(v) => v,
        Err(_) => {
            let code = code_from_status(reply.status);
            return Err(DebridError::new(S, code, Some(reply.status), None).with_retry_after(reply.retry_after));
        }
    };
    if v.get("status").and_then(Value::as_str) == Some("success") {
        return Ok(v.get("data").cloned().unwrap_or(Value::Null));
    }
    let code = v.get("error").and_then(|e| e.get("code")).and_then(Value::as_str);
    Err(map_error(reply.status, code).with_retry_after(reply.retry_after))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinStart {
    pub pin: String,
    /// The secret half. Stays in Rust.
    pub check: String,
    /// The page to open. It already holds the PIN.
    pub verify_url: String,
    pub expires_in_sec: u64,
}

pub fn parse_pin_get(reply: &HttpReply) -> Result<PinStart, DebridError> {
    let d = envelope(reply)?;
    let s = |k: &str| d.get(k).and_then(Value::as_str).map(str::to_string);
    match (s("pin"), s("check"), s("user_url")) {
        (Some(pin), Some(check), Some(verify_url)) => Ok(PinStart {
            pin,
            check,
            verify_url,
            expires_in_sec: d.get("expires_in").and_then(Value::as_u64).unwrap_or(600),
        }),
        _ => Err(DebridError::unreadable(S, Some(reply.status))),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PinPoll {
    Waiting,
    /// The API key. Hand it to Kotlin to store; never log it.
    Connected(String),
    Expired,
}

pub fn parse_pin_check(reply: &HttpReply) -> Result<PinPoll, DebridError> {
    match envelope(reply) {
        Ok(d) => {
            if d.get("activated").and_then(Value::as_bool) == Some(true) {
                match d.get("apikey").and_then(Value::as_str) {
                    Some(k) if !k.is_empty() => Ok(PinPoll::Connected(k.to_string())),
                    _ => Err(DebridError::unreadable(S, Some(reply.status))),
                }
            } else {
                Ok(PinPoll::Waiting)
            }
        }
        Err(e) => match e.service_code.as_deref() {
            Some("PIN_EXPIRED") | Some("PIN_INVALID") => Ok(PinPoll::Expired),
            _ => Err(e),
        },
    }
}

/// `premiumUntil` is epoch seconds, as a number or a string. 0 means none.
fn epoch(v: Option<&Value>) -> Option<i64> {
    let n = match v? {
        Value::Number(n) => n.as_i64()?,
        Value::String(s) => s.trim().parse().ok()?,
        _ => return None,
    };
    if n > 0 {
        Some(n)
    } else {
        None
    }
}

pub fn parse_account(reply: &HttpReply) -> Result<AccountInfo, DebridError> {
    let d = envelope(reply)?;
    let u = d.get("user").ok_or_else(|| DebridError::unreadable(S, Some(reply.status)))?;
    let username = u
        .get("username")
        .and_then(Value::as_str)
        .ok_or_else(|| DebridError::unreadable(S, Some(reply.status)))?
        .to_string();
    let premium = u.get("isPremium").and_then(Value::as_bool).unwrap_or(false);
    let trial = u.get("isTrial").and_then(Value::as_bool).unwrap_or(false);
    Ok(AccountInfo {
        account_id: username.clone(),
        name: username,
        plan: if premium || trial { Plan::Paid } else { Plan::Free },
        premium_until: epoch(u.get("premiumUntil")),
        is_trial: trial,
    })
}

/// What `magnet/upload` says about the magnet it took.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Uploaded {
    pub id: i64,
    pub hash: String,
    pub name: String,
    pub size: u64,
    /// AllDebrid already has the files. This is the only cache signal AllDebrid gives, and it costs an add.
    pub ready: bool,
}

pub fn parse_upload(reply: &HttpReply) -> Result<Uploaded, DebridError> {
    let d = envelope(reply)?;
    // `magnets` for a magnet upload, `files` for a .torrent upload.
    let list = d
        .get("magnets")
        .or_else(|| d.get("files"))
        .and_then(Value::as_array)
        .ok_or_else(|| DebridError::unreadable(S, Some(reply.status)))?;
    let m = list.first().ok_or_else(|| DebridError::unreadable(S, Some(reply.status)))?;
    if let Some(e) = m.get("error") {
        let code = e.get("code").and_then(Value::as_str);
        return Err(map_error(reply.status, code));
    }
    Ok(Uploaded {
        id: m.get("id").and_then(Value::as_i64).ok_or_else(|| DebridError::unreadable(S, Some(reply.status)))?,
        hash: m.get("hash").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase(),
        name: m.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
        size: m.get("size").and_then(Value::as_u64).unwrap_or(0),
        ready: m.get("ready").and_then(Value::as_bool).unwrap_or(false),
    })
}

/// Where a magnet is, from `statusCode`: 0 to 3 working, 4 ready, 5 to 15 failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MagnetPhase {
    Working,
    /// The files are on AllDebrid. Links still need `magnet/files`; ready for downloading only when every file has one.
    Ready,
    Failed(DebridCode),
}

pub fn phase_of(status_code: i64) -> MagnetPhase {
    match status_code {
        0..=3 => MagnetPhase::Working,
        4 => MagnetPhase::Ready,
        // 8: too big for the plan. The rest (5 upload failed, 6 upload failed, 7 nothing in 20 minutes, 9 to 15
        // internal and "no peers") are AllDebrid giving up. 10 is "over 72 h".
        8 => MagnetPhase::Failed(DebridCode::Plan),
        _ => MagnetPhase::Failed(DebridCode::Failed),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MagnetStatus {
    pub id: i64,
    pub name: String,
    pub size: u64,
    pub status_code: i64,
    pub phase: MagnetPhase,
    /// 0.0 to 1.0 from `downloaded` / `size`, `None` when the size is unknown.
    pub progress: Option<f64>,
    pub seeders: u64,
    /// Lower case info-hash, when AllDebrid lists one.
    pub hash: Option<String>,
}

fn parse_magnet(m: &Value) -> Option<MagnetStatus> {
    let code = m.get("statusCode").and_then(Value::as_i64)?;
    let size = m.get("size").and_then(Value::as_u64).unwrap_or(0);
    let downloaded = m.get("downloaded").and_then(Value::as_u64);
    let progress = match (downloaded, size) {
        (Some(d), s) if s > 0 => Some((d as f64 / s as f64).clamp(0.0, 1.0)),
        _ => None,
    };
    Some(MagnetStatus {
        id: m.get("id").and_then(Value::as_i64)?,
        name: m.get("filename").and_then(Value::as_str).unwrap_or("").to_string(),
        size,
        status_code: code,
        phase: phase_of(code),
        progress,
        seeders: m.get("seeders").and_then(Value::as_u64).unwrap_or(0),
        hash: m.get("hash").and_then(Value::as_str).map(|h| h.to_ascii_lowercase()),
    })
}

/// `magnet/status` with an `id`: `magnets` is one object (v4) or a list of one (v4.1). Both are read.
pub fn parse_status_one(reply: &HttpReply) -> Result<MagnetStatus, DebridError> {
    let d = envelope(reply)?;
    let m = match d.get("magnets") {
        Some(Value::Array(a)) => a.first().cloned(),
        Some(v @ Value::Object(_)) => Some(v.clone()),
        _ => None,
    };
    m.as_ref().and_then(parse_magnet).ok_or_else(|| DebridError::unreadable(S, Some(reply.status)))
}

pub fn parse_status_all(reply: &HttpReply) -> Result<Vec<MagnetStatus>, DebridError> {
    let d = envelope(reply)?;
    match d.get("magnets") {
        Some(Value::Array(a)) => Ok(a.iter().filter_map(parse_magnet).collect()),
        Some(Value::Object(o)) => Ok(o.values().filter_map(parse_magnet).collect()),
        Some(Value::Null) | None => Ok(Vec::new()),
        _ => Err(DebridError::unreadable(S, Some(reply.status))),
    }
}

pub fn find_by_hash<'a>(list: &'a [MagnetStatus], hash: &str) -> Option<&'a MagnetStatus> {
    list.iter().find(|m| m.hash.as_deref().map(|h| h.eq_ignore_ascii_case(hash)).unwrap_or(false))
}

/// A magnet's files, flattened from the tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlatFiles {
    /// `id` holds the file's `l` link, which `unlock` turns into a direct link.
    pub files: Vec<ServiceFile>,
    /// Files with no link. A magnet is ready for downloading only when this is 0.
    pub missing_links: u32,
}

fn flatten(nodes: &[Value], prefix: &str, out: &mut FlatFiles) {
    for n in nodes {
        let name = n.get("n").and_then(Value::as_str).unwrap_or("");
        let path = if prefix.is_empty() { name.to_string() } else { format!("{prefix}/{name}") };
        if let Some(children) = n.get("e").and_then(Value::as_array) {
            flatten(children, &path, out);
        } else if let Some(link) = n.get("l").and_then(Value::as_str).filter(|l| !l.is_empty()) {
            out.files.push(ServiceFile { id: link.to_string(), path, size: n.get("s").and_then(Value::as_u64).unwrap_or(0) });
        } else {
            out.missing_links += 1;
        }
    }
}

pub fn parse_files(reply: &HttpReply) -> Result<FlatFiles, DebridError> {
    let d = envelope(reply)?;
    let m = d
        .get("magnets")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .ok_or_else(|| DebridError::unreadable(S, Some(reply.status)))?;
    if let Some(e) = m.get("error") {
        return Err(map_error(reply.status, e.get("code").and_then(Value::as_str)));
    }
    let nodes = m.get("files").and_then(Value::as_array).ok_or_else(|| DebridError::unreadable(S, Some(reply.status)))?;
    let mut out = FlatFiles { files: Vec::new(), missing_links: 0 };
    flatten(nodes, "", &mut out);
    Ok(out)
}

/// What `link/unlock` gives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unlocked {
    /// A direct link. A secret: memory only, never a file or a log.
    Link(String),
    /// AllDebrid is preparing it; poll `delayed` with this id every 5 seconds or more.
    Delayed(String),
}

pub fn parse_unlock(reply: &HttpReply) -> Result<Unlocked, DebridError> {
    let d = envelope(reply)?;
    if let Some(id) = d.get("delayed") {
        let id = match id {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            _ => return Err(DebridError::unreadable(S, Some(reply.status))),
        };
        return Ok(Unlocked::Delayed(id));
    }
    match d.get("link").and_then(Value::as_str) {
        Some(l) if !l.is_empty() => Ok(Unlocked::Link(l.to_string())),
        _ => Err(DebridError::unreadable(S, Some(reply.status))),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DelayedState {
    Working,
    Link(String),
    Failed,
}

/// `status`: 1 processing, 2 link available, 3 error.
pub fn parse_delayed(reply: &HttpReply) -> Result<DelayedState, DebridError> {
    let d = envelope(reply)?;
    match d.get("status").and_then(Value::as_i64) {
        Some(1) => Ok(DelayedState::Working),
        Some(2) => match d.get("link").and_then(Value::as_str) {
            Some(l) if !l.is_empty() => Ok(DelayedState::Link(l.to_string())),
            _ => Err(DebridError::unreadable(S, Some(reply.status))),
        },
        Some(3) => Ok(DelayedState::Failed),
        _ => Err(DebridError::unreadable(S, Some(reply.status))),
    }
}

pub fn parse_ok(reply: &HttpReply) -> Result<(), DebridError> {
    envelope(reply).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(body: &str) -> HttpReply {
        HttpReply { status: 200, retry_after: None, body: body.to_string() }
    }

    #[test]
    fn requests_use_documented_paths_and_bearer() {
        assert_eq!(pin_get().url(), "https://api.alldebrid.com/v4.1/pin/get?agent=Maglev");
        let r = upload_magnet("KEY", "magnet:?xt=urn:btih:abc");
        assert_eq!(r.base_url, "https://api.alldebrid.com/v4/magnet/upload");
        assert_eq!(r.bearer.as_deref(), Some("KEY"));
        assert!(!format!("{r:?}").contains("KEY"));
        assert_eq!(status_one("K", 5).base_url, "https://api.alldebrid.com/v4.1/magnet/status");
        let f = String::from_utf8(magnet_files("K", 5).body_bytes().unwrap()).unwrap();
        assert!(f.contains("id%5B%5D=5"));
    }

    #[test]
    fn parses_pin_flow() {
        let body = r#"{"status":"success","data":{"pin":"ABCD","check":"664c3ca2","expires_in":600,"user_url":"https://alldebrid.com/pin/?pin=ABCD","base_url":"https://alldebrid.com/pin/"}}"#;
        let p = parse_pin_get(&reply(body)).unwrap();
        assert_eq!((p.pin.as_str(), p.expires_in_sec), ("ABCD", 600));
        assert_eq!(p.verify_url, "https://alldebrid.com/pin/?pin=ABCD");
        let waiting = r#"{"status":"success","data":{"activated":false,"expires_in":570}}"#;
        assert_eq!(parse_pin_check(&reply(waiting)).unwrap(), PinPoll::Waiting);
        let done = r#"{"status":"success","data":{"apikey":"KEY-FROM-FIXTURE","activated":true,"expires_in":570}}"#;
        assert_eq!(parse_pin_check(&reply(done)).unwrap(), PinPoll::Connected("KEY-FROM-FIXTURE".into()));
        let expired = r#"{"status":"error","error":{"code":"PIN_EXPIRED","message":"The PIN is expired"}}"#;
        assert_eq!(parse_pin_check(&reply(expired)).unwrap(), PinPoll::Expired);
    }

    #[test]
    fn maps_documented_errors_even_on_http_200() {
        let e = |code: &str| envelope(&reply(&format!(r#"{{"status":"error","error":{{"code":"{code}","message":"m"}}}}"#))).unwrap_err();
        assert_eq!(e("AUTH_BAD_APIKEY").code, DebridCode::SignIn);
        assert_eq!(e("AUTH_BLOCKED").code, DebridCode::Confirm);
        assert_eq!(e("AUTH_USER_BANNED").code, DebridCode::AccountClosed);
        assert_eq!(e("MAGNET_MUST_BE_PREMIUM").code, DebridCode::Plan);
        assert_eq!(e("MAGNET_TOO_MANY_ACTIVE").code, DebridCode::Limit);
        assert_eq!(e("MAGNET_INVALID_URI").code, DebridCode::InvalidSource);
        assert_eq!(e("MAGNET_NO_SERVER").code, DebridCode::NetworkRefused);
        assert_eq!(e("NO_SERVER").code, DebridCode::NetworkRefused);
        assert_eq!(e("MAINTENANCE").code, DebridCode::Unavailable);
        assert_eq!(e("FREE_TRIAL_LIMIT_REACHED").code, DebridCode::Plan);
        assert_eq!(e("MAGNET_INVALID_ID").code, DebridCode::Gone);
        assert_eq!(e("MAGNET_TOO_MANY").code, DebridCode::Limit);
        assert_eq!(e("MAGNET_INVALID_FILE").code, DebridCode::InvalidSource);
        assert_eq!(e("MAGNET_PROCESSING_FAILED").code, DebridCode::Failed);
        assert_eq!(e("ACCOUNT_INVALID").code, DebridCode::SignIn);
        assert_eq!(e("BRAND_NEW").code, DebridCode::Unknown);
        let rate = HttpReply { status: 429, retry_after: None, body: "slow down".into() };
        assert_eq!(envelope(&rate).unwrap_err().code, DebridCode::Unavailable);
    }

    #[test]
    fn parses_account() {
        let body = r#"{"status":"success","data":{"user":{"username":"MyUsername","isPremium":true,"isTrial":false,"premiumUntil":"1545757200"}}}"#;
        let a = parse_account(&reply(body)).unwrap();
        assert_eq!(a.name, "MyUsername");
        assert_eq!(a.plan, Plan::Paid);
        assert_eq!(a.premium_until, Some(1_545_757_200));
        let free = r#"{"status":"success","data":{"user":{"username":"u","isPremium":false,"premiumUntil":0}}}"#;
        let a = parse_account(&reply(free)).unwrap();
        assert_eq!((a.plan, a.premium_until), (Plan::Free, None));
    }

    #[test]
    fn parses_upload_ready_and_error() {
        let body = r#"{"status":"success","data":{"magnets":[{"magnet":"842783e3","hash":"842783E3","name":"ubuntu.iso","size":875773970,"ready":true,"id":123456}]}}"#;
        let u = parse_upload(&reply(body)).unwrap();
        assert!(u.ready);
        assert_eq!((u.id, u.hash.as_str()), (123456, "842783e3"));
        let err = r#"{"status":"success","data":{"magnets":[{"magnet":"x","error":{"code":"MAGNET_INVALID_URI","message":"bad"}}]}}"#;
        assert_eq!(parse_upload(&reply(err)).unwrap_err().code, DebridCode::InvalidSource);
    }

    #[test]
    fn status_codes_follow_the_reference() {
        assert_eq!(phase_of(0), MagnetPhase::Working);
        assert_eq!(phase_of(3), MagnetPhase::Working);
        assert_eq!(phase_of(4), MagnetPhase::Ready);
        assert_eq!(phase_of(8), MagnetPhase::Failed(DebridCode::Plan));
        assert_eq!(phase_of(7), MagnetPhase::Failed(DebridCode::Failed));
        assert_eq!(phase_of(15), MagnetPhase::Failed(DebridCode::Failed));
    }

    #[test]
    fn parses_status_array_and_object() {
        let arr = r#"{"status":"success","data":{"magnets":[{"id":123456,"filename":"u.iso","size":1000,"status":"Downloading","statusCode":1,"downloaded":250,"seeders":4}]}}"#;
        let s = parse_status_one(&reply(arr)).unwrap();
        assert_eq!(s.phase, MagnetPhase::Working);
        assert!((s.progress.unwrap() - 0.25).abs() < 1e-9);
        let obj = r#"{"status":"success","data":{"magnets":{"id":1,"filename":"u","size":0,"statusCode":4}}}"#;
        let s = parse_status_one(&reply(obj)).unwrap();
        assert_eq!((s.phase, s.progress), (MagnetPhase::Ready, None));
    }

    #[test]
    fn flattens_the_file_tree_and_counts_missing_links() {
        let body = r#"{"status":"success","data":{"magnets":[{"id":"123","files":[
            {"n":"ubuntu.iso","s":5665497088,"l":"https://alldebrid.com/f/aaa"},
            {"n":"extras","e":[{"n":"a.txt","s":4,"l":"https://alldebrid.com/f/bbb"},{"n":"b.txt","s":5}]}
        ]}]}}"#;
        let f = parse_files(&reply(body)).unwrap();
        assert_eq!(f.files.len(), 2);
        assert_eq!(f.files[1].path, "extras/a.txt");
        assert_eq!(f.files[1].id, "https://alldebrid.com/f/bbb");
        assert_eq!(f.missing_links, 1);
    }

    #[test]
    fn unlock_direct_and_delayed() {
        let direct = r#"{"status":"success","data":{"link":"http://ombfyx.debrid.it/dl/abcdefgh12/somefile.txt","filename":"somefile.txt","id":"abcdefgh12"}}"#;
        assert_eq!(
            parse_unlock(&reply(direct)).unwrap(),
            Unlocked::Link("http://ombfyx.debrid.it/dl/abcdefgh12/somefile.txt".into())
        );
        let delayed_body = r#"{"status":"success","data":{"link":"","delayed":8899}}"#;
        assert_eq!(parse_unlock(&reply(delayed_body)).unwrap(), Unlocked::Delayed("8899".into()));
        let working = r#"{"status":"success","data":{"status":1,"time_left":12}}"#;
        assert_eq!(parse_delayed(&reply(working)).unwrap(), DelayedState::Working);
        let done = r#"{"status":"success","data":{"status":2,"time_left":0,"link":"http://x/y"}}"#;
        assert_eq!(parse_delayed(&reply(done)).unwrap(), DelayedState::Link("http://x/y".into()));
        let failed = r#"{"status":"success","data":{"status":3}}"#;
        assert_eq!(parse_delayed(&reply(failed)).unwrap(), DelayedState::Failed);
    }

    #[test]
    fn finds_a_copy_by_hash() {
        let body = r#"{"status":"success","data":{"magnets":[{"id":1,"statusCode":4,"hash":"AAAA"},{"id":2,"statusCode":1}]}}"#;
        let l = parse_status_all(&reply(body)).unwrap();
        assert_eq!(find_by_hash(&l, "aaaa").map(|m| m.id), Some(1));
        assert!(find_by_hash(&l, "bbbb").is_none());
    }
}
