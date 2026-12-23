//! BrainPOP movies: www.brainpop.com (`/<subject>/<unit>/<topic>/...`) through the content API, and the legacy sites
//! jr., ell., esp., fr. and il.brainpop.com (`/<a>/<b>/<topic>/`), whose pages carried the topic as `var content` and an
//! `ec_token` for the video links. Each movie comes as an MP4 and an HLS rendition in high and low quality (plus
//! audio-described versions). Most movies are for subscribers: without a signed-in session (--cookies) they answer
//! LOGIN_REQUIRED.

use super::common::{rx, search};
use crate::extract::util::{json_after_re, jstr, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle};
use serde_json::Value;

struct Site {
    name: &'static str,
    host: &'static str,
    video: &'static str,
    hls: &'static str,
    cdn: &'static str,
    legacy: bool,
}

const SITES: &[Site] = &[
    Site { name: "BrainPOP", host: "brainpop.com", video: "https://svideos.brainpop.com", hls: "https://hls.brainpop.com", cdn: "https://cdn.brainpop.com", legacy: false },
    Site { name: "BrainPOPJr", host: "jr.brainpop.com", video: "https://svideos-jr.brainpop.com", hls: "https://hls-jr.brainpop.com", cdn: "https://cdn-jr.brainpop.com", legacy: true },
    Site { name: "BrainPOPELL", host: "ell.brainpop.com", video: "https://svideos-esl.brainpop.com", hls: "https://hls-esl.brainpop.com", cdn: "https://cdn-esl.brainpop.com", legacy: true },
    Site { name: "BrainPOPEsp", host: "esp.brainpop.com", video: "https://svideos.brainpop.com", hls: "https://hls.brainpop.com", cdn: "https://cdn.brainpop.com/mx", legacy: true },
    Site { name: "BrainPOPFr", host: "fr.brainpop.com", video: "https://svideos.brainpop.com", hls: "https://hls.brainpop.com", cdn: "https://cdn.brainpop.com/fr", legacy: true },
    Site { name: "BrainPOPIl", host: "il.brainpop.com", video: "https://svideos.brainpop.com", hls: "https://hls.brainpop.com", cdn: "https://cdn.brainpop.com/he", legacy: true },
];

/// The site, the `a/b/topic` slug and the topic id of a link.
fn parse(url: &str) -> Option<(&'static Site, String, String)> {
    let u = url::Url::parse(url).ok()?;
    if !matches!(u.scheme(), "http" | "https") {
        return None;
    }
    let h = u.host_str()?.to_ascii_lowercase();
    let site = SITES.iter().find(|s| if s.legacy { h == s.host } else { h == "www.brainpop.com" || h == "brainpop.com" })?;
    let c = rx(r"^/([^/]+/[^/]+/([^/?#&]+))").captures(u.path())?;
    Some((site, c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    parse(url).is_some()
}

/// The MP4 and HLS formats of one rendition path.
fn assemble(site: &Site, path: &str, fid: &str, token: &str, quality: i32, note: Option<&str>, lang: Option<&str>) -> Vec<Format> {
    let q = if token.is_empty() { String::new() } else { format!("?{token}") };
    let mut hls = Format::hls(&format!("{fid}-hls"), &format!("{}.m3u8{q}", url_join(&format!("{}/", site.hls), path)));
    let mut mp4 = Format::http(fid, &format!("{}{q}", url_join(&format!("{}/", site.video), path)), "mp4");
    for f in [&mut hls, &mut mp4] {
        f.preference = Some(quality + if note.is_some() { -20 } else { 0 });
        f.format_note = note.map(str::to_string);
        f.language = lang.map(str::to_string);
    }
    vec![hls, mp4]
}

/// yt-dlp's `_extract_adaptive_formats`: `high`/`low` (through `key_format`), and `ad_` audio-described versions.
fn adaptive(site: &Site, data: &Value, token: &str, key_format: &str, lang: Option<&str>, lang_pref: i32) -> Vec<Format> {
    let mut out = Vec::new();
    for (prefix, note) in [("", None), ("ad_", Some("Audio description"))] {
        for (qi, q) in ["high", "low"].iter().enumerate() {
            let key = format!("{prefix}{}", key_format.replace("%s", q));
            if let Some(p) = jstr(data, &[&key]) {
                out.extend(assemble(site, &p, &key, token, -1 - qi as i32 + lang_pref, note, lang));
            }
        }
    }
    out
}

async fn modern(http: &Http, site: &Site, url: &str, slug: &str, display: &str) -> Result<Extracted> {
    let api = "https://api.brainpop.com/api/content/published/bp/en";
    let (_, movie) = http.get_json_status(&format!("{api}/{slug}/movie?full=1"), &[("Referer", "https://www.brainpop.com/")]).await?;
    let md = &movie["data"];
    if md.is_null() {
        let msg = jstr(&movie, &["message"]).unwrap_or_default();
        return Err(ExtractError::login(format!(
            "BrainPOP: the movie is not available without a subscriber's session (pass --cookies) ({msg})"
        )));
    }
    let topic = http
        .get_json(&format!("{api}/{slug}?full=1"), &[("Referer", "https://www.brainpop.com/")])
        .await
        .ok()
        .and_then(|t| t["data"]["topic"].as_object().cloned().map(Value::Object))
        .unwrap_or_else(|| md["topic"].clone());
    if md["access"]["allow"].as_bool() != Some(true) {
        let reason = jstr(md, &["access", "reason"]).unwrap_or_default();
        if reason.contains("logged") {
            return Err(ExtractError::login(format!("BrainPOP: {reason} (pass --cookies)")));
        }
        return Err(ExtractError::unavailable(format!("BrainPOP: {reason}")));
    }
    let feat = &md["feature"];
    let fd = &feat["data"];
    let lang = jstr(feat, &["language"]).unwrap_or_else(|| "en".into());
    let mut formats = adaptive(site, fd, &jstr(fd, &["token"]).unwrap_or_default(), "%s_v2", Some(&lang), 10);
    if let Some(loc) = feat["localization"].as_object() {
        for (l, d) in loc {
            formats.extend(adaptive(site, d, &jstr(d, &["token"]).unwrap_or_default(), "%s_v2", Some(l), -10));
        }
    }
    let mut m = Media {
        id: jstr(&topic, &["topic_id"]).unwrap_or_else(|| display.to_string()),
        title: jstr(&topic, &["name"]).unwrap_or_else(|| display.to_string()),
        description: jstr(&topic, &["synopsis"]),
        extractor: site.name.into(),
        webpage_url: url.to_string(),
        formats,
        ..Default::default()
    };
    if let Some(o) = fd.as_object() {
        for (k, v) in o {
            if let (Some(l), Some(u)) = (k.strip_prefix("subtitles_"), v.as_str().filter(|s| !s.is_empty())) {
                m.subtitles.entry(l.to_string()).or_default().push(Subtitle {
                    url: url_join(&format!("{}/", site.cdn), u),
                    ext: crate::extract::util::url_ext(u).unwrap_or_else(|| "vtt".into()),
                    name: None,
                });
            }
        }
    }
    Ok(Extracted::Video(m))
}

/// A legacy page's topic and video token.
fn legacy_data(page: &str) -> Option<(Value, String)> {
    let content = json_after_re(page, &rx(r"var\s+content\s*=\s*"))?;
    let topic = content["category"]["unit"]["topic"].clone();
    let token = search(page, &[r#"ec_token\s*:\s*['"]([^'"]+)"#])?;
    Some((topic, token))
}

async fn legacy(http: &Http, site: &Site, url: &str, display: &str) -> Result<Extracted> {
    let (_, page) = http.get_text(url, &[]).await?;
    let (topic, token) = legacy_data(&page)
        .ok_or_else(|| ExtractError::login(format!("{}: the page holds no movie; BrainPOP's movies need a subscriber's session (pass --cookies)", site.name)))?;
    let formats = adaptive(site, &topic["movies"], &token, "%s", None, 0);
    Ok(Extracted::Video(Media {
        id: jstr(&topic, &["EntryID"]).unwrap_or_else(|| display.to_string()),
        title: jstr(&topic, &["name"]).or_else(|| jstr(&topic, &["title"])).unwrap_or_else(|| display.to_string()),
        description: jstr(&topic, &["synopsis"]),
        extractor: site.name.into(),
        webpage_url: url.to_string(),
        formats,
        ..Default::default()
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (site, slug, display) = parse(url).ok_or_else(|| ExtractError::unsupported(url))?;
    if site.legacy {
        legacy(http, site, url, &display).await
    } else {
        modern(http, site, url, &slug, &display).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls() {
        let (s, slug, id) = parse("https://www.brainpop.com/health/conflictresolution/martinlutherkingjr/movie?ref=null").unwrap();
        assert_eq!((s.name, slug.as_str(), id.as_str()), ("BrainPOP", "health/conflictresolution/martinlutherkingjr", "martinlutherkingjr"));
        let (s, _, id) = parse("https://jr.brainpop.com/health/feelingsandsel/emotions/").unwrap();
        assert_eq!((s.name, id.as_str()), ("BrainPOPJr", "emotions"));
        assert_eq!(parse("https://ell.brainpop.com/level1/unit1/lesson1/").unwrap().0.name, "BrainPOPELL");
        assert_eq!(parse("https://esp.brainpop.com/ciencia/la_diversidad_de_la_vida/ecosistemas/").unwrap().0.name, "BrainPOPEsp");
        assert_eq!(parse("https://fr.brainpop.com/francais/ecrire/plagiat/").unwrap().0.name, "BrainPOPFr");
        assert_eq!(parse("https://il.brainpop.com/category_9/subcategory_150/subjects_3782/").unwrap().2, "subjects_3782");
        assert!(parse("https://www.brainpop.com/science/").is_none());
        assert!(parse("https://educators.brainpop.com/a/b/c").is_none());
    }

    #[test]
    fn formats() {
        let site = &SITES[0];
        let d = json!({"high_v2": "/health/conflictresolution/martinlutherkingjr/movie.mp4", "low_v2": "/x/low.mp4", "ad_high_v2": "/x/ad.mp4"});
        let f = adaptive(site, &d, "tok=1", "%s_v2", Some("en"), 10);
        assert_eq!(f.len(), 6);
        assert_eq!(f[0].url, "https://hls.brainpop.com/health/conflictresolution/martinlutherkingjr/movie.mp4.m3u8?tok=1");
        assert_eq!(f[1].url, "https://svideos.brainpop.com/health/conflictresolution/martinlutherkingjr/movie.mp4?tok=1");
        assert_eq!(f[1].format_id, "high_v2");
        assert!(f[1].preference > f[3].preference);
        assert_eq!(f[5].format_note.as_deref(), Some("Audio description"));
        let page = r#"<script>var content = {"category":{"unit":{"topic":{"EntryID":"347","name":"Emotions","movies":{"high":"/a/b.mp4"}}}}};
            window.cfg = { ec_token: 'abc=1&def=2' };</script>"#;
        let (t, tok) = legacy_data(page).unwrap();
        assert_eq!((jstr(&t, &["EntryID"]).as_deref(), tok.as_str()), (Some("347"), "abc=1&def=2"));
    }
}
