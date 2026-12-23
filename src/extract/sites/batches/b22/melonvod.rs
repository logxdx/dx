//! Melon music videos (`vod.melon.com/video/detail2.htm?mvId=<id>`, which now redirects to `www.melon.com/video/...`),
//! as yt-dlp's MelonVOD: the player info JSON gives the title and artists, the streaming info JSON the HLS link.
//! Outside Korea the streaming info answers 500 "cannot process the request".

use super::common::rx;
use crate::extract::util::{jstr, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

fn id(url: &str) -> Option<String> {
    rx(r"^https?://(?:vod|www)\.melon\.com/video/detail2\.html?\?.*?mvId=([0-9]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    id(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let referer = [("Referer", url)];
    let play = http.get_json(&format!("https://www.melon.com/video/playerInfo.json?mvId={id}"), &referer).await?;
    let title = jstr(&play, &["mvInfo", "MVTITLE"]).ok_or_else(|| ExtractError::unavailable("Melon: no such video"))?;
    let (status, info) = http
        .get_json_status(&format!("https://www.melon.com/delivery/streamingInfo.json?contsId={id}&contsType=VIDEO&bitrate=HD&stRight=N"), &referer)
        .await?;
    let Some(s) = info.get("streamingInfo").filter(|s| s.is_object()) else {
        let msg = jstr(&info, &["message"]).unwrap_or_else(|| format!("HTTP {status}"));
        return Err(ExtractError::unavailable(format!(
            "Melon refused the stream ({}); Melon videos play only in Korea or with a Melon account",
            msg.replace('\n', " ")
        )));
    };
    let m3u8 = jstr(s, &["encUrl"]).filter(|u| u.starts_with("http")).ok_or_else(|| {
        ExtractError::login("Melon: no stream for this video (it may need a Melon account; try --cookies)")
    })?;
    let artists: Vec<String> = play
        .get("artistList")
        .and_then(|a| a.as_array())
        .into_iter()
        .flatten()
        .filter_map(|a| jstr(a, &["ARTISTNAMEWEBLIST"]))
        .collect();
    let thumb = match (jstr(&info, &["staticDomain"]), jstr(s, &["imgPath"])) {
        (Some(d), Some(p)) => Some(url_join(&d, &p)),
        (None, Some(p)) if p.starts_with("http") => Some(p),
        _ => None,
    };
    let date = jstr(s, &["mvSvcOpenDt"]).filter(|d| d.len() >= 8 && d[..8].bytes().all(|b| b.is_ascii_digit())).map(|d| d[..8].to_string());
    Ok(Extracted::Video(Media {
        id,
        title,
        extractor: "melonvod".into(),
        webpage_url: url.to_string(),
        uploader: (!artists.is_empty()).then(|| artists.join(", ")),
        thumbnail: thumb,
        upload_date: date,
        duration: s.get("playTime").and_then(|t| t.as_f64().or_else(|| t.as_str()?.parse().ok())),
        formats: vec![Format::hls("hls", &m3u8)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(id("http://vod.melon.com/video/detail2.htm?mvId=50158734").as_deref(), Some("50158734"));
        assert_eq!(id("https://vod.melon.com/video/detail2.html?menuId=1&mvId=42").as_deref(), Some("42"));
        assert!(matches("https://www.melon.com/video/detail2.htm?mvId=50158734"));
        assert!(!matches("https://www.melon.com/video/detail.htm?mvId=1"));
    }
}
