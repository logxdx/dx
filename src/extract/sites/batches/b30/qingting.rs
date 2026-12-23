//! QingTing FM (`qingting.fm/channels/<channel>/programs/<id>`, `m.qtfm.cn/vchannels/<channel>/programs/<id>`): the
//! mobile page's `window.__initStores` gives the programme's title, channel, podcaster and M4A audio link.

use crate::extract::util::{json_after, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

/// (channel id, programme id).
fn ids(url: &str) -> Option<(String, String)> {
    let u = url::Url::parse(url).ok()?;
    let h = u.host_str()?.to_ascii_lowercase();
    if !matches!(h.as_str(), "qingting.fm" | "www.qingting.fm" | "m.qingting.fm" | "qtfm.cn" | "www.qtfm.cn" | "m.qtfm.cn") {
        return None;
    }
    let num = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    let p = path_parts(url);
    match p.as_slice() {
        [c, ch, pr, id, ..] if (c == "channels" || c == "vchannels") && pr == "programs" && num(ch) && num(id) => Some((ch.clone(), id.clone())),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    ids(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (channel, pid) = ids(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(&format!("https://m.qtfm.cn/vchannels/{channel}/programs/{pid}/"), &[]).await?;
    let info = json_after(&html, "window.__initStores=")
        .or_else(|| json_after(&html, "window.__initStores ="))
        .ok_or_else(|| ExtractError::parse("QingTing: no programme data on the page"))?;
    let store = &info["ProgramStore"];
    let audio = store["programInfo"]["audioUrl"].as_str().filter(|u| u.starts_with("http")).ok_or_else(|| {
        ExtractError::unavailable("QingTing: this programme has no free audio (paid programmes need the app)")
    })?;
    let f = Format::http("m4a", audio, "m4a").audio_only("mp4a.40.2");
    Ok(Extracted::Video(Media {
        id: pid.clone(),
        title: store["programInfo"]["title"].as_str().map(str::to_string).unwrap_or(pid),
        extractor: "QingTing".into(),
        webpage_url: url.to_string(),
        channel_id: Some(channel),
        channel: store["channelInfo"]["title"].as_str().map(str::to_string),
        uploader: store["podcasterInfo"]["podcaster"]["nickname"].as_str().map(str::to_string),
        thumbnail: store["channelInfo"]["cover"].as_str().map(str::to_string),
        duration: store["programInfo"]["duration"].as_f64(),
        formats: vec![f],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(ids("https://www.qingting.fm/channels/378005/programs/22257411/"), Some(("378005".into(), "22257411".into())));
        assert_eq!(ids("https://m.qtfm.cn/vchannels/378005/programs/23023573/"), Some(("378005".into(), "23023573".into())));
        assert!(!matches("https://www.qingting.fm/channels/378005/"));
        assert!(!matches("https://www.qtfm.cn/radios/1"));
    }
}
