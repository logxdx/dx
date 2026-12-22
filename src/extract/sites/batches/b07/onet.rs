//! Onet (`onet.tv/<k>/<channel>/<slug>/<id>` videos and `onet.tv/<k>/<channel>` channels, `onet100.vod.pl`, and
//! `<section>.onet.pl/.../<id>`, `businessinsider.com.pl`, `plejada.pl` articles): the page's MVP player id, whose
//! asset is read from Onet's player API (`qi.ckm.onetapi.pl`, `get_asset_detail`): MP4/HLS/DASH renditions. An article
//! without an MVP player may embed one through `pulsembed.eu`. A channel lists its videos.

use super::common::{js_json_after, page};
use crate::extract::util::{date_from_unix, enc, html_unescape, jnum, jstr, meta, path_parts, unix_from_iso, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).unwrap())
}

#[derive(Debug, PartialEq)]
enum Page {
    /// onet.tv/<k>/<channel>/<slug>/<id>
    Video(String),
    /// onet.tv/<k>/<channel>
    Channel(String),
    /// An article on onet.pl and its sister sites.
    Article(String),
    /// `onetmvp:<id>`, an MVP asset by id.
    Mvp(String),
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn kind(url: &str) -> Option<Page> {
    if let Some(id) = url.strip_prefix("onetmvp:") {
        return re(&MVP_ID, r"^\d+\.\d+$").is_match(id).then(|| Page::Mvp(id.to_string()));
    }
    let h = crate::extract::util::host(url);
    let p = path_parts(url);
    let lower_alnum = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    let letters = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_lowercase());
    if h == "onet.tv" || h == "onet100.vod.pl" {
        let ps: Vec<&str> = p.iter().map(String::as_str).collect();
        return match ps.as_slice() {
            [k, ch, slug, id] if k.len() == 1 && letters(k) && letters(ch) && slug.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') && lower_alnum(id) => {
                Some(Page::Video(id.to_string()))
            }
            [k, ch] if k.len() == 1 && letters(k) && letters(ch) => Some(Page::Channel(ch.to_string())),
            _ => None,
        };
    }
    let article_host = h == "onet.pl" || h.ends_with(".onet.pl") || h == "businessinsider.com.pl" || h.ends_with(".businessinsider.com.pl") || h == "plejada.pl" || h.ends_with(".plejada.pl");
    if article_host && p.len() >= 2 && lower_alnum(p.last()?) {
        return Some(Page::Article(p.last()?.clone()));
    }
    None
}

static MVP_ID: OnceLock<Regex> = OnceLock::new();

/// The asset's renditions: `formats.{video,audio}.{<format id>: [{url, ...}]}`.
fn formats_of(video: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for (ftype, group) in video["formats"].as_object().into_iter().flatten() {
        for (fid, list) in group.as_object().into_iter().flatten() {
            for f in list.as_array().into_iter().flatten() {
                let Some(u) = jstr(f, &["url"]) else { continue };
                let ext = url_ext(&u).unwrap_or_default();
                if fid.starts_with("ism") {
                    continue; // Smooth Streaming, which dx doesn't read.
                } else if ext == "mpd" {
                    out.push(Format::dash("dash", &u));
                } else if fid.starts_with("hls") {
                    out.push(Format::hls("hls", &u));
                } else {
                    let mut x = Format::http(fid, &u, if ext.is_empty() { "mp4" } else { &ext });
                    x.abr = jnum(f, &["audio_bitrate"]);
                    if ftype == "audio" {
                        x.vcodec = Some("none".into());
                    } else {
                        x.height = jnum(f, &["vertical_resolution"]).map(|v| v as u32);
                        x.width = jnum(f, &["horizontal_resolution"]).map(|v| v as u32);
                        x.tbr = jnum(f, &["video_bitrate"]).zip(x.abr).map(|(v, a)| v + a).or(jnum(f, &["video_bitrate"]));
                    }
                    out.push(x);
                }
            }
        }
    }
    out
}

async fn from_mvp(http: &Http, mvp: &str, webpage: Option<(&str, &str)>) -> Result<Media> {
    let q = [
        ("body[id]", mvp),
        ("body[jsonrpc]", "2.0"),
        ("body[method]", "get_asset_detail"),
        ("body[params][ID_Publikacji]", mvp),
        ("body[params][Service]", "www.onet.pl"),
        ("content-type", "application/jsonp"),
        ("x-onet-app", "player.front.onetapi.pl"),
    ];
    let qs: Vec<String> = q.iter().map(|(k, v)| format!("{}={}", enc(k), enc(v))).collect();
    let resp = http.get_json(&format!("https://qi.ckm.onetapi.pl/?{}", qs.join("&")), &[]).await.map_err(|e| {
        if e.code == "NOT_FOUND" {
            ExtractError::unavailable("Onet: the player API no longer knows this video")
        } else {
            e
        }
    })?;
    if let Some(msg) = jstr(&resp, &["error", "message"]) {
        return Err(ExtractError::unavailable(format!("Onet said: {msg}")));
    }
    let video = &resp["result"]["0"];
    let formats = formats_of(video);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Onet: this video has no files"));
    }
    let m = &video["meta"];
    let html = webpage.map(|(_, h)| h).unwrap_or("");
    let ts = jstr(m, &["addDate"]).and_then(|d| unix_from_iso(&d));
    Ok(Media {
        id: mvp.to_string(),
        title: meta(html, &["og:title"]).or_else(|| jstr(m, &["title"])).unwrap_or_else(|| mvp.to_string()),
        extractor: "onet".into(),
        webpage_url: webpage.map(|(u, _)| u.to_string()).unwrap_or_else(|| format!("onetmvp:{mvp}")),
        description: meta(html, &["og:description"]).or_else(|| jstr(m, &["description"])),
        thumbnail: meta(html, &["og:image"]),
        duration: jnum(m, &["length"]).or_else(|| jnum(m, &["lenght"])),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        formats,
        ..Default::default()
    })
}

fn mvp_in_article(html: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    re(&RE, r#"data-(?:params-)?mvp=["'](\d+\.\d+)"#).captures(html).map(|c| c[1].to_string())
}

fn mvp_in_tv(html: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    re(&RE, r#"id=["']mvp:([^"']+)["']"#).captures(html).map(|c| c[1].to_string())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Page::Mvp(id) => Ok(Extracted::Video(from_mvp(http, &id, None).await?)),
        Page::Video(id) => {
            let (page_url, html) = page(http, url, "Onet", &[]).await?;
            let mvp = mvp_in_tv(&html).ok_or_else(|| ExtractError::unavailable("Onet: no video on this page"))?;
            let mut m = from_mvp(http, &mvp, Some((&page_url, &html))).await?;
            m.id = id;
            Ok(Extracted::Video(m))
        }
        Page::Article(_) => {
            let (page_url, html) = page(http, url, "Onet", &[]).await?;
            let mvp = match mvp_in_article(&html) {
                Some(m) => m,
                None => {
                    static PULS: OnceLock<Regex> = OnceLock::new();
                    let p = re(&PULS, r#"data-src=["']((?:https?:)?//pulsembed\.eu/[^"']+)["']"#)
                        .captures(&html)
                        .map(|c| crate::extract::util::abs_url(&html_unescape(&c[1])))
                        .ok_or_else(|| ExtractError::unavailable("Onet: no video in this article"))?;
                    let (_, emb) = http.get_text(&p, &[]).await?;
                    mvp_in_article(&emb).ok_or_else(|| ExtractError::unavailable("Onet: no video in this article"))?
                }
            };
            Ok(Extracted::Video(from_mvp(http, &mvp, Some((&page_url, &html))).await?))
        }
        Page::Channel(ch) => {
            let (page_url, html) = page(http, url, "Onet", &[]).await?;
            static LINK: OnceLock<Regex> = OnceLock::new();
            let mut seen = std::collections::HashSet::new();
            let entries: Vec<Entry> = re(&LINK, r#"<a[^>]+href=['"](https?://(?:(?:www\.)?onet\.tv|onet100\.vod\.pl)/[a-z]/[a-z]+/[0-9a-z-]+/[0-9a-z]+)"#)
                .captures_iter(&html)
                .map(|c| c[1].to_string())
                .filter(|u| seen.insert(u.clone()))
                .map(|url| Entry { url, ..Default::default() })
                .collect();
            if entries.is_empty() {
                // A channel page that only plays its current clip.
                static CLIP: OnceLock<Regex> = OnceLock::new();
                let clip = js_json_after(&html, re(&CLIP, r"var\s+currentClip\s*="));
                if let Some(id) = clip.as_ref().and_then(|c| jstr(c, &["ckmId"])) {
                    return Ok(Extracted::Video(from_mvp(http, id.trim_start_matches("mvp:"), Some((&page_url, &html))).await?));
                }
            }
            static NAME: OnceLock<Regex> = OnceLock::new();
            let title = re(&NAME, r#"(?s)class=["'][^"']*\bo_channelName\b[^"']*["'][^>]*>(.*?)<"#).captures(&html).map(|c| html_unescape(c[1].trim()));
            Ok(Extracted::Playlist(Playlist {
                id: ch.clone(),
                title: title.unwrap_or(ch),
                extractor: "onet.tv:channel".into(),
                webpage_url: page_url,
                entries,
                ..Default::default()
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(kind("http://onet.tv/k/openerfestival/open-er-festival-2016-najdziwniejsze-wymagania-gwiazd/qbpyqc"), Some(Page::Video("qbpyqc".into())));
        assert_eq!(kind("https://onet100.vod.pl/k/openerfestival/open-er-festival-2016-najdziwniejsze-wymagania-gwiazd/qbpyqc"), Some(Page::Video("qbpyqc".into())));
        assert_eq!(kind("http://onet.tv/k/openerfestival"), Some(Page::Channel("openerfestival".into())));
        assert_eq!(kind("http://eurosport.onet.pl/zimowe/skoki-narciarskie/ziobro-wygral-kwalifikacje-w-pjongczangu/9ckrly"), Some(Page::Article("9ckrly".into())));
        assert!(kind("http://film.onet.pl/zwiastuny/ghost-in-the-shell-drugi-zwiastun-pl/5q6yl3").is_some());
        assert!(kind("http://businessinsider.com.pl/wideo/scenariusz-na-koniec-swiata-wedlug-nasa/dwnqptk").is_some());
        assert!(kind("http://plejada.pl/weronika-rosati-o-swoim-domniemanym-slubie/n2bq89").is_some());
        assert_eq!(kind("onetmvp:381027.1509591944"), Some(Page::Mvp("381027.1509591944".into())));
        assert!(kind("https://www.onet.pl/").is_none());
        assert!(kind("https://wiadomosci.onet.pl/kraj").is_none());
    }

    #[test]
    fn assets() {
        let v: Value = serde_json::from_str(
            r#"{"formats":{"wideo":{"mp4":[{"url":"https://a/b.mp4","vertical_resolution":720,"horizontal_resolution":1280,"video_bitrate":2000,"audio_bitrate":128}],
            "hls":[{"url":"https://a/b.m3u8"}],"ism":[{"url":"https://a/b.ism/manifest"}]},"audio":{"mp3":[{"url":"https://a/b.mp3","audio_bitrate":128}]},"x":"y"}}"#,
        )
        .unwrap();
        let f = formats_of(&v);
        assert_eq!(f.len(), 3);
        assert!(f.iter().any(|x| x.height == Some(720)));
        assert!(f.iter().any(|x| x.is_audio_only()));
        assert_eq!(mvp_in_article(r#"<div data-params-mvp="1561707.1685479">"#).as_deref(), Some("1561707.1685479"));
        assert_eq!(mvp_in_tv(r#"<div id="mvp:381027.1509591944">"#).as_deref(), Some("381027.1509591944"));
    }
}
