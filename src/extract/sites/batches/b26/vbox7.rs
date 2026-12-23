//! Vbox7 (Bulgaria): a video (`vbox7.com/play:<id>`, the embed `vbox7.com/emb/external.php?vid=<id>`, the old Flash
//! player `.../player/ext.swf?vid=<id>`) through the player's options API: the HLS and the MP4 of each resolution.
//! A video limited to Bulgaria answers GEO_BLOCKED elsewhere.

use super::common::{captures, media};
use crate::extract::util::{date_from_unix, json_ld, jnum, jstr, parse_duration, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};

const VALID: &str =
    r"^https?://(?:[^/]+\.)?vbox7\.com/(?:play:|(?:emb/external\.php|player/ext\.swf)\?.*?\bvid=)([\da-fA-F]+)";

pub fn matches(url: &str) -> bool {
    captures(VALID, url).is_some()
}

/// The link base for the formats (`https://host/dir/<name>` from `.../<name>_<n>.mpd`), or None for the geo stand-in.
fn format_base(src: &str) -> Option<Option<String>> {
    let path = src.split(['?', '#']).next()?;
    let (dir, file) = path.rsplit_once('/')?;
    let stem = file.rsplit_once('.').map(|(s, _)| s).unwrap_or(file);
    let name = stem.rsplit_once('_').map(|(s, _)| s).unwrap_or(stem);
    Some((name != "vn").then(|| format!("{dir}/{name}")))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = captures(VALID, url).and_then(|c| c[1].clone()).ok_or_else(|| ExtractError::unsupported(url))?;
    let d = http.get_json(&format!("https://www.vbox7.com/aj/player/item/options?vid={id}"), &[]).await?;
    let o = &d["options"];
    let src = jstr(o, &["src"]).filter(|s| s != "blank").ok_or_else(|| ExtractError::unavailable("Vbox7: video is unavailable"))?;
    let base = format_base(&src)
        .ok_or_else(|| ExtractError::parse("Vbox7: unexpected stream link"))?
        .ok_or_else(|| ExtractError::new("GEO_BLOCKED", "Vbox7: this video plays only in Bulgaria (try --proxy)"))?;
    let mut formats = vec![Format::hls("hls", &format!("{base}.m3u8"))];
    for r in o["resolutions"].as_array().into_iter().flatten().filter_map(|r| r.as_u64()).filter(|r| *r != 0) {
        let mut f = Format::http(&format!("http-{r}"), &format!("{base}_{r}.mp4"), "mp4");
        f.height = Some(r as u32);
        formats.push(f);
    }
    let mut m = media(&id, &jstr(o, &["title"]).unwrap_or_else(|| id.clone()), "Vbox7", &format!("https://www.vbox7.com/play:{id}"), formats);
    m.uploader = jstr(o, &["uploader"]);
    m.duration = jnum(o, &["duration"]);
    if let Ok((_, page)) = http.get_text(&format!("https://www.vbox7.com/play:{id}"), &[]).await {
        if let Some(ld) = json_ld(&page).into_iter().find(|v| jstr(v, &["@type"]).as_deref() == Some("VideoObject")) {
            m.description = jstr(&ld, &["description"]);
            m.thumbnail = jstr(&ld, &["thumbnailUrl"]).or_else(|| jstr(&ld, &["thumbnailUrl", "0"]));
            m.timestamp = jstr(&ld, &["uploadDate"]).and_then(|s| unix_from_iso(&s));
            m.upload_date = m.timestamp.map(date_from_unix);
            m.duration = m.duration.or_else(|| jstr(&ld, &["duration"]).and_then(|s| parse_duration(&s)));
        }
    }
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_links() {
        let id = |u: &str| captures(VALID, u).and_then(|c| c[1].clone());
        assert_eq!(id("http://vbox7.com/play:0946fff23c").as_deref(), Some("0946fff23c"));
        assert_eq!(id("http://vbox7.com/emb/external.php?vid=a240d20f9c&autoplay=1").as_deref(), Some("a240d20f9c"));
        assert_eq!(id("http://i49.vbox7.com/player/ext.swf?vid=0946fff23c&autoplay=1").as_deref(), Some("0946fff23c"));
        assert!(!matches("https://www.vbox7.com/user:abc"));
        assert_eq!(
            format_base("https://edge1.vbox7.com/sl/x/2016/08/0946fff23c/0946fff23c_576.mpd"),
            Some(Some("https://edge1.vbox7.com/sl/x/2016/08/0946fff23c/0946fff23c".into()))
        );
        assert_eq!(format_base("https://i49.vbox7.com/o/vn_1.mp4"), Some(None));
    }
}
