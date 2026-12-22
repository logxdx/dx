//! SAPO Vídeos (`videos.sapo.pt/<20-char id>`, also `.cv`, `.ao`, `.mz`, `.tl` and `v2.`): the clip's MRSS feed
//! (`rd3.videos.sapo.pt/<id>/rss2`) gives the MP4 and, for HD clips, a 720p rendition.

use crate::extract::util::parse_duration;
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn video_id(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    let h = u.host_str()?.to_ascii_lowercase();
    let h = h.strip_prefix("www.").or_else(|| h.strip_prefix("v2.")).unwrap_or(&h);
    let tld = h.strip_prefix("videos.sapo.")?;
    if !matches!(tld, "pt" | "cv" | "ao" | "mz" | "tl") {
        return None;
    }
    let first = u.path().trim_start_matches('/').split('/').next()?;
    let id: String = first.chars().take(20).collect();
    (id.len() == 20 && id.chars().all(|c| c.is_ascii_alphanumeric())).then_some(id)
}

const SAPO_NS: &str = "http://videos.sapo.pt/mrss/";
const MEDIA_NS: &str = "http://search.yahoo.com/mrss/";

/// The `<item>` of the feed as a video.
fn parse_feed(xml: &str, id: &str, page: &str) -> Result<Media> {
    let doc = roxmltree::Document::parse(xml).map_err(|e| ExtractError::parse(format!("SAPO: bad feed ({e})")))?;
    let item = doc.descendants().find(|n| n.has_tag_name("item")).ok_or_else(|| ExtractError::unavailable("SAPO: video not found"))?;
    let child = |ns: Option<&str>, name: &str| {
        item.children().find(|c| c.tag_name().name() == name && (ns.is_none() || c.tag_name().namespace() == ns)).map(|c| c.text().unwrap_or("").trim().to_string())
    };
    let video_url = child(Some(SAPO_NS), "videoFile").filter(|u| !u.is_empty()).ok_or_else(|| ExtractError::unavailable("SAPO: no video file"))?;
    let size = child(Some(SAPO_NS), "videoSize").unwrap_or_default();
    let (w, h) = size.split_once('x').map(|(w, h)| (w.trim().parse().ok(), h.trim().parse().ok())).unwrap_or((None, None));
    let mut sd = Format::http("sd", &video_url, "mp4");
    sd.width = w;
    sd.height = h;
    let mut formats = vec![sd];
    if child(Some(SAPO_NS), "HD").as_deref() == Some("true") {
        let hd_url = match video_url.strip_suffix("/mov/1") {
            Some(base) => format!("{base}/mov/39"),
            None => video_url.clone(),
        };
        let mut hd = Format::http("hd", &hd_url, "mp4");
        hd.width = Some(1280);
        hd.height = Some(720);
        formats.push(hd);
    }
    let thumbnail = item.children().find(|c| c.tag_name().name() == "content" && c.tag_name().namespace() == Some(MEDIA_NS)).and_then(|c| c.attribute("url")).map(str::to_string);
    let upload_date = child(None, "pubDate").and_then(|d| rfc822_date(&d));
    let tags = child(Some(SAPO_NS), "tags").map(|t| t.split_whitespace().map(str::to_string).collect()).unwrap_or_default();
    Ok(Media {
        id: id.to_string(),
        title: child(None, "title").filter(|t| !t.is_empty()).unwrap_or_else(|| id.to_string()),
        extractor: "sapo".into(),
        webpage_url: page.to_string(),
        description: child(Some(SAPO_NS), "synopse").filter(|d| !d.is_empty()),
        thumbnail,
        duration: child(Some(SAPO_NS), "time").and_then(|t| parse_duration(&t)),
        uploader: child(Some(SAPO_NS), "author").filter(|a| !a.is_empty()),
        upload_date,
        view_count: child(Some(SAPO_NS), "views").and_then(|v| v.parse().ok()),
        age_limit: Some(if child(Some(SAPO_NS), "m18").as_deref() == Some("true") { 18 } else { 0 }),
        tags,
        formats,
        ..Default::default()
    })
}

/// `YYYYMMDD` of an RFC 822 date (`Fri, 29 Feb 2008 14:51:13 +0000`).
fn rfc822_date(s: &str) -> Option<String> {
    let parts: Vec<&str> = s.split_whitespace().collect();
    let parts = if parts.first()?.ends_with(',') { &parts[1..] } else { &parts[..] };
    let day: u32 = parts.first()?.parse().ok()?;
    let months = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let m = months.iter().position(|m| parts.get(1).is_some_and(|x| x.to_ascii_lowercase().starts_with(m)))? + 1;
    let y: u32 = parts.get(2)?.parse().ok()?;
    Some(format!("{y:04}{m:02}{day:02}"))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, xml) = http.get_text(&format!("http://rd3.videos.sapo.pt/{id}/rss2"), &[]).await.map_err(|e| {
        if e.code == "NOT_FOUND" {
            ExtractError::unavailable("SAPO Vídeos: this video (or the service) is gone")
        } else {
            e
        }
    })?;
    if !xml.contains("<rss") {
        return Err(ExtractError::unavailable("SAPO Vídeos: this video (or the service) is gone"));
    }
    Ok(Extracted::Video(parse_feed(&xml, &id, url)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(video_id("http://videos.sapo.pt/UBz95kOtiWYUMTA5Ghfi").as_deref(), Some("UBz95kOtiWYUMTA5Ghfi"));
        assert_eq!(video_id("http://v2.videos.sapo.pt/yLqjzPtbTimsn2wWBKHz").as_deref(), Some("yLqjzPtbTimsn2wWBKHz"));
        assert!(video_id("https://www.videos.sapo.cv/IyusNAZ791ZdoCY5H5IF").is_some());
        assert!(video_id("https://videos.sapo.pt/short").is_none());
        assert!(video_id("https://sapo.pt/IyusNAZ791ZdoCY5H5IF").is_none());
    }

    #[test]
    fn feed() {
        let xml = r#"<?xml version="1.0"?><rss xmlns:sapo="http://videos.sapo.pt/mrss/" xmlns:media="http://search.yahoo.com/mrss/"><channel><item>
            <title>Codebits VII - Report</title><pubDate>Sun, 27 Apr 2014 10:00:00 +0000</pubDate>
            <sapo:synopse>Report</sapo:synopse><media:content url="https://a/thumb.jpg"/><sapo:time>00:02:24</sapo:time>
            <sapo:author>codebits</sapo:author><sapo:views>100</sapo:views><sapo:comment_count>0</sapo:comment_count>
            <sapo:tags>codebits codebits2014</sapo:tags><sapo:m18>false</sapo:m18>
            <sapo:videoFile>http://rd3.videos.sapo.pt/IyusNAZ791ZdoCY5H5IF/mov/1</sapo:videoFile><sapo:videoSize>640x360</sapo:videoSize><sapo:HD>true</sapo:HD>
            </item></channel></rss>"#;
        let m = parse_feed(xml, "IyusNAZ791ZdoCY5H5IF", "http://videos.sapo.pt/IyusNAZ791ZdoCY5H5IF").unwrap();
        assert_eq!(m.title, "Codebits VII - Report");
        assert_eq!(m.duration, Some(144.0));
        assert_eq!(m.upload_date.as_deref(), Some("20140427"));
        assert_eq!(m.uploader.as_deref(), Some("codebits"));
        assert_eq!(m.formats.len(), 2);
        assert_eq!(m.formats[0].height, Some(360));
        assert_eq!(m.formats[1].url, "http://rd3.videos.sapo.pt/IyusNAZ791ZdoCY5H5IF/mov/39");
        assert_eq!(m.tags, vec!["codebits", "codebits2014"]);
    }
}
