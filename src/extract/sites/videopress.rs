//! VideoPress, WordPress's video host (`videopress.com/embed/<guid>`, `video.wordpress.com/embed/<guid>`,
//! `videopress.com/v/<guid>`): the public WordPress.com REST API's video object, with every transcoded MP4, the
//! original upload, the HLS manifest when there is one, and subtitles. Pages with a VideoPress iframe (most WordPress
//! sites with Jetpack video) are sent here by `generic`.

use crate::extract::util::{host, jnum, jstr, path_parts, unix_from_iso, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use serde_json::Value;
use std::collections::BTreeMap;

pub fn matches(url: &str) -> bool {
    guid(url).is_some()
}

fn guid(url: &str) -> Option<String> {
    let h = host(url);
    if !matches!(h.as_str(), "videopress.com" | "video.wordpress.com" | "v.wordpress.com") {
        return None;
    }
    let p = path_parts(url);
    let id = match p.first().map(String::as_str) {
        Some("embed" | "v") => p.get(1)?.clone(),
        Some(id) if h == "v.wordpress.com" => id.to_string(),
        _ => return None,
    };
    (id.len() == 8 && id.chars().all(|c| c.is_ascii_alphanumeric())).then_some(id)
}

/// Quality order of the API's `files` keys, worst first.
const QUALITIES: &[&str] = &["std", "dvd", "hd", "hd_1080p"];

fn parse(v: &Value) -> (Vec<Format>, BTreeMap<String, Vec<Subtitle>>) {
    let base = jstr(v, &["file_url_base", "https"]).or_else(|| jstr(v, &["file_url_base", "http"])).unwrap_or_default();
    let mut formats = Vec::new();
    if let Some(hls) = jstr(v, &["adaptive_streaming"]).filter(|u| u.starts_with("http")) {
        formats.push(Format::hls("hls", &hls));
    }
    for (key, files) in v["files"].as_object().into_iter().flatten() {
        for (ext, path) in files.as_object().into_iter().flatten() {
            let (Some(path), true) = (path.as_str(), ext == "mp4" || ext == "ogg") else { continue };
            let mut f = Format::http(&format!("{key}-{ext}"), &url_join(&base, path), if ext == "ogg" { "ogv" } else { "mp4" });
            f.height = jnum(v, &["format_meta", key, "vertical_lines"]).map(|h| h as u32);
            f.preference = Some(QUALITIES.iter().position(|q| q == key).map(|i| i as i32).unwrap_or(0) - 10);
            formats.push(f);
        }
    }
    if let Some(orig) = jstr(v, &["original"]) {
        let mut f = Format::http("original", &orig, crate::extract::util::url_ext(&orig).as_deref().unwrap_or("mp4"));
        f.width = jnum(v, &["width"]).map(|x| x as u32);
        f.height = jnum(v, &["height"]).map(|x| x as u32);
        f.preference = Some(1);
        formats.push(f);
    }
    let mut subs: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for t in v["tracks"].as_array().into_iter().chain(v["subtitles"].as_array()).flatten() {
        let Some(src) = jstr(t, &["src"]).or_else(|| jstr(t, &["url"])) else { continue };
        if jstr(t, &["kind"]).is_some_and(|k| k == "chapters" || k == "metadata") {
            continue;
        }
        let lang = jstr(t, &["srcLang"]).or_else(|| jstr(t, &["srclang"])).or_else(|| jstr(t, &["language"])).unwrap_or_else(|| "und".into());
        subs.entry(lang).or_default().push(Subtitle { url: url_join(&base, &src), ext: "vtt".into(), name: jstr(t, &["label"]) });
    }
    (formats, subs)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (url, _) = crate::extract::util::unsmuggle_referer(url);
    let id = guid(&url).ok_or_else(|| ExtractError::unsupported(&url))?;
    // Videos rated for adults want the viewer's birth date, as the player asks for it.
    let api = format!("https://public-api.wordpress.com/rest/v1.1/videos/{id}?birth_year=1990&birth_month=1&birth_day=1");
    let (status, v) = http.get_json_status(&api, &[]).await?;
    if status >= 400 || v.get("error").is_some() {
        let msg = jstr(&v, &["message"]).unwrap_or_else(|| format!("answered {status}"));
        return Err(match status {
            403 | 401 => ExtractError::login(format!("VideoPress: {msg}")),
            _ => ExtractError::unavailable(format!("VideoPress: {msg}")),
        });
    }
    let (formats, subtitles) = parse(&v);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("VideoPress has no playable file for this video (still processing, or private)"));
    }
    let ts = jstr(&v, &["upload_date"]).and_then(|d| unix_from_iso(&d.replace("+0000", "Z")));
    let thumb = jstr(&v, &["poster"]);
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(&v, &["title"]).filter(|t| !t.is_empty()).unwrap_or_else(|| id.clone()),
        extractor: "videopress".into(),
        webpage_url: format!("https://videopress.com/v/{id}"),
        description: jstr(&v, &["description"]).filter(|t| !t.is_empty()),
        duration: jnum(&v, &["duration"]).map(|ms| ms / 1000.0),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        age_limit: jstr(&v, &["rating"]).map(|r| match r.as_str() {
            "X-18" => 18,
            "R-17" => 17,
            "PG-13" => 13,
            _ => 0,
        }),
        thumbnail: thumb.clone(),
        thumbnails: thumb.map(|url| vec![Thumbnail { url, width: None, height: None }]).unwrap_or_default(),
        formats,
        subtitles,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ids_and_files() {
        assert_eq!(guid("https://videopress.com/embed/kUJmAcSf?hd=1").as_deref(), Some("kUJmAcSf"));
        assert_eq!(guid("https://video.wordpress.com/embed/kUJmAcSf").as_deref(), Some("kUJmAcSf"));
        assert_eq!(guid("https://videopress.com/v/kUJmAcSf").as_deref(), Some("kUJmAcSf"));
        assert_eq!(guid("https://videopress.com/pricing/"), None);
        let v = json!({"width":1920,"height":1080,"original":"https://videos.files.wordpress.com/kUJmAcSf/bbb.mp4",
            "file_url_base":{"https":"https://videos.files.wordpress.com/kUJmAcSf/"},
            "files":{"std":{"mp4":"bbb_std.mp4","ogg":"bbb_std.ogv","original_img":"x.jpg"},"hd":{"mp4":"bbb_hd.mp4"}},
            "format_meta":{"hd":{"vertical_lines":720}},
            "tracks":[{"kind":"subtitles","src":"en.vtt","srcLang":"en","label":"English"}]});
        let (f, s) = parse(&v);
        assert_eq!(f.len(), 4);
        let hd = f.iter().find(|f| f.format_id == "hd-mp4").unwrap();
        assert_eq!(hd.url, "https://videos.files.wordpress.com/kUJmAcSf/bbb_hd.mp4");
        assert_eq!(hd.height, Some(720));
        assert_eq!(f.iter().find(|f| f.format_id == "original").unwrap().height, Some(1080));
        assert_eq!(s["en"][0].url, "https://videos.files.wordpress.com/kUJmAcSf/en.vtt");
    }
}
