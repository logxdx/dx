//! ThePlatform (mpx): releases (`link.theplatform.com/s/<provider>/<id>`, `player.theplatform.com/p/<provider>/...`,
//! `theplatform:<id>`) and feed entries (`feed.theplatform.com/f/<provider>/<feed>?byGuid=<id>`). The SMIL and preview
//! readers live in `batches/b04/theplatform.rs` (NBCUniversal's sites use them too); this adds the URL signing that
//! some publishers' players do (A+E Networks) and the feed lookup.

use super::common::{hex, hmac_sha1, set_query};
use crate::extract::sites::batches::b04::theplatform::{self as tp, parse_preview, smil_formats, Smil};
use crate::extract::util::{date_from_unix, html_unescape, jnum, jstr, query_param};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

fn release_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(?:https?://(?:link|player)\.theplatform\.com/[sp]/(?P<provider>[^/]+)/(?:(?:(?:[^/]+/)+select/)?(?P<media>media/(?:guid/\d+/)?)?|(?P<config>(?:[^/?]+/(?:swf|config)|onsite)/select/))?|theplatform:)(?P<id>[^/?&#]+)",
        )
        .unwrap()
    })
}

fn feed_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^https?://feed\.theplatform\.com/f/(?P<provider>[^/]+)/(?P<feed>[^?/]+)\?(?:[^&]+&)*(?P<filter>by(?:Gui|I)d=(?P<id>[^&#]+))").unwrap()
    })
}

pub fn matches(url: &str) -> bool {
    release_re().is_match(url) || feed_re().is_match(url)
}

/// `url` signed the way ThePlatform's players sign release links (`sig=`: flags, expiry, HMAC-SHA1 of the path under
/// `key`, and `secret`), valid for 10 minutes from `now`.
pub fn sign_url(url: &str, key: &str, secret: &str, now: u64) -> String {
    let flags = "00";
    let expiry = format!("{:x}", now + 600);
    let rel = url.split("://link.theplatform.com/s/").nth(1).unwrap_or("").split('?').next().unwrap_or("");
    let mut clear = vec![0u8];
    clear.extend(decode_hex(&expiry));
    clear.extend_from_slice(rel.as_bytes());
    let checksum = hex(&hmac_sha1(key.as_bytes(), &clear));
    let sep = if url.contains('?') { '&' } else { '?' };
    format!("{url}{sep}sig={flags}{expiry}{checksum}{}", hex(secret.as_bytes()))
}

fn decode_hex(s: &str) -> Vec<u8> {
    let s = if s.len() % 2 == 1 { format!("0{s}") } else { s.to_string() };
    (0..s.len()).step_by(2).filter_map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// The SMIL answer of `smil_url` (any query; `format=SMIL` is added), an error when it holds no media.
pub async fn smil(http: &Http, site: &str, smil_url: &str) -> Result<Smil> {
    let s = tp::smil_at(http, &set_query(smil_url, &[("format", "SMIL")])).await?;
    if s.videos.is_empty() {
        if let Some((e, t)) = &s.exception {
            return Err(tp::exception_error(site, e, t));
        }
    }
    Ok(s)
}

/// The SMIL's caption streams as subtitles.
pub fn smil_subtitles(s: &Smil, into: &mut BTreeMap<String, Vec<Subtitle>>) {
    for (lang, src) in &s.subtitles {
        let ext = crate::extract::util::url_ext(src).unwrap_or_else(|| "ttml".into());
        let list = into.entry(lang.clone()).or_default();
        if !list.iter().any(|x| &x.url == src) {
            list.push(Subtitle { url: src.clone(), ext, name: None });
        }
    }
}

/// A media item from a release's preview metadata (`format=preview` of `path`), without formats.
pub async fn media_from_preview(http: &Http, path: &str, id: &str, extractor: &str, webpage_url: &str) -> Media {
    let raw = tp::preview(http, path).await;
    media_from_preview_json(&raw, id, extractor, webpage_url)
}

pub fn media_from_preview_json(raw: &Value, id: &str, extractor: &str, webpage_url: &str) -> Media {
    let p = parse_preview(raw);
    Media {
        id: id.to_string(),
        title: p.title.clone().unwrap_or_else(|| id.to_string()),
        extractor: extractor.into(),
        webpage_url: webpage_url.into(),
        description: p.description,
        duration: p.duration,
        timestamp: p.timestamp,
        upload_date: p.timestamp.map(date_from_unix),
        uploader: p.uploader,
        thumbnail: p.thumbnails.first().map(|t| t.url.clone()),
        thumbnails: p.thumbnails,
        tags: p.tags,
        subtitles: p.subtitles,
        chapters: p.chapters,
        age_limit: p.age_limit,
        ..Default::default()
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(c) = feed_re().captures(url) {
        let id = c["id"].to_string();
        let m = feed_info(http, &c["provider"], &c["feed"], &c["filter"], &id, None).await?;
        return Ok(Extracted::Video(Media { webpage_url: url.to_string(), ..m }));
    }
    let c = release_re().captures(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let provider = c.name("provider").map(|m| m.as_str()).unwrap_or("dJ5BDC").to_string();
    let id = c["id"].to_string();
    let mut path = format!("{provider}/{}{id}", c.name("media").map(|m| m.as_str()).unwrap_or(""));

    let smil_url = if let Some(guid) = query_param(url, "guid") {
        // A player page that picks its release from a feed: the feed id sits in one of the player's scripts.
        let (_, page) = http.get_text(url, &[]).await?;
        static SCRIPT: OnceLock<Regex> = OnceLock::new();
        let script_re = SCRIPT.get_or_init(|| Regex::new(r#"<script[^>]+src="([^"]+)""#).unwrap());
        static FEED: OnceLock<Regex> = OnceLock::new();
        let feed_id_re = FEED.get_or_init(|| Regex::new(r#"defaultFeedId\s*:\s*"([^"]+)""#).unwrap());
        let scripts: Vec<String> = script_re.captures_iter(&page).map(|c| crate::extract::util::url_join(url, &c[1])).collect();
        let mut feed_id = None;
        for s in scripts.iter().rev() {
            if let Ok((_, js)) = http.get_text(s, &[]).await {
                if let Some(c) = feed_id_re.captures(&js) {
                    feed_id = Some(c[1].to_string());
                    break;
                }
            }
        }
        let feed_id = feed_id.ok_or_else(|| ExtractError::parse("ThePlatform: no feed id in the player"))?;
        return Ok(Extracted::Url { url: format!("https://feed.theplatform.com/f/{provider}/{feed_id}?byGuid={}", crate::extract::util::enc(&guid)) });
    } else if url.contains("/guid/") {
        let (_, page) = http.get_text(url, &[]).await?;
        static LINK: OnceLock<Regex> = OnceLock::new();
        let re = LINK.get_or_init(|| Regex::new(r#"<link[^>]+href=["']([^"']+)["'][^>]+type=["']application/smil\+xml"#).unwrap());
        let smil_url = re.captures(&page).map(|c| html_unescape(&c[1])).ok_or_else(|| ExtractError::parse("ThePlatform: no SMIL link in the player"))?;
        if let Some(p) = smil_url.split("link.theplatform.com/s/").nth(1) {
            path = p.split(['?', '#']).next().unwrap_or(p).to_string();
        }
        set_query(&smil_url, &[("formats", "m3u,mpeg4")])
    } else if c.name("config").is_some() {
        let config_url = format!("{url}&form=json").replace("swf/", "config/").replace("onsite/", "onsite/config/");
        let config = http.get_json(&config_url, &[]).await.unwrap_or(Value::Null);
        let release = jstr(&config, &["releaseUrl"]).unwrap_or_else(|| format!("https://link.theplatform.com/s/{path}?mbr=true"));
        set_query(&release, &[("formats", "MPEG4,M3U"), ("manifest", "m3u")])
    } else {
        format!("https://link.theplatform.com/s/{path}?mbr=true")
    };

    let s = smil(http, "ThePlatform", &smil_url).await?;
    let mut formats = smil_formats(&s);
    let mut subtitles = BTreeMap::new();
    smil_subtitles(&s, &mut subtitles);
    // Some publishers only hand out HLS when the manifest is asked for by name.
    if !formats.iter().any(|f| f.format_id.starts_with("hls")) && url.contains("://link.theplatform.com/") {
        let m3u8 = set_query(url.split('#').next().unwrap_or(url), &[("mbr", "true"), ("manifest", "m3u")]);
        if let Ok((final_url, ct, _)) = http.probe(&m3u8, &[]).await {
            if ct.is_some_and(|c| c.contains("mpegurl")) || final_url.contains(".m3u8") {
                formats.push(Format::hls("hls", &final_url));
            }
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("ThePlatform: no media for this release"));
    }
    let mut m = media_from_preview(http, &path, &id, "ThePlatform", url).await;
    for (lang, subs) in subtitles {
        let list = m.subtitles.entry(lang).or_default();
        for sub in subs {
            if !list.iter().any(|x| x.url == sub.url) {
                list.push(sub);
            }
        }
    }
    m.formats = formats;
    Ok(Extracted::Video(m))
}

/// A feed entry (`feed.theplatform.com/f/<provider>/<feed>?form=json&<filter>`): the SMIL of each of its asset types,
/// with the release's preview metadata. `account_id` builds the release link from the entry's guid instead of its
/// `publicUrl`.
pub async fn feed_info(http: &Http, provider: &str, feed: &str, filter: &str, id: &str, account_id: Option<u64>) -> Result<Media> {
    let feed_url = format!("https://feed.theplatform.com/f/{provider}/{feed}?form=json&{filter}");
    let (status, v) = http.get_json_status(&feed_url, &[]).await?;
    if status >= 400 || v["isException"].as_bool() == Some(true) {
        let why = jstr(&v, &["description"]).unwrap_or_else(|| format!("the feed answered {status}"));
        return Err(ExtractError::unavailable(format!("ThePlatform: {why}")));
    }
    let entry = v["entries"].get(0).ok_or_else(|| ExtractError::unavailable("ThePlatform: the feed has no such entry"))?;
    let main_smil = match account_id {
        Some(a) => jstr(entry, &["guid"]).map(|g| format!("https://link.theplatform.com/s/{provider}/media/guid/{a}/{g}")),
        None => jstr(entry, &["plmedia$publicUrl"]),
    };
    let mut formats: Vec<Format> = Vec::new();
    let mut subtitles = BTreeMap::new();
    let mut first_id: Option<String> = None;
    let mut duration = None;
    let mut seen: Vec<String> = Vec::new();
    let mut last_err = None;
    for item in entry["media$content"].as_array().into_iter().flatten() {
        let Some(smil_url) = jstr(item, &["plfile$url"]) else { continue };
        if first_id.is_none() {
            first_id = release_re().captures(&smil_url).map(|c| c["id"].to_string());
            duration = jnum(item, &["plfile$duration"]);
        }
        let types: Vec<String> = match item["plfile$assetTypes"].as_array() {
            Some(a) if !a.is_empty() => a.iter().filter_map(|t| t.as_str().map(str::to_string)).collect(),
            _ => query_param(&smil_url, "assetTypes").map(|t| vec![t]).unwrap_or_default(),
        };
        for t in types {
            if seen.contains(&t) {
                continue;
            }
            seen.push(t.clone());
            let fmt = jstr(item, &["plfile$format"]).unwrap_or_default();
            let u = set_query(main_smil.as_deref().unwrap_or(&smil_url), &[("mbr", "true"), ("formats", &fmt), ("assetTypes", &t)]);
            match smil(http, "ThePlatform", &u).await {
                Ok(s) => {
                    for f in smil_formats(&s) {
                        if !formats.iter().any(|x| x.url == f.url) {
                            formats.push(f);
                        }
                    }
                    smil_subtitles(&s, &mut subtitles);
                }
                Err(e) if e.code == "GEO_BLOCKED" => return Err(e),
                Err(e) => last_err = Some(e),
            }
        }
    }
    if formats.is_empty() {
        return Err(last_err.unwrap_or_else(|| ExtractError::unavailable("ThePlatform: no media for this entry")));
    }
    let first_id = first_id.unwrap_or_else(|| id.to_string());
    let mut m = media_from_preview(http, &format!("{provider}/{first_id}"), id, "ThePlatformFeed", &feed_url).await;
    if m.title == id {
        if let Some(t) = jstr(entry, &["title"]) {
            m.title = t;
        }
    }
    let thumbs: Vec<Thumbnail> = entry["media$thumbnails"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| {
            Some(Thumbnail {
                url: jstr(t, &["plfile$url"])?,
                width: jnum(t, &["plfile$width"]).map(|w| w as u32),
                height: jnum(t, &["plfile$height"]).map(|h| h as u32),
            })
        })
        .collect();
    if !thumbs.is_empty() {
        m.thumbnail = thumbs.iter().max_by_key(|t| t.width.unwrap_or(0)).map(|t| t.url.clone());
        m.thumbnails = thumbs;
    }
    if duration.is_some() {
        m.duration = duration;
    }
    if let Some(ts) = jnum(entry, &["media$availableDate"]).map(|t| (t / 1000.0) as i64).filter(|t| *t > 0) {
        m.timestamp = Some(ts);
        m.upload_date = Some(date_from_unix(ts));
    }
    for (lang, subs) in subtitles {
        m.subtitles.entry(lang).or_default().extend(subs);
    }
    m.formats = formats;
    Ok(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        for u in [
            "http://link.theplatform.com/s/dJ5BDC/e9I_cZgTgIPd/meta.smil?format=smil&Tracking=true&mbr=true",
            "http://link.theplatform.com/s/kYEXFC/22d_qsQ6MIRT",
            "https://player.theplatform.com/p/D6x-PC/pulse_preview/embed/select/media/yMBg9E8KFxZD",
            "http://player.theplatform.com/p/NnzsPC/widget/select/media/4Y0TlYUr_ZT7",
            "http://player.theplatform.com/p/2E2eJC/nbcNewsOffsite?guid=tdy_or_siri_150701",
            "http://player.theplatform.com/p/NnzsPC/onsite_universal/select/media/guid/2410887629/2928790?fwsitesection=x",
            "http://feed.theplatform.com/f/7wvmTC/msnbc_video-p-test?form=json&pretty=true&range=-40&byGuid=n_hardball_5biden_140207",
            "http://feed.theplatform.com/f/2E2eJC/nnd_NBCNews?byGuid=nn_netcast_180306.Copy.01",
            "theplatform:e9I_cZgTgIPd",
        ] {
            assert!(matches(u), "{u}");
        }
        assert!(!matches("https://www.theplatform.com/"));
        assert!(!matches("http://feed.theplatform.com/f/2E2eJC/nnd_NBCNews"));
        let c = release_re().captures("https://player.theplatform.com/p/D6x-PC/pulse_preview/embed/select/media/yMBg9E8KFxZD").unwrap();
        assert_eq!((&c["provider"], c.name("media").map(|m| m.as_str()), &c["id"]), ("D6x-PC", Some("media/"), "yMBg9E8KFxZD"));
        let c = release_re().captures("http://player.theplatform.com/p/NnzsPC/onsite_universal/select/media/guid/2410887629/2928790?x").unwrap();
        assert_eq!((c.name("media").map(|m| m.as_str()), &c["id"]), (Some("media/guid/2410887629/"), "2928790"));
        let c = release_re().captures("http://link.theplatform.com/s/dJ5BDC/e9I_cZgTgIPd/meta.smil?format=smil").unwrap();
        assert_eq!(&c["id"], "e9I_cZgTgIPd");
        let c = release_re().captures("http://player.theplatform.com/p/2E2eJC/nbcNewsOffsite?guid=x").unwrap();
        assert_eq!(&c["id"], "nbcNewsOffsite");
        let c = release_re().captures("https://player.theplatform.com/p/abc/xyz/swf/select/rel1").unwrap();
        // As in yt-dlp, the first branch takes `.../swf/select/` too, so the config branch rarely applies.
        assert_eq!(&c["id"], "rel1");
        let c = feed_re().captures("http://feed.theplatform.com/f/7wvmTC/msnbc_video-p-test?form=json&pretty=true&byGuid=n_hb").unwrap();
        assert_eq!((&c["provider"], &c["feed"], &c["filter"], &c["id"]), ("7wvmTC", "msnbc_video-p-test", "byGuid=n_hb", "n_hb"));
    }

    #[test]
    fn preview_media() {
        let v = serde_json::json!({"title": "Inlawful Entry", "duration": 1285871, "ratings": [{"rating": "TV-PG"}],
            "chapters": [{"startTime": 0, "endTime": 338000}, {"startTime": 338000, "endTime": 689000}, {"startTime": 689000}],
            "captions": [{"type": "text/scc", "src": "http://a/c.scc"}]});
        let m = media_from_preview_json(&v, "147486", "aenetworks", "u");
        assert_eq!((m.title.as_str(), m.age_limit, m.chapters.len()), ("Inlawful Entry", Some(0), 3));
        assert_eq!(m.chapters[2].end_time, 1285.871);
        assert_eq!(m.subtitles["en"][0].ext, "scc");
    }

    #[test]
    fn signing() {
        // Same inputs as yt-dlp's ThePlatformIE._sign_url with time() = 1700000000.
        let s = sign_url("https://link.theplatform.com/s/xc6n8B/media/vshf_NPLQDFs?mbr=true", "43jXaGRQud", "S10BPXHMlb", 1_700_000_000);
        assert_eq!(query_param(&s, "sig").unwrap(), "006553f358a438824419d96b162ec79d5f7830baa6c68a01bf533130425058484d6c62");
    }
}
