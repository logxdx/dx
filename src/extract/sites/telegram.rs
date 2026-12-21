//! Telegram public channel posts (`t.me/<channel>/<id>`, `t.me/s/<channel>/<id>`) through the post's embed widget
//! (`?embed=1`), which carries the video files. A post with several videos is a playlist unless `?single` is given.

use crate::extract::util::{date_from_unix, host, html_unescape, parse_duration, path_parts, query_param, title_from_text, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Entry, Format, Http, Media, Playlist, Result};
use regex::Regex;
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    post(url).is_some()
}

fn post(url: &str) -> Option<(String, String)> {
    let h = host(url);
    if !(h == "t.me" || h == "telegram.me") {
        return None;
    }
    let p = path_parts(url);
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    let (ch, id) = match p.as_slice() {
        ["s", ch, id] | [ch, id] => (*ch, *id),
        _ => return None,
    };
    let ok = ch.len() >= 4 && ch.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !id.is_empty() && id.chars().all(|c| c.is_ascii_digit());
    ok.then(|| (ch.to_string(), id.to_string()))
}

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).expect("valid regex"))
}

fn strip_tags(s: &str) -> String {
    static TAG: OnceLock<Regex> = OnceLock::new();
    let s = s.replace("<br/>", "\n").replace("<br>", "\n");
    html_unescape(&re(&TAG, r"(?s)<[^>]+>").replace_all(&s, ""))
}

struct Clip {
    id: String,
    url: String,
    duration: Option<f64>,
    thumb: Option<String>,
}

/// The videos in a post's embed widget.
fn clips(html: &str) -> Vec<Clip> {
    static BLOCK: OnceLock<Regex> = OnceLock::new();
    static SRC: OnceLock<Regex> = OnceLock::new();
    static HREF: OnceLock<Regex> = OnceLock::new();
    static DUR: OnceLock<Regex> = OnceLock::new();
    static THUMB: OnceLock<Regex> = OnceLock::new();
    re(&BLOCK, r#"(?s)<a class="tgme_widget_message_video_player.+?</time>"#)
        .find_iter(html)
        .filter_map(|m| {
            let b = m.as_str();
            let url = html_unescape(&re(&SRC, r#"<video[^>]+src="([^"]+)""#).captures(b)?[1]);
            let page = re(&HREF, r#"<a class="tgme_widget_message_video_player[^>]+href="([^"]+)""#).captures(b)?[1].to_string();
            let id = page.split('?').next()?.rsplit('/').next()?.to_string();
            Some(Clip {
                id,
                url,
                duration: re(&DUR, r#"<time[^>]+duration[^>]*>([\d:]+)</time>"#).captures(b).and_then(|c| parse_duration(&c[1])),
                thumb: re(&THUMB, r#"tgme_widget_message_video_thumb"[^>]+background-image:url\('([^']+)'\)"#).captures(b).map(|c| c[1].to_string()),
            })
        })
        .collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (ch, id) = post(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(&format!("https://t.me/{ch}/{id}?embed=1&mode=tme"), &[]).await?;
    if html.contains("tgme_widget_message_error") {
        return Err(ExtractError::unavailable("Telegram: post not found, or the channel is private"));
    }
    static TEXT: OnceLock<Regex> = OnceLock::new();
    static AUTHOR: OnceLock<Regex> = OnceLock::new();
    static TIME: OnceLock<Regex> = OnceLock::new();
    let text = re(&TEXT, r#"(?s)<div class="tgme_widget_message_text[^"]*"[^>]*>(.*?)</div>"#).captures(&html).map(|c| strip_tags(&c[1]));
    let channel = re(&AUTHOR, r#"(?s)class="tgme_widget_message_owner_name"[^>]*>(?:<span[^>]*>)?(.*?)</"#).captures(&html).map(|c| strip_tags(&c[1]));
    let ts = re(&TIME, r#"<time[^>]*datetime="([^"]+)""#).captures(&html).and_then(|c| unix_from_iso(&c[1]));
    let all = clips(&html);
    if all.is_empty() {
        return Err(ExtractError::unavailable("this Telegram post has no video (or it is too large for the web preview)"));
    }
    let single = url.contains("?single") || url.contains("&single");
    let make = |c: &Clip| Media {
        id: c.id.clone(),
        title: text.as_deref().and_then(|t| title_from_text(t, 80)).unwrap_or_else(|| format!("{ch} {}", c.id)),
        extractor: "telegram".into(),
        webpage_url: format!("https://t.me/{ch}/{}", c.id),
        description: text.clone(),
        channel: channel.clone(),
        channel_id: Some(ch.clone()),
        uploader: channel.clone(),
        duration: c.duration,
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: c.thumb.clone(),
        formats: vec![Format::http("http", &c.url, "mp4")],
        ..Default::default()
    };
    if all.len() == 1 || single || query_param(url, "single").is_some() {
        let c = all.iter().find(|c| c.id == id).unwrap_or(&all[0]);
        return Ok(Extracted::Video(make(c)));
    }
    Ok(Extracted::Playlist(Playlist {
        id: format!("{ch}-{id}"),
        title: channel.clone().map(|c| format!("{c} {id}")).unwrap_or_else(|| format!("{ch} {id}")),
        extractor: "telegram".into(),
        webpage_url: url.to_string(),
        uploader: channel.clone(),
        entries: all
            .iter()
            .map(|c| Entry { url: format!("https://t.me/{ch}/{}?single", c.id), id: Some(c.id.clone()), title: None, duration: c.duration, uploader: channel.clone() })
            .collect(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn posts_and_widget() {
        assert_eq!(post("https://t.me/europa_press/613"), Some(("europa_press".into(), "613".into())));
        assert_eq!(post("https://t.me/s/vorposte/29342?single"), Some(("vorposte".into(), "29342".into())));
        assert_eq!(post("https://t.me/joinchat/abc"), None);
        assert_eq!(post("https://t.me/durov"), None);
        let html = r#"<a class="tgme_widget_message_video_player js-message_video_player" href="https://t.me/ch/5?single"><i class="tgme_widget_message_video_thumb" style="background-image:url('https://cdn/t.jpg')"></i>
            <video src="https://cdn4.telesco.pe/file/v.mp4?token=a&amp;b=1" class="tgme_widget_message_video"></video><time class="message_video_duration js-message_video_duration">1:05</time>"#;
        let c = clips(html);
        assert_eq!(c.len(), 1);
        assert_eq!((c[0].id.as_str(), c[0].url.as_str(), c[0].duration), ("5", "https://cdn4.telesco.pe/file/v.mp4?token=a&b=1", Some(65.0)));
        assert_eq!(c[0].thumb.as_deref(), Some("https://cdn/t.jpg"));
    }
}
