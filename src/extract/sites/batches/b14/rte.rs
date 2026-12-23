//! RTÉ Player items (`rte.ie/player/<cc>/show/<slug>/<id>`) and RTÉ Radio player links
//! (`rte.ie/radio/utils/radioplayer/rteradioweb.html#!rii=<channel>:<id>:...`): the playlist feeds (`feeds.rasset.ie`
//! and `rte.ie/rteavgen/getplaylist`) give the metadata and the HLS stream. The RTMP and HDS (Flash) copies they also
//! list are not used.

use crate::extract::util::{host, html_unescape, jnum, jstr, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

/// (item id, is radio).
fn item(url: &str) -> Option<(String, bool)> {
    if host(url) != "rte.ie" {
        return None;
    }
    let p = path_parts(url);
    let s: Vec<&str> = p.iter().map(String::as_str).collect();
    match s.as_slice() {
        ["player", cc, "show", _, id, ..] if (2..=3).contains(&cc.len()) && id.chars().all(|c| c.is_ascii_digit()) && !id.is_empty() => {
            Some((id.to_string(), false))
        }
        ["radio", "utils", "radioplayer", "rteradioweb.html"] => {
            // `#!rii=16:10507902:2414:27-12-2015:` or `#!rii=b16_3250678_8861_06-04-2012_`.
            static RE: OnceLock<Regex> = OnceLock::new();
            let re = RE.get_or_init(|| Regex::new(r"#!rii=b?\d*(?:%3A|:|%5F|_)(\d+)").unwrap());
            re.captures(url).map(|c| (c[1].to_string(), true))
        }
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    item(url).is_some()
}

/// The HLS links of one feed answer's first show, and that show.
fn feed_show(d: &Value) -> Option<(Value, Vec<String>)> {
    let show = d["shows"].as_array()?.first()?.clone();
    let mut hls = Vec::new();
    for mg in show["media:group"].as_array().into_iter().flatten().take(1) {
        if let (Some(s), Some(u)) = (jstr(mg, &["hls_server"]), jstr(mg, &["hls_url"])) {
            hls.push(format!("{s}{u}"));
        }
    }
    Some((show, hls))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (id, radio) = item(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let endpoints = [
        format!("https://feeds.rasset.ie/rteavgen/player/playlist?type=iptv&format=json&showId={id}"),
        format!("https://www.rte.ie/rteavgen/getplaylist/?type=web&format=json&id={id}"),
    ];
    let mut info: Option<Value> = None;
    let mut formats: Vec<Format> = Vec::new();
    let mut last_err = None;
    for ep in &endpoints {
        let d = match http.get_json_status(ep, &[]).await {
            Ok((s, d)) if s < 400 => d,
            Ok((_, d)) => {
                last_err = jstr(&d, &["message"]).map(|m| ExtractError::unavailable(format!("RTÉ: {m}")));
                continue;
            }
            Err(e) => {
                last_err = Some(e);
                continue;
            }
        };
        let Some((show, hls)) = feed_show(&d) else { continue };
        info.get_or_insert(show);
        for u in hls {
            if !formats.iter().any(|f| f.url == u) {
                formats.push(Format::hls("hls", &u));
            }
        }
    }
    let Some(show) = info else {
        return Err(last_err.unwrap_or_else(|| ExtractError::unavailable("RTÉ: no such programme")));
    };
    if formats.is_empty() {
        return Err(ExtractError::unavailable("RTÉ: this programme has no HLS stream (only the old Flash copies, which dx doesn't play)"));
    }
    if radio {
        for f in &mut formats {
            f.vcodec = Some("none".into());
        }
    }
    let ts = jstr(&show, &["published"]).and_then(|p| unix_from_iso(&p));
    let thumb = jstr(&show, &["thumbnail"]);
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(&show, &["title"]).map(|t| html_unescape(&t)).unwrap_or(id),
        extractor: if radio { "rte:radio" } else { "rte" }.into(),
        webpage_url: url.to_string(),
        description: jstr(&show, &["description"]).map(|t| html_unescape(&t)),
        channel: jstr(&show, &["channel"]),
        duration: jnum(&show, &["duration"]).map(|d| d / 1000.0),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_feed() {
        assert_eq!(item("http://www.rte.ie/player/ie/show/iwitness-862/10478715/"), Some(("10478715".into(), false)));
        assert_eq!(item("http://www.rte.ie/radio/utils/radioplayer/rteradioweb.html#!rii=16:10507902:2414:27-12-2015:"), Some(("10507902".into(), true)));
        assert_eq!(item("http://rte.ie/radio/utils/radioplayer/rteradioweb.html#!rii=b16_3250678_8861_06-04-2012_"), Some(("3250678".into(), true)));
        assert_eq!(item("https://www.rte.ie/player/"), None);
        let d = json!({"shows":[{"title":"iWitness","duration":60046,"media:group":[{"hls_server":"https://cdn.rasset.ie/hls-vod","hls_url":"/2015/x/manifest.m3u8","url":"rtmpe://x/y/mp4:z"}]}]});
        let (show, hls) = feed_show(&d).unwrap();
        assert_eq!(jstr(&show, &["title"]).as_deref(), Some("iWitness"));
        assert_eq!(hls, vec!["https://cdn.rasset.ie/hls-vod/2015/x/manifest.m3u8".to_string()]);
    }
}
