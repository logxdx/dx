//! Offcloud: request builders and answer parsers, all pure. `http::send` runs the requests.
//!
//! Offcloud's published reference (https://github.com/Offcloud/offcloud-api) is old: it sends the API key as `?key=`
//! and forms. Current clients send `Authorization: Bearer <key>` and JSON. Maglev sends the header only, because a key
//! in a URL ends up in server and proxy logs; `client` adds `?key=` only after the server answered 401 to the header.
//! Sign-in is a pasted API key only; Offcloud has no device or PIN flow.
//!
//! Calls used: `account/info`, `cloud` (add a magnet as a cloud download), `cloud/history` (every request with its
//! status: used both to find a copy by hash and to read a request's status, because it is the one list whose shape
//! several clients agree on), `cloud/explore/{id}` (the files and their direct links) and `cloud/remove/{id}`.
//! A plan limit comes back as `{"not_available": "<reason>"}`, any other refusal as `{"error": "<text>"}`.
//!
//! Not proved on a real account, so read leniently: the status words beyond `created`, `downloaded` and `error`, the
//! shape of `explore` for a single-file torrent, the answer of `remove`, and whether `?key=` still works.

use serde_json::Value;

use super::errors::{code_from_status, DebridCode, DebridError};
use super::http::{Body, HttpReply, Method, RequestSpec};
use super::time::parse_iso8601;
use super::{AccountInfo, Plan, Service, ServiceFile};

pub const BASE: &str = "https://offcloud.com/api";
const S: Service = Service::Offcloud;

fn authed(spec: RequestSpec, key: &str) -> RequestSpec {
    spec.bearer(key)
}

/// The same request with the key also in the query, for a server that only reads the old `?key=` form.
pub fn with_query_key(spec: RequestSpec, key: &str) -> RequestSpec {
    spec.query("key", key)
}

/// Offcloud ids are hex. Anything else is dropped so an id can never change the path.
fn path_id(id: &str) -> String {
    id.chars().filter(|c| c.is_ascii_alphanumeric()).collect()
}

fn json_string(s: &str) -> String {
    Value::String(s.to_string()).to_string()
}

// ---- request builders ------------------------------------------------------------------------------------------

pub fn account(key: &str) -> RequestSpec {
    authed(RequestSpec::new(S, "offcloud.account", Method::Get, format!("{BASE}/account/info")), key)
}

/// Start a cloud download of a magnet.
pub fn add(key: &str, magnet: &str) -> RequestSpec {
    authed(RequestSpec::new(S, "offcloud.cloud", Method::Post, format!("{BASE}/cloud")), key)
        .body(Body::Json(format!("{{\"url\":{}}}", json_string(magnet))))
}

pub fn history(key: &str) -> RequestSpec {
    authed(RequestSpec::new(S, "offcloud.history", Method::Get, format!("{BASE}/cloud/history")), key)
}

pub fn explore(key: &str, request_id: &str) -> RequestSpec {
    authed(RequestSpec::new(S, "offcloud.explore", Method::Get, format!("{BASE}/cloud/explore/{}", path_id(request_id))), key)
}

pub fn remove(key: &str, request_id: &str) -> RequestSpec {
    authed(RequestSpec::new(S, "offcloud.remove", Method::Get, format!("{BASE}/cloud/remove/{}", path_id(request_id))), key)
}

/// Offcloud takes links, not files: a .torrent the user opened goes as a magnet of its info-hash. The service finds
/// the peers itself.
pub fn magnet_for_hash(hash: &str) -> String {
    format!("magnet:?xt=urn:btih:{}", hash.to_ascii_lowercase())
}

/// A .torrent file as a magnet: its hash, its name (`dn`) and its trackers (`tr`), so Offcloud can find peers even when
/// the torrent is not in the DHT. A private torrent is refused: its trackers only let in the user's own client, so
/// Offcloud could never fetch it. A file that can't be read goes as the bare hash.
pub fn magnet_for_torrent(hash: &str, bytes: &[u8]) -> Result<String, DebridError> {
    let mut magnet = magnet_for_hash(hash);
    let Some(t) = read_torrent(bytes) else { return Ok(magnet) };
    if t.private {
        let mut e = DebridError::new(S, DebridCode::InvalidSource, None, None);
        e.message = "Offcloud can't fetch torrents from private trackers. Download it directly instead.".to_string();
        return Err(e);
    }
    if let Some(n) = t.name.filter(|n| !n.is_empty()) {
        magnet.push_str("&dn=");
        magnet.push_str(&super::http::percent_encode(&n));
    }
    for tr in t.trackers {
        magnet.push_str("&tr=");
        magnet.push_str(&super::http::percent_encode(&tr));
    }
    Ok(magnet)
}

/// What a magnet needs from a .torrent file.
#[derive(Debug, Default, PartialEq, Eq)]
struct TorrentInfo {
    name: Option<String>,
    trackers: Vec<String>,
    private: bool,
}

/// One bencoded value, borrowing from the file.
enum Ben<'a> {
    Int(i64),
    Bytes(&'a [u8]),
    List(Vec<Ben<'a>>),
    Dict(Vec<(&'a [u8], Ben<'a>)>),
}

impl<'a> Ben<'a> {
    fn get(&self, key: &str) -> Option<&Ben<'a>> {
        match self {
            Ben::Dict(d) => d.iter().find(|(k, _)| *k == key.as_bytes()).map(|(_, v)| v),
            _ => None,
        }
    }
    fn text(&self) -> Option<String> {
        match self {
            Ben::Bytes(b) => std::str::from_utf8(b).ok().map(str::to_string),
            _ => None,
        }
    }
}

/// A small bencode reader: enough for the top of a .torrent file. Nesting is capped so a hostile file can't exhaust
/// the stack.
fn bdecode(b: &[u8], at: usize, depth: u32) -> Option<(Ben<'_>, usize)> {
    if depth > 32 {
        return None;
    }
    match *b.get(at)? {
        b'i' => {
            let end = at + 1 + b[at + 1..].iter().position(|c| *c == b'e')?;
            let n = std::str::from_utf8(&b[at + 1..end]).ok()?.parse().ok()?;
            Some((Ben::Int(n), end + 1))
        }
        b'l' => {
            let mut i = at + 1;
            let mut out = Vec::new();
            while *b.get(i)? != b'e' {
                let (v, next) = bdecode(b, i, depth + 1)?;
                out.push(v);
                i = next;
            }
            Some((Ben::List(out), i + 1))
        }
        b'd' => {
            let mut i = at + 1;
            let mut out = Vec::new();
            while *b.get(i)? != b'e' {
                let (Ben::Bytes(k), next) = bdecode(b, i, depth + 1)? else { return None };
                let (v, after) = bdecode(b, next, depth + 1)?;
                out.push((k, v));
                i = after;
            }
            Some((Ben::Dict(out), i + 1))
        }
        b'0'..=b'9' => {
            let colon = at + b[at..].iter().position(|c| *c == b':')?;
            let len: usize = std::str::from_utf8(&b[at..colon]).ok()?.parse().ok()?;
            let start = colon + 1;
            let end = start.checked_add(len)?;
            Some((Ben::Bytes(b.get(start..end)?), end))
        }
        _ => None,
    }
}

fn read_torrent(bytes: &[u8]) -> Option<TorrentInfo> {
    let (top, _) = bdecode(bytes, 0, 0)?;
    let info = top.get("info")?;
    let mut trackers: Vec<String> = Vec::new();
    let mut push = |t: Option<String>| {
        if let Some(t) = t.filter(|t| !t.is_empty()) {
            if !trackers.contains(&t) {
                trackers.push(t);
            }
        }
    };
    push(top.get("announce").and_then(Ben::text));
    if let Some(Ben::List(tiers)) = top.get("announce-list") {
        for tier in tiers {
            if let Ben::List(urls) = tier {
                for u in urls {
                    push(u.text());
                }
            }
        }
    }
    Some(TorrentInfo {
        name: info.get("name.utf-8").or_else(|| info.get("name")).and_then(Ben::text),
        trackers,
        private: matches!(info.get("private"), Some(Ben::Int(1))),
    })
}

// ---- answers ---------------------------------------------------------------------------------------------------

/// Map an `{error}` text or a `not_available` reason, and the HTTP status. Offcloud sends words, not codes, so this
/// matches on the parts that say what happened.
pub fn map_error(status: u16, error: Option<&str>, not_available: Option<&str>) -> DebridError {
    let c = if let Some(reason) = not_available {
        match reason {
            // Out of links or cloud space for the plan: the account is full until a slot frees or the plan grows.
            "links" | "cloud" => DebridCode::Limit,
            _ => DebridCode::Plan,
        }
    } else {
        let e = error.unwrap_or("").to_ascii_lowercase();
        if e.contains("not authorized") || e.contains("not authenticated") || e.contains("noauth") || e.contains("invalid api key") {
            DebridCode::SignIn
        } else if e.contains("ip address needs to be registered") {
            DebridCode::Confirm
        } else if e.contains("quota") {
            DebridCode::Quota
        } else if e.contains("premium") {
            DebridCode::Plan
        } else if e.contains("not found") || e.contains("does not exist") {
            DebridCode::Gone
        } else if e.contains("not available on the server") {
            DebridCode::Failed
        } else {
            match status {
                // Current clients read 401 and 403 as a refused key.
                401 | 403 => DebridCode::SignIn,
                404 => DebridCode::Gone,
                s => code_from_status(s),
            }
        }
    };
    let service_code = not_available.map(|r| format!("not_available:{r}"));
    DebridError::new(S, c, Some(status), service_code)
}

/// The JSON of an answer, or the mapped error. An `{error}` or `{not_available}` object is an error even on HTTP 200.
pub fn read(reply: &HttpReply) -> Result<Value, DebridError> {
    let v: Value = match serde_json::from_str(&reply.body) {
        Ok(v) => v,
        Err(_) => {
            let code = if (200..300).contains(&reply.status) { DebridCode::Unknown } else { code_from_status(reply.status) };
            let code = if matches!(reply.status, 401 | 403) { DebridCode::SignIn } else { code };
            return Err(DebridError::new(S, code, Some(reply.status), None).with_retry_after(reply.retry_after));
        }
    };
    if let Value::Object(o) = &v {
        let na = o.get("not_available").and_then(Value::as_str);
        let err = o.get("error").and_then(Value::as_str);
        if na.is_some() || err.is_some() {
            return Err(map_error(reply.status, err, na).with_retry_after(reply.retry_after));
        }
    }
    if !(200..300).contains(&reply.status) {
        return Err(map_error(reply.status, None, None).with_retry_after(reply.retry_after));
    }
    Ok(v)
}

pub fn parse_account(reply: &HttpReply) -> Result<AccountInfo, DebridError> {
    let v = read(reply)?;
    let id = match v.get("user_id").or_else(|| v.get("userId")) {
        Some(Value::String(s)) if !s.is_empty() => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => return Err(DebridError::unreadable(S, Some(reply.status))),
    };
    let premium = v.get("is_premium").and_then(Value::as_bool);
    let until = v.get("expiration_date").and_then(Value::as_str).and_then(|d| {
        if d.contains('T') { parse_iso8601(d) } else { parse_iso8601(&format!("{d}T00:00:00Z")) }
    });
    let name = v.get("email").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| id.clone());
    Ok(AccountInfo {
        account_id: id,
        name,
        plan: match premium {
            Some(true) => Plan::Paid,
            Some(false) => Plan::Free,
            None => Plan::Unknown,
        },
        premium_until: if premium == Some(true) { until } else { None },
        is_trial: false,
    })
}

/// One cloud request, from the add answer or the history list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub id: String,
    pub name: String,
    pub status: String,
    /// The magnet it was made from, used to find a copy by hash.
    pub original: String,
    /// A direct link Offcloud may give for a single file. Secret: memory only.
    pub url: Option<String>,
    /// The download server, when listed. With the id and name it makes the single-file link.
    pub server: Option<String>,
}

impl Request {
    /// The info-hash in `originalLink`, as lower-case hex. A magnet may carry it as 40 hex or 32 base32 characters.
    pub fn hash(&self) -> Option<String> {
        let at = self.original.to_ascii_lowercase().find("btih:")? + 5;
        let h: String = self.original[at..].chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
        crate::source::normalize_btih(&h)
    }
}

fn parse_request(v: &Value) -> Option<Request> {
    let s = |k: &str| v.get(k).and_then(Value::as_str).filter(|x| !x.is_empty()).map(str::to_string);
    Some(Request {
        id: s("requestId")?,
        name: s("fileName").unwrap_or_default(),
        status: s("status").unwrap_or_default().to_ascii_lowercase(),
        original: s("originalLink").unwrap_or_default(),
        url: s("url"),
        server: s("server"),
    })
}

pub fn parse_added(reply: &HttpReply) -> Result<Request, DebridError> {
    parse_request(&read(reply)?).ok_or_else(|| DebridError::unreadable(S, Some(reply.status)))
}

/// `cloud/history`: a bare list. Some clients have seen it wrapped in `{history: [...]}` or `{requests: [...]}`.
pub fn parse_history(reply: &HttpReply) -> Result<Vec<Request>, DebridError> {
    let v = read(reply)?;
    let list = match &v {
        Value::Array(a) => a,
        Value::Object(o) => match o.get("history").or_else(|| o.get("requests")).and_then(Value::as_array) {
            Some(a) => a,
            None => return Err(DebridError::unreadable(S, Some(reply.status))),
        },
        Value::Null => return Ok(Vec::new()),
        _ => return Err(DebridError::unreadable(S, Some(reply.status))),
    };
    Ok(list.iter().filter_map(parse_request).collect())
}

pub fn find_by_hash<'a>(list: &'a [Request], hash: &str) -> Option<&'a Request> {
    list.iter().find(|r| r.hash().map(|h| h.eq_ignore_ascii_case(hash)).unwrap_or(false))
}

pub fn find_by_id<'a>(list: &'a [Request], id: &str) -> Option<&'a Request> {
    list.iter().find(|r| r.id == id)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Working,
    Ready,
    Failed,
}

pub fn phase_of(status: &str) -> Phase {
    match status {
        "downloaded" => Phase::Ready,
        "error" | "canceled" | "cancelled" => Phase::Failed,
        "created" | "queued" | "downloading" | "processing" => Phase::Working,
        other => {
            super::note_unknown_status(S, other);
            Phase::Working
        }
    }
}

/// The last path part of a link, decoded, as a file name.
fn name_from_url(url: &str, request_id: &str) -> String {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    // Links look like https://<server>.offcloud.com/cloud/download/<requestId>/<folder>/<file>: keep what follows the id.
    let tail = match path.find(&format!("/{request_id}/")) {
        Some(i) => &path[i + request_id.len() + 2..],
        None => path.rsplit('/').next().unwrap_or(path),
    };
    percent_decode(tail)
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Some(n) = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(n);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// One file of a finished request. `url` is its direct link: a secret, memory only, fetched again for every download.
#[derive(Clone, PartialEq, Eq)]
pub struct OcFile {
    pub path: String,
    /// 0 when the list gives none.
    pub size: u64,
    pub url: String,
}

impl std::fmt::Debug for OcFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "OcFile({:?}, {}, [link])", self.path, self.size)
    }
}

impl OcFile {
    /// What the job keeps: the path stands for the file, and the link is looked up again when a download needs it.
    pub fn to_service_file(&self) -> ServiceFile {
        ServiceFile { id: self.path.clone(), path: self.path.clone(), size: self.size }
    }
}

/// `cloud/explore/{id}`: a list of direct links (the documented shape), or `{files: [{path, name, size, url}]}`.
pub fn parse_explore(reply: &HttpReply, request_id: &str) -> Result<Vec<OcFile>, DebridError> {
    let v = read(reply)?;
    let files = match &v {
        Value::Array(a) => a
            .iter()
            .filter_map(Value::as_str)
            .filter(|u| !u.is_empty())
            .map(|u| OcFile { url: u.to_string(), path: name_from_url(u, request_id), size: 0 })
            .collect(),
        Value::Object(o) => o
            .get("files")
            .and_then(Value::as_array)
            .ok_or_else(|| DebridError::unreadable(S, Some(reply.status)))?
            .iter()
            .filter_map(|f| {
                let url = f.get("url").and_then(Value::as_str).filter(|u| !u.is_empty())?;
                let path = f
                    .get("path")
                    .or_else(|| f.get("name"))
                    .and_then(Value::as_str)
                    .map(|p| p.trim_start_matches('/').to_string())
                    .unwrap_or_else(|| name_from_url(url, request_id));
                Some(OcFile { url: url.to_string(), path, size: f.get("size").and_then(Value::as_u64).unwrap_or(0) })
            })
            .collect(),
        _ => return Err(DebridError::unreadable(S, Some(reply.status))),
    };
    Ok(files)
}

/// The link of a single-file download, from the request itself, when `explore` has no list for it.
pub fn single_file(r: &Request) -> Option<OcFile> {
    let url = match (&r.url, &r.server) {
        (Some(u), _) if u.starts_with("https://") || u.starts_with("http://") => u.clone(),
        (_, Some(server)) if !r.name.is_empty() => format!(
            "https://{}.offcloud.com/cloud/download/{}/{}",
            path_id(server),
            path_id(&r.id),
            super::http::percent_encode(&r.name)
        ),
        _ => return None,
    };
    Some(OcFile { url, path: r.name.clone(), size: 0 })
}

pub fn parse_ok(reply: &HttpReply) -> Result<(), DebridError> {
    if reply.body.trim().is_empty() && (200..300).contains(&reply.status) {
        return Ok(());
    }
    read(reply).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(status: u16, body: &str) -> HttpReply {
        HttpReply { status, retry_after: None, body: body.to_string() }
    }

    const HASH: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn requests_send_the_key_as_a_header_and_hide_it() {
        let r = add("KEY-FIXTURE", "magnet:?xt=urn:btih:abc");
        assert_eq!(r.base_url, "https://offcloud.com/api/cloud");
        assert_eq!(r.bearer.as_deref(), Some("KEY-FIXTURE"));
        assert!(!r.url().contains("KEY-FIXTURE"));
        assert!(with_query_key(r.clone(), "KEY-FIXTURE").url().contains("key=KEY-FIXTURE"));
        assert!(!format!("{r:?}").contains("KEY-FIXTURE"));
        assert_eq!(String::from_utf8(r.body_bytes().unwrap()).unwrap(), r#"{"url":"magnet:?xt=urn:btih:abc"}"#);
        assert_eq!(explore("K", "abc/../d").base_url, "https://offcloud.com/api/cloud/explore/abcd");
        assert_eq!(magnet_for_hash("ABC"), "magnet:?xt=urn:btih:abc");
    }

    #[test]
    fn maps_errors_and_plan_limits() {
        let e = |status: u16, body: &str| read(&reply(status, body)).unwrap_err().code;
        assert_eq!(e(200, r#"{"error":"User not authorized"}"#), DebridCode::SignIn);
        assert_eq!(e(401, "<html>"), DebridCode::SignIn);
        assert_eq!(e(200, r#"{"not_available":"premium"}"#), DebridCode::Plan);
        assert_eq!(e(200, r#"{"not_available":"links"}"#), DebridCode::Limit);
        assert_eq!(e(200, r#"{"not_available":"cloud"}"#), DebridCode::Limit);
        assert_eq!(e(200, r#"{"error":"Purchase a premium downloading addon to continue with this operation."}"#), DebridCode::Plan);
        assert_eq!(e(200, r#"{"error":"You have exceeded your daily quota for this host"}"#), DebridCode::Quota);
        assert_eq!(e(200, r#"{"error":"IP address needs to be registered. Check your email for further information."}"#), DebridCode::Confirm);
        assert_eq!(e(503, ""), DebridCode::Unavailable);
        assert_eq!(e(200, r#"{"error":"something new"}"#), DebridCode::Unknown);
    }

    #[test]
    fn parses_account() {
        let body = r#"{"user_id":"u-fixture","is_premium":true,"expiration_date":"2027-01-03","can_download":true}"#;
        let a = parse_account(&reply(200, body)).unwrap();
        assert_eq!((a.account_id.as_str(), a.plan, a.premium_until), ("u-fixture", Plan::Paid, Some(1_798_934_400)));
        let free = r#"{"user_id":"u2","is_premium":false,"expiration_date":"","can_download":false}"#;
        let a = parse_account(&reply(200, free)).unwrap();
        assert_eq!((a.plan, a.premium_until), (Plan::Free, None));
    }

    #[test]
    fn parses_add_history_and_finds_by_hash() {
        let added = format!(r#"{{"requestId":"5f1a2b","fileName":"ubuntu.iso","status":"downloaded","originalLink":"magnet:?xt=urn:btih:{}&dn=u"}}"#, HASH.to_uppercase());
        let r = parse_added(&reply(200, &added)).unwrap();
        assert_eq!((r.id.as_str(), phase_of(&r.status)), ("5f1a2b", Phase::Ready));
        assert_eq!(r.hash().as_deref(), Some(HASH));
        let hist = format!(r#"[{{"requestId":"a1","fileName":"x","status":"downloading","originalLink":"magnet:?xt=urn:btih:{HASH}","createdOn":"2026-12-01T10:00:00Z"}},{{"requestId":"b2","status":"queued","originalLink":"https://example.test/file"}}]"#);
        let l = parse_history(&reply(200, &hist)).unwrap();
        assert_eq!(find_by_hash(&l, HASH).map(|r| r.id.as_str()), Some("a1"));
        assert_eq!(find_by_id(&l, "b2").map(|r| phase_of(&r.status)), Some(Phase::Working));
        assert!(parse_history(&reply(200, r#"{"error":"User not authorized"}"#)).is_err());
        assert_eq!(phase_of("error"), Phase::Failed);
        assert_eq!(phase_of("canceled"), Phase::Failed);
        assert_eq!(phase_of("created"), Phase::Working);
    }

    #[test]
    fn parses_explore_in_both_shapes() {
        let list = r#"["https://fx1.offcloud.com/cloud/download/5f1a2b/Show/Episode%201.mkv","https://fx1.offcloud.com/cloud/download/5f1a2b/Show/readme.txt"]"#;
        let f = parse_explore(&reply(200, list), "5f1a2b").unwrap();
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].path, "Show/Episode 1.mkv");
        assert_eq!(f[0].url, "https://fx1.offcloud.com/cloud/download/5f1a2b/Show/Episode%201.mkv");
        // The job keeps the path, never the link.
        assert_eq!(f[0].to_service_file().id, "Show/Episode 1.mkv");
        assert!(!format!("{:?}", f[0]).contains("offcloud.com"));
        let detailed = r#"{"files":[{"path":"/Show/e1.mkv","size":100,"url":"https://fx1.offcloud.com/cloud/download/5f1a2b/Show/e1.mkv"}]}"#;
        let f = parse_explore(&reply(200, detailed), "5f1a2b").unwrap();
        assert_eq!((f[0].path.as_str(), f[0].size), ("Show/e1.mkv", 100));
        let r = Request { id: "5f1a2b".into(), name: "ubuntu.iso".into(), status: "downloaded".into(), original: String::new(), url: None, server: Some("fx1".into()) };
        assert_eq!(single_file(&r).unwrap().url, "https://fx1.offcloud.com/cloud/download/5f1a2b/ubuntu.iso");
    }

    #[test]
    fn finds_a_base32_hash_in_the_original_link() {
        // The base32 form of 0123456789abcdef0123456789abcdef01234567.
        let r = Request {
            id: "a".into(),
            name: String::new(),
            status: String::new(),
            original: "magnet:?xt=urn:btih:AERUKZ4JVPG66AJDIVTYTK6N54ASGRLH&dn=x".into(),
            url: None,
            server: None,
        };
        assert_eq!(r.hash().as_deref(), Some(HASH));
    }

    // d8:announce...4:infod4:name...7:privatei1eee
    fn torrent(private: bool) -> Vec<u8> {
        let mut info = b"d4:name9:Show S01E".to_vec();
        if private {
            info.extend_from_slice(b"7:privatei1e");
        }
        info.extend_from_slice(b"6:pieces0:e");
        let mut t = b"d8:announce30:udp://tracker.example.test:801".to_vec();
        t.extend_from_slice(b"13:announce-listll30:udp://tracker.example.test:801el25:http://b.example.test/annee");
        t.extend_from_slice(b"4:info");
        t.extend_from_slice(&info);
        t.push(b'e');
        t
    }

    #[test]
    fn a_torrent_file_goes_as_a_magnet_with_its_name_and_trackers() {
        let m = magnet_for_torrent(HASH, &torrent(false)).unwrap();
        assert_eq!(
            m,
            format!("magnet:?xt=urn:btih:{HASH}&dn=Show%20S01E&tr=udp%3A%2F%2Ftracker.example.test%3A801&tr=http%3A%2F%2Fb.example.test%2Fann")
        );
        // A file that isn't bencode still goes, as the bare hash.
        assert_eq!(magnet_for_torrent(HASH, b"not a torrent").unwrap(), magnet_for_hash(HASH));
        assert!(magnet_for_torrent(HASH, b"llllllllllllllllllllllllllllllllllllllllllllllllllllllllllllllllllllllllllllllll").is_ok());
    }

    #[test]
    fn a_private_torrent_is_refused_in_plain_words() {
        let e = magnet_for_torrent(HASH, &torrent(true)).unwrap_err();
        assert_eq!(e.code, DebridCode::InvalidSource);
        assert_eq!(e.message, "Offcloud can't fetch torrents from private trackers. Download it directly instead.");
    }
}
