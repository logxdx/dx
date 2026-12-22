//! XVideos (`xvideos.com/video<id>/<slug>`, `/video.<id>/<slug>`, the language subdomains, `xvideos2.com`,
//! `xvideos.es`, `embedframe/<id>` and the old `xv-player.swf?id_video=` embeds) and its Quickies (`<profile>#quickies/
//! a/<id>`), as yt-dlp's XVideos extractors: the page's `setVideoUrlLow/High/HLS(...)` player calls hold the files.

use super::common::{fetch, media, rx, search, unescape};
use crate::extract::util::{meta, parse_duration, query_param};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};

fn safe_id(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit() || b.is_ascii_lowercase())
}

/// The video id in `url`, and the host to ask for it.
fn video_id(url: &str) -> Option<(String, String)> {
    let c = rx(r"^https?://((?:[^/?#]+\.)?xvideos2?\.com|(?:www\.)?xvideos\.es)/video\.?([0-9a-z]+)").captures(url);
    if let Some(c) = c {
        return Some((c[2].to_string(), c[1].to_string()));
    }
    if let Some(c) = rx(r"^https?://(?:www|flashservice)\.xvideos\.com/embedframe/([0-9a-z]+)").captures(url) {
        return Some((c[1].to_string(), "www.xvideos.com".into()));
    }
    if rx(r"^https?://static-hw\.xvideos\.com/swf/xv-player\.swf\?").is_match(url) {
        let id = query_param(url, "id_video").filter(|i| safe_id(i))?;
        return Some((id, "www.xvideos.com".into()));
    }
    None
}

/// A Quickies link: the profile's host and the clip's id.
fn quickie(url: &str) -> Option<(String, String)> {
    let c = rx(r"^https?://((?:[^/?#]+\.)?xvideos2?\.com)/(?:profiles/|amateur-channels/)?[^/?#]+#quickies/a/(\w+)").captures(url)?;
    Some((c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some() || quickie(url).is_some()
}

fn page_url(host: &str, id: &str) -> String {
    let dot = if id.bytes().all(|b| b.is_ascii_digit()) { "" } else { "." };
    format!("https://{host}/video{dot}{id}/_")
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (id, host) = match quickie(url) {
        Some(q) => (q.1, q.0),
        None => video_id(url).ok_or_else(|| ExtractError::unsupported(url))?,
    };
    // The embed and swf shapes have no player calls of their own; the watch page does.
    let (final_url, page) = fetch(http, "XVideos", &page_url(&host, &id), &[]).await?;
    if let Some(msg) = search(&page, &[r#"(?s)<h1 class="inlineError">(.+?)</h1>"#]) {
        return Err(ExtractError::unavailable(format!("XVideos said: {}", super::common::clean_html(&msg))));
    }
    let title = search(&page, &[r"(?s)<title>(.+?)\s+-\s+XVID", r#"setVideoTitle\s*\(\s*'((?:[^'\\]|\\.)+)'"#, r#"setVideoTitle\s*\(\s*"((?:[^"\\]|\\.)+)""#])
        .map(|t| unescape(&t))
        .or_else(|| meta(&page, &["og:title"]))
        .ok_or_else(|| ExtractError::parse("XVideos: no title"))?;

    let mut formats = Vec::new();
    if let Some(flv) = search(&page, &[r"flv_url=(.+?)&"]) {
        let u = url::form_urlencoded::parse(format!("u={flv}").as_bytes()).next().map(|(_, v)| v.into_owned()).unwrap_or(flv);
        if u.starts_with("http") {
            formats.push(Format::http("flv", &u, "flv"));
        }
    }
    for c in rx(r#"setVideo([^(]+)\((["'])(http.+?)["']\)"#).captures_iter(&page) {
        let kind = c[1].to_ascii_lowercase();
        let u = &c[3];
        match kind.as_str() {
            "hls" => formats.push(Format::hls("hls", u)),
            "urllow" | "urlhigh" => {
                let ext = crate::extract::util::url_ext(u).unwrap_or_else(|| "mp4".into());
                let mut f = Format::http(&format!("{ext}-{}", &kind[3..]), u, &ext);
                f.height = super::common::height_of(u);
                f.preference = Some(if kind == "urllow" { -2 } else { 0 });
                formats.push(f);
            }
            _ => {}
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("XVideos: the page has no video files"));
    }
    let mut m = media("xvideos", &id, &title, &final_url);
    m.duration = meta(&page, &["og:duration"])
        .and_then(|d| d.parse::<f64>().ok())
        .or_else(|| search(&page, &[r#"(?s)<span[^>]+class=["']duration["'][^>]*>.*?(\d[^<]+)"#]).and_then(|d| parse_duration(&d)));
    m.thumbnail = search(&page, &[r#"setThumbUrl169\(\s*["']([^"']+)"#, r#"setThumbUrl\(\s*["']([^"']+)"#]);
    m.formats = formats;
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        for u in [
            "http://xvideos.com/video.ucuvbkfda4e/a_beautiful_red-haired_stranger",
            "https://www.xvideos.com/video65982001/what_s_her_name",
            "https://flashservice.xvideos.com/embedframe/4588838",
            "https://www.xvideos.com/embedframe/ucuvbkfda4e",
            "http://static-hw.xvideos.com/swf/xv-player.swf?id_video=4588838",
            "https://www.xvideos.es/video4588838/biker_takes_his_girl",
            "https://fr.xvideos.com/video4588838/biker_takes_his_girl",
            "https://xvideos.es/video.ucuvbkfda4e/a_beautiful",
            "https://www.xvideos.com/lili_love#quickies/a/ipdtikh1a4c",
            "https://www.xvideos.com/profiles/lili_love#quickies/a/ipphaob6fd1",
            "https://www.xvideos.com/amateur-channels/wifeluna#quickies/a/47258683",
        ] {
            assert!(matches(u), "{u}");
        }
        assert!(!matches("https://www.xvideos.com/lili_love"));
        assert!(!matches("https://www.xvideos.com/tags/foo"));
        assert_eq!(video_id("https://de.xvideos.com/video4588838/x").unwrap(), ("4588838".into(), "de.xvideos.com".into()));
        assert_eq!(quickie("https://www.xvideos.com/amateur-channels/wifeluna#quickies/a/47258683").unwrap().1, "47258683");
        assert_eq!(page_url("www.xvideos.com", "47258683"), "https://www.xvideos.com/video47258683/_");
        assert_eq!(page_url("www.xvideos.com", "ipdtikh1a4c"), "https://www.xvideos.com/video.ipdtikh1a4c/_");
    }
}
