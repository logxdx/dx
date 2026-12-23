//! RedGifs clips (`redgifs.com/watch/<id>`, `/ifr/<id>`, `v3.redgifs.com/watch/<id>`, `thumbs2.redgifs.com/<Id>.mp4`),
//! a user's clips (`redgifs.com/users/<name>[?order=..&type=..&page=N]`) and a tag search
//! (`redgifs.com/browse?tags=<tags>[&order=..&type=..&page=N]`), through the public API with the temporary token the
//! site's own player fetches. With `page=N` a list is that page only; a search without one reads its first 25 pages
//! (2000 clips). All of it is adult content.

use crate::extract::util::{date_from_unix, enc, host, jnum, jstr, path_parts, query_param};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

const API: &str = "https://api.redgifs.com/v2";

fn gif_id(url: &str) -> Option<String> {
    let h = host(url);
    let p = path_parts(url);
    let raw = match (h.as_str(), p.as_slice()) {
        ("redgifs.com" | "v3.redgifs.com", [w, id, ..]) if w == "watch" || w == "ifr" => id.clone(),
        ("thumbs2.redgifs.com" | "thumbs3.redgifs.com" | "thumbs4.redgifs.com" | "media.redgifs.com", [file]) => {
            file.split(['.', '-']).next()?.to_string()
        }
        _ => return None,
    };
    let id = raw.to_ascii_lowercase();
    (id.len() >= 3 && id.chars().all(|c| c.is_ascii_alphanumeric())).then_some(id)
}

/// A list page: a user's clips or a tag search.
#[derive(Debug, PartialEq)]
enum List {
    User(String),
    Search(String),
}

fn list_kind(url: &str) -> Option<List> {
    if host(url) != "redgifs.com" {
        return None;
    }
    match path_parts(url).as_slice() {
        [u, name] if u == "users" && !name.is_empty() => Some(List::User(name.clone())),
        [b] if b == "browse" => query_param(url, "tags").filter(|t| !t.is_empty()).map(List::Search),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    gif_id(url).is_some() || list_kind(url).is_some()
}

/// The API query of a list (its own defaults, then the page's options) and the one page asked for, if any.
fn list_query(url: &str, list: &List) -> (Vec<(String, String)>, Option<u32>) {
    let mut q: Vec<(String, String)> = Vec::new();
    let order_default = match list {
        List::User(_) => "recent",
        List::Search(t) => {
            q.push(("search_text".into(), t.clone()));
            "trending"
        }
    };
    q.push(("order".into(), query_param(url, "order").unwrap_or_else(|| order_default.into())));
    if let Some(t) = query_param(url, "type") {
        q.push(("type".into(), t));
    }
    (q, query_param(url, "page").and_then(|p| p.parse().ok()).filter(|p| *p > 0))
}

async fn token(http: &Http) -> Result<String> {
    let auth = http.get_json(&format!("{API}/auth/temporary"), &[("Referer", "https://www.redgifs.com/")]).await?;
    jstr(&auth, &["token"]).map(|t| format!("Bearer {t}")).ok_or_else(|| ExtractError::parse("RedGifs: no temporary token"))
}

async fn list(http: &Http, url: &str, l: List) -> Result<Extracted> {
    let (q, only) = list_query(url, &l);
    let is_user = matches!(l, List::User(_));
    let (ep, name, max_pages) = match &l {
        List::User(u) => (format!("users/{u}/search"), u.clone(), 200),
        List::Search(t) => ("gifs/search".to_string(), t.clone(), 25),
    };
    let mut bearer = token(http).await?;
    let qs: String = q.iter().map(|(k, v)| format!("&{k}={}", enc(v))).collect();
    let mut entries = Vec::new();
    let mut page = only.unwrap_or(1);
    let mut retried = false;
    loop {
        let api = format!("{API}/{ep}?count=80&page={page}{qs}");
        let (status, d) = http
            .get_json_status(&api, &[("Authorization", &bearer), ("Referer", "https://www.redgifs.com/"), ("Origin", "https://www.redgifs.com")])
            .await?;
        if status == 401 && !retried {
            retried = true;
            bearer = token(http).await?;
            continue;
        }
        if status == 404 {
            return Err(ExtractError::unavailable(format!("RedGifs: no user or search {name}")));
        }
        if let Some(e) = d.get("error") {
            let msg = jstr(e, &["description"]).or_else(|| jstr(e, &["message"])).or_else(|| e.as_str().map(str::to_string)).unwrap_or_default();
            return Err(ExtractError::unavailable(format!("RedGifs said: {msg}")));
        }
        let gifs = d["gifs"].as_array().cloned().unwrap_or_default();
        for g in &gifs {
            let Some(id) = jstr(g, &["id"]) else { continue };
            entries.push(Entry {
                url: format!("https://www.redgifs.com/watch/{id}"),
                title: jstr(g, &["description"]).and_then(|d| crate::extract::util::title_from_text(&d, 80)),
                duration: jnum(g, &["duration"]),
                uploader: jstr(g, &["userName"]),
                id: Some(id),
            });
        }
        let pages = jnum(&d, &["pages"]).unwrap_or(0.0) as u32;
        if only.is_some() || gifs.is_empty() || page >= pages || page >= max_pages {
            break;
        }
        page += 1;
    }
    let query = url.split_once('?').map(|(_, q)| q.split('#').next().unwrap_or(q).to_string());
    let pid = match query {
        Some(q) if is_user => format!("{name}?{q}"),
        Some(q) => q,
        None => name.clone(),
    };
    Ok(Extracted::Playlist(Playlist {
        id: pid,
        title: name.clone(),
        extractor: if is_user { "RedGifsUser".into() } else { "RedGifsSearch".into() },
        webpage_url: url.to_string(),
        uploader: is_user.then(|| name.clone()),
        entries,
    }))
}

fn formats_of(g: &Value) -> Vec<Format> {
    let height = jnum(g, &["height"]).map(|h| h as u32);
    let width = jnum(g, &["width"]).map(|w| w as u32);
    let mut out = Vec::new();
    for (id, cap, pref) in [("sd", Some(480u32), -1), ("hd", None, 0)] {
        let Some(u) = jstr(g, &["urls", id]) else { continue };
        let mut f = Format::http(id, &u, "mp4");
        f.height = match (height, cap) {
            (Some(h), Some(c)) => Some(h.min(c)),
            (h, _) => h,
        };
        f.width = match (width, height, f.height) {
            (Some(w), Some(h), Some(fh)) if h > 0 => Some((w as u64 * fh as u64 / h as u64) as u32),
            _ => width,
        };
        if g["hasAudio"].as_bool() == Some(false) {
            f.acodec = Some("none".into());
        }
        f.preference = Some(pref);
        out.push(f);
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(l) = list_kind(url) {
        return list(http, url, l).await;
    }
    let id = gif_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let auth = http.get_json(&format!("{API}/auth/temporary"), &[("Referer", "https://www.redgifs.com/")]).await?;
    let token = jstr(&auth, &["token"]).ok_or_else(|| ExtractError::parse("RedGifs: no temporary token"))?;
    let bearer = format!("Bearer {token}");
    let page = format!("https://www.redgifs.com/watch/{id}");
    let (status, d) = http
        .get_json_status(
            &format!("{API}/gifs/{id}?views=yes"),
            &[("Authorization", &bearer), ("Referer", "https://www.redgifs.com/"), ("Origin", "https://www.redgifs.com"), ("x-customheader", &page)],
        )
        .await?;
    if status == 404 || status == 410 {
        return Err(ExtractError::unavailable(format!("RedGifs: {id} was removed or does not exist")));
    }
    if let Some(e) = d.get("error") {
        let msg = jstr(e, &["description"]).or_else(|| jstr(e, &["message"])).or_else(|| e.as_str().map(str::to_string)).unwrap_or_default();
        return Err(ExtractError::unavailable(format!("RedGifs: {msg}")));
    }
    let g = &d["gif"];
    let formats = formats_of(g);
    if formats.is_empty() {
        return Err(ExtractError::unavailable(format!("RedGifs: {id} has no video")));
    }
    let ts = jnum(g, &["createDate"]).map(|t| t as i64);
    let tags: Vec<String> = g["tags"].as_array().into_iter().flatten().filter_map(|t| t.as_str().map(str::to_string)).collect();
    let user = jstr(g, &["userName"]);
    Ok(Extracted::Video(Media {
        id: jstr(g, &["id"]).unwrap_or(id.clone()),
        title: jstr(g, &["description"])
            .and_then(|d| crate::extract::util::title_from_text(&d, 80))
            .or_else(|| (!tags.is_empty()).then(|| tags.iter().take(5).cloned().collect::<Vec<_>>().join(", ")))
            .unwrap_or_else(|| id.clone()),
        extractor: "redgifs".into(),
        webpage_url: page,
        uploader: user.clone(),
        uploader_id: user,
        description: jstr(g, &["description"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(g, &["duration"]),
        view_count: jnum(g, &["views"]).map(|x| x as u64),
        like_count: jnum(g, &["likes"]).map(|x| x as u64),
        thumbnail: jstr(g, &["urls", "poster"]).or_else(|| jstr(g, &["urls", "thumbnail"])),
        tags,
        age_limit: Some(18),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ids() {
        assert_eq!(gif_id("https://www.redgifs.com/watch/squeakyhelplesswisent").as_deref(), Some("squeakyhelplesswisent"));
        assert_eq!(gif_id("https://redgifs.com/ifr/SqueakyHelplessWisent?x=1").as_deref(), Some("squeakyhelplesswisent"));
        assert_eq!(gif_id("https://thumbs2.redgifs.com/SqueakyHelplessWisent-mobile.mp4").as_deref(), Some("squeakyhelplesswisent"));
        assert_eq!(gif_id("https://www.redgifs.com/users/someone"), None);
    }

    #[test]
    fn lists() {
        assert_eq!(list_kind("https://www.redgifs.com/users/lamsinka89"), Some(List::User("lamsinka89".into())));
        assert_eq!(list_kind("https://www.redgifs.com/users/lamsinka89?order=best&type=g"), Some(List::User("lamsinka89".into())));
        assert_eq!(list_kind("https://www.redgifs.com/browse?type=g&order=latest&tags=Lesbian&page=2"), Some(List::Search("Lesbian".into())));
        assert_eq!(list_kind("https://www.redgifs.com/browse?order=latest"), None);
        assert_eq!(list_kind("https://www.redgifs.com/watch/abc"), None);
        assert!(matches("https://www.redgifs.com/browse?tags=Lesbian"));
        let (q, page) = list_query("https://www.redgifs.com/browse?type=g&order=latest&tags=Lesbian&page=2", &List::Search("Lesbian".into()));
        assert_eq!(page, Some(2));
        assert!(q.contains(&("order".to_string(), "latest".to_string())) && q.contains(&("search_text".to_string(), "Lesbian".to_string())));
        let (q, page) = list_query("https://www.redgifs.com/users/x", &List::User("x".into()));
        assert_eq!((q, page), (vec![("order".to_string(), "recent".to_string())], None));
    }

    #[test]
    fn formats() {
        let g = json!({"width": 608, "height": 1080, "hasAudio": false, "urls": {"sd": "https://m/x-mobile.mp4", "hd": "https://m/x.mp4"}});
        let f = formats_of(&g);
        assert_eq!(f.len(), 2);
        assert_eq!((f[0].width, f[0].height), (Some(270), Some(480)));
        assert_eq!((f[1].width, f[1].height), (Some(608), Some(1080)));
        assert_eq!(f[1].acodec.as_deref(), Some("none"));
    }
}
