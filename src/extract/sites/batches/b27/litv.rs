//! LiTV (`litv.tv/<type>/watch/<content id>`, old `litv.tv/vod/<type>/content.do?content_id=<id>`): the page's
//! Next.js data gives the program and its series tree; the site's `get-urls` API (with the `PUID` cookie from
//! `--cookies`, else a fresh device id) gives the HLS link. Like yt-dlp, an episode of a series yields the whole
//! series as a playlist; each entry carries `#dx-item=<id>` so it opens as the single episode. Taiwan only.

use super::common::{cap, cookie, next_data, rand_u64};
use crate::extract::util::jstr;
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::{json, Value};

fn content_id(url: &str) -> Option<String> {
    cap(r"^https?://(?:www\.)?litv\.tv/(?:[^/?#]+/watch/|vod/[^/?#]+/content\.do\?content_id=)([\w-]+)", url, "")
}

pub fn matches(url: &str) -> bool {
    content_id(url).is_some()
}

fn uuid4() -> String {
    let (a, b) = (rand_u64(), rand_u64());
    let h = format!("{a:016x}{b:016x}");
    format!("{}-{}-4{}-{:x}{}-{}", &h[0..8], &h[8..12], &h[13..16], 8 + (b >> 62), &h[17..20], &h[20..32])
}

/// The series' episodes as entries (`https://www.litv.tv/<type>/watch/<id>#dx-item=<id>`).
fn episodes(tree: &Value, content_type: &str) -> Vec<Entry> {
    let mut out = Vec::new();
    for s in tree["seasons"].as_array().into_iter().flatten() {
        for e in s["episodes"].as_array().into_iter().flatten() {
            let Some(id) = jstr(e, &["content_id"]) else { continue };
            out.push(Entry {
                url: format!("https://www.litv.tv/{content_type}/watch/{id}#dx-item={id}"),
                title: jstr(e, &["secondary_mark"]).filter(|t| !t.is_empty()),
                id: Some(id),
                ..Default::default()
            });
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = content_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let single = url.contains("#dx-item=");
    let page = url.split('#').next().unwrap_or(url);
    let (_, html) = http.get_text(page, &[]).await?;
    let data = next_data(&html).ok_or_else(|| ExtractError::parse("LiTV: no page data"))?;
    let props = &data["props"]["pageProps"];
    let info = &props["programInformation"];
    if !info.is_object() {
        return Err(ExtractError::unavailable("LiTV: this program does not exist"));
    }
    let content_type = jstr(info, &["content_type"]).unwrap_or_else(|| "vod".into());
    let tree = &props["seriesTree"];
    if !single && jstr(info, &["series_id"]).is_some() && tree.is_object() {
        let entries = episodes(tree, &content_type);
        if !entries.is_empty() {
            return Ok(Extracted::Playlist(Playlist {
                id: jstr(tree, &["content_id"]).unwrap_or_else(|| id.clone()),
                title: jstr(tree, &["title"]).unwrap_or_else(|| id.clone()),
                extractor: "LiTV".into(),
                webpage_url: page.to_string(),
                entries,
                ..Default::default()
            }));
        }
    }
    let (asset, media_type) = match jstr(info, &["assets", "0", "asset_id"]) {
        Some(a) => (a, "vod".to_string()),
        None => (jstr(info, &["content_id"]).unwrap_or_else(|| id.clone()), content_type.clone()),
    };
    let puid = cookie(http, "https://www.litv.tv/", "PUID").unwrap_or_else(uuid4);
    let body = json!({"AssetId": asset, "MediaType": media_type, "puid": puid});
    let v = http.post_json("https://www.litv.tv/api/get-urls", &body, &[("Accept", "application/json, text/plain, */*")]).await?;
    if let Some(err) = v["error"].as_object() {
        let msg = err.get("message").and_then(|m| m.as_str()).unwrap_or_default();
        if msg.contains("OutsideRegionError") {
            return Err(ExtractError::new("GEO_BLOCKED", "LiTV: this video is available in Taiwan only"));
        }
        return Err(ExtractError::unavailable(format!("LiTV said: {}", if msg.is_empty() { "unexpected error" } else { msg })));
    }
    let hls = jstr(&v, &["result", "AssetURLs", "0"]).ok_or_else(|| ExtractError::parse("LiTV: no stream link in the answer"))?;
    let title = [jstr(info, &["title"]), jstr(info, &["secondary_mark"])].into_iter().flatten().collect::<String>();
    let live = media_type != "vod";
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: if title.is_empty() { id.clone() } else { title },
        extractor: "LiTV".into(),
        webpage_url: page.to_string(),
        description: jstr(info, &["description"]).filter(|d| !d.is_empty()),
        thumbnail: jstr(info, &["picture"]).map(|p| if p.starts_with("http") { p } else { format!("https://p-cdnstatic.svc.litv.tv/{p}") }),
        is_live: live.then_some(true),
        // LiTV's segments break with compressed transfers.
        formats: vec![Format::hls("hls", &hls).header("Accept-Encoding", "identity")],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids() {
        assert_eq!(content_id("https://www.litv.tv/drama/watch/VOD00041610").as_deref(), Some("VOD00041610"));
        assert_eq!(content_id("https://www.litv.tv/vod/drama/content.do?content_id=VOD00041610").as_deref(), Some("VOD00041610"));
        assert_eq!(content_id("https://www.litv.tv/channel/watch/4gtv-4gtv009").as_deref(), Some("4gtv-4gtv009"));
        assert_eq!(content_id("https://www.litv.tv/drama/watch/VOD00041610#dx-item=VOD00041610").as_deref(), Some("VOD00041610"));
        assert!(!matches("https://www.litv.tv/drama"));
        let u = uuid4();
        assert_eq!(u.len(), 36);
        assert_eq!(&u[14..15], "4");
    }

    #[test]
    fn tree() {
        let t = json!({"seasons": [{"episodes": [{"content_id": "VOD1", "secondary_mark": "第1集"}, {"content_id": "VOD2"}]}]});
        let e = episodes(&t, "drama");
        assert_eq!(e.len(), 2);
        assert_eq!(e[0].url, "https://www.litv.tv/drama/watch/VOD1#dx-item=VOD1");
        assert_eq!(e[0].title.as_deref(), Some("第1集"));
    }
}
