//! FC Zenit videos (`fc-zenit.ru/video/<id>/`): the page's player config names an MSI video id, whose
//! `player.fc-zenit.ru/msi/video` JSON lists one MP4 per quality. fc-zenit.ru's QRATOR filter refuses some foreign
//! networks with a 403, reported as BLOCKED.

use super::common::{media, search};
use crate::extract::util::{date_from_unix, enc, jnum, jstr};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};
use serde_json::Value;

fn video_id(url: &str) -> Option<String> {
    search(url, &[r"^https?://(?:www\.)?fc-zenit\.ru/video/([0-9]+)"])
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn msi_id(page: &str) -> Option<String> {
    search(page, &[r"(?s)config\s*=\s*\{.+?video_id\s*:\s*'([^']+)'"])
}

fn formats(d: &Value) -> Vec<Format> {
    d["qualities"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|q| {
            let u = jstr(q, &["url"])?;
            let label = jstr(q, &["label"]).unwrap_or_else(|| "mp4".into());
            let mut f = Format::http(&label, &u, "mp4");
            f.height = label.trim_end_matches('p').parse().ok();
            Some(f)
        })
        .collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let forbidden = |e: ExtractError| match e.code {
        "HTTP_FORBIDDEN" => ExtractError::blocked("fc-zenit.ru"),
        _ => e,
    };
    let (_, page) = http.get_text(url, &[]).await.map_err(forbidden)?;
    let msi = msi_id(&page).ok_or_else(|| ExtractError::parse("FC Zenit: no player config in the page"))?;
    let v = http.get_json(&format!("https://player.fc-zenit.ru/msi/video?video={}", enc(&msi)), &[("Referer", url)]).await.map_err(forbidden)?;
    let d = &v["data"];
    let fmts = formats(d);
    if fmts.is_empty() {
        return Err(ExtractError::unavailable("FC Zenit: the video has no files"));
    }
    let mut m = media("Fczenit", &id, &jstr(d, &["name"]).unwrap_or_else(|| id.clone()), url);
    m.thumbnail = jstr(d, &["preview"]);
    m.duration = jnum(d, &["duration"]);
    m.timestamp = jnum(d, &["date"]).map(|t| t as i64);
    m.upload_date = m.timestamp.map(date_from_unix);
    m.tags = d["tags"].as_array().into_iter().flatten().filter_map(|t| jstr(t, &["label"])).collect();
    m.formats = fmts;
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls_and_parsing() {
        assert_eq!(video_id("http://fc-zenit.ru/video/41044/").as_deref(), Some("41044"));
        assert!(video_id("http://fc-zenit.ru/news/1/").is_none());
        let page = "<script>var config = {\n  autoplay: false,\n  video_id: 'abc123def',\n};</script>";
        assert_eq!(msi_id(page).as_deref(), Some("abc123def"));
        let f = formats(&json!({"qualities": [{"label": "720", "url": "https://v/720.mp4"}, {"label": "360"}]}));
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].height, Some(720));
    }
}
