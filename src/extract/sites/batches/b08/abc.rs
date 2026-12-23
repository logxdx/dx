//! ABC (Australia): articles of ABC News, Behind the News and ABC Listen (`abc.net.au/{news,btn,listen}/.../<id>`:
//! the MP4/M4A renditions in the page, or its YouTube embeds) and ABC iview (`iview.abc.net.au/.../video/<id>`: HLS
//! signed with the HMAC the Android app computes in the open; Australia only; `iview.abc.net.au/show/<slug>` and
//! `/show/<slug>/series/<n>`: the series' episodes).

use super::common::{cap, js_after, search, search_html};
use crate::extract::util::{date_from_unix, html_unescape, jnum, jstr, ju64, meta, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use serde_json::Value;

const NEWS_RE: &str = r"^https?://(?:www\.)?abc\.net\.au/(?:news|btn|listen)/(?:[^/?#]+/){1,4}(\d{5,})";
const IVIEW_RE: &str = r"^https?://iview\.abc\.net\.au/(?:[^/]+/)*video/([^/?#]+)";
const SHOW_RE: &str = r"^https?://iview\.abc\.net\.au/show/([^/?#]+)(?:/series/(\d+))?/?(?:[?#].*)?$";

pub fn matches(url: &str) -> bool {
    cap(NEWS_RE, url, "").is_some() || cap(IVIEW_RE, url, "").is_some() || cap(SHOW_RE, url, "").is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(id) = cap(IVIEW_RE, url, "") {
        return iview(http, &id).await;
    }
    if let Some(slug) = cap(SHOW_RE, url, "") {
        let series = crate::extract::util::regex_cached(SHOW_RE).ok().and_then(|r| r.captures(url)?.get(2).map(|m| m.as_str().to_string()));
        return iview_show(http, url, &slug, series).await;
    }
    let id = cap(NEWS_RE, url, "").ok_or_else(|| ExtractError::unsupported(url))?;
    news(http, url, &id).await
}

async fn news(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let (_, page) = http.get_text(url, &[]).await?;
    let mut infos: Vec<Value> = Vec::new();
    let (mut youtube, mut video) = (false, false);
    if let Some(u) = search(&page, &[r#"<a\s+href="([^"]+)"\s+data-duration="\d+"\s+title="Download audio directly">"#]) {
        infos.push(serde_json::json!({ "url": u }));
    } else if let Some(u) = search(
        &page,
        &[
            r#"<a href="(http://www\.youtube\.com/watch\?v=[^"]+)"><span><strong>External Link:</strong>"#,
            r#"<iframe width="100%" src="(//www\.youtube-nocookie\.com/embed/[^?"]+)"#,
        ],
    ) {
        infos.push(serde_json::json!({ "url": crate::extract::util::abs_url(&u) }));
        youtube = true;
    } else if let Some(v) = crate::extract::util::regex_cached(r#""(?:sources|files|renditions)":\s*\["#)
        .ok()
        .and_then(|r| r.find(&page))
        .and_then(|m| crate::extract::util::json_at(&page, m.end() - 1))
    {
        infos = v.as_array().cloned().unwrap_or_else(|| vec![v]);
        video = infos.first().and_then(|i| jstr(i, &["contentType"]).or_else(|| jstr(i, &["MIMEType"]))).as_deref() == Some("video/mp4");
    } else if let Some(c) = crate::extract::util::regex_cached(r"inline(Video|Audio|YouTube)Data\.push\(").ok().and_then(|r| r.captures(&page)) {
        let kind = c[1].to_string();
        let v = js_after(&page, r"inline(?:Video|Audio|YouTube)Data\.push\(").unwrap_or_default();
        infos = v.as_array().cloned().unwrap_or_else(|| vec![v]);
        youtube = kind == "YouTube";
        video = kind == "Video";
    } else {
        if let Some(why) = search_html(&page, &[r#"(?s)class="expired-(?:video|audio)".+?<span>(.+?)</span>"#]) {
            return Err(ExtractError::unavailable(format!("abc.net.au said: {why}")));
        }
        return Err(ExtractError::unavailable("abc.net.au: no video or audio in this page"));
    }
    if youtube {
        let entries: Vec<Entry> = infos.iter().filter_map(|i| jstr(i, &["url"])).map(|u| Entry { url: u, ..Default::default() }).collect();
        if entries.len() == 1 {
            return Ok(Extracted::Url { url: entries[0].url.clone() });
        }
        return Ok(Extracted::Playlist(Playlist {
            id: id.to_string(),
            title: meta(&page, &["og:title"]).unwrap_or_else(|| id.to_string()),
            extractor: "abc.net.au".into(),
            webpage_url: url.to_string(),
            entries,
            ..Default::default()
        }));
    }
    let name_re = crate::extract::util::regex_cached(r"_(?:(\d+)|(\d+)k)\.mp4$").expect("re");
    let mut formats = Vec::new();
    for (n, i) in infos.iter().enumerate() {
        let Some(u) = jstr(i, &["url"]) else { continue };
        let mut height = ju64(i, &["height"]).map(|h| h as u32);
        let mut width = ju64(i, &["width"]).map(|w| w as u32);
        let mut tbr = jnum(i, &["bitrate"]).or_else(|| jnum(i, &["bitRate"]));
        let mut label = None;
        let name = jstr(i, &["name"]).unwrap_or_else(|| u.clone());
        if let Some(c) = name_re.captures(&u).or_else(|| name_re.captures(&name)) {
            if let Some(h) = c.get(1) {
                height = height.or_else(|| h.as_str().parse().ok());
                width = width.or_else(|| jstr(i, &["label"]).and_then(|l| l.parse().ok()));
            } else if let Some(b) = c.get(2) {
                tbr = tbr.or_else(|| b.as_str().parse().ok());
                label = jstr(i, &["label"]);
            }
        }
        let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| if video { "mp4".into() } else { "m4a".into() });
        let fid = label.unwrap_or_else(|| match (height, tbr) {
            (Some(h), _) if video => format!("{h}p"),
            (_, Some(b)) => format!("{}k", b as u64),
            _ => format!("http-{n}"),
        });
        let mut f = if u.contains(".m3u8") { Format::hls(&fid, &u) } else { Format::http(&fid, &u, &ext) };
        if !video {
            f.vcodec = Some("none".into());
        } else {
            f.vcodec = jstr(i, &["codec"]).map(|c| c.to_lowercase());
        }
        f.width = width;
        f.height = height;
        f.tbr = tbr;
        f.filesize = ju64(i, &["filesize"]).or_else(|| ju64(i, &["size"]));
        formats.push(f);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("abc.net.au: no media link in this page"));
    }
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: meta(&page, &["og:title"]).unwrap_or_else(|| id.to_string()),
        extractor: "abc.net.au".into(),
        webpage_url: url.to_string(),
        description: meta(&page, &["og:description", "description"]),
        thumbnail: meta(&page, &["og:image"]),
        formats,
        ..Default::default()
    }))
}

/// HMAC-SHA256 of `msg` with `key`, as lowercase hex.
fn hmac_sha256_hex(key: &[u8], msg: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    inner.update(k.map(|b| b ^ 0x36));
    inner.update(msg);
    let mut outer = Sha256::new();
    outer.update(k.map(|b| b ^ 0x5c));
    outer.update(inner.finalize());
    outer.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// The path of the HLS token request and its signature (the Android app's key).
fn sign_path(ts: i64, house_number: &str) -> (String, String) {
    let path = format!("/auth/hls/sign?ts={ts}&hn={house_number}&d=android-tablet");
    let sig = hmac_sha256_hex(b"android.content.res.Resources", path.as_bytes());
    (path, sig)
}

async fn iview(http: &Http, id: &str) -> Result<Extracted> {
    let p = http.get_json(&format!("https://iview.abc.net.au/api/programs/{id}"), &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable(format!("ABC iview: video {id} not found or expired")),
        _ => e,
    })?;
    let stream = p["playlist"].as_array().and_then(|a| a.iter().find(|s| matches!(jstr(s, &["type"]).as_deref(), Some("program" | "livestream"))));
    let Some(stream) = stream else {
        // Outside Australia the playlist is left out; the v3 API says why.
        let v3 = http.get_json(&format!("https://api.iview.abc.net.au/v3/video/{id}"), &[]).await.unwrap_or_default();
        let msg = jstr(&v3, &["unavailableMessage"]).or_else(|| jstr(&p, &["statusMessage"])).unwrap_or_default();
        if msg.contains("outside Australia") || msg.contains("international") {
            return Err(ExtractError::new("GEO_BLOCKED", format!("ABC iview: {msg}")));
        }
        if v3["requiresLogin"] == true && v3["playable"] == true {
            return Err(ExtractError::login("ABC iview: this video needs an ABC account (use --cookies)"));
        }
        return Err(ExtractError::unavailable(format!("ABC iview: video unavailable {msg}")));
    };
    let title = html_unescape(&jstr(&p, &["title"]).or_else(|| jstr(&p, &["seriesTitle"])).unwrap_or_else(|| id.to_string()));
    let house = jstr(&p, &["episodeHouseNumber"]).unwrap_or_else(|| id.to_string());
    let (path, sig) = sign_path(super::common::now_secs(), &house);
    let (_, token) = http.get_text(&format!("http://iview.abc.net.au{path}&sig={sig}"), &[]).await?;
    let token = token.trim();
    let mut formats = Vec::new();
    for sd in ["1080", "720", "sd", "sd-low"] {
        if let Some(u) = jstr(stream, &["streams", "hls", sd]) {
            let sep = if u.contains('?') { '&' } else { '?' };
            formats.push(Format::hls("hls", &format!("{u}{sep}hdnea={}", crate::extract::util::enc(token))));
            break;
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("ABC iview gave no stream"));
    }
    let mut subtitles = std::collections::BTreeMap::new();
    if let Some(vtt) = jstr(stream, &["captions", "src-vtt"]) {
        subtitles.insert("en".to_string(), vec![Subtitle { url: vtt, ext: "vtt".into(), name: None }]);
    }
    let ts = jstr(&p, &["pubDate"]).and_then(|d| unix_from_iso(&format!("{}+10:00", d.replace(' ', "T"))));
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title,
        extractor: "abc.net.au:iview".into(),
        webpage_url: format!("https://iview.abc.net.au/video/{id}"),
        description: jstr(&p, &["description"]),
        thumbnail: jstr(&p, &["thumbnail"]),
        duration: jnum(&p, &["eventDuration"]).or_else(|| jnum(&p, &["duration"])),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        uploader_id: jstr(&p, &["channel"]),
        is_live: Some(jstr(&p, &["livestream"]).as_deref() == Some("1")),
        formats,
        subtitles,
        ..Default::default()
    }))
}

async fn iview_show(http: &Http, url: &str, slug: &str, series: Option<String>) -> Result<Extracted> {
    let api = match &series {
        Some(n) => format!("https://api.iview.abc.net.au/v3/series/{slug}/{n}"),
        None => {
            // The series the show page opens on.
            let (_, page) = http.get_text(url, &[]).await?;
            match search(&page, &[r"iview://series/([\w-]+)"]) {
                Some(sid) => format!("https://api.iview.abc.net.au/v3/series/{sid}"),
                None => format!("https://api.iview.abc.net.au/v3/series/{slug}/1"),
            }
        }
    };
    let s = http.get_json(&api, &[]).await?;
    let eps = &s["_embedded"]["videoEpisodes"];
    let items = eps["items"].as_array().or_else(|| eps.as_array()).cloned().unwrap_or_default();
    let entries: Vec<Entry> = items
        .iter()
        .filter_map(|e| {
            let u = jstr(e, &["shareUrl"]).or_else(|| jstr(e, &["id"]).map(|i| format!("https://iview.abc.net.au/video/{i}")))?;
            Some(Entry { url: u, id: jstr(e, &["id"]), title: jstr(e, &["title"]), duration: jnum(e, &["duration"]), ..Default::default() })
        })
        .collect();
    let season = jstr(&s, &["title"]).or_else(|| jstr(&s, &["displaySubtitle"]));
    let show = jstr(&s, &["showTitle"]).or_else(|| jstr(&s, &["displayTitle"]));
    Ok(Extracted::Playlist(Playlist {
        id: jstr(&s, &["id"]).unwrap_or_else(|| slug.to_string()),
        title: match (show, season) {
            (Some(a), Some(b)) => format!("{a} - {b}"),
            (a, b) => a.or(b).unwrap_or_else(|| slug.to_string()),
        },
        extractor: "abc.net.au:iview:showseries".into(),
        webpage_url: url.to_string(),
        entries,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(
            cap(NEWS_RE, "http://www.abc.net.au/news/2015-10-23/nab-lifts-interest-rates-following-westpac-and-cba/6880080", "").as_deref(),
            Some("6880080")
        );
        assert_eq!(cap(NEWS_RE, "https://www.abc.net.au/btn/classroom/wwi-centenary/10527914", "").as_deref(), Some("10527914"));
        assert_eq!(
            cap(NEWS_RE, "https://www.abc.net.au/listen/programs/the-followers-madness-of-two/presents-followers-madness-of-two/105697646", "")
                .as_deref(),
            Some("105697646")
        );
        assert_eq!(cap(IVIEW_RE, "https://iview.abc.net.au/show/utopia/series/1/video/CO1211V001S00", "").as_deref(), Some("CO1211V001S00"));
        assert_eq!(cap(IVIEW_RE, "https://iview.abc.net.au/video/CO1211V001S00", "").as_deref(), Some("CO1211V001S00"));
        assert_eq!(cap(SHOW_RE, "https://iview.abc.net.au/show/upper-middle-bogan", "").as_deref(), Some("upper-middle-bogan"));
        assert_eq!(cap(SHOW_RE, "https://iview.abc.net.au/show/the-inbestigators/series/1", "").as_deref(), Some("the-inbestigators"));
        assert!(cap(SHOW_RE, "https://iview.abc.net.au/show/utopia/series/1/video/CO1211V001S00", "").is_none());
        assert!(!matches("https://www.abc.net.au/news/"));
    }

    #[test]
    fn hmac_rfc4231() {
        // RFC 4231 test case 2.
        assert_eq!(
            hmac_sha256_hex(b"Jefe", b"what do ya want for nothing?"),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        let (path, sig) = sign_path(1, "CO1211V001S00");
        assert_eq!(path, "/auth/hls/sign?ts=1&hn=CO1211V001S00&d=android-tablet");
        assert_eq!(sig.len(), 64);
    }
}
