//! OK.ru (Odnoklassniki) videos (`ok.ru/video/<id>`, `/videoembed/<id>`, `/live/<id>`): the player's `data-options`
//! in the page holds the metadata with progressive MP4 per quality, HLS and DASH. A video OK only links (YouTube, or
//! an external player) is handed to that extractor.

use crate::extract::util::{date_from_iso, host, html_unescape, jnum, jstr, meta, path_parts, query_param};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// (id, is the embed form).
fn video_id(url: &str) -> Option<(String, bool)> {
    if !matches!(host(url).as_str(), "ok.ru" | "odnoklassniki.ru") {
        return None;
    }
    let ok = |s: &str| (!s.is_empty() && s.chars().all(|c| c.is_ascii_digit() || c == '-')).then(|| s.to_string());
    let p = path_parts(url);
    let parts: Vec<&str> = p.iter().map(String::as_str).collect();
    match parts.as_slice() {
        ["video", id, ..] | ["live", id, ..] => ok(id).map(|i| (i, false)),
        ["videoembed", id, ..] => ok(id).map(|i| (i, true)),
        ["web-api", "video", "moviePlayer", id, ..] => ok(id).map(|i| (i, false)),
        ["dk"] => query_param(url, "st.mvId").and_then(|i| ok(&i)).map(|i| (i, false)),
        _ => None,
    }
}

fn height_of(name: &str) -> Option<u32> {
    Some(match name {
        "mobile" => 144,
        "lowest" => 240,
        "low" => 360,
        "sd" => 480,
        "hd" => 720,
        "full" => 1080,
        "quad" => 1440,
        "ultra" => 2160,
        _ => return None,
    })
}

fn formats_from(md: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for v in md["videos"].as_array().into_iter().flatten() {
        let Some(u) = jstr(v, &["url"]).filter(|u| u.starts_with("http")) else { continue };
        let name = jstr(v, &["name"]).unwrap_or_else(|| "mp4".into());
        let mut f = Format::http(&name, &u, "mp4");
        f.height = height_of(&name);
        out.push(f);
    }
    if let Some(u) = jstr(md, &["hlsManifestUrl"]).or_else(|| jstr(md, &["ondemandHls"])) {
        out.push(Format::hls("hls", &u));
    }
    if let Some(u) = jstr(md, &["ondemandDash"]) {
        out.push(Format::dash("dash", &u));
    }
    if let Some(u) = jstr(md, &["metadataWebmUrl"]) {
        out.push(Format::dash("webm", &u));
    }
    // Live.
    if let Some(u) = jstr(md, &["hlsMasterPlaylistUrl"]) {
        out.push(Format::hls("hls-live", &u));
    }
    out
}

/// The player's options JSON: the `data-options` attribute that names this video.
fn player_options(html: &str, id: &str) -> Option<Value> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"data-options=(?:"([^"]+)"|'([^']+)')"#).unwrap());
    re.captures_iter(html)
        .filter_map(|c| c.get(1).or(c.get(2)).map(|m| html_unescape(m.as_str())))
        .filter(|s| s.starts_with('{') && s.contains(id))
        .find_map(|s| serde_json::from_str(&s).ok())
}

fn stub_text(html: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"(?s)class="[^"]*\bvp_video_stub_txt\b[^"]*"[^>]*>(.*?)</div>"#).unwrap());
    re.captures(html).map(|c| html_unescape(c[1].trim())).filter(|s| !s.is_empty())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (id, embed) = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let mode = if embed { "videoembed" } else { "video" };
    let (_, mut html) = http.get_text(&format!("https://ok.ru/{mode}/{id}"), &[]).await?;
    let upload_date = meta(&html, &["ya:ovs:upload_date"]).and_then(|d| date_from_iso(&d));
    let adult = meta(&html, &["ya:ovs:adult"]);
    // The full page sometimes comes without the player; the embed page has the same one.
    if !embed && player_options(&html, &id).is_none() && stub_text(&html).is_none() {
        if let Ok((_, h)) = http.get_text(&format!("https://ok.ru/videoembed/{id}"), &[]).await {
            if player_options(&h, &id).is_some() {
                html = h;
            }
        }
    }
    let opts = match player_options(&html, &id) {
        Some(o) => o,
        None => {
            if html.contains(">Access to this video is restricted</div>") {
                return Err(ExtractError::login("OK.ru: access to this video is restricted (--cookies)"));
            }
            return Err(match stub_text(&html) {
                Some(t) => ExtractError::unavailable(format!("OK.ru: {t}")),
                None => ExtractError::parse("OK.ru: no player in the page"),
            });
        }
    };
    if opts["isExternalPlayer"].as_bool() == Some(true) {
        if let Some(u) = jstr(&opts, &["url"]) {
            return Ok(Extracted::Url { url: u });
        }
    }
    let fv = &opts["flashvars"];
    let md: Value = match &fv["metadata"] {
        Value::String(s) => serde_json::from_str(s).map_err(|e| ExtractError::parse(format!("OK.ru metadata: {e}")))?,
        Value::Object(_) => fv["metadata"].clone(),
        _ => {
            let murl = jstr(fv, &["metadataUrl"]).ok_or_else(|| ExtractError::parse("OK.ru: no metadata"))?;
            let murl = url::form_urlencoded::parse(format!("u={murl}").as_bytes()).next().map(|(_, v)| v.into_owned()).unwrap_or(murl);
            let loc = jstr(fv, &["location"]).unwrap_or_default();
            let form: Vec<(&str, &str)> = if loc.is_empty() { vec![] } else { vec![("st.location", loc.as_str())] };
            let text = http.post_form(&murl, &form, &[]).await?;
            serde_json::from_str(&text).map_err(|e| ExtractError::parse(format!("OK.ru metadata: {e}")))?
        }
    };
    let movie = &md["movie"];
    let provider = jstr(&md, &["provider"]).unwrap_or_default();
    if provider == "USER_YOUTUBE" {
        if let Some(c) = jstr(movie, &["contentId"]) {
            return Ok(Extracted::Url { url: c });
        }
    }
    let formats = formats_from(&md);
    if formats.is_empty() {
        if md.get("paymentInfo").is_some_and(|p| !p.is_null()) {
            return Err(ExtractError::login("OK.ru: this video is paid"));
        }
        return Err(ExtractError::unavailable("OK.ru returned no streams"));
    }
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for s in movie["subtitleTracks"].as_array().into_iter().flatten() {
        if let Some(u) = jstr(s, &["url"]) {
            subtitles.entry(jstr(s, &["language"]).unwrap_or_else(|| "en".into())).or_default().push(Subtitle { url: u, ext: "vtt".into(), name: None });
        }
    }
    let thumb = jstr(movie, &["poster"]);
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(movie, &["title"]).unwrap_or_else(|| id.clone()),
        extractor: "odnoklassniki".into(),
        webpage_url: format!("https://ok.ru/video/{id}"),
        uploader: jstr(&md, &["author", "name"]),
        uploader_id: jstr(&md, &["author", "id"]),
        duration: jnum(movie, &["duration"]),
        upload_date,
        like_count: jnum(&md, &["likeCount"]).map(|x| x as u64),
        age_limit: adult.map(|a| if a == "true" { 18 } else { 0 }),
        is_live: movie["isLive"].as_bool(),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        subtitles,
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_options() {
        assert_eq!(video_id("https://ok.ru/video/20079905452"), Some(("20079905452".into(), false)));
        assert_eq!(video_id("https://ok.ru/video/63567059965189-0?fromTime=5"), Some(("63567059965189-0".into(), false)));
        assert_eq!(video_id("https://www.ok.ru/videoembed/20648036891"), Some(("20648036891".into(), true)));
        assert_eq!(video_id("https://ok.ru/web-api/video/moviePlayer/20079905452"), Some(("20079905452".into(), false)));
        assert_eq!(video_id("https://ok.ru/dk?cmd=x&st.mvId=123"), Some(("123".into(), false)));
        assert_eq!(video_id("https://ok.ru/group/123"), None);
        let html = r#"<div data-module="OKVideo" data-options="{&quot;flashvars&quot;:{&quot;metadata&quot;:&quot;{\&quot;movie\&quot;:{\&quot;id\&quot;:\&quot;42\&quot;},\&quot;videos\&quot;:[{\&quot;name\&quot;:\&quot;hd\&quot;,\&quot;url\&quot;:\&quot;https://vd.okcdn.ru/?type=3\&quot;}],\&quot;hlsManifestUrl\&quot;:\&quot;https://vd.okcdn.ru/video.m3u8\&quot;}&quot;},&quot;id&quot;:&quot;42&quot;}"></div>"#;
        let o = player_options(html, "42").unwrap();
        let md: Value = serde_json::from_str(o["flashvars"]["metadata"].as_str().unwrap()).unwrap();
        let f = formats_from(&md);
        assert_eq!(f.iter().map(|f| (f.format_id.as_str(), f.height)).collect::<Vec<_>>(), vec![("hd", Some(720)), ("hls", None)]);
    }
}
