//! TorBox: request builders and answer parsers, all pure. `http::send` runs the requests.
//!
//! Every endpoint, field and error code here was read in TorBox's own API reference (the OpenAPI file served at
//! `https://api.torbox.app/openapi.json`, the pages under `https://api-docs.torbox.app/`) on 2026-12-02:
//! - envelope `{success, error, detail, data}`: https://api-docs.torbox.app/docs/errors
//! - auth `Authorization: Bearer <key>`; `requestdl` takes the key as the `token` query value:
//!   https://api-docs.torbox.app/docs/authentication
//! - device sign-in: https://api-docs.torbox.app/operations/start_device_code_authorization_process and
//!   https://api-docs.torbox.app/operations/get_token_from_device_code_process
//! - checkcached https://api-docs.torbox.app/operations/get_torrent_cached_availability, createtorrent
//!   https://api-docs.torbox.app/operations/create_torrent, mylist https://api-docs.torbox.app/operations/get_torrent_list,
//!   requestdl https://api-docs.torbox.app/operations/request_torrent_download_link, controltorrent
//!   https://api-docs.torbox.app/operations/control_torrent, user/me https://api-docs.torbox.app/operations/get_user_data
//! - limits (300 a minute per key; 60 uncached adds an hour; 429 with `Retry-After`): https://api-docs.torbox.app/docs/rate-limits
//!
//! Not in the reference, so parsed leniently and still to be proved on a real account: the exact shape of
//! `checkcached` with `format=list&list_files=true` (an array of entries with `hash`, `name`, `size`, `files`, or an
//! object keyed by hash), whether `mylist` `progress` is 0..1 or 0..100, `requestdl` link life and Range support.

use serde_json::Value;

use super::errors::{code_from_status, DebridCode, DebridError};
use super::http::{Body, HttpReply, Method, MultipartBuilder, RequestSpec, UPLOAD_TIMEOUT};
use super::time::parse_iso8601;
use super::{AccountInfo, Cached, Plan, Service, ServiceFile};

pub const BASE: &str = "https://api.torbox.app/v1/api";
const S: Service = Service::TorBox;

/// A fixed boundary: the parts are a magnet text or a .torrent file, and neither can contain this line.
const BOUNDARY: &str = "----MaglevTorBoxBoundary7d2f9a41c8e5";

fn url(path: &str) -> String {
    format!("{BASE}{path}")
}

// ---- request builders ------------------------------------------------------------------------------------------

/// Start the device sign-in. No key needed. `app` names Maglev on the approval page.
pub fn device_start() -> RequestSpec {
    RequestSpec::new(S, "torbox.device_start", Method::Get, url("/user/auth/device/start")).query("app", "Maglev")
}

/// Ask whether the user approved the code.
pub fn device_token(device_code: &str) -> RequestSpec {
    let body = serde_json::json!({ "device_code": device_code }).to_string();
    RequestSpec::new(S, "torbox.device_token", Method::Post, url("/user/auth/device/token")).body(Body::Json(body))
}

pub fn account(key: &str) -> RequestSpec {
    RequestSpec::new(S, "torbox.user_me", Method::Get, url("/user/me")).bearer(key)
}

/// Is this torrent cached? `hash` is the 40-character hex info-hash.
pub fn check_cached(key: &str, hash: &str) -> RequestSpec {
    RequestSpec::new(S, "torbox.checkcached", Method::Get, url("/torrents/checkcached"))
        .query("hash", hash)
        .query("format", "list")
        .query("list_files", "true")
        .bearer(key)
}

/// What to send to `createtorrent`.
pub enum AddSource<'a> {
    Magnet(&'a str),
    TorrentFile { file_name: &'a str, bytes: &'a [u8] },
}

/// Add a torrent. `only_if_cached` sets `add_only_if_cached`: an uncached torrent then answers `DOWNLOAD_NOT_CACHED`
/// and nothing is added, so a lookup never takes an active slot. `seed=1` lets TorBox choose seeding; `allow_zip=false`
/// keeps files separate.
pub fn create_torrent(key: &str, source: AddSource<'_>, only_if_cached: bool) -> RequestSpec {
    let mut m = MultipartBuilder::new(BOUNDARY);
    m = match source {
        AddSource::Magnet(magnet) => m.text("magnet", magnet),
        AddSource::TorrentFile { file_name, bytes } => m.file("file", file_name, "application/x-bittorrent", bytes),
    };
    m = m.text("seed", "1").text("allow_zip", "false");
    if only_if_cached {
        m = m.text("add_only_if_cached", "true");
    }
    RequestSpec::new(S, "torbox.createtorrent", Method::Post, url("/torrents/createtorrent"))
        .bearer(key)
        .body(m.finish())
        .timeout(UPLOAD_TIMEOUT)
}

/// One torrent's state. `bypass_cache` because without it the answer can be 10 minutes old.
pub fn my_list_one(key: &str, torrent_id: i64) -> RequestSpec {
    RequestSpec::new(S, "torbox.mylist", Method::Get, url("/torrents/mylist"))
        .query("id", torrent_id.to_string())
        .query("bypass_cache", "true")
        .bearer(key)
}

/// A page of the account's torrents, to find a copy by hash.
pub fn my_list_page(key: &str, offset: u32, limit: u32) -> RequestSpec {
    RequestSpec::new(S, "torbox.mylist", Method::Get, url("/torrents/mylist"))
        .query("offset", offset.to_string())
        .query("limit", limit.to_string())
        .query("bypass_cache", "true")
        .bearer(key)
}

/// A direct link for one file. The key goes in the `token` query value, as TorBox's API requires; the spec's `Debug`
/// never prints it. `redirect=false` makes TorBox answer with the link instead of a redirect.
pub fn request_download(key: &str, torrent_id: i64, file_id: i64) -> RequestSpec {
    RequestSpec::new(S, "torbox.requestdl", Method::Get, url("/torrents/requestdl"))
        .query("token", key)
        .query("torrent_id", torrent_id.to_string())
        .query("file_id", file_id.to_string())
        .query("redirect", "false")
}

pub fn delete_torrent(key: &str, torrent_id: i64) -> RequestSpec {
    let body = serde_json::json!({ "operation": "delete", "torrent_id": torrent_id }).to_string();
    RequestSpec::new(S, "torbox.controltorrent", Method::Post, url("/torrents/controltorrent"))
        .bearer(key)
        .body(Body::Json(body))
}

// ---- answers ---------------------------------------------------------------------------------------------------

/// Map a TorBox error code (the envelope's `error`) and HTTP status to a [`DebridError`].
pub fn map_error(status: u16, error: Option<&str>) -> DebridError {
    let code = match error {
        Some("BAD_TOKEN") | Some("NO_AUTH") | Some("AUTH_ERROR") => DebridCode::SignIn,
        // A Free account is refused every app call by one of these two; a paid plan never sees them.
        Some("PLAN_RESTRICTED_FEATURE") | Some("UPGRADE_REQUIRED") => DebridCode::PlanNoApps,
        Some("DOWNLOAD_TOO_LARGE") => DebridCode::TooLarge,
        Some("ACTIVE_LIMIT") | Some("MONTHLY_LIMIT") | Some("COOLDOWN_LIMIT") => DebridCode::Limit,
        Some("DAILY_BANDWIDTH_LIMIT_EXCEEDED") | Some("DOWNLOAD_LIMIT_REACHED") => DebridCode::Quota,
        Some("RATE_LIMIT_EXCEEDED")
        | Some("AUTH_UNAVAILABLE")
        | Some("NO_SERVERS_AVAILABLE_ERROR")
        | Some("DOWNLOAD_SERVER_OFFLINE")
        | Some("DOWNLOAD_SERVER_ERROR")
        | Some("LINK_OFFLINE")
        | Some("TEMPORARILY_DISABLED")
        | Some("DATABASE_ERROR")
        | Some("STORAGE_ERROR") => DebridCode::Unavailable,
        Some("BOZO_TORRENT") | Some("INVALID_HASH") => DebridCode::InvalidSource,
        Some("DUPLICATE_ITEM") => DebridCode::AlreadyOnService,
        Some("DOWNLOAD_NOT_CACHED") => DebridCode::NotCached,
        Some("ITEM_NOT_FOUND") | Some("NOT_OWNER") => DebridCode::Gone,
        Some("ITEM_NOT_ALLOWED") => DebridCode::Refused,
        Some("DOWNLOAD_METADATA_ERROR") => DebridCode::Failed,
        Some("DEVICE_CODE_NOT_USED") => DebridCode::AuthPending,
        _ => code_from_status(status),
    };
    DebridError::new(S, code, Some(status), error.map(|e| e.to_string()))
}

/// Read the envelope and return `data` on success.
pub fn envelope(reply: &HttpReply) -> Result<Value, DebridError> {
    let v: Value = match serde_json::from_str(&reply.body) {
        Ok(v) => v,
        Err(_) => {
            // Not JSON: a gateway page, most often. Say "unavailable" for 5xx and 429, otherwise "not understood".
            let code = code_from_status(reply.status);
            return Err(DebridError::new(S, code, Some(reply.status), None).with_retry_after(reply.retry_after));
        }
    };
    if v.get("success").and_then(Value::as_bool) == Some(true) {
        return Ok(v.get("data").cloned().unwrap_or(Value::Null));
    }
    let err = v.get("error").and_then(Value::as_str);
    Err(map_error(reply.status, err).with_retry_after(reply.retry_after))
}

/// What `device_start` returns, ready for the sign-in sheet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceStart {
    /// Kept in Rust. The sheet never sees it.
    pub device_code: String,
    /// The 6-digit code the user types on TorBox.
    pub user_code: String,
    /// The short address to open (`friendly_verification_url`, else `verification_url`).
    pub verify_url: String,
    pub expires_in_sec: u64,
    /// Poll interval in seconds. TorBox sends `interval`; 5 if it doesn't.
    pub interval_sec: u64,
}

pub fn parse_device_start(reply: &HttpReply) -> Result<DeviceStart, DebridError> {
    let d = envelope(reply)?;
    let s = |k: &str| d.get(k).and_then(Value::as_str).map(str::to_string);
    let device_code = s("device_code");
    let user_code = s("code");
    let verify_url = s("friendly_verification_url").or_else(|| s("verification_url"));
    match (device_code, user_code, verify_url) {
        (Some(device_code), Some(user_code), Some(verify_url)) => Ok(DeviceStart {
            device_code,
            user_code,
            verify_url,
            expires_in_sec: d.get("expires_in").and_then(Value::as_f64).map(|x| x as u64).unwrap_or(600),
            interval_sec: d.get("interval").and_then(Value::as_f64).map(|x| (x as u64).max(1)).unwrap_or(5),
        }),
        _ => Err(DebridError::unreadable(S, Some(reply.status))),
    }
}

/// The answer to one sign-in poll.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignInPoll {
    Waiting,
    /// The API key. Hand it to Kotlin to store; never log it.
    Connected(String),
    /// The code expired or was already used. Start again.
    Expired,
}

pub fn parse_device_token(reply: &HttpReply) -> Result<SignInPoll, DebridError> {
    match envelope(reply) {
        Ok(d) => match d.get("access_token").and_then(Value::as_str) {
            Some(t) if !t.is_empty() => Ok(SignInPoll::Connected(t.to_string())),
            _ => Err(DebridError::unreadable(S, Some(reply.status))),
        },
        Err(e) if e.code == DebridCode::AuthPending => Ok(SignInPoll::Waiting),
        Err(e) => match e.service_code.as_deref() {
            Some("DEVICE_CODE_USED") => Ok(SignInPoll::Expired),
            _ if e.http_status == Some(404) => Ok(SignInPoll::Expired),
            _ => Err(e),
        },
    }
}

pub fn parse_account(reply: &HttpReply) -> Result<AccountInfo, DebridError> {
    let d = envelope(reply)?;
    let email = d.get("email").and_then(Value::as_str).unwrap_or("");
    let account_id = d
        .get("auth_id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| d.get("id").and_then(Value::as_i64).map(|i| i.to_string()))
        .ok_or_else(|| DebridError::unreadable(S, Some(reply.status)))?;
    let plan = match d.get("plan").and_then(Value::as_i64) {
        Some(0) => Plan::Free,
        Some(_) => Plan::Paid,
        None => Plan::Unknown,
    };
    Ok(AccountInfo {
        account_id,
        name: email.to_string(),
        plan,
        premium_until: d.get("premium_expires_at").and_then(Value::as_str).and_then(parse_iso8601),
        is_trial: false,
    })
}

/// Parse a `checkcached` answer for one hash. Shapes handled: an array of entries (each with `hash`, optional `files`),
/// an object keyed by hash, and an empty or false `data`, which means not cached. Anything else is `Unknown`.
pub fn parse_check_cached(reply: &HttpReply, hash: &str) -> Result<(Cached, Option<Vec<ServiceFile>>), DebridError> {
    let d = envelope(reply)?;
    let hash = hash.to_ascii_lowercase();
    let entry: Option<&Value> = match &d {
        Value::Array(a) => {
            if a.is_empty() {
                return Ok((Cached::No, None));
            }
            a.iter().find(|e| {
                e.get("hash").and_then(Value::as_str).map(|h| h.eq_ignore_ascii_case(&hash)).unwrap_or(false)
            })
        }
        Value::Object(o) => {
            if o.is_empty() {
                return Ok((Cached::No, None));
            }
            o.iter().find(|(k, _)| k.eq_ignore_ascii_case(&hash)).map(|(_, v)| v)
        }
        Value::Null | Value::Bool(false) => return Ok((Cached::No, None)),
        _ => return Ok((Cached::Unknown, None)),
    };
    let Some(entry) = entry else { return Ok((Cached::No, None)) };
    if entry.is_null() || entry.as_bool() == Some(false) {
        return Ok((Cached::No, None));
    }
    let files = entry.get("files").and_then(Value::as_array).map(|fs| {
        fs.iter()
            .enumerate()
            .filter_map(|(i, f)| {
                let path = f.get("name").and_then(Value::as_str)?.to_string();
                let size = f.get("size").and_then(Value::as_u64).unwrap_or(0);
                // `checkcached` gives no file ids. The index is a placeholder; the real ids come from `mylist`.
                Some(ServiceFile { id: i.to_string(), path, size })
            })
            .collect::<Vec<_>>()
    });
    Ok((Cached::Yes, files))
}

/// What `createtorrent` returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Created {
    /// `None` when TorBox queued it (`queued_id` set).
    pub torrent_id: Option<i64>,
    pub queued_id: Option<i64>,
    pub hash: Option<String>,
}

pub fn parse_created(reply: &HttpReply) -> Result<Created, DebridError> {
    let d = envelope(reply)?;
    let created = Created {
        torrent_id: d.get("torrent_id").and_then(Value::as_i64),
        queued_id: d.get("queued_id").and_then(Value::as_i64),
        hash: d.get("hash").and_then(Value::as_str).map(str::to_string),
    };
    if created.torrent_id.is_none() && created.queued_id.is_none() {
        return Err(DebridError::unreadable(S, Some(reply.status)));
    }
    Ok(created)
}

/// One torrent on the account.
#[derive(Debug, Clone, PartialEq)]
pub struct TorrentInfo {
    pub id: i64,
    pub hash: String,
    pub name: String,
    pub size: u64,
    /// 0.0 to 1.0, or `None` when TorBox sent none.
    pub progress: Option<f64>,
    pub state: String,
    pub seeds: u64,
    /// Files can be linked: `download_present`. `download_finished` alone is not enough, because it can be true for
    /// 10 to 17 seconds before the files exist.
    pub ready: bool,
    pub files: Vec<TorrentFile>,
    /// Files TorBox flagged `infected` and will not serve.
    pub held_back: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TorrentFile {
    pub id: i64,
    pub path: String,
    pub size: u64,
}

fn parse_torrent(v: &Value) -> Option<TorrentInfo> {
    let id = v.get("id").and_then(Value::as_i64)?;
    let mut held_back = 0;
    let files = v
        .get("files")
        .and_then(Value::as_array)
        .map(|fs| {
            fs.iter()
                .filter_map(|f| {
                    if f.get("infected").and_then(Value::as_bool) == Some(true) {
                        held_back += 1;
                        return None;
                    }
                    Some(TorrentFile {
                        id: f.get("id").and_then(Value::as_i64)?,
                        path: f.get("name").and_then(Value::as_str)?.to_string(),
                        size: f.get("size").and_then(Value::as_u64).unwrap_or(0),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    // The reference says `progress` is a number without a range. qBittorrent-style states use 0..1; a value above 1
    // is read as a percentage.
    let progress = v.get("progress").and_then(Value::as_f64).map(|p| if p > 1.0 { (p / 100.0).min(1.0) } else { p.max(0.0) });
    Some(TorrentInfo {
        id,
        hash: v.get("hash").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase(),
        name: v.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
        size: v.get("size").and_then(Value::as_u64).unwrap_or(0),
        progress,
        state: v.get("download_state").and_then(Value::as_str).unwrap_or("").to_string(),
        seeds: v.get("seeds").and_then(Value::as_u64).unwrap_or(0),
        ready: v.get("download_present").and_then(Value::as_bool).unwrap_or(false),
        files,
        held_back,
    })
}

/// `mylist` with `id`: `data` is one object. A missing torrent answers `ITEM_NOT_FOUND` (mapped to `Gone`).
pub fn parse_torrent_one(reply: &HttpReply) -> Result<TorrentInfo, DebridError> {
    let d = envelope(reply)?;
    if d.is_null() {
        return Err(DebridError::new(S, DebridCode::Gone, Some(reply.status), None));
    }
    // Some answers wrap a single torrent in a list; take the first.
    let one = match &d {
        Value::Array(a) => a.first().cloned().unwrap_or(Value::Null),
        v => v.clone(),
    };
    parse_torrent(&one).ok_or_else(|| DebridError::unreadable(S, Some(reply.status)))
}

/// `mylist` without `id`: `data` is a list.
pub fn parse_torrent_list(reply: &HttpReply) -> Result<Vec<TorrentInfo>, DebridError> {
    let d = envelope(reply)?;
    match d {
        Value::Array(a) => Ok(a.iter().filter_map(parse_torrent).collect()),
        Value::Null => Ok(Vec::new()),
        _ => Err(DebridError::unreadable(S, Some(reply.status))),
    }
}

/// Find a torrent on the account by info-hash (case-insensitive).
pub fn find_by_hash<'a>(list: &'a [TorrentInfo], hash: &str) -> Option<&'a TorrentInfo> {
    list.iter().find(|t| t.hash.eq_ignore_ascii_case(hash))
}

/// `requestdl` returns the link as a string in `data`. It is a secret: the caller keeps it in memory and in a
/// download marked secret, never in a file or a log.
pub fn parse_download_link(reply: &HttpReply) -> Result<String, DebridError> {
    let d = envelope(reply)?;
    match d.as_str() {
        Some(l) if l.starts_with("https://") || l.starts_with("http://") => Ok(l.to_string()),
        _ => Err(DebridError::unreadable(S, Some(reply.status))),
    }
}

/// `controltorrent` delete: success is all we need.
pub fn parse_ok(reply: &HttpReply) -> Result<(), DebridError> {
    envelope(reply).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(status: u16, body: &str) -> HttpReply {
        HttpReply { status, retry_after: None, body: body.to_string() }
    }

    #[test]
    fn device_start_request_has_no_key() {
        let r = device_start();
        assert_eq!(r.url(), "https://api.torbox.app/v1/api/user/auth/device/start?app=Maglev");
        assert!(r.bearer.is_none());
    }

    #[test]
    fn parses_device_start() {
        let body = r#"{"success":true,"error":null,"detail":"Success","data":{"device_code":"dc-1","code":"123456","interval":5,"expires_in":600,"expires_at":"2026-12-02T10:10:00Z","verification_url":"https://torbox.app/auth/device","verification_url_complete":"https://torbox.app/auth/device?code=123456","friendly_verification_url":"tbx.to/d"}}"#;
        let d = parse_device_start(&reply(200, body)).unwrap();
        assert_eq!(d.user_code, "123456");
        assert_eq!(d.verify_url, "tbx.to/d");
        assert_eq!(d.interval_sec, 5);
        assert_eq!(d.expires_in_sec, 600);
    }

    #[test]
    fn device_start_without_interval_polls_every_5s() {
        let body = r#"{"success":true,"detail":"ok","data":{"device_code":"d","code":"1","verification_url":"https://x"}}"#;
        assert_eq!(parse_device_start(&reply(200, body)).unwrap().interval_sec, 5);
    }

    #[test]
    fn device_poll_states() {
        let pending = r#"{"success":false,"error":"DEVICE_CODE_NOT_USED","detail":"not used","data":null}"#;
        assert_eq!(parse_device_token(&reply(400, pending)).unwrap(), SignInPoll::Waiting);
        let used = r#"{"success":false,"error":"DEVICE_CODE_USED","detail":"used","data":null}"#;
        assert_eq!(parse_device_token(&reply(400, used)).unwrap(), SignInPoll::Expired);
        let ok = r#"{"success":true,"detail":"ok","data":{"access_token":"KEY-FROM-FIXTURE","token_type":"Bearer"}}"#;
        assert_eq!(parse_device_token(&reply(200, ok)).unwrap(), SignInPoll::Connected("KEY-FROM-FIXTURE".into()));
    }

    #[test]
    fn maps_documented_errors() {
        let e = |code: &str, status| envelope(&reply(status, &format!(r#"{{"success":false,"error":"{code}","detail":"x","data":null}}"#))).unwrap_err();
        assert_eq!(e("BAD_TOKEN", 401).code, DebridCode::SignIn);
        assert_eq!(e("AUTH_ERROR", 403).code, DebridCode::SignIn);
        assert_eq!(e("ACTIVE_LIMIT", 429).code, DebridCode::Limit);
        assert_eq!(e("MONTHLY_LIMIT", 429).code, DebridCode::Limit);
        assert_eq!(e("COOLDOWN_LIMIT", 429).code, DebridCode::Limit);
        assert_eq!(e("DAILY_BANDWIDTH_LIMIT_EXCEEDED", 429).code, DebridCode::Quota);
        assert_eq!(e("RATE_LIMIT_EXCEEDED", 429).code, DebridCode::Unavailable);
        assert_eq!(e("AUTH_UNAVAILABLE", 503).code, DebridCode::Unavailable);
        assert_eq!(e("DOWNLOAD_TOO_LARGE", 400).code, DebridCode::TooLarge);
        assert_eq!(e("PLAN_RESTRICTED_FEATURE", 403).code, DebridCode::PlanNoApps);
        assert_eq!(e("UPGRADE_REQUIRED", 403).code, DebridCode::PlanNoApps);
        assert_eq!(e("BOZO_TORRENT", 400).code, DebridCode::InvalidSource);
        assert_eq!(e("DUPLICATE_ITEM", 409).code, DebridCode::AlreadyOnService);
        assert_eq!(e("DOWNLOAD_NOT_CACHED", 404).code, DebridCode::NotCached);
        assert_eq!(e("ITEM_NOT_FOUND", 404).code, DebridCode::Gone);
        assert_eq!(e("SOMETHING_NEW", 400).code, DebridCode::Unknown);
        assert_eq!(e("SOMETHING_NEW", 401).code, DebridCode::SignIn);
        assert_eq!(e("SOMETHING_NEW", 503).code, DebridCode::Unavailable);
    }

    #[test]
    fn html_gateway_error_is_unavailable_and_keeps_retry_after() {
        let r = HttpReply { status: 503, retry_after: Some(std::time::Duration::from_secs(30)), body: "<html>".into() };
        let e = envelope(&r).unwrap_err();
        assert_eq!(e.code, DebridCode::Unavailable);
        assert_eq!(e.retry_after, Some(std::time::Duration::from_secs(30)));
    }

    #[test]
    fn check_cached_list_with_files() {
        let hash = "0123456789abcdef0123456789abcdef01234567";
        let body = format!(
            r#"{{"success":true,"detail":"Found","data":[{{"hash":"{hash}","name":"ubuntu","size":100,"files":[{{"name":"ubuntu/a.iso","size":60}},{{"name":"ubuntu/b.txt","size":40}}]}}]}}"#
        );
        let (c, files) = parse_check_cached(&reply(200, &body), &hash.to_uppercase()).unwrap();
        assert_eq!(c, Cached::Yes);
        let files = files.unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].path, "ubuntu/a.iso");
        assert_eq!(files[1].size, 40);
    }

    #[test]
    fn check_cached_not_cached_shapes() {
        for data in ["[]", "{}", "null", "false"] {
            let body = format!(r#"{{"success":true,"detail":"x","data":{data}}}"#);
            assert_eq!(parse_check_cached(&reply(200, &body), "ab").unwrap().0, Cached::No, "{data}");
        }
        // An answer that lists a different hash is not a hit.
        let body = r#"{"success":true,"detail":"x","data":[{"hash":"ffff","files":[]}]}"#;
        assert_eq!(parse_check_cached(&reply(200, body), "abcd").unwrap().0, Cached::No);
    }

    #[test]
    fn check_cached_object_keyed_by_hash() {
        let body = r#"{"success":true,"detail":"x","data":{"abcd":{"name":"n","size":5}}}"#;
        let (c, files) = parse_check_cached(&reply(200, body), "ABCD").unwrap();
        assert_eq!(c, Cached::Yes);
        assert!(files.is_none());
    }

    #[test]
    fn create_request_is_multipart_and_flags_cached_only() {
        let r = create_torrent("K", AddSource::Magnet("magnet:?xt=urn:btih:abc"), true);
        let s = String::from_utf8(r.body_bytes().unwrap()).unwrap();
        assert!(s.contains("name=\"magnet\"\r\n\r\nmagnet:?xt=urn:btih:abc"));
        assert!(s.contains("name=\"add_only_if_cached\"\r\n\r\ntrue"));
        assert!(s.contains("name=\"seed\"\r\n\r\n1"));
        assert!(s.contains("name=\"allow_zip\"\r\n\r\nfalse"));
        assert!(r.content_type().unwrap().starts_with("multipart/form-data; boundary="));
        let r2 = create_torrent("K", AddSource::Magnet("m"), false);
        assert!(!String::from_utf8(r2.body_bytes().unwrap()).unwrap().contains("add_only_if_cached"));
    }

    #[test]
    fn parses_created() {
        let body = r#"{"success":true,"detail":"Added","data":{"hash":"abc","torrent_id":42,"auth_id":"u","name":"n"}}"#;
        assert_eq!(parse_created(&reply(200, body)).unwrap().torrent_id, Some(42));
        let queued = r#"{"success":true,"detail":"Queued","data":{"queued_id":7}}"#;
        let c = parse_created(&reply(200, queued)).unwrap();
        assert_eq!((c.torrent_id, c.queued_id), (None, Some(7)));
    }

    #[test]
    fn parses_torrent_ready_only_when_download_present() {
        let finished_no_files = r#"{"success":true,"detail":"x","data":{"id":9,"hash":"ABCD","name":"n","size":10,"progress":1,"download_state":"cached","seeds":3,"download_finished":true,"download_present":false,"files":null}}"#;
        let t = parse_torrent_one(&reply(200, finished_no_files)).unwrap();
        assert!(!t.ready);
        assert_eq!(t.hash, "abcd");
        assert!(t.files.is_empty());
        let ready = r#"{"success":true,"detail":"x","data":{"id":9,"hash":"abcd","name":"n","size":10,"progress":1,"download_state":"cached","download_present":true,"files":[{"id":0,"name":"n/a.mkv","size":6,"infected":false},{"id":1,"name":"n/bad.exe","size":4,"infected":true}]}}"#;
        let t = parse_torrent_one(&reply(200, ready)).unwrap();
        assert!(t.ready);
        assert_eq!(t.files, vec![TorrentFile { id: 0, path: "n/a.mkv".into(), size: 6 }]);
        assert_eq!(t.held_back, 1);
    }

    #[test]
    fn progress_percent_is_normalised() {
        let body = r#"{"success":true,"detail":"x","data":{"id":1,"progress":42.5}}"#;
        let t = parse_torrent_one(&reply(200, body)).unwrap();
        assert!((t.progress.unwrap() - 0.425).abs() < 1e-9);
    }

    #[test]
    fn finds_a_copy_by_hash() {
        let body = r#"{"success":true,"detail":"x","data":[{"id":1,"hash":"aaaa"},{"id":2,"hash":"BBBB"}]}"#;
        let list = parse_torrent_list(&reply(200, body)).unwrap();
        assert_eq!(find_by_hash(&list, "bbbb").map(|t| t.id), Some(2));
        assert!(find_by_hash(&list, "cccc").is_none());
    }

    #[test]
    fn download_link_request_carries_key_only_in_query() {
        let r = request_download("KEY", 5, 2);
        assert!(r.bearer.is_none());
        assert_eq!(
            r.url(),
            "https://api.torbox.app/v1/api/torrents/requestdl?token=KEY&torrent_id=5&file_id=2&redirect=false"
        );
        let body = r#"{"success":true,"detail":"x","data":"https://cdn.example/file?sig=1"}"#;
        assert_eq!(parse_download_link(&reply(200, body)).unwrap(), "https://cdn.example/file?sig=1");
        assert!(parse_download_link(&reply(200, r#"{"success":true,"detail":"x","data":"nope"}"#)).is_err());
    }

    #[test]
    fn delete_request_body() {
        let r = delete_torrent("K", 5);
        assert_eq!(String::from_utf8(r.body_bytes().unwrap()).unwrap(), r#"{"operation":"delete","torrent_id":5}"#);
    }

    #[test]
    fn parses_account() {
        let body = r#"{"success":true,"detail":"x","data":{"id":77,"auth_id":"u-1","email":"me@example.com","plan":0,"premium_expires_at":"2027-01-03T00:00:00Z"}}"#;
        let a = parse_account(&reply(200, body)).unwrap();
        assert_eq!(a.account_id, "u-1");
        assert_eq!(a.plan, Plan::Free);
        assert_eq!(a.premium_until, Some(1_798_934_400));
        let paid = r#"{"success":true,"detail":"x","data":{"id":77,"plan":1}}"#;
        let a = parse_account(&reply(200, paid)).unwrap();
        assert_eq!((a.account_id.as_str(), a.plan), ("77", Plan::Paid));
    }
}
