//! WeVidi (yt-dlp's WeVidi, `wevidi.net/watch/<11-character id>`): the watch page starts its player with
//! `WVPlayer({...})`, whose source path and resolution list give the MP4 links
//! (`wevidi.net/videoplayback/<vid>/<uid>/<name>/<n>`, as the site's player script builds them). WeVidi has shut down:
//! its pages now redirect away, answered VIDEO_UNAVAILABLE.

use super::common::{clean_html, element_by_class, page, re};
use super::js::js_to_json;
use crate::extract::util::{host, jnum, jstr, meta};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

const SITE: &str = "WeVidi";

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    Some(re(&RE, r"^https?://(?:www\.)?wevidi\.net/watch/([\w-]{11})").captures(url)?[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// The object passed to `WVPlayer(`, as JSON (the page writes `||` where the object closes).
fn player_props(html: &str) -> Option<Value> {
    let at = html.find("WVPlayer(")? + "WVPlayer(".len();
    let rest = html[at..].replace("||", "}");
    let c: Vec<char> = rest.chars().collect();
    let start = c.iter().position(|ch| *ch == '{')?;
    let mut depth = 0;
    let mut quote: Option<char> = None;
    for (i, ch) in c.iter().enumerate().skip(start) {
        match (quote, ch) {
            (Some(q), x) if *x == q && c.get(i.wrapping_sub(1)) != Some(&'\\') => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(*ch),
            (None, '{') => depth += 1,
            (None, '}') => {
                depth -= 1;
                if depth == 0 {
                    let obj: String = c[start..=i].iter().collect();
                    return serde_json::from_str(&js_to_json(&obj)).ok();
                }
            }
            _ => {}
        }
    }
    None
}

fn formats(props: &Value) -> Vec<Format> {
    let (Some(vid), Some(uid), Some(name)) = (jstr(props, &["srcVID"]), jstr(props, &["srcUID"]), jstr(props, &["srcNAME"])) else {
        return Vec::new();
    };
    let heights = [(1, 144), (2, 240), (3, 360), (4, 480), (5, 720), (6, 1080)];
    props["resolutions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r.as_i64().filter(|r| *r > 0))
        .map(|res| {
            // The player's file index: ceil(res / 2) - 1.
            let id = ((res + 1) / 2 - 1).to_string();
            let mut f = Format::http(&id, &format!("https://www.wevidi.net/videoplayback/{vid}/{uid}/{name}/{id}"), "mp4");
            f.height = heights.iter().find(|(k, _)| *k == res).map(|(_, h)| *h);
            f.vcodec = Some("avc1.42E01E".into());
            f.acodec = Some("mp4a.40.2".into());
            f
        })
        .collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, html) = page(http, url, SITE).await?;
    if host(&final_url) != "wevidi.net" {
        return Err(ExtractError::unavailable(format!("{SITE}: the site has shut down (its pages redirect to {})", host(&final_url))));
    }
    let props = player_props(&html).ok_or_else(|| ExtractError::unavailable(format!("{SITE}: no player on this page")))?;
    let formats = formats(&props);
    if formats.is_empty() {
        return Err(ExtractError::unavailable(format!("{SITE}: no playable file")));
    }
    let text = |class: &str| element_by_class(&html, class).map(|h| clean_html(&h)).filter(|t| !t.is_empty());
    Ok(Extracted::Video(Media {
        title: text("video_title").unwrap_or_else(|| id.clone()),
        id,
        extractor: "WeVidi".into(),
        webpage_url: url.to_string(),
        description: text("descr_long"),
        uploader: text("username"),
        thumbnail: meta(&html, &["og:image"]),
        duration: jnum(&props, &["duration"]),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_player() {
        assert_eq!(video_id("https://wevidi.net/watch/2th7UO5F4KV").as_deref(), Some("2th7UO5F4KV"));
        assert_eq!(video_id("https://wevidi.net/watch/wJnRqDHNe_u").as_deref(), Some("wJnRqDHNe_u"));
        assert!(!matches("https://wevidi.net/watch/short"));
        let html = r#"<script>var p = new WVPlayer({srcVID: 'v1', srcUID: "u2", srcNAME: 'n3', duration: '932.098', resolutions: [1, 3, 5, 0],||);</script>"#;
        let props = player_props(html).unwrap();
        assert_eq!(props["srcVID"], "v1");
        let f = formats(&props);
        assert_eq!(f.iter().map(|f| (f.format_id.as_str(), f.height)).collect::<Vec<_>>(), [("0", Some(144)), ("1", Some(360)), ("2", Some(720))]);
        assert_eq!(f[2].url, "https://www.wevidi.net/videoplayback/v1/u2/n3/2");
        assert_eq!(jnum(&props, &["duration"]), Some(932.098));
    }
}
