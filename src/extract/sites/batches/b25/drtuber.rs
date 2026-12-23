//! DrTuber (`drtuber.com/video/<id>/<slug>`, `/embed/<id>`, `m.drtuber.com`): the page for the title and counts, the
//! player's `player_config_json` call for the files. From some regions drtuber.com redirects to a local mirror
//! (drtuber.desi), whose player answers without files: that is reported as GEO_BLOCKED.

use super::common::{media, rx, search, str_to_int};
use crate::extract::util::{html_unescape, jstr, ju64, parse_duration};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};
use serde_json::Value;

fn video_id(url: &str) -> Option<String> {
    search(url, &[r"^https?://(?:(?:www|m)\.)?drtuber\.com/(?:video|embed)/(\d+)"])
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn formats(cfg: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    if let Some(files) = cfg["files"].as_object() {
        for (k, v) in files {
            let Some(u) = v.as_str().filter(|u| u.starts_with("http")) else { continue };
            let mut f = Format::http(k, u, "mp4");
            f.preference = Some(if k == "hq" { 2 } else { 1 });
            out.push(f);
        }
    }
    out
}

fn title(page: &str) -> Option<String> {
    search(
        page,
        &[
            r#"<h1[^>]+class=["']title[^>]+>([^<]+)"#,
            r"<title>([^<]+)\s*@\s+DrTuber",
            r#"class="title_watch"[^>]*><(?:p|h\d+)[^>]*>([^<]+)<"#,
            r#"<p[^>]+class="title_substrate">([^<]+)</p>"#,
            r"<title>([^<]+) - \d+",
            r"<title>([^<]+?)\s+at DrTuber",
        ],
    )
    .map(|t| html_unescape(t.trim()))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, page) = http.get_text(&format!("https://www.drtuber.com/video/{id}"), &[]).await?;
    let origin = crate::extract::util::origin(&final_url).unwrap_or_else(|| "https://www.drtuber.com".into());
    let cfg = http
        .get_json(
            &format!("{origin}/player_config_json/?vid={id}&embed=0&aid=0&domain_id=0"),
            &[("Referer", final_url.as_str()), ("X-Requested-With", "XMLHttpRequest")],
        )
        .await?;
    let fmts = formats(&cfg);
    if fmts.is_empty() {
        if !origin.contains("drtuber.com") {
            return Err(ExtractError::new("GEO_BLOCKED", format!("DrTuber: the site's regional mirror ({origin}) serves no files for this video")));
        }
        return Err(ExtractError::unavailable("DrTuber: the video has no files"));
    }
    let mut m = media("DrTuber", &id, &title(&page).unwrap_or_else(|| id.clone()), url);
    m.thumbnail = search(&page, &[r#"poster="([^"]+)""#]);
    m.duration = ju64(&cfg, &["duration"]).map(|d| d as f64).or_else(|| jstr(&cfg, &["duration_format"]).and_then(|d| parse_duration(&d)));
    m.like_count = search(&page, &[r#"<span[^>]+(?:class|id)="rate_likes"[^>]*>([\d,\.]+)</span>"#]).and_then(|s| str_to_int(&s));
    m.tags = search(&page, &[r#"(?s)<div[^>]+class="categories_list">(.+?)</div>"#])
        .map(|c| {
            rx(r#"<a title="([^"]+)"|<a href="/categories/[^"]+">([^<]+)</a>"#)
                .captures_iter(&c)
                .filter_map(|x| x.get(1).or(x.get(2)).map(|m| html_unescape(m.as_str().trim())))
                .collect()
        })
        .unwrap_or_default();
    m.age_limit = Some(18);
    m.formats = fmts;
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls_and_parsing() {
        assert_eq!(video_id("http://www.drtuber.com/video/1740434/hot-perky-blonde-naked-golf").as_deref(), Some("1740434"));
        assert_eq!(video_id("http://www.drtuber.com/embed/489939").as_deref(), Some("489939"));
        assert_eq!(video_id("http://m.drtuber.com/video/3893529/lingerie").as_deref(), Some("3893529"));
        assert!(video_id("https://www.drtuber.com/categories/babe").is_none());
        let f = formats(&json!({"files": {"lq": "https://a/l.mp4", "hq": "https://a/h.mp4", "4k": ""}}));
        assert_eq!(f.len(), 2);
        assert_eq!(f.iter().find(|f| f.format_id == "hq").unwrap().preference, Some(2));
        assert_eq!(title(r#"<h1 class="title">hot perky blonde naked golf <i>x</i></h1>"#).as_deref(), Some("hot perky blonde naked golf"));
        assert_eq!(title("<title>Hot Perky Blonde Naked Golf at DrTuber</title>").as_deref(), Some("Hot Perky Blonde Naked Golf"));
    }
}
