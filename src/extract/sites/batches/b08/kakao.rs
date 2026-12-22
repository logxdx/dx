//! Kakao TV clips (`tv.kakao.com/channel/<n>/cliplink/<id>`, `play-tv.kakao.com/embed/player/cliplink/<id>`): the
//! clip's metadata from the playmeta API and one MP4 per profile from `readyNplay`.

use super::common::cap;
use crate::extract::util::{date_from_unix, enc, jnum, jstr, ju64, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};

const FIELDS: &str = "-*,tid,clipLink,displayTitle,clip,title,description,channelId,createTime,duration,playCount,likeCount,\
commentCount,tagList,channel,name,clipChapterThumbnailList,thumbnailUrl,timeInSec,isDefault,videoOutputList,width,height,kbps,profile,label";

pub fn matches(url: &str) -> bool {
    clip_id(url).is_some()
}

fn clip_id(url: &str) -> Option<String> {
    cap(r"^https?://(?:play-)?tv\.kakao\.com/(?:channel/\d+|embed/player)/cliplink/(\d+|[^?#&]+@my)", url, "")
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = clip_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let meta = format!("https://tv.kakao.com/api/v1/ft/playmeta/cliplink/{id}/?fields={}", enc(FIELDS));
    let api = http.get_json(&meta, &[]).await.map_err(|e| match e.code {
        "NETWORK" => ExtractError::unavailable(format!("Kakao TV did not answer (the service has closed): {}", e.message)),
        "NOT_FOUND" => ExtractError::unavailable("Kakao TV: clip not found or removed"),
        _ => e,
    })?;
    let link = &api["clipLink"];
    let clip = &link["clip"];
    let mut formats = Vec::new();
    for o in clip["videoOutputList"].as_array().into_iter().flatten() {
        let Some(profile) = jstr(o, &["profile"]).filter(|p| p != "AUDIO") else { continue };
        let q = format!(
            "https://tv.kakao.com/katz/v1/ft/cliplink/{id}/readyNplay?player=monet_html5&referer={}&uuid=&service=kakao_tv&section=&dteType=PC&profile={profile}&fields={}",
            enc(url),
            enc("-*,code,message,url")
        );
        let (status, v) = http.get_json_status(&q, &[]).await?;
        if status == 403 && jstr(&v, &["code"]).as_deref() == Some("GeoBlocked") {
            return Err(ExtractError::new("GEO_BLOCKED", "Kakao TV: this clip is not available in your country"));
        }
        if status == 403 || jstr(&v, &["code"]).as_deref() == Some("NeedLogin") {
            return Err(ExtractError::login(format!("Kakao TV: {}", jstr(&v, &["message"]).unwrap_or_else(|| "sign-in required".into()))));
        }
        let Some(u) = jstr(&v, &["videoLocation", "url"]) else { continue };
        let mut f = if u.contains(".m3u8") { Format::hls(&profile, &u) } else { Format::http(&profile, &u, "mp4") };
        f.width = ju64(o, &["width"]).map(|n| n as u32);
        f.height = ju64(o, &["height"]).map(|n| n as u32);
        f.format_note = jstr(o, &["label"]);
        f.filesize = ju64(o, &["filesize"]);
        f.tbr = jnum(o, &["kbps"]);
        formats.push(f);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Kakao TV gave no video link"));
    }
    let mut thumbnails: Vec<Thumbnail> = clip["clipChapterThumbnailList"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| jstr(t, &["thumbnailUrl"]).map(|url| Thumbnail { url, ..Default::default() }))
        .collect();
    let top = jstr(clip, &["thumbnailUrl"]);
    if let Some(t) = &top {
        thumbnails.push(Thumbnail { url: t.clone(), ..Default::default() });
    }
    // "2017-02-27 10:49:59", Korean time.
    let ts = jstr(link, &["createTime"]).and_then(|t| unix_from_iso(&format!("{}+09:00", t.replace(' ', "T"))));
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(clip, &["title"]).or_else(|| jstr(link, &["displayTitle"])).unwrap_or_else(|| id.clone()),
        extractor: "kakao".into(),
        webpage_url: url.to_string(),
        description: jstr(clip, &["description"]).map(|d| d.trim().to_string()),
        uploader: jstr(link, &["channel", "name"]),
        uploader_id: jstr(link, &["channelId"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(clip, &["duration"]),
        view_count: ju64(clip, &["playCount"]),
        like_count: ju64(clip, &["likeCount"]),
        thumbnail: top,
        thumbnails,
        tags: clip["tagList"].as_array().into_iter().flatten().filter_map(|t| t.as_str().map(str::to_string)).collect(),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn ids() {
        assert_eq!(super::clip_id("http://tv.kakao.com/channel/2671005/cliplink/301965083").as_deref(), Some("301965083"));
        assert_eq!(super::clip_id("https://play-tv.kakao.com/embed/player/cliplink/300103180?a=1").as_deref(), Some("300103180"));
        assert_eq!(super::clip_id("https://tv.kakao.com/channel/2671005"), None);
    }
}
