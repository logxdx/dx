//! Stripchat live rooms (`stripchat.com/<model>`), as yt-dlp's Stripchat extractor: the page's
//! `__PRELOADED_STATE__` says whether the model is live and names the HLS hosts, whose
//! `edge-hls.<host>/hls/<id>/master/<id>_auto.m3u8` is the stream. An offline room answers `NOT_LIVE`.
//!
//! The site's player now asks for its media playlists with a MOUFLON key and decodes the segment names they list;
//! a client that doesn't is redirected to an advert clip instead. dx checks for that and says so rather than
//! recording the advert.

use super::common::{fetch, media, rx};
use crate::extract::util::{json_after_re, jstr, meta};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};
use serde_json::Value;

const RESERVED: &[&str] = &[
    "girls", "couples", "men", "trans", "api", "favorites", "login", "signup", "settings", "privacy", "terms",
    "tags", "search", "studios", "affiliates", "support", "dmca", "2257", "blog", "new", "recommended", "messenger",
];

fn model(url: &str) -> Option<String> {
    let c = rx(r"^https?://stripchat\.com/([^/?#]+)").captures(url)?;
    let id = c[1].to_string();
    (!RESERVED.contains(&id.to_ascii_lowercase().as_str())).then_some(id)
}

pub fn matches(url: &str) -> bool {
    model(url).is_some()
}

/// The HLS hosts the page's config names, most specific first.
fn hosts(state: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |v: &Value| {
        if let Some(h) = v.as_str().filter(|h| !h.is_empty()) {
            if !out.iter().any(|x| x == h) {
                out.push(h.to_string());
            }
        }
    };
    for base in [&state["config"]["data"], &state["configV3"]["static"]] {
        for f in ["features", "featuresV2", "featureSettings"] {
            for d in base[f]["hlsFallback"]["fallbackDomains"].as_array().into_iter().flatten() {
                push(d);
            }
        }
        push(&base["hlsStreamHost"]);
    }
    push(&state["configV3"]["initialCommon"]["hlsStreamHost"]);
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = model(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let page_url = format!("https://stripchat.com/{id}");
    // The site answers 406 to a request that doesn't ask for HTML.
    let (_, page) = fetch(http, "Stripchat", &page_url, &[("Accept", "text/html,application/xhtml+xml")]).await?;
    let state = json_after_re(&page, &rx(r"<script\b[^>]*>\s*window\.__PRELOADED_STATE__\s*=\s*"))
        .ok_or_else(|| ExtractError::parse("Stripchat: no page state"))?;
    let cam = &state["viewCam"];
    let status = jstr(cam, &["model", "status"]).unwrap_or_default();
    let show_running = cam["show"].is_object() && cam["show"]["endedAt"].is_null() && cam["show"]["mode"].as_str().is_some_and(|m| m != "public");
    if matches!(status.as_str(), "private" | "p2p" | "virtualPrivate" | "groupShow") || (status.is_empty() && show_running) {
        return Err(ExtractError::unavailable(format!("Stripchat: {id} is in a private show")));
    }
    if cam["model"]["isLive"] != true {
        return Err(ExtractError::new("NOT_LIVE", format!("Stripchat: {id} is not live now")));
    }
    let model_id = cam["model"]["id"]
        .as_u64()
        .map(|n| n.to_string())
        .or_else(|| jstr(cam, &["model", "id"]))
        .ok_or_else(|| ExtractError::parse("Stripchat: no model id"))?;
    let mut master = None;
    for host in hosts(&state) {
        let u = format!("https://edge-hls.{host}/hls/{model_id}/master/{model_id}_auto.m3u8");
        if let Ok((_, body)) = http.get_text(&u, &[]).await {
            if body.starts_with("#EXTM3U") {
                master = Some((u, body));
                break;
            }
        }
    }
    let (master_url, body) = master.ok_or_else(|| ExtractError::unavailable("Stripchat: unable to find the stream host"))?;
    // A media playlist asked for without the player's key is an advert in place of the stream.
    if let Some(variant) = body.lines().map(str::trim).find(|l| l.starts_with("http")) {
        if let Ok((final_url, media_pl)) = http.get_text(variant, &[]).await {
            if final_url.contains("/cpa/") || media_pl.contains("#EXT-X-MOUFLON-ADVERT") {
                return Err(ExtractError::new(
                    "EXTRACT_FAILED",
                    "Stripchat: the stream is served only to its own player (MOUFLON-coded segment names); other clients get an advert, which dx doesn't record",
                ));
            }
        }
    }
    let mut m = media("stripchat", &id, &id, &page_url);
    m.uploader = Some(id.clone());
    m.description = meta(&page, &["og:description", "description"]);
    m.is_live = Some(true);
    m.formats = vec![Format::hls("hls", &master_url)];
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn models() {
        assert_eq!(model("https://stripchat.com/Joselin_Flower").as_deref(), Some("Joselin_Flower"));
        assert_eq!(model("https://stripchat.com/Rakhijaan@xh").as_deref(), Some("Rakhijaan@xh"));
        assert!(model("https://stripchat.com/girls").is_none());
        assert!(model("https://stripchat.com/").is_none());
    }

    #[test]
    fn host_list() {
        let s: Value = serde_json::json!({
            "configV3": {"static": {"featureSettings": {"hlsFallback": {"fallbackDomains": ["doppiocdn.media"]}}},
                         "initialCommon": {"hlsStreamHost": "doppiocdn.org"}}
        });
        assert_eq!(hosts(&s), vec!["doppiocdn.media".to_string(), "doppiocdn.org".to_string()]);
    }
}
