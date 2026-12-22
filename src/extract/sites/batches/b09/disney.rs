//! Disney's video sites (disney.com and its regional sites, Disney Junior, DisneyMe, Disney Latino, Disney Türkiye,
//! Disney Channel Germany, starwars.com, marvelkids.com): embeds (`<site>/embed/<24-char id>`) carry
//! `Disney.EmbedVideo` data; pages carry the video in `Grill.burger` (older) or the Matterhorn app data (current
//! starwars.com). Each video lists its Kaltura flavors (MP4 files, an HLS playlist) and captions. As in yt-dlp, every
//! page link on these sites is claimed; one without a video answers "no video".

use super::common::find_object;
use crate::extract::util::{host, jnum, json_at, jstr, path_parts, unix_from_iso, date_from_unix, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

fn site_host(url: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"^(?:[^/]+\.)?(?:disney\.[a-z]{2,3}(?:\.[a-z]{2})?|disney(?:(?:me|latino)\.com|turkiye\.com\.tr|channel\.de)|(?:starwars|marvelkids)\.com)$").unwrap()
    });
    let h = url::Url::parse(url).ok()?.host_str()?.to_ascii_lowercase();
    re.is_match(&h).then_some(h)
}

/// The 24-character video id of an embed or `<slug>-<id>` link.
fn video_id(url: &str) -> Option<String> {
    let p = path_parts(url);
    let is_id = |s: &str| s.len() == 24 && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    if p.first().map(String::as_str) == Some("embed") {
        return p.get(1).filter(|s| is_id(s)).cloned();
    }
    if p.len() >= 2 {
        let (_, id) = p.last()?.rsplit_once('-')?;
        return is_id(id).then(|| id.to_string());
    }
    None
}

pub fn matches(url: &str) -> bool {
    site_host(url).is_some() && !path_parts(url).is_empty()
}

/// The video object of a page: `Grill.burger` stack data, or the first object with `flavors` in the app data.
fn page_video(html: &str) -> Option<(Value, Value)> {
    if let Some(i) = html.find("Grill.burger") {
        static CAT: OnceLock<Regex> = OnceLock::new();
        let rest = CAT.get_or_init(|| Regex::new(r#""\s*\+\s*""#).unwrap()).replace_all(&html[i..], "");
        if let Some(eq) = rest.find('=') {
            if let Some(g) = json_at(&rest, eq + 1) {
                if let Some(s) = g["stack"].as_array().and_then(|a| a.iter().find(|s| jstr(s, &["type"]).as_deref() == Some("video"))) {
                    return Some((s["data"][0].clone(), s.clone()));
                }
            }
        }
    }
    static APP: OnceLock<Regex> = OnceLock::new();
    let app = APP.get_or_init(|| Regex::new(r"window\['__[\w-]+__'\]\s*=\s*").unwrap());
    for m in app.find_iter(html) {
        if let Some(v) = json_at(html, m.end()) {
            if let Some(o) = find_object(&v, &|o| o["flavors"].is_array() && o.get("title").is_some()) {
                return Some((o.clone(), Value::Null));
            }
        }
    }
    None
}

fn formats(video: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for f in video["flavors"].as_array().into_iter().flatten() {
        let Some(u) = jstr(f, &["url"]).filter(|u| u.starts_with("http")) else { continue };
        let fmt = jstr(f, &["format"]).unwrap_or_default();
        if fmt == "mp4_access" {
            continue;
        }
        let tbr = jnum(f, &["bitrate"]).map(|b| b as u64);
        if tbr == Some(99999) {
            // An HLS master whose `ks` (Kaltura signature) must be emptied.
            let mut url = url::Url::parse(&u).ok();
            if let Some(url) = url.as_mut() {
                let q: Vec<(String, String)> = url.query_pairs().map(|(k, v)| { let empty = k == "ks"; (k.into_owned(), if empty { String::new() } else { v.into_owned() }) }).collect();
                url.query_pairs_mut().clear().extend_pairs(q);
            }
            out.push(Format::hls(&fmt, &url.map(|u| u.to_string()).unwrap_or(u)));
            continue;
        }
        let ext = url_ext(&u).filter(|e| fmt != "applehttp" && e != "m3u8").unwrap_or("mp4".into());
        let id = [fmt.clone(), tbr.map(|t| t.to_string()).unwrap_or_default()].iter().filter(|s| !s.is_empty()).cloned().collect::<Vec<_>>().join("-");
        let mut x = Format::http(&id, &u, &ext);
        x.width = jnum(f, &["width"]).map(|w| w as u32);
        x.height = jnum(f, &["height"]).map(|h| h as u32);
        x.tbr = tbr.map(|t| t as f64);
        if x.width == Some(0) && x.height == Some(0) {
            x.vcodec = Some("none".into());
            x.width = None;
            x.height = None;
        }
        out.push(x);
    }
    out
}

fn subtitles(video: &Value) -> BTreeMap<String, Vec<Subtitle>> {
    let mut out: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for c in video["captions"].as_array().into_iter().flatten() {
        let (Some(u), Some(fmt)) = (jstr(c, &["url"]), jstr(c, &["format"])) else { continue };
        if fmt.starts_with("unknown") {
            continue;
        }
        let ext = if fmt == "webvtt" { "vtt".to_string() } else { fmt };
        out.entry(jstr(c, &["language"]).unwrap_or("en".into())).or_default().push(Subtitle { url: u, ext, name: None });
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let domain = site_host(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (video, page) = match video_id(url) {
        Some(id) => {
            let (_, html) = http.get_text(&format!("https://{domain}/embed/{id}"), &[]).await?;
            let i = html.find("Disney.EmbedVideo").ok_or_else(|| ExtractError::unavailable("Disney: no video in this embed"))?;
            let rest = &html[i..];
            let page = rest.find('=').and_then(|eq| json_at(rest, eq + 1)).ok_or_else(|| ExtractError::parse("Disney: unreadable embed data"))?;
            (page["video"].clone(), page)
        }
        None => {
            let (_, html) = http.get_text(url, &[]).await?;
            page_video(&html).ok_or_else(|| ExtractError::unavailable("Disney: no video on this page"))?
        }
    };
    if video["externals"].as_array().into_iter().flatten().any(|e| jstr(e, &["source"]).as_deref() == Some("vevo")) {
        return Err(ExtractError::unavailable("Disney: this video is hosted on Vevo, which has closed"));
    }
    let id = jstr(&video, &["id"]).ok_or_else(|| ExtractError::parse("Disney: video has no id"))?;
    let formats = formats(&video);
    if formats.is_empty() {
        if video["expired"].as_bool() == Some(true) {
            let msg = jstr(&page, &["translations", "video_expired"]).unwrap_or("this video has expired".into());
            return Err(ExtractError::unavailable(format!("Disney: {msg}")));
        }
        return Err(ExtractError::unavailable("Disney: no video files for this video"));
    }
    let date = jstr(&video, &["publish_date"]).or_else(|| jstr(&video, &["first_published_at"])).and_then(|d| crate::extract::util::date_from_iso(&d));
    let thumb = jstr(&video, &["thumb"]).or_else(|| jstr(&video, &["thumb_secure"]));
    Ok(Extracted::Video(Media {
        id,
        title: jstr(&video, &["title"]).unwrap_or_default(),
        extractor: "Disney".into(),
        webpage_url: url.to_string(),
        description: jstr(&video, &["description"]).or_else(|| jstr(&video, &["short_desc"])),
        duration: jnum(&video, &["duration_sec"]),
        upload_date: date,
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        subtitles: subtitles(&video),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert!(matches("http://video.disney.com/watch/moana-trailer-545ed1857afee5a0ec239977"));
        assert_eq!(video_id("http://video.disney.com/watch/moana-trailer-545ed1857afee5a0ec239977").as_deref(), Some("545ed1857afee5a0ec239977"));
        assert_eq!(video_id("http://disneyjunior.disney.com/embed/546a4798ddba3d1612e4005d").as_deref(), Some("546a4798ddba3d1612e4005d"));
        assert!(matches("http://www.starwars.com/video/rogue-one-a-star-wars-story-intro-featurette"));
        assert_eq!(video_id("http://www.starwars.com/video/rogue-one-a-star-wars-story-intro-featurette"), None);
        assert!(matches("http://video.disneyturkiye.com.tr/izle/7c-7-cuceler/kimin-sesi-zaten-5456f3d015f6b36c8afdd0e2"));
        assert!(matches("http://disneychannel.de/sehen/soy-luna-folge-118-5518518987ba27f3cc729268"));
        assert!(matches("http://spiderman.marvelkids.com/videos/contest-of-champions-part-four-clip-1"));
        assert!(matches("http://video.en.disneyme.com/watch/future-worm/robo-carp-2001-544b66002aa7353cdd3f5114"));
        assert!(!matches("https://www.disney.com/"));
        assert!(!matches("https://disneyplus.com/video/x"));
        assert!(!matches("https://www.notdisney.com/a"));
    }

    #[test]
    fn page_data() {
        let grill = r#"<script>Grill.burger={"stack":[{"type":"hero"},{"type":"video","data":[{"id":"5454e9f4e9804a552e3524c8","title":"Intro" + "","flavors":[{"format":"mp4","bitrate":465,"width":480,"height":270,"url":"https://a/x.mp4"},{"format":"applehttp","bitrate":99999,"url":"https://a/m.m3u8?ks=abc&x=1"},{"format":"mp4_access","url":"https://a/ad.mp4"}],"captions":[{"url":"https://a/c.vtt","format":"webvtt","language":"en"}]}]}]}:</script>"#;
        let (v, _) = page_video(grill).unwrap();
        assert_eq!(jstr(&v, &["id"]).as_deref(), Some("5454e9f4e9804a552e3524c8"));
        let f = formats(&v);
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].format_id, "mp4-465");
        assert_eq!(f[1].url, "https://a/m.m3u8?ks=&x=1");
        assert_eq!(subtitles(&v)["en"][0].ext, "vtt");
        let app = r#"<script>window['__matterhorn-fitt__']={"page":{"content":{"stack":[{"module_data":{"data":[{"id":"x","title":"T","flavors":[{"format":"mp4","bitrate":3251,"width":1920,"height":1080,"url":"https://a/y.mp4?__hdnea__=st"}]}]}}]}}};</script>"#;
        let (v, _) = page_video(app).unwrap();
        assert_eq!(formats(&v)[0].height, Some(1080));
    }
}
