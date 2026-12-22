//! Xiaohongshu (小红书, RedNote) video notes (`xiaohongshu.com/explore/<id>`, `/discovery/item/<id>`, and the same
//! paths on `rednote.com`): the streams of the page's `__INITIAL_STATE__` (master and backup links per quality) and
//! the original upload when the CDN serves it.

use super::common::{cap, js_after};
use crate::extract::util::{jnum, jstr, ju64, meta};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};

pub fn matches(url: &str) -> bool {
    note_id(url).is_some()
}

fn note_id(url: &str) -> Option<String> {
    cap(r"^https?://(?:www\.)?(?:xiaohongshu|rednote)\.com/(?:explore|discovery/item)/([\da-f]+)", url, "")
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = note_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, page) = http.get_text(url, &[]).await?;
    if final_url.contains("/404") || final_url.contains("/website-login") {
        return Err(ExtractError::login(
            "Xiaohongshu refused this note to a signed-out client (it needs a fresh link with its xsec_token, or --cookies from a signed-in browser)",
        ));
    }
    let state = js_after(&page, r"window\.__INITIAL_STATE__\s*=").ok_or_else(|| ExtractError::parse("Xiaohongshu: no page state"))?;
    let note = &state["note"]["noteDetailMap"][&id]["note"];
    if note.as_object().is_none_or(|o| o.is_empty()) {
        return Err(ExtractError::unavailable("Xiaohongshu: note not found, removed, or not viewable signed out"));
    }
    let mut formats = Vec::new();
    for codec in note["video"]["media"]["stream"].as_object().into_iter().flat_map(|m| m.values()) {
        for (n, s) in codec.as_array().into_iter().flatten().enumerate() {
            let mut urls: Vec<String> = jstr(s, &["masterUrl"]).into_iter().collect();
            urls.extend(s["backupUrls"].as_array().into_iter().flatten().filter_map(|u| u.as_str().map(str::to_string)));
            let quality = jstr(s, &["qualityType"]).unwrap_or_else(|| n.to_string());
            for (i, u) in urls.iter().filter(|u| u.starts_with("http")).enumerate() {
                let vc = jstr(s, &["videoCodec"]).unwrap_or_default();
                let mut f = Format::http(&format!("{vc}-{quality}-{i}"), u, "mp4");
                f.fps = jnum(s, &["fps"]);
                f.width = ju64(s, &["width"]).map(|v| v as u32);
                f.height = ju64(s, &["height"]).map(|v| v as u32);
                f.vcodec = jstr(s, &["videoCodec"]);
                f.acodec = jstr(s, &["audioCodec"]);
                f.abr = jnum(s, &["audioBitrate"]).map(|b| b / 1000.0);
                f.tbr = jnum(s, &["avgBitrate"]).map(|b| b / 1000.0);
                f.filesize = ju64(s, &["size"]);
                f.format_note = Some(quality.clone());
                f.preference = Some(if i == 0 { 0 } else { -1 });
                formats.push(f);
            }
        }
    }
    let duration = note["video"]["media"]["stream"]
        .as_object()
        .and_then(|m| m.values().find_map(|c| c.as_array()?.iter().find_map(|s| jnum(s, &["duration"]))))
        .map(|d| d / 1000.0)
        .or_else(|| jnum(note, &["video", "capa", "duration"]));
    if let Some(key) = jstr(note, &["video", "consumer", "originVideoKey"]) {
        // The original upload; the CDN answers 404 when it doesn't keep it, so check before offering it.
        let u = format!("https://sns-video-bd.xhscdn.com/{key}");
        if let Ok((fin, ct, size)) = http.probe(&u, &[]).await {
            let mut f = Format::http("direct", &fin, ct.as_deref().and_then(crate::extract::util::mime_ext).unwrap_or("mp4"));
            f.filesize = size;
            f.preference = Some(1);
            formats.push(f);
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Xiaohongshu: this note has no video"));
    }
    let thumbnails = note["imageList"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|im| {
            ["urlDefault", "urlPre"].into_iter().filter_map(move |k| {
                jstr(im, &[k]).filter(|u| u.starts_with("http")).map(|url| Thumbnail {
                    url,
                    width: ju64(im, &["width"]).map(|v| v as u32),
                    height: ju64(im, &["height"]).map(|v| v as u32),
                })
            })
        })
        .collect::<Vec<_>>();
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(note, &["title"]).or_else(|| meta(&page, &["og:title"])).unwrap_or_else(|| id.clone()),
        extractor: "xiaohongshu".into(),
        webpage_url: url.to_string(),
        description: jstr(note, &["desc"]),
        uploader: jstr(note, &["user", "nickname"]),
        uploader_id: jstr(note, &["user", "userId"]),
        duration,
        thumbnail: thumbnails.first().map(|t| t.url.clone()),
        thumbnails,
        tags: note["tagList"].as_array().into_iter().flatten().filter_map(|t| jstr(t, &["name"])).collect(),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn ids() {
        assert_eq!(super::note_id("https://www.xiaohongshu.com/explore/6411cf99000000001300b6d9").as_deref(), Some("6411cf99000000001300b6d9"));
        assert_eq!(
            super::note_id("https://www.xiaohongshu.com/discovery/item/674051740000000007027a15?xsec_token=CBge=").as_deref(),
            Some("674051740000000007027a15")
        );
        assert_eq!(super::note_id("https://www.rednote.com/explore/68d69606000000000e0270cd").as_deref(), Some("68d69606000000000e0270cd"));
        assert_eq!(super::note_id("https://www.xiaohongshu.com/user/profile/5c31698d"), None);
    }

    #[test]
    fn state_with_undefined() {
        let page = r#"<script>window.__INITIAL_STATE__={"user":{"userId":undefined},"note":{"noteDetailMap":{"ab":{"note":{"title":"t"}}}}}</script>"#;
        let v = super::js_after(page, r"window\.__INITIAL_STATE__\s*=").unwrap();
        assert_eq!(v["note"]["noteDetailMap"]["ab"]["note"]["title"], "t");
        assert!(v["user"]["userId"].is_null());
    }
}
