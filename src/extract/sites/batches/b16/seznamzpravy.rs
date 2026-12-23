//! Seznam Zprávy: the video player (`seznamzpravy.cz/iframe/player?...&src=<SDN link>`), whose SDN link's `spl2` JSON
//! lists MP4 files and HLS/DASH playlists, and articles (`seznamzpravy.cz/clanek/<slug>-<id>`,
//! `seznam.cz/zpravy/clanek/...`), whose videos (the caption video, figures and video galleries) come from the site's
//! document API as player links. Articles no longer carry the player iframes yt-dlp looked for.

use crate::extract::util::{enc, jnum, jstr, query_param, split_codecs, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

fn is_player(url: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^https?://(?:www\.)?seznamzpravy\.cz/iframe/player\?.*\bsrc=").unwrap()).is_match(url)
}

fn article_id(url: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^https?://(?:www\.)?(?:seznam\.cz/zpravy|seznamzpravy\.cz)/clanek/[^/?#&]+-(\d+)").unwrap());
    re.captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    is_player(url) || article_id(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if is_player(url) {
        return player(http, url).await;
    }
    let id = article_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    article(http, url, &id).await
}

/// The last path segment of the SDN link (its raw id).
fn raw_id(src: &str) -> String {
    url::Url::parse(src)
        .ok()
        .and_then(|u| u.path().rsplit('/').next().map(str::to_string))
        .unwrap_or_default()
}

fn sdn_formats(sdn_url: &str, data: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    if let Some(mp4) = data["data"]["mp4"].as_object() {
        for (id, f) in mp4 {
            let Some(rel) = jstr(f, &["url"]) else { continue };
            let mut fm = Format::http(&format!("http-{id}"), &url_join(sdn_url, &rel), "mp4");
            if let Some([w, h]) = f["resolution"].as_array().map(Vec::as_slice) {
                fm.width = w.as_u64().map(|x| x as u32);
                fm.height = h.as_u64().map(|x| x as u32);
            }
            fm.tbr = jnum(f, &["bandwidth"]).map(|b| b / 1000.0);
            if let Some(c) = jstr(f, &["codec"]) {
                let (v, a) = split_codecs(&c);
                fm.vcodec = v;
                fm.acodec = a;
            }
            out.push(fm);
        }
    }
    // DASH here is MPEG-TS in DASH, which the HLS playlist carries just as well.
    if let Some(rel) = jstr(data, &["pls", "hls", "url"]) {
        out.push(Format::hls("hls", &url_join(sdn_url, &rel)));
    }
    out
}

/// The formats behind one SDN link (`<src>spl2,2,VOD`, following its `Location` once).
async fn formats_for(http: &Http, src: &str) -> Result<Vec<Format>> {
    let mut sdn = format!("{src}spl2,2,VOD");
    let mut data = http.get_json(&sdn, &[]).await?;
    if let Some(loc) = jstr(&data, &["Location"]) {
        sdn = url_join(&sdn, &loc);
        data = http.get_json(&sdn, &[]).await?;
    }
    let f = sdn_formats(&sdn, &data);
    if f.is_empty() {
        return Err(ExtractError::unavailable("Seznam Zprávy: the video has no streams (it may have expired)"));
    }
    Ok(f)
}

async fn player(http: &Http, url: &str) -> Result<Extracted> {
    let src = query_param(url, "src").ok_or_else(|| ExtractError::unsupported(url))?;
    let id = query_param(url, "contentId").filter(|s| !s.is_empty()).unwrap_or_else(|| raw_id(&src));
    let formats = formats_for(http, &src).await?;
    let poster = query_param(url, "poster").map(|p| if p.starts_with("//") { format!("https:{p}") } else { p });
    Ok(Extracted::Video(Media {
        title: query_param(url, "title").unwrap_or_else(|| id.clone()),
        id,
        extractor: "SeznamZpravy".into(),
        webpage_url: url.to_string(),
        duration: query_param(url, "duration").and_then(|d| d.parse().ok()),
        thumbnail: poster,
        channel: query_param(url, "series").filter(|s| !s.is_empty()),
        formats,
        ..Default::default()
    }))
}

/// The article's videos: (uid, title, SDN link, duration).
fn article_videos(doc: &Value) -> Vec<(String, String, String, Option<f64>)> {
    let mut media: Vec<&Value> = vec![&doc["caption"]];
    for c in doc["content"].as_array().into_iter().flatten() {
        let p = &c["properties"];
        media.push(&p["media"]);
        for m in p["videoGallery"]["mediaList"].as_array().into_iter().flatten() {
            media.push(&m["media"]);
        }
    }
    let mut seen = std::collections::HashSet::new();
    media
        .into_iter()
        .filter_map(|m| {
            // Recorded live streams (`_cls: Live`) keep their SDN link in `liveStreamUrl`.
            let sdn = jstr(m, &["video", "sdn"]).or_else(|| jstr(m, &["liveStreamUrl"]))?;
            let uid = jnum(m, &["uid"]).map(|u| (u as u64).to_string()).unwrap_or_else(|| raw_id(&sdn));
            if !seen.insert(uid.clone()) {
                return None;
            }
            let dur = jnum(m, &["video", "videoInfo", "durationS"]);
            Some((uid, jstr(m, &["title"]).unwrap_or_default(), sdn, dur))
        })
        .collect()
}

fn player_link(uid: &str, title: &str, sdn: &str, dur: Option<f64>) -> String {
    let mut u = format!("https://www.seznamzpravy.cz/iframe/player?src={}&title={}&contentId={uid}", enc(sdn), enc(title));
    if let Some(d) = dur {
        u.push_str(&format!("&duration={}", d as u64));
    }
    u
}

async fn article(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let api = format!(
        "https://api-web.seznamzpravy.cz/v1/documents/{id}?embedded={}",
        enc("caption,content.properties.media.sources,content.properties.videoGallery.mediaList.media.sources")
    );
    let doc = http.get_json(&api, &[("Referer", url)]).await?;
    let videos = article_videos(&doc);
    if videos.is_empty() {
        return Err(ExtractError::unavailable("Seznam Zprávy: no video in this article"));
    }
    Ok(Extracted::Playlist(Playlist {
        id: id.to_string(),
        title: jstr(&doc, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "SeznamZpravyArticle".into(),
        webpage_url: url.to_string(),
        uploader: None,
        entries: videos
            .into_iter()
            .map(|(uid, title, sdn, dur)| Entry {
                url: player_link(&uid, &title, &sdn, dur),
                id: Some(uid),
                title: Some(title),
                duration: dur,
                uploader: None,
            })
            .collect(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert!(is_player("https://www.seznamzpravy.cz/iframe/player?duration=241&serviceSlug=zpravy&src=https%3A%2F%2Fv39-a.sdn.szn.cz%2Fv_39%2Fvmd%2F5999c902ea707c67d8e267a9%3Ffl%3Dmdk%2C432f65a0%7C&itemType=video"));
        assert!(!is_player("https://www.seznamzpravy.cz/iframe/player?duration=241"));
        assert_eq!(
            article_id("https://www.seznamzpravy.cz/clanek/jejich-svet-na-nas-utoci-je-lepsi-branit-se-na-jejich-pisecku-rika-reziser-a-major-v-zaloze-marhoul-35990").as_deref(),
            Some("35990")
        );
        assert_eq!(article_id("https://www.seznam.cz/zpravy/clanek/znovu-do-vlady-s-ano-pavel-belobradek-ve-volebnim-specialu-seznamu-38489").as_deref(), Some("38489"));
        assert!(!matches("https://www.seznamzpravy.cz/sekce/domaci"));
        assert_eq!(raw_id("https://v39-a.sdn.szn.cz/v_39/vmd/5999c902ea707c67d8e267a9?fl=mdk,432f65a0|"), "5999c902ea707c67d8e267a9");
    }

    #[test]
    fn spl_formats() {
        let sdn = "https://v39-a.sdn.cz/~SEC1~x/v_39/vmd/5999c902ea707c67d8e267a9?fl=mdk,432f65a0|spl2,2,VOD";
        let data: Value = serde_json::from_str(r#"{"data":{"mp4":{"360p":{"bandwidth":800000,"codec":"avc1.42c01e,mp4a.40.2","resolution":[640,360],
            "url":"../vd_5999c902ea707c67d8e267a9_1503250723/h264_aac_360p_mp4/432f65a0.mp4"}}},
            "pls":{"hls":{"url":"../vmd_5999c902ea707c67d8e267a9/1503250723?fl=mdk,432f65a0|hls2,4,VOD,0,,,TS"}}}"#).unwrap();
        let f = sdn_formats(sdn, &data);
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].url, "https://v39-a.sdn.cz/~SEC1~x/v_39/vd_5999c902ea707c67d8e267a9_1503250723/h264_aac_360p_mp4/432f65a0.mp4");
        assert_eq!((f[0].width, f[0].height, f[0].tbr), (Some(640), Some(360), Some(800.0)));
        assert!(f[1].url.starts_with("https://v39-a.sdn.cz/~SEC1~x/v_39/vmd_5999c902ea707c67d8e267a9/1503250723?fl=mdk,432f65a0"));
    }

    #[test]
    fn article_document() {
        let doc: Value = serde_json::from_str(r#"{"title":"T","caption":{"_cls":"Video","uid":170889,"title":"A","video":{"sdn":"https://v/vmd/1?fl=x|","videoInfo":{"durationS":241}}},
            "content":[{"properties":{"text":"p"}},{"properties":{"media":{"_cls":"Video","uid":170887,"title":"B","video":{"sdn":"https://v/vmd/2?fl=y|"}}}},
            {"properties":{"media":{"_cls":"Video","uid":170889,"title":"A","video":{"sdn":"https://v/vmd/1?fl=x|"}}}}]}"#).unwrap();
        let v = article_videos(&doc);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].0, "170889");
        assert_eq!(v[1].1, "B");
        let link = player_link(&v[0].0, &v[0].1, &v[0].2, v[0].3);
        assert!(is_player(&link));
        assert_eq!(query_param(&link, "src").as_deref(), Some("https://v/vmd/1?fl=x|"));
    }
}
