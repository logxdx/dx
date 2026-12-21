//! Real-Debrid: request builders and answer parsers, all pure. `http::send` runs the requests; `client` adds the
//! access-token refresh around them.
//!
//! Read in Real-Debrid's own reference, https://api.real-debrid.com/ : REST base `rest/1.0`, answers are bare JSON on
//! success (201 for an add, 204 with no body for `selectFiles` and `delete`) and `{error, error_code}` on failure; 250
//! calls a minute, and a refused call still counts. Sign-in is the device flow for open-source apps (`oauth/v2/device/
//! code`, `device/credentials`, `token`) with the shared open-source client id, or the user's private API token pasted.
//!
//! The device flow ends with a short-lived access token and a refresh token that lasts until the user revokes the app.
//! Maglev stores one text for the account, so a device-flow sign-in is saved as `rdoauth1:<client_id>:<client_secret>:
//! <refresh_token>` and the client trades it for an access token in memory when needed. A pasted private token is saved
//! as it is and used straight as the Bearer.
//!
//! "Is it cached" has no endpoint any more (`instantAvailability` was turned off), so the add itself is the check: add,
//! pick every file, then read `torrents/info`; a cached torrent is `downloaded` at once.
//!
//! Not proved on a real account: the exact answer of `device/credentials` while the user has not approved yet (read as
//! "keep waiting" for any 4xx until the code runs out), and whether `links` keep the order of the selected files.

use serde_json::Value;

use super::errors::{code_from_status, DebridCode, DebridError};
use super::http::{Body, HttpReply, Method, RequestSpec, UPLOAD_TIMEOUT};
use super::time::parse_iso8601;
use super::{AccountInfo, Plan, Service, ServiceFile};

pub const BASE: &str = "https://api.real-debrid.com/rest/1.0";
pub const OAUTH: &str = "https://api.real-debrid.com/oauth/v2";
/// The client id Real-Debrid publishes for open-source apps. Not a secret.
pub const OPEN_SOURCE_CLIENT_ID: &str = "X245A4XAIBGVM";
const DEVICE_GRANT: &str = "http://oauth.net/grant_type/device/1.0";
const S: Service = Service::RealDebrid;
/// The prefix of a stored device-flow sign-in. A pasted private token never starts with it.
pub const OAUTH_PREFIX: &str = "rdoauth1:";

fn form(pairs: &[(&str, &str)]) -> Body {
    Body::Form(pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect())
}

// ---- the stored key --------------------------------------------------------------------------------------------

/// A device-flow sign-in, as stored. All three parts are secrets.
#[derive(Clone, PartialEq, Eq)]
pub struct OAuthKey {
    pub client_id: String,
    pub client_secret: String,
    pub refresh_token: String,
}

impl std::fmt::Debug for OAuthKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OAuthKey([key])")
    }
}

impl OAuthKey {
    pub fn encode(&self) -> String {
        format!("{OAUTH_PREFIX}{}:{}:{}", self.client_id, self.client_secret, self.refresh_token)
    }

    /// `None` for a private token (anything without the prefix) or a damaged text.
    pub fn decode(stored: &str) -> Option<OAuthKey> {
        let rest = stored.trim().strip_prefix(OAUTH_PREFIX)?;
        let mut parts = rest.splitn(3, ':');
        let (a, b, c) = (parts.next()?, parts.next()?, parts.next()?);
        if a.is_empty() || b.is_empty() || c.is_empty() {
            return None;
        }
        Some(OAuthKey { client_id: a.to_string(), client_secret: b.to_string(), refresh_token: c.to_string() })
    }
}

// ---- request builders: sign-in ---------------------------------------------------------------------------------

pub fn device_code() -> RequestSpec {
    RequestSpec::new(S, "realdebrid.device_code", Method::Get, format!("{OAUTH}/device/code"))
        .query("client_id", OPEN_SOURCE_CLIENT_ID)
        .query("new_credentials", "yes")
}

/// Poll: has the user approved? `code` is the device code, a secret that stays in Rust.
pub fn device_credentials(device_code: &str) -> RequestSpec {
    RequestSpec::new(S, "realdebrid.device_credentials", Method::Get, format!("{OAUTH}/device/credentials"))
        .query("client_id", OPEN_SOURCE_CLIENT_ID)
        .query("code", device_code)
}

/// Trade the device code (first sign-in) or the refresh token (later) for an access token. Both use the device grant.
pub fn token(client_id: &str, client_secret: &str, code: &str) -> RequestSpec {
    RequestSpec::new(S, "realdebrid.token", Method::Post, format!("{OAUTH}/token")).body(form(&[
        ("client_id", client_id),
        ("client_secret", client_secret),
        ("code", code),
        ("grant_type", DEVICE_GRANT),
    ]))
}

// ---- request builders: the account and torrents -----------------------------------------------------------------

pub fn account(bearer: &str) -> RequestSpec {
    RequestSpec::new(S, "realdebrid.user", Method::Get, format!("{BASE}/user")).bearer(bearer)
}

/// One page of the account's torrents, newest first.
pub fn torrents_page(bearer: &str, page: u32, limit: u32) -> RequestSpec {
    RequestSpec::new(S, "realdebrid.torrents", Method::Get, format!("{BASE}/torrents"))
        .bearer(bearer)
        .query("page", page.to_string())
        .query("limit", limit.to_string())
}

pub fn add_magnet(bearer: &str, magnet: &str) -> RequestSpec {
    RequestSpec::new(S, "realdebrid.add_magnet", Method::Post, format!("{BASE}/torrents/addMagnet"))
        .bearer(bearer)
        .body(form(&[("magnet", magnet)]))
}

pub fn add_torrent(bearer: &str, bytes: &[u8]) -> RequestSpec {
    RequestSpec::new(S, "realdebrid.add_torrent", Method::Put, format!("{BASE}/torrents/addTorrent"))
        .bearer(bearer)
        .body(Body::Raw { content_type: "application/x-bittorrent".into(), bytes: bytes.to_vec() })
        .timeout(UPLOAD_TIMEOUT)
}

/// Pick every file. Maglev's own file choice happens later, on the phone; picking all is also what makes a cached
/// torrent show as `downloaded` at once.
pub fn select_all(bearer: &str, id: &str) -> RequestSpec {
    RequestSpec::new(S, "realdebrid.select_files", Method::Post, format!("{BASE}/torrents/selectFiles/{}", path_id(id)))
        .bearer(bearer)
        .body(form(&[("files", "all")]))
}

pub fn info(bearer: &str, id: &str) -> RequestSpec {
    RequestSpec::new(S, "realdebrid.info", Method::Get, format!("{BASE}/torrents/info/{}", path_id(id))).bearer(bearer)
}

pub fn unrestrict(bearer: &str, link: &str) -> RequestSpec {
    RequestSpec::new(S, "realdebrid.unrestrict", Method::Post, format!("{BASE}/unrestrict/link"))
        .bearer(bearer)
        .body(form(&[("link", link)]))
}

pub fn delete(bearer: &str, id: &str) -> RequestSpec {
    RequestSpec::new(S, "realdebrid.delete", Method::Delete, format!("{BASE}/torrents/delete/{}", path_id(id))).bearer(bearer)
}

/// Real-Debrid ids are short letters and digits. Anything else is dropped so an id can never change the path.
fn path_id(id: &str) -> String {
    id.chars().filter(|c| c.is_ascii_alphanumeric()).collect()
}

// ---- answers ---------------------------------------------------------------------------------------------------

/// Map Real-Debrid's numeric `error_code` and the HTTP status.
pub fn map_error(status: u16, code: Option<i64>) -> DebridError {
    let c = match code {
        Some(8) => DebridCode::SignIn,
        Some(14) => DebridCode::AccountClosed,
        Some(9) | Some(20) | Some(26) | Some(29) => DebridCode::Plan,
        Some(21) => DebridCode::Limit,
        Some(18) | Some(23) | Some(36) => DebridCode::Quota,
        Some(22) => DebridCode::NetworkRefused,
        Some(-1) | Some(5) | Some(17) | Some(19) | Some(25) | Some(34) => DebridCode::Unavailable,
        Some(7) => DebridCode::Gone,
        Some(24) | Some(27) => DebridCode::Failed,
        Some(28) | Some(35) => DebridCode::Refused,
        Some(30) => DebridCode::InvalidSource,
        // "Torrent already active": the copy is on the account. The add finds it instead of failing.
        Some(33) => DebridCode::AlreadyOnService,
        _ => match status {
            // Real-Debrid answers 403 for "permission denied": a locked or non-premium account.
            403 => DebridCode::Plan,
            404 => DebridCode::Gone,
            s => code_from_status(s),
        },
    };
    let service_code = code.map(|n| n.to_string());
    DebridError::new(S, c, Some(status), service_code)
}

/// A 2xx answer's JSON (`Null` for 204 or an empty body), or the mapped error.
pub fn read(reply: &HttpReply) -> Result<Value, DebridError> {
    let parsed: Option<Value> = if reply.body.trim().is_empty() { None } else { serde_json::from_str(&reply.body).ok() };
    if (200..300).contains(&reply.status) {
        return match parsed {
            Some(v) => Ok(v),
            None if reply.body.trim().is_empty() => Ok(Value::Null),
            None => Err(DebridError::unreadable(S, Some(reply.status))),
        };
    }
    let code = parsed.as_ref().and_then(|v| v.get("error_code")).and_then(Value::as_i64);
    Err(map_error(reply.status, code).with_retry_after(reply.retry_after))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceStart {
    /// Secret: stays in Rust.
    pub device_code: String,
    pub user_code: String,
    pub verify_url: String,
    pub interval_sec: u64,
    pub expires_in_sec: u64,
}

pub fn parse_device_code(reply: &HttpReply) -> Result<DeviceStart, DebridError> {
    let v = read(reply)?;
    let s = |k: &str| v.get(k).and_then(Value::as_str).filter(|x| !x.is_empty()).map(str::to_string);
    // `direct_verification_url` already holds the code; the plain page asks for it.
    let url = s("direct_verification_url").or_else(|| s("verification_url"));
    match (s("device_code"), s("user_code"), url) {
        (Some(device_code), Some(user_code), Some(verify_url)) => Ok(DeviceStart {
            device_code,
            user_code,
            verify_url,
            interval_sec: v.get("interval").and_then(Value::as_u64).unwrap_or(5).max(1),
            expires_in_sec: v.get("expires_in").and_then(Value::as_u64).unwrap_or(600),
        }),
        _ => Err(DebridError::unreadable(S, Some(reply.status))),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialsPoll {
    Waiting,
    /// The app's own id and secret for this user. Secrets.
    Approved { client_id: String, client_secret: String },
}

/// Real-Debrid says only "an error" until the user approves, so any refusal is read as "keep waiting"; the session's
/// own clock ends it. A busy or unreachable service is still an error, so the screen can say so.
pub fn parse_credentials(reply: &HttpReply) -> Result<CredentialsPoll, DebridError> {
    match read(reply) {
        Ok(v) => match (v.get("client_id").and_then(Value::as_str), v.get("client_secret").and_then(Value::as_str)) {
            (Some(id), Some(secret)) if !id.is_empty() && !secret.is_empty() => {
                Ok(CredentialsPoll::Approved { client_id: id.to_string(), client_secret: secret.to_string() })
            }
            _ => Ok(CredentialsPoll::Waiting),
        },
        Err(e) if e.code == DebridCode::Unavailable => Err(e),
        Err(_) => Ok(CredentialsPoll::Waiting),
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in_sec: u64,
}

impl std::fmt::Debug for Tokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Tokens([key], expires_in_sec: {})", self.expires_in_sec)
    }
}

/// The `token` answer. "Sign in again" wipes the stored sign-in for every job, so only an answer that names the
/// sign-in itself counts: a 400 or 401 with `invalid_grant`, `invalid_client` or `bad_token`, or error code 8. A
/// refused network (code 22) says so. Anything else (a proxy's HTML page, a 404, a 403 with no code) keeps the key and
/// is tried again later.
pub fn parse_token(reply: &HttpReply) -> Result<Tokens, DebridError> {
    let v = match read(reply) {
        Ok(v) => v,
        Err(e) => return Err(token_error(reply, e)),
    };
    let s = |k: &str| v.get(k).and_then(Value::as_str).filter(|x| !x.is_empty()).map(str::to_string);
    match (s("access_token"), s("refresh_token")) {
        (Some(access_token), Some(refresh_token)) => Ok(Tokens {
            access_token,
            refresh_token,
            expires_in_sec: v.get("expires_in").and_then(Value::as_u64).unwrap_or(3600),
        }),
        _ => Err(DebridError::unreadable(S, Some(reply.status))),
    }
}

fn token_error(reply: &HttpReply, e: DebridError) -> DebridError {
    let word = serde_json::from_str::<Value>(&reply.body)
        .ok()
        .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_string));
    let revoked = e.service_code.as_deref() == Some("8")
        || (matches!(reply.status, 400 | 401) && matches!(word.as_deref(), Some("invalid_grant" | "invalid_client" | "bad_token")));
    if revoked {
        return DebridError::new(S, DebridCode::SignIn, e.http_status, e.service_code);
    }
    match e.code {
        DebridCode::NetworkRefused | DebridCode::AccountClosed => e,
        _ => DebridError::new(S, DebridCode::Unavailable, e.http_status, e.service_code).with_retry_after(e.retry_after),
    }
}

pub fn parse_account(reply: &HttpReply) -> Result<AccountInfo, DebridError> {
    let v = read(reply)?;
    let username = v.get("username").and_then(Value::as_str).ok_or_else(|| DebridError::unreadable(S, Some(reply.status)))?;
    let id = match v.get("id") {
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::String(s)) => s.clone(),
        _ => username.to_string(),
    };
    let premium = v.get("type").and_then(Value::as_str) == Some("premium");
    let until = if premium { v.get("expiration").and_then(Value::as_str).and_then(parse_iso8601) } else { None };
    Ok(AccountInfo {
        account_id: id,
        name: username.to_string(),
        plan: match v.get("type").and_then(Value::as_str) {
            Some("premium") => Plan::Paid,
            Some("free") => Plan::Free,
            _ => Plan::Unknown,
        },
        premium_until: until,
        is_trial: false,
    })
}

/// The `{id, uri}` of an add.
pub fn parse_added(reply: &HttpReply) -> Result<String, DebridError> {
    let v = read(reply)?;
    match v.get("id") {
        Some(Value::String(s)) if !s.is_empty() => Ok(s.clone()),
        Some(Value::Number(n)) => Ok(n.to_string()),
        _ => Err(DebridError::unreadable(S, Some(reply.status))),
    }
}

/// `selectFiles`: 204, or "action already done" when the files were picked before.
pub fn parse_selected(reply: &HttpReply) -> Result<(), DebridError> {
    match read(reply) {
        Ok(_) => Ok(()),
        Err(e) if e.service_code.as_deref() == Some("31") => Ok(()),
        Err(e) => Err(e),
    }
}

/// One torrent from `torrents` or `torrents/info`.
#[derive(Debug, Clone, PartialEq)]
pub struct Torrent {
    pub id: String,
    pub name: String,
    pub hash: String,
    pub size: u64,
    pub status: String,
    /// 0.0 to 1.0.
    pub progress: Option<f64>,
    pub seeders: Option<u64>,
    /// Only `torrents/info` lists files.
    pub files: Vec<RdFile>,
    /// Host links, in the order of the selected files. Each goes through `unrestrict`.
    pub links: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RdFile {
    pub id: i64,
    pub path: String,
    pub size: u64,
    pub selected: bool,
}

fn parse_torrent(v: &Value) -> Option<Torrent> {
    let id = match v.get("id")? {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => return None,
    };
    let files = v
        .get("files")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|f| {
                    Some(RdFile {
                        id: f.get("id").and_then(Value::as_i64)?,
                        path: f.get("path").and_then(Value::as_str).unwrap_or("").trim_start_matches('/').to_string(),
                        size: f.get("bytes").and_then(Value::as_u64).unwrap_or(0),
                        selected: f.get("selected").and_then(Value::as_i64).unwrap_or(0) == 1,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Some(Torrent {
        id,
        name: v.get("filename").and_then(Value::as_str).unwrap_or("").to_string(),
        hash: v.get("hash").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase(),
        size: v.get("bytes").and_then(Value::as_u64).unwrap_or(0),
        status: v.get("status").and_then(Value::as_str).unwrap_or("").to_string(),
        progress: v.get("progress").and_then(Value::as_f64).map(|p| (p / 100.0).clamp(0.0, 1.0)),
        seeders: v.get("seeders").and_then(Value::as_u64),
        files,
        links: v
            .get("links")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|l| l.as_str().map(str::to_string)).collect())
            .unwrap_or_default(),
    })
}

pub fn parse_info(reply: &HttpReply) -> Result<Torrent, DebridError> {
    parse_torrent(&read(reply)?).ok_or_else(|| DebridError::unreadable(S, Some(reply.status)))
}

/// A page of `torrents`. An empty account answers 204 with no body.
pub fn parse_list(reply: &HttpReply) -> Result<Vec<Torrent>, DebridError> {
    match read(reply)? {
        Value::Array(a) => Ok(a.iter().filter_map(parse_torrent).collect()),
        Value::Null => Ok(Vec::new()),
        _ => Err(DebridError::unreadable(S, Some(reply.status))),
    }
}

/// Where a torrent is, from `status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    /// Real-Debrid read the magnet and waits for a file choice. Maglev picks all.
    NeedsSelection,
    Working,
    Ready,
    Failed(DebridCode),
}

pub fn phase_of(status: &str) -> Phase {
    match status {
        "waiting_files_selection" => Phase::NeedsSelection,
        "downloaded" => Phase::Ready,
        "virus" => Phase::Failed(DebridCode::Refused),
        "magnet_error" | "error" | "dead" => Phase::Failed(DebridCode::Failed),
        "magnet_conversion" | "queued" | "downloading" | "compressing" | "uploading" => Phase::Working,
        other => {
            super::note_unknown_status(S, other);
            Phase::Working
        }
    }
}

/// What the links of a `downloaded` torrent stand for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadyFiles {
    /// One link per selected file, in order. Empty while Real-Debrid has not listed the links yet.
    Files(Vec<ServiceFile>),
    /// Real-Debrid packed several files into one archive: this one link is the whole torrent. Its name and size come
    /// from the archive itself (`unrestrict`), not from the files inside.
    Archive { link: String },
    /// Neither one link per file nor one for all. Pairing them by position could save a file under another file's
    /// name, so nothing is paired.
    Mismatch,
}

pub fn ready_files(t: &Torrent) -> ReadyFiles {
    let selected: Vec<&RdFile> = t.files.iter().filter(|f| f.selected).collect();
    if t.links.is_empty() {
        return ReadyFiles::Files(Vec::new());
    }
    if t.links.len() == 1 && selected.len() > 1 {
        return ReadyFiles::Archive { link: t.links[0].clone() };
    }
    if selected.len() != t.links.len() {
        return ReadyFiles::Mismatch;
    }
    ReadyFiles::Files(
        selected
            .iter()
            .zip(t.links.iter())
            .map(|(f, l)| ServiceFile { id: l.clone(), path: f.path.clone(), size: f.size })
            .collect(),
    )
}

/// The name an archive link is saved under when `unrestrict` gave none: the torrent's name, marked as an archive.
pub fn archive_name(torrent_name: &str) -> String {
    let base = if torrent_name.is_empty() { "archive" } else { torrent_name };
    let lower = base.to_ascii_lowercase();
    if lower.ends_with(".zip") || lower.ends_with(".rar") {
        base.to_string()
    } else {
        format!("{base}.zip")
    }
}

/// `unrestrict/link`. `download` is the direct link, a secret kept in memory only.
#[derive(Clone, PartialEq, Eq)]
pub struct Unrestricted {
    pub download: String,
    pub filename: String,
    /// 0 when not given.
    pub filesize: u64,
}

impl std::fmt::Debug for Unrestricted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Unrestricted([link], filesize: {})", self.filesize)
    }
}

pub fn parse_unrestrict(reply: &HttpReply) -> Result<Unrestricted, DebridError> {
    let v = read(reply)?;
    match v.get("download").and_then(Value::as_str) {
        Some(l) if !l.is_empty() => Ok(Unrestricted {
            download: l.to_string(),
            filename: v.get("filename").and_then(Value::as_str).unwrap_or("").to_string(),
            filesize: v.get("filesize").and_then(Value::as_u64).unwrap_or(0),
        }),
        _ => Err(DebridError::unreadable(S, Some(reply.status))),
    }
}

pub fn parse_ok(reply: &HttpReply) -> Result<(), DebridError> {
    read(reply).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(status: u16, body: &str) -> HttpReply {
        HttpReply { status, retry_after: None, body: body.to_string() }
    }

    #[test]
    fn requests_use_documented_paths_and_bearer() {
        assert_eq!(
            device_code().url(),
            "https://api.real-debrid.com/oauth/v2/device/code?client_id=X245A4XAIBGVM&new_credentials=yes"
        );
        let r = add_magnet("KEY", "magnet:?xt=urn:btih:abc");
        assert_eq!(r.base_url, "https://api.real-debrid.com/rest/1.0/torrents/addMagnet");
        assert_eq!(r.bearer.as_deref(), Some("KEY"));
        assert!(!format!("{r:?}").contains("KEY"));
        assert_eq!(add_torrent("K", b"d1:a").method, Method::Put);
        assert_eq!(delete("K", "ABC123").method, Method::Delete);
        assert_eq!(delete("K", "AB/../x").base_url, "https://api.real-debrid.com/rest/1.0/torrents/delete/ABx");
        let sel = String::from_utf8(select_all("K", "ABC").body_bytes().unwrap()).unwrap();
        assert_eq!(sel, "files=all");
        let t = String::from_utf8(token("cid", "sec", "dc").body_bytes().unwrap()).unwrap();
        assert!(t.contains("grant_type=http%3A%2F%2Foauth.net%2Fgrant_type%2Fdevice%2F1.0"));
    }

    #[test]
    fn stored_key_round_trips_and_hides_in_debug() {
        let k = OAuthKey { client_id: "CID".into(), client_secret: "SECRET".into(), refresh_token: "REFRESH".into() };
        let text = k.encode();
        assert_eq!(OAuthKey::decode(&text), Some(k.clone()));
        assert!(!format!("{k:?}").contains("SECRET"));
        assert_eq!(OAuthKey::decode("PRIVATETOKEN123"), None);
        assert_eq!(OAuthKey::decode("rdoauth1:a::c"), None);
    }

    #[test]
    fn parses_the_device_flow() {
        let body = r#"{"device_code":"DC-FIXTURE","user_code":"ABCDEFGH","interval":5,"expires_in":1800,"verification_url":"https://real-debrid.com/device","direct_verification_url":"https://real-debrid.com/device?code=ABCDEFGH"}"#;
        let d = parse_device_code(&reply(200, body)).unwrap();
        assert_eq!((d.user_code.as_str(), d.interval_sec, d.expires_in_sec), ("ABCDEFGH", 5, 1800));
        assert_eq!(d.verify_url, "https://real-debrid.com/device?code=ABCDEFGH");
        let pending = r#"{"error":"authorization_pending","error_code":1}"#;
        assert_eq!(parse_credentials(&reply(403, pending)).unwrap(), CredentialsPoll::Waiting);
        assert!(parse_credentials(&reply(503, "")).is_err());
        let ok = r#"{"client_id":"CID-FIXTURE","client_secret":"SECRET-FIXTURE"}"#;
        assert_eq!(
            parse_credentials(&reply(200, ok)).unwrap(),
            CredentialsPoll::Approved { client_id: "CID-FIXTURE".into(), client_secret: "SECRET-FIXTURE".into() }
        );
        let tok = r#"{"access_token":"ACCESS-FIXTURE","expires_in":3600,"token_type":"Bearer","refresh_token":"REFRESH-FIXTURE"}"#;
        let t = parse_token(&reply(200, tok)).unwrap();
        assert_eq!((t.access_token.as_str(), t.expires_in_sec), ("ACCESS-FIXTURE", 3600));
        assert_eq!(parse_token(&reply(400, r#"{"error":"invalid_grant"}"#)).unwrap_err().code, DebridCode::SignIn);
    }

    // Only an answer about the sign-in itself signs the user out; the rest keeps the key and waits.
    #[test]
    fn a_token_refusal_signs_out_only_when_it_names_the_sign_in() {
        let code = |status: u16, body: &str| parse_token(&reply(status, body)).unwrap_err().code;
        assert_eq!(code(401, r#"{"error":"bad_token","error_code":8}"#), DebridCode::SignIn);
        assert_eq!(code(400, r#"{"error":"invalid_client"}"#), DebridCode::SignIn);
        assert_eq!(code(403, "<!DOCTYPE html><html><title>Just a moment...</title></html>"), DebridCode::Unavailable);
        assert_eq!(code(404, "Not Found"), DebridCode::Unavailable);
        assert_eq!(code(403, r#"{"error":"permission_denied"}"#), DebridCode::Unavailable);
        assert_eq!(code(403, r#"{"error":"ip_not_allowed","error_code":22}"#), DebridCode::NetworkRefused);
        assert_eq!(code(503, ""), DebridCode::Unavailable);
    }

    #[test]
    fn maps_documented_error_codes() {
        let e = |status: u16, code: i64| read(&reply(status, &format!(r#"{{"error":"x","error_code":{code}}}"#))).unwrap_err().code;
        assert_eq!(e(401, 8), DebridCode::SignIn);
        assert_eq!(e(403, 14), DebridCode::AccountClosed);
        assert_eq!(e(403, 9), DebridCode::Plan);
        assert_eq!(e(503, 21), DebridCode::Limit);
        assert_eq!(e(403, 22), DebridCode::NetworkRefused);
        assert_eq!(e(503, 23), DebridCode::Quota);
        assert_eq!(e(429, 34), DebridCode::Unavailable);
        assert_eq!(e(404, 7), DebridCode::Gone);
        assert_eq!(e(451, 35), DebridCode::Refused);
        assert_eq!(e(400, 30), DebridCode::InvalidSource);
        assert_eq!(e(400, 33), DebridCode::AlreadyOnService);
        assert_eq!(e(400, 99), DebridCode::Unknown);
        assert_eq!(read(&reply(403, "")).unwrap_err().code, DebridCode::Plan);
        assert_eq!(read(&reply(401, "")).unwrap_err().code, DebridCode::SignIn);
        assert_eq!(read(&reply(204, "")).unwrap(), Value::Null);
    }

    #[test]
    fn parses_account() {
        let body = r#"{"id":4242,"username":"fixtureuser","email":"a@b.test","points":10,"locale":"en","avatar":"","type":"premium","premium":2592000,"expiration":"2027-01-03T00:00:00.000Z"}"#;
        let a = parse_account(&reply(200, body)).unwrap();
        assert_eq!((a.account_id.as_str(), a.name.as_str(), a.plan), ("4242", "fixtureuser", Plan::Paid));
        assert_eq!(a.premium_until, Some(1_798_934_400));
        let free = r#"{"id":1,"username":"u","type":"free","premium":0,"expiration":"2020-01-01T00:00:00.000Z"}"#;
        let a = parse_account(&reply(200, free)).unwrap();
        assert_eq!((a.plan, a.premium_until), (Plan::Free, None));
    }

    #[test]
    fn parses_info_and_pairs_links_with_selected_files() {
        let body = r#"{"id":"ABCDEF123","filename":"Show","hash":"AAAABBBB","bytes":300,"progress":100,"status":"downloaded",
            "files":[{"id":1,"path":"/Show/e1.mkv","bytes":100,"selected":1},{"id":2,"path":"/Show/readme.txt","bytes":1,"selected":0},{"id":3,"path":"/Show/e2.mkv","bytes":200,"selected":1}],
            "links":["https://real-debrid.com/d/AAA","https://real-debrid.com/d/BBB"]}"#;
        let t = parse_info(&reply(200, body)).unwrap();
        assert_eq!((t.hash.as_str(), t.progress), ("aaaabbbb", Some(1.0)));
        assert_eq!(phase_of(&t.status), Phase::Ready);
        let ReadyFiles::Files(files) = ready_files(&t) else { panic!("not paired") };
        assert_eq!(files.len(), 2);
        assert_eq!((files[1].path.as_str(), files[1].id.as_str(), files[1].size), ("Show/e2.mkv", "https://real-debrid.com/d/BBB", 200));
    }

    #[test]
    fn one_link_for_many_files_is_an_archive() {
        let body = r#"{"id":"X","filename":"Pack","bytes":50,"status":"downloaded",
            "files":[{"id":1,"path":"/a","bytes":20,"selected":1},{"id":2,"path":"/b","bytes":30,"selected":1}],"links":["https://real-debrid.com/d/ZZZ"]}"#;
        assert_eq!(ready_files(&parse_info(&reply(200, body)).unwrap()), ReadyFiles::Archive { link: "https://real-debrid.com/d/ZZZ".into() });
        assert_eq!(archive_name("Pack"), "Pack.zip");
        assert_eq!(archive_name("Pack.RAR"), "Pack.RAR");
        assert_eq!(archive_name(""), "archive.zip");
    }

    // Three files and two links: pairing by position would save a file under another one's name.
    #[test]
    fn links_that_do_not_match_the_files_are_never_paired() {
        let body = r#"{"id":"X","filename":"Pack","bytes":60,"status":"downloaded",
            "files":[{"id":1,"path":"/a","bytes":20,"selected":1},{"id":2,"path":"/b","bytes":20,"selected":1},{"id":3,"path":"/c","bytes":20,"selected":1}],
            "links":["https://real-debrid.com/d/A","https://real-debrid.com/d/B"]}"#;
        assert_eq!(ready_files(&parse_info(&reply(200, body)).unwrap()), ReadyFiles::Mismatch);
        let none = r#"{"id":"X","filename":"P","bytes":1,"status":"downloaded","files":[{"id":1,"path":"/a","bytes":1,"selected":1}],"links":[]}"#;
        assert_eq!(ready_files(&parse_info(&reply(200, none)).unwrap()), ReadyFiles::Files(Vec::new()));
    }

    #[test]
    fn status_values_follow_the_reference() {
        assert_eq!(phase_of("waiting_files_selection"), Phase::NeedsSelection);
        for s in ["magnet_conversion", "queued", "downloading", "compressing", "uploading"] {
            assert_eq!(phase_of(s), Phase::Working);
        }
        assert_eq!(phase_of("virus"), Phase::Failed(DebridCode::Refused));
        for s in ["magnet_error", "error", "dead"] {
            assert_eq!(phase_of(s), Phase::Failed(DebridCode::Failed));
        }
    }

    #[test]
    fn parses_add_list_unrestrict_and_select() {
        assert_eq!(parse_added(&reply(201, r#"{"id":"NEWID1","uri":"https://api.real-debrid.com/rest/1.0/torrents/info/NEWID1"}"#)).unwrap(), "NEWID1");
        assert!(parse_list(&reply(204, "")).unwrap().is_empty());
        let l = parse_list(&reply(200, r#"[{"id":"A1","filename":"x","hash":"ABC","bytes":5,"status":"downloading","progress":40}]"#)).unwrap();
        assert_eq!((l[0].hash.as_str(), l[0].progress), ("abc", Some(0.4)));
        let u = r#"{"id":"U","filename":"e1.mkv","filesize":100,"link":"https://real-debrid.com/d/AAA","host":"real-debrid.com","download":"https://fixture.download.real-debrid.com/d/U/e1.mkv"}"#;
        let un = parse_unrestrict(&reply(200, u)).unwrap();
        assert_eq!((un.download.as_str(), un.filename.as_str(), un.filesize), ("https://fixture.download.real-debrid.com/d/U/e1.mkv", "e1.mkv", 100));
        assert!(!format!("{un:?}").contains("fixture.download"));
        assert!(parse_selected(&reply(204, "")).is_ok());
        assert!(parse_selected(&reply(400, r#"{"error":"action_already_done","error_code":31}"#)).is_ok());
    }
}
