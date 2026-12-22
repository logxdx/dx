//! Mail.Ru: videos on My World (`my.mail.ru/<kind>/<user>/video/<album>/<n>.html`, `#video=` links, `/video/embed/<id>`,
//! `videoapi.my.mail.ru` embeds) through the player's meta JSON, and music (`my.mail.ru/music/songs/<slug>-<id>`, and
//! `my.mail.ru/music/search/<query>` as a playlist) through the song page and the music search.

use crate::extract::util::{abs_url, enc, host, html_unescape, jnum, jstr, meta, parse_duration, path_parts};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

#[derive(Debug, PartialEq)]
enum Target {
    /// A video page (`<prefix>/<album>/<n>`), read for its meta link.
    Video(String),
    /// A meta id: the meta JSON straight away.
    Meta(String),
    /// A song's hex id.
    Song(String),
    Search(String),
}

fn video_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(
            r"(?x)^https?://(?:(?:www|m|videoapi)\.)?my\.mail\.ru/+
            (?:
                video/[^\#]*\#video=/?(?P<idv1>(?:[^/]+/){3}\d+)|
                (?:videos/embed/)?(?:(?P<idv2prefix>(?:[^/]+/+){2})(?:video/(?:embed/)?)?(?P<idv2suffix>[^/]+/\d+))(?:\.html)?|
                (?:video/embed|\+/video/meta)/(?P<metaid>\d+)
            )",
        )
        .unwrap()
    })
}

fn target(url: &str) -> Option<Target> {
    let h = host(url);
    if !matches!(h.as_str(), "my.mail.ru" | "videoapi.my.mail.ru") {
        return None;
    }
    let p = path_parts(url);
    match p.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["music", "songs", slug] if h == "my.mail.ru" => {
            let id = slug.rsplit('-').next()?;
            return (slug.contains('-') && !id.is_empty() && id.chars().all(|c| c.is_ascii_hexdigit())).then(|| Target::Song(id.to_string()));
        }
        ["music", "search", q] if h == "my.mail.ru" => {
            let q = url::form_urlencoded::parse(format!("q={q}").as_bytes()).next()?.1.into_owned();
            return Some(Target::Search(q));
        }
        ["music", ..] => return None,
        // Meta ids (`+/video/meta/<id>` would also fit the looser page shape).
        ["video", "embed", id] | ["+", "video", "meta", id] if id.chars().all(|c| c.is_ascii_digit() || c == '-') => {
            return Some(Target::Meta(id.to_string()));
        }
        _ => {}
    }
    let c = video_re().captures(url)?;
    if let Some(v) = c.name("idv1") {
        return Some(Target::Video(v.as_str().to_string()));
    }
    if let (Some(a), Some(b)) = (c.name("idv2prefix"), c.name("idv2suffix")) {
        let prefix: Vec<&str> = a.as_str().split('/').filter(|s| !s.is_empty()).collect();
        return Some(Target::Video(format!("{}/{}", prefix.join("/"), b.as_str())));
    }
    c.name("metaid").map(|m| Target::Meta(m.as_str().to_string()))
}

pub fn matches(url: &str) -> bool {
    target(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match target(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Target::Meta(id) => video(http, url, &format!("https://my.mail.ru/+/video/meta/{id}"), &id).await,
        Target::Video(id) => {
            // The video's own page (`#video=` links and embeds name it only in parts).
            let parts: Vec<&str> = id.split('/').collect();
            let page = format!("https://my.mail.ru/{}/{}/video/{}.html", parts[0], parts[1], parts[2..].join("/"));
            let (final_url, html) = http.get_text(&page, &[]).await?;
            // A removed video sends the browser to the front page.
            if final_url.contains("my.mail.ru/?page=") {
                return Err(ExtractError::unavailable("Mail.Ru: this video was removed or made private"));
            }
            let meta_url = page_meta_url(&html).unwrap_or_else(|| format!("http://api.video.mail.ru/videos/{id}.json?new=1"));
            video(http, url, &meta_url, &id).await
        }
        Target::Song(id) => song(http, url, &id).await,
        Target::Search(q) => search_list(http, url, &q).await,
    }
}

/// The meta link the page's player config names.
fn page_meta_url(html: &str) -> Option<String> {
    static CFG: OnceLock<Regex> = OnceLock::new();
    let re = CFG.get_or_init(|| Regex::new(r#"(?s)<script[^>]+class="sp-video__page-config"[^>]*>(.+?)</script>"#).unwrap());
    let cfg: Value = re.captures(html).and_then(|c| serde_json::from_str(c[1].trim()).ok())?;
    let u = jstr(&cfg, &["metaUrl"]).or_else(|| jstr(&cfg, &["video", "metaUrl"])).or_else(|| jstr(&cfg, &["metadataUrl"]))?;
    Some(if u.starts_with("/+/") { format!("https://my.mail.ru{u}") } else { abs_url(&u) })
}

async fn video(http: &Http, url: &str, meta_url: &str, fallback_id: &str) -> Result<Extracted> {
    let (_, body, cookies) = http.get_with_cookies(meta_url, &[("Referer", "https://my.mail.ru/")]).await?;
    let d: Value = serde_json::from_str(&body).map_err(|_| ExtractError::parse("Mail.Ru: the video meta is not JSON"))?;
    if let Some(e) = jstr(&d, &["error"]) {
        return Err(ExtractError::unavailable(format!("Mail.Ru: {}", jstr(&d, &["error_description"]).unwrap_or(e))));
    }
    // The CDN checks the `video_key` cookie the meta answer set.
    let key = cookies.iter().find(|c| c.starts_with("video_key=")).cloned();
    let formats: Vec<Format> = d["videos"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| {
            let u = abs_url(&jstr(v, &["url"])?);
            let k = jstr(v, &["key"]).unwrap_or_else(|| "mp4".into());
            let mut f = Format::http(&k, &u, "mp4");
            f.height = k.strip_suffix(['p', 'P']).and_then(|h| h.parse().ok());
            if let Some(c) = &key {
                f = f.header("Cookie", c);
            }
            Some(f)
        })
        .collect();
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Mail.Ru gave no files for this video"));
    }
    let m = &d["meta"];
    let id = match (jstr(m, &["accId"]), jstr(m, &["itemId"])) {
        (Some(a), Some(i)) => format!("{a}_{i}"),
        _ => fallback_id.replace('/', "_"),
    };
    let ts = jnum(m, &["timestamp"]).map(|t| t as i64);
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(m, &["title"]).map(|t| t.trim_end_matches(".mp4").to_string()).unwrap_or(id),
        extractor: "mailru".into(),
        webpage_url: jstr(m, &["url"]).map(|u| abs_url(&u)).unwrap_or_else(|| url.to_string()),
        uploader: jstr(&d, &["author", "name"]),
        uploader_id: jstr(&d, &["author", "id"]).or_else(|| jstr(&d, &["author", "email"])),
        duration: jnum(m, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        view_count: jnum(m, &["viewsCount"]).or_else(|| jnum(&d, &["viewsCount"])).or_else(|| jnum(&d, &["views_count"])).map(|x| x as u64),
        thumbnail: jstr(m, &["poster"]).map(|u| abs_url(&u)),
        is_live: d["isLive"].as_bool(),
        formats,
        ..Default::default()
    }))
}

/// One page of the music search: the track objects and the total.
async fn search_page(http: &Http, referer: &str, query: &str, limit: usize, offset: usize) -> Result<(Vec<Value>, Option<usize>)> {
    let params = format!(r#"{{"music": {{"limit": {limit}, "offset": {offset}}}}}"#);
    let u = format!(
        "https://my.mail.ru/cgi-bin/my/ajax?xemail=&ajax_call=1&func_name=music.search&mna=&mnb=&arg_query={}&arg_extended=1&arg_search_params={}&arg_limit={limit}&arg_offset={offset}",
        enc(query),
        enc(&params)
    );
    let r = http.get_json(&u, &[("Referer", referer), ("X-Requested-With", "XMLHttpRequest")]).await?;
    let obj = r.as_array().and_then(|a| a.iter().find(|e| e.is_object())).cloned().unwrap_or(Value::Null);
    let total = jstr(&obj, &["Results", "music", "Total"]).and_then(|t| t.parse().ok()).or_else(|| jnum(&obj, &["Results", "music", "Total"]).map(|t| t as usize));
    Ok((obj["MusicData"].as_array().cloned().unwrap_or_default(), total))
}

fn track_title(t: &Value) -> Option<String> {
    let name = jstr(t, &["Name"]).or_else(|| jstr(t, &["Name_Text_HTML"])).map(|s| html_unescape(&s))?;
    Some(match jstr(t, &["Author"]).or_else(|| jstr(t, &["Author_Text_HTML"])).map(|s| html_unescape(&s)) {
        Some(a) if !a.is_empty() => format!("{a} - {name}"),
        _ => name,
    })
}

fn track_media(t: &Value, page: &str, title: Option<String>) -> Option<Media> {
    let id = jstr(t, &["File"])?;
    let mut f = Format::http("mp3", &abs_url(&jstr(t, &["URL"])?), "mp3").audio_only("mp3");
    f.abr = jnum(t, &["BitRate"]);
    f.tbr = f.abr;
    Some(Media {
        title: title.or_else(|| track_title(t)).unwrap_or_else(|| id.clone()),
        id,
        extractor: "mailru:music".into(),
        webpage_url: page.to_string(),
        uploader: jstr(t, &["OwnerName"]).or_else(|| jstr(t, &["OwnerName_Text_HTML"])),
        uploader_id: jstr(t, &["UploaderID"]),
        duration: jnum(t, &["DurationInSeconds"]).or_else(|| jstr(t, &["Duration"]).or_else(|| jstr(t, &["DurationStr"])).and_then(|d| parse_duration(&d))),
        view_count: jnum(t, &["PlayCount"]).map(|x| x as u64),
        thumbnail: jstr(t, &["AlbumCoverURL"]).filter(|s| !s.is_empty()).or_else(|| jstr(t, &["FiledAlbumCover"])),
        formats: vec![f],
        ..Default::default()
    })
}

async fn song(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let (_, html) = http.get_text(url, &[]).await?;
    let title = meta(&html, &["og:title"]);
    // The search knows the artist, the bit rate and the length; the page has the file link too.
    if let Some(t) = &title {
        if let Ok((tracks, _)) = search_page(http, url, t, 100, 0).await {
            if let Some(m) = tracks.iter().find(|t| jstr(t, &["File"]).as_deref() == Some(id)).and_then(|t| track_media(t, url, title.clone())) {
                return Ok(Extracted::Video(m));
            }
        }
    }
    let re = Regex::new(&format!(r#"(?:https?:)?//moosic\.my\.mail\.ru/file/{id}\.mp3[^"'\s<>\\]*"#)).unwrap();
    let link = re.find(&html).map(|m| abs_url(&html_unescape(m.as_str()))).ok_or_else(|| ExtractError::unavailable("Mail.Ru: this song is not available"))?;
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: title.unwrap_or_else(|| id.to_string()),
        extractor: "mailru:music".into(),
        webpage_url: url.to_string(),
        formats: vec![Format::http("mp3", &link, "mp3").audio_only("mp3")],
        ..Default::default()
    }))
}

async fn search_list(http: &Http, url: &str, query: &str) -> Result<Extracted> {
    const LIMIT: usize = 100;
    let mut entries = Vec::new();
    let mut offset = 0;
    // At most 2000 results.
    for _ in 0..20 {
        let (tracks, total) = search_page(http, url, query, LIMIT, offset).await?;
        if tracks.is_empty() {
            break;
        }
        for t in &tracks {
            let (Some(file), Some(urlid)) = (jstr(t, &["File"]), jstr(t, &["URLID"])) else { continue };
            entries.push(Entry {
                url: format!("https://my.mail.ru/music/songs/{}", enc(&urlid).replace('+', "%20")),
                id: Some(file),
                title: track_title(t),
                duration: jnum(t, &["DurationInSeconds"]),
                uploader: jstr(t, &["OwnerName"]),
            });
        }
        offset += LIMIT;
        if total.is_some_and(|t| offset >= t) {
            break;
        }
    }
    Ok(Extracted::Playlist(Playlist {
        id: query.to_string(),
        title: query.to_string(),
        extractor: "mailru:music:search".into(),
        webpage_url: url.to_string(),
        uploader: None,
        entries,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        let v = |s: &str| Some(Target::Video(s.into()));
        let m = |s: &str| Some(Target::Meta(s.into()));
        assert_eq!(target("http://my.mail.ru/video/top#video=/mail/sonypicturesrus/75/76"), v("mail/sonypicturesrus/75/76"));
        assert_eq!(target("http://my.mail.ru/corp/hitech/video/news_hi-tech_mail_ru/1263.html"), v("corp/hitech/news_hi-tech_mail_ru/1263"));
        assert_eq!(target("http://my.mail.ru/mail/720pizle/video/_myvideo/502.html"), v("mail/720pizle/_myvideo/502"));
        assert_eq!(target("http://m.my.mail.ru/mail/3sktvtr/video/_myvideo/138.html"), v("mail/3sktvtr/_myvideo/138"));
        assert_eq!(target("https://my.mail.ru/video/embed/7949340477499637815"), m("7949340477499637815"));
        assert_eq!(target("http://my.mail.ru/+/video/meta/7949340477499637815"), m("7949340477499637815"));
        assert_eq!(target("https://my.mail.ru//list/sinyutin10/video/_myvideo/4.html"), v("list/sinyutin10/_myvideo/4"));
        assert_eq!(target("https://my.mail.ru//list//sinyutin10/video/_myvideo/4.html"), v("list/sinyutin10/_myvideo/4"));
        assert_eq!(target("https://my.mail.ru/mail/cloud-strife/video/embed/Games/2009"), v("mail/cloud-strife/Games/2009"));
        assert_eq!(target("https://videoapi.my.mail.ru/videos/embed/mail/cloud-strife/Games/2009.html"), v("mail/cloud-strife/Games/2009"));
        assert_eq!(target("https://my.mail.ru/v/topclips/video/alltop/94290.html"), v("v/topclips/alltop/94290"));
        assert_eq!(
            target("https://my.mail.ru/music/songs/%D0%BC8%D0%BB8%D1%82%D1%85-l-a-h-single-2017-4e31f7125d0dfaef505d947642366893"),
            Some(Target::Song("4e31f7125d0dfaef505d947642366893".into()))
        );
        assert_eq!(target("https://my.mail.ru/music/search/black%20shadow"), Some(Target::Search("black shadow".into())));
        assert_eq!(target("https://my.mail.ru/"), None);
        assert_eq!(target("https://my.mail.ru/mail/someone/"), None);
        assert_eq!(target("https://mail.ru/a/b/c/1.html"), None);
    }

    #[test]
    fn page_config() {
        let html = r#"<script type="text/plain" class="sp-video__page-config">
            {"itemId": "-1584", "metaUrl": "https://my.mail.ru/+/video/meta/-1584", "video": {}}</script>"#;
        assert_eq!(page_meta_url(html).as_deref(), Some("https://my.mail.ru/+/video/meta/-1584"));
        let html = r#"<script class="sp-video__page-config">{"video": {"metaUrl": "/+/video/meta/9"}}</script>"#;
        assert_eq!(page_meta_url(html).as_deref(), Some("https://my.mail.ru/+/video/meta/9"));
    }
}
