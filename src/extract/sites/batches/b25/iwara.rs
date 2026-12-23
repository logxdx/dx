//! Iwara through its API (`api.iwara.tv`): a video (`iwara.tv/video/<id>`, `www.`/`ecchi.` hosts), a user's videos
//! (`iwara.tv/profile/<name>[/videos]`) and a playlist (`iwara.tv/playlist/<uuid>`). A video's file list is signed with
//! an `X-Version` header, the SHA-1 of the file id, the link's expiry and the salt the site's player ships in the open.
//! Private or adult-gated videos answer LOGIN_REQUIRED; the API's Cloudflare check answers BLOCKED.

use super::common::{media, search};
use crate::extract::util::{abs_url, date_from_unix, enc, jstr, ju64, query_param, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Playlist, Result};
use serde_json::Value;
use sha1::{Digest, Sha1};

const API: &str = "https://api.iwara.tv";
const SALT: &str = "mSvL05GfEmeEmsEYfGCnVpEjYgTJraJN";
const PER_PAGE: u64 = 32;

#[derive(Debug, PartialEq)]
enum Kind {
    Video(String),
    User(String),
    Playlist(String),
}

fn kind(url: &str) -> Option<Kind> {
    if let Some(id) = search(url, &[r"^https?://(?:www\.|ecchi\.)?iwara\.tv/videos?/([a-zA-Z0-9]+)"]) {
        return Some(Kind::Video(id));
    }
    if let Some(u) = search(url, &[r"^https?://(?:www\.)?iwara\.tv/profile/([^/?#&]+)"]) {
        return Some(Kind::User(u));
    }
    search(url, &[r"^https?://(?:www\.)?iwara\.tv/playlist/([0-9a-f-]+)"]).map(Kind::Playlist)
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The `X-Version` signature of a file-list link: SHA-1 hex of `<file id>_<expires>_<salt>`.
fn x_version(file_url: &str) -> Option<String> {
    let u = url::Url::parse(file_url).ok()?;
    let last = u.path().trim_end_matches('/').rsplit('/').next()?.to_string();
    let expires = query_param(file_url, "expires")?;
    let mut h = Sha1::new();
    h.update(format!("{last}_{expires}_{SALT}").as_bytes());
    Some(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn quality(name: &str) -> i32 {
    match name {
        "preview" => 0,
        "360" => 1,
        "540" => 2,
        "Source" => 3,
        _ => -1,
    }
}

fn formats(files: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for f in files.as_array().into_iter().flatten() {
        let Some(src) = jstr(f, &["src", "view"]).or_else(|| jstr(f, &["src", "download"])) else { continue };
        let name = jstr(f, &["name"]).unwrap_or_else(|| "mp4".into());
        let ext = match jstr(f, &["type"]).as_deref() {
            Some("video/webm") => "webm",
            _ => "mp4",
        };
        let mut fm = Format::http(&name, &abs_url(&src), ext);
        fm.height = name.parse().ok();
        fm.preference = Some(quality(&name));
        out.push(fm);
    }
    out
}

/// A GET on the API, its JSON whatever the status (errors come as `{"message": "errors.x"}`).
async fn api(http: &Http, path: &str) -> Result<(u16, Value)> {
    http.get_json_status(&format!("{API}/{path}"), &[("Accept", "application/json"), ("Origin", "https://www.iwara.tv"), ("Referer", "https://www.iwara.tv/")])
        .await
        .map_err(|e| match e.code {
            // A Cloudflare challenge page (HTML) where JSON was expected.
            "HTTP_STATUS" | "EXTRACT_FAILED" => ExtractError::blocked("api.iwara.tv"),
            _ => e,
        })
}

async fn video(http: &Http, id: &str) -> Result<Extracted> {
    let (_, v) = api(http, &format!("video/{id}")).await?;
    match jstr(&v, &["message"]).as_deref() {
        None => {}
        Some("errors.privateVideo") => return Err(ExtractError::login("Iwara: private video; sign in (pass --cookies) if you may watch it")),
        Some("errors.notFound") => return Err(ExtractError::login("Iwara: video not found; it may need a signed-in account to view")),
        Some(m) => return Err(ExtractError::unavailable(format!("Iwara says: {m}"))),
    }
    let Some(file_url) = jstr(&v, &["fileUrl"]) else {
        if let Some(e) = jstr(&v, &["embedUrl"]) {
            return Ok(Extracted::Url { url: e });
        }
        return Err(ExtractError::unavailable("Iwara: this video is unplayable"));
    };
    let sig = x_version(&file_url).ok_or_else(|| ExtractError::parse("Iwara: unexpected file link"))?;
    let files = http
        .get_json(&file_url, &[("X-Version", sig.as_str()), ("Origin", "https://www.iwara.tv"), ("Referer", "https://www.iwara.tv/")])
        .await
        .map_err(|e| if e.code == "EXTRACT_FAILED" { ExtractError::blocked("files.iwara.tv") } else { e })?;
    let fmts = formats(&files);
    if fmts.is_empty() {
        return Err(ExtractError::unavailable("Iwara: the video has no files"));
    }
    let mut m = media("iwara", id, &jstr(&v, &["title"]).unwrap_or_else(|| id.to_string()), &format!("https://www.iwara.tv/video/{id}"));
    m.description = jstr(&v, &["body"]);
    m.uploader = jstr(&v, &["user", "name"]);
    m.uploader_id = jstr(&v, &["user", "username"]);
    m.tags = v["tags"].as_array().into_iter().flatten().filter_map(|t| jstr(t, &["id"])).collect();
    m.like_count = ju64(&v, &["numLikes"]);
    m.view_count = ju64(&v, &["numViews"]);
    m.timestamp = jstr(&v, &["createdAt"]).and_then(|t| unix_from_iso(&t));
    m.upload_date = m.timestamp.map(date_from_unix);
    m.thumbnail = jstr(&v, &["file", "id"]).map(|f| format!("https://files.iwara.tv/image/thumbnail/{f}/thumbnail-00.jpg"));
    m.age_limit = Some(if jstr(&v, &["rating"]).as_deref() == Some("ecchi") { 18 } else { 0 });
    m.formats = fmts;
    Ok(Extracted::Video(m))
}

fn page_entries(page: &Value) -> Vec<Entry> {
    page["results"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let id = jstr(r, &["id"])?;
            Some(Entry { url: format!("https://www.iwara.tv/video/{id}"), id: Some(id), title: jstr(r, &["title"]), uploader: jstr(r, &["user", "name"]), ..Default::default() })
        })
        .collect()
}

/// Every page of a listing, `query(page)` giving the API path of each.
async fn all_pages(http: &Http, first: Option<Value>, query: impl Fn(u64) -> String) -> Result<Vec<Entry>> {
    let mut out = Vec::new();
    let mut next = first;
    for page in 0..1000u64 {
        let p = match next.take() {
            Some(p) => p,
            None => api(http, &query(page)).await?.1,
        };
        let got = page_entries(&p);
        let count = ju64(&p, &["count"]);
        let n = got.len();
        out.extend(got);
        if n == 0 || (n as u64) < PER_PAGE || count.is_some_and(|c| out.len() as u64 >= c) {
            break;
        }
    }
    Ok(out)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Video(id) => video(http, &id).await,
        Kind::User(name) => {
            let (status, info) = api(http, &format!("profile/{}", enc(&name))).await?;
            let uid = jstr(&info, &["user", "id"]).ok_or_else(|| {
                if status == 404 {
                    ExtractError::unavailable("Iwara: no such user")
                } else {
                    ExtractError::parse(format!("Iwara: no user id ({})", jstr(&info, &["message"]).unwrap_or_default()))
                }
            })?;
            let entries = all_pages(http, None, |p| format!("videos?page={p}&sort=date&user={uid}&limit={PER_PAGE}")).await?;
            Ok(Extracted::Playlist(Playlist {
                id: name.clone(),
                title: jstr(&info, &["user", "name"]).unwrap_or(name.clone()),
                extractor: "iwara:user".into(),
                webpage_url: format!("https://www.iwara.tv/profile/{name}/videos"),
                uploader: jstr(&info, &["user", "name"]),
                entries,
            }))
        }
        Kind::Playlist(id) => {
            let (status, first) = api(http, &format!("playlist/{id}?page=0&limit={PER_PAGE}")).await?;
            if status == 404 {
                return Err(ExtractError::unavailable("Iwara: no such playlist"));
            }
            if let Some(m) = jstr(&first, &["message"]) {
                return Err(ExtractError::unavailable(format!("Iwara says: {m}")));
            }
            let title = jstr(&first, &["playlist", "title"]).or_else(|| jstr(&first, &["title", "name"])).or_else(|| jstr(&first, &["title"]));
            let entries = all_pages(http, Some(first), |p| format!("playlist/{id}?page={p}&limit={PER_PAGE}")).await?;
            Ok(Extracted::Playlist(Playlist {
                id: id.clone(),
                title: title.unwrap_or(id.clone()),
                extractor: "iwara:playlist".into(),
                webpage_url: format!("https://www.iwara.tv/playlist/{id}"),
                uploader: None,
                entries,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls() {
        assert_eq!(kind("https://www.iwara.tv/video/k2ayoueezfkx6gvq"), Some(Kind::Video("k2ayoueezfkx6gvq".into())));
        assert_eq!(kind("https://iwara.tv/video/1ywe1sbkqwumpdxz5/"), Some(Kind::Video("1ywe1sbkqwumpdxz5".into())));
        assert_eq!(kind("https://ecchi.iwara.tv/videos/abc123"), Some(Kind::Video("abc123".into())));
        assert_eq!(kind("https://iwara.tv/profile/user792540/videos"), Some(Kind::User("user792540".into())));
        assert_eq!(kind("https://www.iwara.tv/profile/lumymmd"), Some(Kind::User("lumymmd".into())));
        assert_eq!(
            kind("https://iwara.tv/playlist/458e5486-36a4-4ac0-b233-7e9eef01025f"),
            Some(Kind::Playlist("458e5486-36a4-4ac0-b233-7e9eef01025f".into()))
        );
        assert!(kind("https://www.iwara.tv/videos?sort=date").is_none());
    }

    #[test]
    fn signing_and_formats() {
        // hashlib.sha1(b"581d12b5-46f4-4f15-beb2-cfe2cde5d13d_1700000000_mSvL05GfEmeEmsEYfGCnVpEjYgTJraJN").hexdigest()
        let got = x_version("https://files.iwara.tv/file/581d12b5-46f4-4f15-beb2-cfe2cde5d13d?expires=1700000000&hash=abc").unwrap();
        assert_eq!(got, "725e7cf2869f57fa77075f175942cecfcfb91318");
        assert!(x_version("https://files.iwara.tv/file/x").is_none());
        let f = formats(&json!([
            {"name": "Source", "type": "video/mp4", "src": {"view": "//x.iwara.tv/view?filename=a_Source.mp4", "download": "//x/d"}},
            {"name": "540", "type": "video/mp4", "src": {"download": "//x.iwara.tv/d540"}},
            {"name": "preview", "type": "video/mp4", "src": {}}
        ]));
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].url, "https://x.iwara.tv/view?filename=a_Source.mp4");
        assert_eq!((f[1].height, f[1].url.as_str()), (Some(540), "https://x.iwara.tv/d540"));
        assert!(f[0].preference > f[1].preference);
        let e = page_entries(&json!({"count": 2, "results": [{"id": "a1", "title": "A"}, {"id": "b2"}]}));
        assert_eq!(e[0].url, "https://www.iwara.tv/video/a1");
        assert_eq!(e.len(), 2);
    }
}
