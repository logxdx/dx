//! NHL.com (and the 2016 World Cup of Hockey site): videos and articles by their content id (`.../c-<id>`), through
//! BAMTech's content API (`nhl.bamcontent.com`), whose playbacks are HLS and MP4 renditions.

use crate::extract::util::{jnum, jstr, unix_from_iso, date_from_unix};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

fn re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^https?://(?:www\.)?(?P<site>nhl|wch2016)\.com/(?:[^/]+/)*c-(?P<id>\d+)").unwrap())
}

pub fn matches(url: &str) -> bool {
    re().is_match(url)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let c = re().captures(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let api = format!("https://nhl.bamcontent.com/{}/id/v1/{}/details/web-v1.json", &c["site"][..3], &c["id"]);
    let v = http.get_json(&api, &[]).await.map_err(|e| match e.code {
        "NETWORK" => ExtractError::unavailable("NHL: the content API (nhl.bamcontent.com) is gone; NHL.com no longer serves these links"),
        _ => e,
    })?;
    media_from_details(&v, url).map(Extracted::Video)
}

/// The video of a details answer (a video, or an article's lead video).
fn media_from_details(v: &Value, url: &str) -> Result<Media> {
    let mut d = v;
    if jstr(d, &["type"]).as_deref() != Some("video") {
        d = &v["media"];
        if d["video"].is_object() {
            d = &d["video"];
        } else if d["videos"][0].is_object() {
            d = &d["videos"][0];
        }
    }
    let id = jstr(d, &["id"]).or_else(|| jnum(d, &["id"]).map(|n| (n as u64).to_string())).ok_or_else(|| ExtractError::unavailable("NHL: no video here"))?;
    let title = jstr(d, &["title"]).unwrap_or_else(|| id.clone());
    let mut formats = Vec::new();
    static TBR: OnceLock<Regex> = OnceLock::new();
    let tbr_re = TBR.get_or_init(|| Regex::new(r"_(\d+)[kK]").unwrap());
    for p in d["playbacks"].as_array().into_iter().flatten() {
        let Some(u) = jstr(p, &["url"]).filter(|u| u.starts_with("http")) else { continue };
        let name = jstr(p, &["name"]);
        if u.contains(".m3u8") {
            formats.push(Format::hls(name.as_deref().unwrap_or("hls"), &u));
        } else {
            let height = jstr(p, &["height"]).and_then(|h| h.parse().ok()).or(jnum(p, &["height"]).map(|h| h as u32));
            let fid = name.unwrap_or_else(|| height.map(|h| format!("http-{h}p")).unwrap_or_else(|| "http".into()));
            let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| "mp4".into());
            let mut f = Format::http(&fid, &u, &ext);
            f.height = height;
            f.width = jstr(p, &["width"]).and_then(|w| w.parse().ok()).or(jnum(p, &["width"]).map(|w| w as u32));
            f.tbr = tbr_re.captures(&u).and_then(|c| c[1].parse().ok());
            formats.push(f);
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("NHL: no playable renditions"));
    }
    let cuts: Vec<Value> = match &d["image"]["cuts"] {
        Value::Object(o) => o.values().cloned().collect(),
        Value::Array(a) => a.clone(),
        _ => Vec::new(),
    };
    let thumbnails: Vec<Thumbnail> = cuts
        .iter()
        .filter_map(|t| Some(Thumbnail { url: jstr(t, &["src"])?, width: jnum(t, &["width"]).map(|w| w as u32), height: jnum(t, &["height"]).map(|h| h as u32) }))
        .collect();
    let ts = jstr(d, &["date"]).and_then(|t| unix_from_iso(&t));
    Ok(Media {
        id,
        title,
        extractor: "nhl.com".into(),
        webpage_url: url.into(),
        description: jstr(d, &["description"]),
        duration: jstr(d, &["duration"]).and_then(|s| crate::extract::util::parse_duration(&s)),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: thumbnails.iter().max_by_key(|t| t.width.unwrap_or(0)).map(|t| t.url.clone()),
        thumbnails,
        formats,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls() {
        let c = re().captures("https://www.nhl.com/video/anisimov-cleans-up-mess/t-277752844/c-43663503").unwrap();
        assert_eq!((&c["site"], &c["id"]), ("nhl", "43663503"));
        assert!(matches("https://www.nhl.com/news/dennis-wideman-suspended/c-278258934"));
        assert!(matches("https://www.nhl.com/predators/video/poile-laviolette-on-subban-trade/t-277437416/c-44315003"));
        assert!(matches("https://www.wch2016.com/video/caneur-best-of-game-2-micd-up/t-281230378/c-44983703"));
        assert!(!matches("https://www.nhl.com/scores"));
    }

    #[test]
    fn details() {
        let v = json!({"type": "article", "media": {"type": "video", "videos": [{"id": 40784403, "title": "Wideman suspended by NHL", "duration": "00:01:30",
            "playbacks": [{"name": "FLASH_1800K_960X540", "url": "https://a/x_1800K.mp4", "width": "960", "height": "540"}, {"name": "HTTP_CLOUD_WIRED", "url": "https://a/m.m3u8"}],
            "image": {"cuts": {"a": {"src": "https://a/t.jpg", "width": 640, "height": 360}}}}]}});
        let m = media_from_details(&v, "u").unwrap();
        assert_eq!((m.id.as_str(), m.title.as_str(), m.duration), ("40784403", "Wideman suspended by NHL", Some(90.0)));
        assert_eq!(m.formats.len(), 2);
        assert_eq!((m.formats[0].height, m.formats[0].tbr), (Some(540), Some(1800.0)));
        assert_eq!(m.thumbnails.len(), 1);
    }
}
