//! Rule34Video (`rule34video.com/video/<id>/<slug>`, `/videos/<id>/...`), as yt-dlp's Rule34Video extractor: the
//! page's download links (and its KVS player's flashvars, which list the same files) give the MP4s.

use super::common::{clean_html, fetch, height_of, kvs_formats, ld_video, media, merge_ld, rx, search, str_to_int, unescape};
use crate::extract::util::{html_title, parse_duration};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};

fn video_id(url: &str) -> Option<String> {
    rx(r"^https?://(?:www\.)?rule34video\.com/videos?/(\d+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, page) = fetch(http, "Rule34Video", url, &[]).await?;
    let (mut formats, vars) = kvs_formats(&page, &final_url);
    if formats.is_empty() {
        let re = rx(r#"(?s)<a[^>]+href="([^"]+download=true[^"]+)"[^>]*>(?:[^<]|<(?:svg|path|/svg)[^>]*>)*?([A-Za-z0-9]+) (\d+)p"#);
        for c in re.captures_iter(&page) {
            let u = unescape(&c[1]);
            let ext = c[2].to_ascii_lowercase();
            let mut f = Format::http(&format!("{ext}-{}p", &c[3]), &u, &ext);
            f.height = c[3].parse().ok();
            formats.push(f);
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Rule34Video: the page has no video files"));
    }
    let title = vars
        .get("video_title")
        .map(|t| unescape(t))
        .or_else(|| html_title(&page))
        .ok_or_else(|| ExtractError::parse("Rule34Video: no title"))?;
    let mut m = media("rule34video", &id, title.trim(), &final_url);
    m.thumbnail = vars.get("preview_url").cloned().or_else(|| search(&page, &[r"preview_url:\s+'([^']+)'"]));
    m.duration = search(&page, &[r#""icon-clock"></i>\s+<span>((?:\d+:?)+)"#]).and_then(|d| parse_duration(&d));
    m.view_count = search(&page, &[r#""icon-eye"></i>\s+<span>([ \d]+)"#]).and_then(|v| str_to_int(&v));
    m.tags = rx(r#"<a class="tag_item"[^>]+\bhref="https://rule34video\.com/tags/\d+/"[^>]*>([^>]*)</a>"#)
        .captures_iter(&page)
        .map(|c| clean_html(&c[1]))
        .collect();
    if m.tags.is_empty() {
        m.tags = vars.get("video_tags").map(|t| t.split(", ").map(str::to_string).filter(|t| !t.is_empty()).collect()).unwrap_or_default();
    }
    if let Some(ld) = ld_video(&page) {
        merge_ld(&mut m, &ld);
    }
    for f in &mut formats {
        if f.height.is_none() {
            f.height = height_of(&f.format_id);
        }
    }
    m.formats = formats;
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(video_id("https://rule34video.com/video/3065157/shot-it-mmd-hmv/").as_deref(), Some("3065157"));
        assert_eq!(video_id("https://rule34video.com/videos/3065296/lara-in-trouble-ep-7-wildeerstudio/").as_deref(), Some("3065296"));
        assert!(!matches("https://rule34video.com/tags/123/"));
    }
}
