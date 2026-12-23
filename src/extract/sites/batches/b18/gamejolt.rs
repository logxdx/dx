//! Game Jolt, through its site API, as yt-dlp's GameJolt extractors: a post (`gamejolt.com/p/<slug>-<hash>`: its
//! video's HLS/DASH/MP4 renditions, its GIFs as a list, or the video it embeds), a user's posts (`/@<user>`), a
//! game's posts (`/games/<slug>/<id>`), a game's soundtrack (`/get/soundtrack?game=<id>`), a community channel's
//! posts (`/c/<community>[/<channel>][?sort=...]`) and a search (`/search[/users|games|communities]?q=...`).
//! GIFs and soundtrack songs have no page of their own; they are `<page>#dx-item=<id>`.
//! Communities and post searches are open-ended feeds: dx reads their first 25 pages.

use super::common::media;
use crate::extract::util::{date_from_unix, enc, host, jnum, jstr, ju64, path_parts, query_param, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Thumbnail};
use serde_json::{json, Value};

const API: &str = "https://gamejolt.com/site-api/";

#[derive(Debug, PartialEq)]
enum Kind {
    Post(String),
    User(String),
    Game(String),
    Soundtrack(String),
    /// (community, channel, sort)
    Community(String, Option<String>, Option<String>),
    /// (filter, query)
    Search(Option<String>, String),
}

/// A query parameter that may also sit in the fragment (`#!game=1`), as the site's old links spell it.
fn param(url: &str, name: &str) -> Option<String> {
    query_param(url, name).or_else(|| {
        let frag = url.split_once('#')?.1.trim_start_matches('!');
        let frag = frag.split("#dx-item=").next()?;
        url::form_urlencoded::parse(frag.as_bytes()).find(|(k, _)| k == name).map(|(_, v)| v.into_owned())
    })
}

fn kind(url: &str) -> Option<Kind> {
    if host(url) != "gamejolt.com" {
        return None;
    }
    let p = path_parts(url);
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    let word = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-');
    match p.as_slice() {
        ["p", slug, ..] => {
            let id: String = slug.rsplit('-').next()?.to_string();
            (id.len() == 8 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')).then_some(Kind::Post(id))
        }
        [u, ..] if u.starts_with('@') && word(&u[1..]) => Some(Kind::User(u[1..].to_string())),
        ["games", slug, id, ..] if word(slug) && id.chars().all(|c| c.is_ascii_digit()) => Some(Kind::Game(id.to_string())),
        ["get", "soundtrack"] => param(url, "game").filter(|g| !g.is_empty() && g.chars().all(|c| c.is_ascii_digit())).map(Kind::Soundtrack),
        ["c", c] if word(c) => Some(Kind::Community(c.to_string(), None, param(url, "sort"))),
        ["c", c, ch, ..] if word(c) && word(ch) => Some(Kind::Community(c.to_string(), Some(ch.to_string()), param(url, "sort"))),
        ["search"] => param(url, "q").filter(|q| !q.is_empty()).map(|q| Kind::Search(None, q)),
        ["search", f] if matches!(*f, "communities" | "users" | "games") => param(url, "q").filter(|q| !q.is_empty()).map(|q| Kind::Search(Some(f.to_string()), q)),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn item_fragment(url: &str) -> Option<String> {
    url.split_once("#dx-item=").map(|(_, id)| id.to_string())
}

async fn api(http: &Http, endpoint: &str) -> Result<Value> {
    let d = http.get_json(&format!("{API}{endpoint}"), &[("Accept", "image/webp,*/*")]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("Game Jolt: not found"),
        _ => e,
    })?;
    Ok(d["payload"].clone())
}

/// A rich-text document (the site's ProseMirror JSON) as plain text.
fn content_text(c: &Value) -> String {
    let mut out = Vec::new();
    for outer in c["content"].as_array().into_iter().flatten() {
        if jstr(outer, &["type"]).as_deref() != Some("paragraph") {
            out.push(content_text(outer));
            continue;
        }
        let mut t = String::new();
        for inner in outer["content"].as_array().into_iter().flatten() {
            if let Some(s) = jstr(inner, &["text"]) {
                t.push_str(&s);
            } else if jstr(inner, &["type"]).as_deref() == Some("hardBreak") {
                t.push('\n');
            }
        }
        out.push(t);
    }
    out.join("\n")
}

fn json_text(s: Option<String>) -> String {
    s.and_then(|s| serde_json::from_str::<Value>(&s).ok()).map(|v| content_text(&v)).unwrap_or_default()
}

/// What a post holds: a video, a list of GIFs, or a link it embeds.
enum Post {
    Video(Media),
    Gifs(Media, Vec<Media>),
    Embed(String),
    Nothing,
}

fn parse_post(p: &Value) -> Post {
    let hash = jstr(p, &["hash"]).unwrap_or_default();
    let lead = jstr(p, &["leadStr"]).unwrap_or_else(|| json_text(jstr(p, &["lead_content"])));
    let page = jstr(p, &["url"]).unwrap_or_else(|| format!("https://gamejolt.com/p/{hash}"));
    let title = if lead.trim().is_empty() { hash.clone() } else { lead.trim().to_string() };
    let mut m = media("GameJolt", &hash, &title, &page);
    m.uploader = jstr(p, &["user", "display_name"]).or_else(|| jstr(p, &["user", "name"]));
    m.uploader_id = jstr(p, &["user", "username"]);
    m.like_count = ju64(p, &["like_count"]);
    m.timestamp = jnum(p, &["added_on"]).map(|t| (t / 1000.0) as i64);
    m.upload_date = jnum(p, &["published_on"]).or(jnum(p, &["added_on"])).map(|t| date_from_unix((t / 1000.0) as i64));
    if let Some(a) = jstr(p, &["article_content"]) {
        let t = json_text(Some(a));
        if !t.trim().is_empty() {
            m.description = Some(t);
        }
    }
    if let Some(v) = p["videos"].as_array().and_then(|a| a.iter().find(|v| v.is_object())) {
        for md in v["media"].as_array().into_iter().flatten() {
            let Some(u) = jstr(md, &["img_url"]) else { continue };
            let mime = jstr(md, &["filetype"]).unwrap_or_default();
            let mid = jstr(md, &["type"]).unwrap_or_else(|| "video".into());
            let ext = url_ext(&u).unwrap_or_default();
            let (w, h) = (ju64(md, &["width"]).map(|x| x as u32), ju64(md, &["height"]).map(|x| x as u32));
            if mime == "application/vnd.apple.mpegurl" || ext == "m3u8" {
                m.formats.push(Format::hls(&mid, &u));
            } else if mime == "application/dash+xml" || ext == "mpd" {
                m.formats.push(Format::dash(&mid, &u));
            } else if mime.contains("image") {
                m.thumbnails.push(Thumbnail { url: u, width: w, height: h });
            } else {
                let mut f = Format::http(&mid, &u, if ext.is_empty() { "mp4" } else { &ext });
                f.width = w;
                f.height = h;
                f.filesize = ju64(md, &["filesize"]);
                if u.contains("video-card") {
                    f.acodec = Some("none".into());
                    f.preference = Some(-10);
                }
                m.formats.push(f);
            }
        }
        m.view_count = ju64(v, &["view_count"]);
        m.thumbnail = m.thumbnails.first().map(|t| t.url.clone());
        if !m.formats.is_empty() {
            return Post::Video(m);
        }
    }
    let mut gifs = Vec::new();
    for md in p["media"].as_array().into_iter().flatten() {
        let Some(img) = jstr(md, &["img_url"]) else { continue };
        if url_ext(&img).as_deref() != Some("gif") || !jstr(md, &["filetype"]).unwrap_or_default().contains("gif") {
            continue;
        }
        let gid = jstr(md, &["hash"]).unwrap_or_default();
        let name = jstr(md, &["filename"]).map(|f| f.split('.').next().unwrap_or_default().to_string()).unwrap_or_else(|| gid.clone());
        let mut g = media("GameJolt", &gid, &name, &format!("{page}#dx-item={gid}"));
        for (key, ext) in [("img_url", "gif"), ("mediaserver_url", "gif"), ("mediaserver_url_mp4", "mp4"), ("mediaserver_url_webm", "webm")] {
            let Some(u) = jstr(md, &[key]) else { continue };
            let mut f = Format::http(key, &u, ext);
            f.acodec = Some("none".into());
            if key == "img_url" {
                f.width = ju64(md, &["width"]).map(|x| x as u32);
                f.height = ju64(md, &["height"]).map(|x| x as u32);
                f.filesize = ju64(md, &["filesize"]);
                f.preference = Some(-5);
            }
            g.formats.push(f);
        }
        gifs.push(g);
    }
    if !gifs.is_empty() {
        return Post::Gifs(m, gifs);
    }
    if let Some(u) = p["embeds"].as_array().into_iter().flatten().find_map(|e| jstr(e, &["url"])) {
        return Post::Embed(u);
    }
    Post::Nothing
}

fn post_entry(item: &Value) -> Option<Entry> {
    let p = &item["action_resource_model"];
    let hash = jstr(p, &["hash"])?;
    let lead = jstr(p, &["leadStr"]).unwrap_or_default();
    Some(Entry {
        url: jstr(p, &["url"]).unwrap_or_else(|| format!("https://gamejolt.com/p/{hash}")),
        id: Some(hash),
        title: crate::extract::util::title_from_text(&lead, 100),
        uploader: jstr(p, &["user", "display_name"]),
        duration: None,
    })
}

/// A post feed, following its scroll ids for up to `max_pages` pages.
async fn feed(http: &Http, endpoint: &str, initial: Option<Vec<Value>>, max_pages: usize) -> Result<Vec<Entry>> {
    let mut items = match initial {
        Some(i) => i,
        None => api(http, endpoint).await?["items"].as_array().cloned().unwrap_or_default(),
    };
    let mut out = Vec::new();
    for _ in 0..max_pages {
        if items.is_empty() {
            break;
        }
        out.extend(items.iter().filter_map(post_entry));
        let scroll = items.last().map(|i| i["scroll_id"].clone()).unwrap_or(Value::Null);
        if scroll.is_null() {
            break;
        }
        let body = json!({"scrollDirection": "from", "scrollId": scroll});
        let d = http.post_json(&format!("{API}{endpoint}"), &body, &[("Accept", "image/webp,*/*")]).await?;
        items = d["payload"]["items"].as_array().cloned().unwrap_or_default();
    }
    Ok(out)
}

fn playlist(id: &str, title: &str, extractor: &str, url: &str, entries: Vec<Entry>) -> Extracted {
    Extracted::Playlist(Playlist { id: id.into(), title: title.into(), extractor: extractor.into(), webpage_url: url.into(), uploader: None, entries })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Post(id) => {
            let d = api(http, &format!("web/posts/view/{id}")).await?;
            let p = &d["post"];
            if !p.is_object() {
                return Err(ExtractError::unavailable("Game Jolt: no such post"));
            }
            match parse_post(p) {
                Post::Video(m) => Ok(Extracted::Video(m)),
                Post::Embed(u) => Ok(Extracted::Url { url: u }),
                Post::Nothing => Err(ExtractError::unavailable("Game Jolt: this post has no video")),
                Post::Gifs(m, gifs) => {
                    if let Some(want) = item_fragment(url) {
                        return gifs.into_iter().find(|g| g.id == want).map(Extracted::Video).ok_or_else(|| ExtractError::unavailable(format!("Game Jolt: no GIF {want} in this post")));
                    }
                    if gifs.len() == 1 {
                        let mut g = gifs.into_iter().next().expect("one gif");
                        g.webpage_url = m.webpage_url.clone();
                        return Ok(Extracted::Video(g));
                    }
                    let entries = gifs.iter().map(|g| Entry { url: g.webpage_url.clone(), id: Some(g.id.clone()), title: Some(g.title.clone()), ..Default::default() }).collect();
                    Ok(playlist(&m.id, &m.title, "GameJolt", &m.webpage_url, entries))
                }
            }
        }
        Kind::User(u) => {
            let d = api(http, &format!("web/profile/@{u}")).await?;
            let user = &d["user"];
            if !user.is_object() {
                return Err(ExtractError::unavailable("Game Jolt: no such user"));
            }
            let entries = feed(http, &format!("web/posts/fetch/user/@{u}?tab=active"), None, 200).await?;
            let id = jstr(user, &["id"]).unwrap_or(u.clone());
            let title = jstr(user, &["display_name"]).or_else(|| jstr(user, &["name"])).unwrap_or(u.clone());
            Ok(playlist(&id, &title, "GameJoltUser", &format!("https://gamejolt.com/@{u}"), entries))
        }
        Kind::Game(id) => {
            let d = api(http, &format!("web/discover/games/{id}")).await?;
            let title = jstr(&d, &["game", "title"]).unwrap_or(id.clone());
            let entries = feed(http, &format!("web/posts/fetch/game/{id}"), None, 200).await?;
            Ok(playlist(&id, &title, "GameJoltGame", url, entries))
        }
        Kind::Soundtrack(id) => {
            let d = api(http, &format!("web/discover/games/overview/{id}")).await?;
            let title = jstr(&d, &["microdata", "name"]).or_else(|| jstr(&d, &["twitter", "title"])).or_else(|| jstr(&d, &["fb", "title"])).unwrap_or(id.clone());
            let page = format!("https://gamejolt.com/get/soundtrack?game={id}");
            let songs: Vec<Media> = d["songs"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|s| {
                    let sid = jstr(s, &["id"])?;
                    let u = jstr(s, &["url"])?;
                    let mut m = media("GameJoltGameSoundtrack", &sid, &jstr(s, &["title"]).unwrap_or(sid.clone()), &format!("{page}#dx-item={sid}"));
                    m.formats = vec![super::common::audio_format("mp3", &u, None)];
                    m.timestamp = jnum(s, &["posted_on"]).map(|t| (t / 1000.0) as i64);
                    m.upload_date = m.timestamp.map(date_from_unix);
                    m.playlist = Some(title.clone());
                    Some(m)
                })
                .collect();
            if let Some(want) = item_fragment(url) {
                return songs.into_iter().find(|s| s.id == want).map(Extracted::Video).ok_or_else(|| ExtractError::unavailable(format!("Game Jolt: no song {want} in this soundtrack")));
            }
            let entries = songs.iter().map(|s| Entry { url: s.webpage_url.clone(), id: Some(s.id.clone()), title: Some(s.title.clone()), ..Default::default() }).collect();
            Ok(playlist(&id, &title, "GameJoltGameSoundtrack", &page, entries))
        }
        Kind::Community(c, ch, sort) => {
            let ch = ch.unwrap_or_else(|| "featured".into());
            let sort = sort.unwrap_or_else(|| "new".into());
            let d = api(http, &format!("web/communities/view/{c}")).await?;
            let name = jstr(&d, &["community", "name"]).unwrap_or(c.clone());
            let chd = api(http, &format!("web/communities/view-channel/{c}/{ch}")).await.unwrap_or_default();
            let chname = jstr(&chd, &["channel", "display_title"]).unwrap_or(ch.clone());
            let ep = format!("web/posts/fetch/community/{c}?channels[]={}&channels[]={}", enc(&sort), enc(&ch));
            let entries = feed(http, &ep, None, 25).await?;
            Ok(playlist(&format!("{c}/{ch}"), &format!("{name} - {chname}"), "GameJoltCommunity", url, entries))
        }
        Kind::Search(None, q) => {
            let d = api(http, &format!("web/search?q={}", enc(&q))).await?;
            let initial = d["posts"].as_array().cloned().unwrap_or_default();
            let entries = feed(http, &format!("web/posts/fetch/search/{}", enc(&q)), Some(initial), 25).await?;
            Ok(playlist(&q, &q, "GameJoltSearch", url, entries))
        }
        Kind::Search(Some(mode), q) => {
            let first = api(http, &format!("web/search/{mode}?q={}", enc(&q))).await?;
            let count = jnum(&first, &["count"]).or_else(|| jnum(&first, &[&format!("{mode}Count")])).unwrap_or(0.0) as usize;
            let per = jnum(&first, &["perPage"]).unwrap_or(24.0).max(1.0) as usize;
            let pages = count.div_ceil(per).min(100);
            let mut entries = Vec::new();
            for page in 1..=pages {
                let d = if page == 1 { first.clone() } else { api(http, &format!("web/search/{mode}?q={}&page={page}", enc(&q))).await? };
                let rows = d[mode.as_str()].as_array().cloned().unwrap_or_default();
                if rows.is_empty() {
                    break;
                }
                for r in &rows {
                    let (u, t) = match mode.as_str() {
                        "users" => (jstr(r, &["username"]).map(|n| format!("https://gamejolt.com/@{n}")), jstr(r, &["display_name"])),
                        "communities" => (jstr(r, &["path"]).map(|n| format!("https://gamejolt.com/c/{n}")), jstr(r, &["name"])),
                        _ => (jstr(r, &["slug"]).zip(jstr(r, &["id"])).map(|(s, i)| format!("https://gamejolt.com/games/{s}/{i}")), jstr(r, &["title"])),
                    };
                    if let Some(u) = u {
                        entries.push(Entry { url: u, title: t, ..Default::default() });
                    }
                }
            }
            Ok(playlist(&q, &q, "GameJoltSearch", url, entries))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(kind("https://gamejolt.com/p/introducing-ramses-jackson-some-fnf-himbo-i-ve-been-animating-fo-c6achnzu"), Some(Kind::Post("c6achnzu".into())));
        assert_eq!(kind("https://gamejolt.com/p/gif-yhsqkumq#dx-item=abc"), Some(Kind::Post("yhsqkumq".into())));
        assert_eq!(kind("https://gamejolt.com/@BlazikenSuperStar"), Some(Kind::User("BlazikenSuperStar".into())));
        assert_eq!(kind("https://gamejolt.com/games/Friday4Fun/655124"), Some(Kind::Game("655124".into())));
        assert_eq!(kind("https://gamejolt.com/get/soundtrack?foo=bar&game=657899"), Some(Kind::Soundtrack("657899".into())));
        assert_eq!(kind("https://gamejolt.com/get/soundtrack#!game=657899"), Some(Kind::Soundtrack("657899".into())));
        assert_eq!(kind("https://gamejolt.com/c/fnf/videos"), Some(Kind::Community("fnf".into(), Some("videos".into()), None)));
        assert_eq!(kind("https://gamejolt.com/c/youtubers?sort=hot"), Some(Kind::Community("youtubers".into(), None, Some("hot".into()))));
        assert_eq!(kind("https://gamejolt.com/search?foo=bar&q=%23fnf"), Some(Kind::Search(None, "#fnf".into())));
        assert_eq!(kind("https://gamejolt.com/search/communities?q=cookie%20run"), Some(Kind::Search(Some("communities".into()), "cookie run".into())));
        assert_eq!(kind("https://gamejolt.com/games"), None);
    }

    #[test]
    fn post() {
        let p = json!({"hash": "c6achnzu", "leadStr": "Hi", "added_on": 1633499655000u64, "user": {"username": "u"},
            "videos": [{"media": [
                {"type": "transcoded-video-card", "filetype": "video/mp4", "img_url": "https://v/video-card-x.mp4", "width": 150, "height": 240},
                {"type": "video-manifest", "filetype": "application/vnd.apple.mpegurl", "img_url": "https://v/manifest.m3u8"},
                {"type": "video-poster", "filetype": "image/png", "img_url": "https://i/p.png"}]}]});
        let Post::Video(m) = parse_post(&p) else { panic!("video") };
        assert_eq!(m.formats.len(), 2);
        assert_eq!(m.formats[0].acodec.as_deref(), Some("none"));
        assert_eq!(m.thumbnail.as_deref(), Some("https://i/p.png"));
        assert_eq!(m.upload_date.as_deref(), Some("20211006"));
        let doc = json!({"content": [{"type": "paragraph", "content": [{"text": "a"}, {"type": "hardBreak"}, {"text": "b"}]}]});
        assert_eq!(content_text(&doc), "a\nb");
    }
}
