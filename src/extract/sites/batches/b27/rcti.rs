//! RCTI+ (`rctiplus.com`): videos (`/programs/<n>/<slug>/{episode,clip,extra}/<id>/<slug>`, `/live-event/<id>/...`,
//! `/missed-event/<id>/...`) through the site's API with a visitor token; series (`/programs/<id>/<slug>[/episodes|
//! extras|clips]`) as playlists of their seasons' episodes, extras and clips; TV channels (`/tv/<name>`) and the
//! live/missed event pages through the player link on the page. Streams play in Indonesia only.

use super::common::{cap, now_secs, rand_u64};
use crate::extract::util::jstr;
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Thumbnail};
use serde_json::{json, Value};

const API: &str = "https://api.rctiplus.com/api";

/// (type, id, display id) of a video URL.
fn video(url: &str) -> Option<(String, String, String)> {
    let re = crate::extract::util::regex_cached(
        r"^https?://www\.rctiplus\.com/(?:programs/\d+?/.*?/)?(episode|clip|extra|live-event|missed-event)/(\d+)/([^/?#&]+)",
    )
    .ok()?;
    let c = re.captures(url)?;
    Some((c[1].to_string(), c[2].to_string(), c[3].to_string()))
}

/// (series id, display id, only this kind) of a series URL.
fn series(url: &str) -> Option<(String, String, Option<String>)> {
    if video(url).is_some() {
        return None;
    }
    let re = crate::extract::util::regex_cached(r"^https?://www\.rctiplus\.com/programs/(\d+)/([^/?#&]+)(?:/(episodes|extras|clips))?").ok()?;
    let c = re.captures(url)?;
    Some((c[1].to_string(), c[2].to_string(), c.get(3).map(|m| m.as_str().to_string())))
}

/// The TV channel or event list name of a `/tv/<name>`, `/live-event` or `/missed-event` page.
fn tv(url: &str) -> Option<String> {
    if video(url).is_some() {
        return None;
    }
    cap(r"^https?://www\.rctiplus\.com/(?:tv/(\w+)|(live-event|missed-event))", url, "")
        .or_else(|| cap(r"^https?://www\.rctiplus\.com/(live-event|missed-event)", url, ""))
}

pub fn matches(url: &str) -> bool {
    video(url).is_some() || series(url).is_some() || tv(url).is_some()
}

async fn token(http: &Http) -> Result<String> {
    let v = http.get_json(&format!("{API}/v1/visitor?platform=web"), &[]).await?;
    jstr(&v, &["data", "access_token"]).ok_or_else(|| ExtractError::parse("RCTI+: no visitor token"))
}

/// An API call: (data, meta). A non-zero status is an error with the API's message.
async fn call(http: &Http, auth: &str, url: &str) -> Result<(Value, Value)> {
    let (_, v) = http.get_json_status(url, &[("Authorization", auth)]).await?;
    let code = v["status"]["code"].as_i64().unwrap_or(0);
    if code != 0 {
        let msg = jstr(&v, &["status", "message_client"]).unwrap_or_else(|| format!("code {code}"));
        return Err(ExtractError::unavailable(format!("RCTI+ said: {msg}")));
    }
    Ok((v["data"].clone(), v["meta"].clone()))
}

fn num(v: &Value, k: &str) -> Option<i64> {
    v[k].as_i64().or_else(|| v[k].as_str().and_then(|s| s.parse().ok()))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some((kind, id, display)) = video(url) {
        return extract_video(http, url, &kind, &id, &display).await;
    }
    if let Some((sid, display, only)) = series(url) {
        return extract_series(http, url, &sid, &display, only.as_deref()).await;
    }
    let name = tv(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await?;
    let re = crate::extract::util::regex_cached(r#"url\s*:\s*["']https://api\.rctiplus\.com/api/v./([^/]+)/(\d+)/url"#).expect("valid regex");
    let c = re.captures(&html).ok_or_else(|| ExtractError::unavailable("RCTI+: no player on this page"))?;
    Ok(Extracted::Url { url: format!("https://www.rctiplus.com/{}/{}/{name}", &c[1], &c[2]) })
}

async fn extract_video(http: &Http, url: &str, kind: &str, id: &str, display: &str) -> Result<Extracted> {
    let auth = token(http).await?;
    let ver = if kind == "missed-event" { "v2" } else { "v1" };
    let appier = format!("23984824_{}", rand_u64() % 10_000_000_000);
    let (vj, _) = call(http, &auth, &format!("{API}/{ver}/{kind}/{id}/url?appierid={appier}")).await?;
    let video_url = jstr(&vj, &["url"]).filter(|u| u.starts_with("http"));
    let now = num(&vj, "current_date");
    let upcoming = match (now, num(&vj, "live_at").or_else(|| num(&vj, "start_date"))) {
        (Some(n), Some(s)) => n < s,
        _ => false,
    };
    if upcoming {
        let when = jstr(&vj, &["live_label"]).map(|l| format!("This event will start at {l}.")).unwrap_or_else(|| "This event has not started yet.".into());
        return Err(ExtractError::unavailable(format!("RCTI+: {when}")));
    }
    let video_url = video_url.ok_or_else(|| ExtractError::unavailable("RCTI+: no stream for this video"))?;
    if video_url.contains("akamaized") {
        // Akamai-hosted streams want a Conviva session first (as the web player opens one).
        let body = json!({"t": "CwsSessionHb", "cid": "ff84ae928c3b33064b76dec08f12500465e59a6f", "clid": "0", "sid": 0, "seq": 0,
            "caps": 0, "sf": 7, "sdk": true, "url": video_url, "sst": now_secs()});
        let _ = http.post_json("https://ff84ae928c3b33064b76dec08f12500465e59a6f.cws.conviva.com/0/wsg", &body, &[]).await;
    }
    // Probe the playlist: outside Indonesia the CDN answers 403.
    if let Err(e) = http.get_text(&video_url, &[("Referer", "https://www.rctiplus.com/")]).await {
        if e.code == "HTTP_FORBIDDEN" {
            return Err(ExtractError::new("GEO_BLOCKED", "RCTI+: this video is only available in Indonesia"));
        }
        return Err(e);
    }
    let (meta, paths) = call(http, &auth, &format!("{API}/v1/{kind}/{id}")).await.unwrap_or((Value::Null, Value::Null));
    let image_path = jstr(&paths, &["image_path"]).unwrap_or_else(|| "https://rstatic.akamaized.net/media/".into());
    let thumbs: Vec<Thumbnail> = ["landscape_image", "portrait_image"]
        .iter()
        .filter_map(|k| jstr(&meta, &[k]).map(|p| Thumbnail { url: format!("{image_path}2000{p}"), ..Default::default() }))
        .collect();
    let title = jstr(&meta, &["title"])
        .or_else(|| jstr(&meta, &["name"]))
        .or_else(|| jstr(&vj, &["content_name"]))
        .or_else(|| jstr(&vj, &["assets_name"]))
        .unwrap_or_else(|| display.to_string());
    // A live channel's `start_date` is the channel's, not a broadcast date.
    let ts = num(&meta, "release_date").or_else(|| (kind != "live-event").then(|| num(&vj, "start_date")).flatten());
    Ok(Extracted::Video(Media {
        id: jstr(&meta, &["product_id"]).or_else(|| num(&meta, "product_id").map(|n| n.to_string())).or_else(|| num(&vj, "product_id").map(|n| n.to_string())).unwrap_or_else(|| id.to_string()),
        title,
        extractor: "RCTIPlus".into(),
        webpage_url: url.to_string(),
        description: jstr(&meta, &["summary"]).filter(|s| !s.is_empty()),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        duration: meta["duration"].as_f64(),
        channel: jstr(&vj, &["tv_name"]),
        channel_id: num(&vj, "tv_id").map(|n| n.to_string()),
        tags: jstr(&meta, &["genre"]).into_iter().collect(),
        thumbnail: thumbs.first().map(|t| t.url.clone()),
        thumbnails: thumbs,
        is_live: (kind == "live-event").then_some(true),
        formats: vec![Format::hls("hls", &video_url).header("Referer", "https://www.rctiplus.com/")],
        ..Default::default()
    }))
}

async fn entries(http: &Http, auth: &str, base: &str, out: &mut Vec<Entry>) -> Result<()> {
    let total = match call(http, auth, &format!("{base}&length=20&page=0")).await {
        Ok((_, meta)) => meta["pagination"]["total_page"].as_i64().unwrap_or(0),
        Err(e) if e.message.to_lowercase().contains("not found") => return Ok(()),
        Err(e) => return Err(e),
    };
    for page in 1..=total {
        let (data, _) = call(http, auth, &format!("{base}&length=20&page={page}")).await?;
        for v in data.as_array().into_iter().flatten() {
            let Some(link) = jstr(v, &["share_link"]) else { continue };
            out.push(Entry {
                url: link,
                id: num(v, "product_id").map(|n| n.to_string()).or_else(|| jstr(v, &["product_id"])),
                title: jstr(v, &["title"]),
                duration: v["duration"].as_f64(),
                ..Default::default()
            });
        }
    }
    Ok(())
}

async fn extract_series(http: &Http, url: &str, sid: &str, display: &str, only: Option<&str>) -> Result<Extracted> {
    let auth = token(http).await?;
    let (meta, _) = call(http, &auth, &format!("{API}/v1/program/{sid}/detail")).await?;
    let mut out = Vec::new();
    if only.is_none() || only == Some("episodes") {
        let seasons = match call(http, &auth, &format!("{API}/v1/program/{sid}/season")).await {
            Ok((d, _)) => d,
            Err(e) if e.message.to_lowercase().contains("not found") => Value::Null,
            Err(e) => return Err(e),
        };
        for s in seasons.as_array().into_iter().flatten() {
            let n = s["season"].to_string();
            entries(http, &auth, &format!("{API}/v2/program/{sid}/episode?season={}", n.trim_matches('"')), &mut out).await?;
        }
    }
    if only.is_none() || only == Some("extras") {
        entries(http, &auth, &format!("{API}/v2/program/{sid}/extra?content_id=0"), &mut out).await?;
    }
    if only.is_none() || only == Some("clips") {
        entries(http, &auth, &format!("{API}/v2/program/{sid}/clip?content_id=0"), &mut out).await?;
    }
    if out.is_empty() {
        return Err(ExtractError::unavailable("RCTI+: this program has no videos"));
    }
    Ok(Extracted::Playlist(Playlist {
        id: sid.to_string(),
        title: jstr(&meta, &["title"]).unwrap_or_else(|| display.to_string()),
        extractor: "RCTIPlusSeries".into(),
        webpage_url: url.to_string(),
        entries: out,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(
            video("https://www.rctiplus.com/programs/1259/kiko-untuk-lola/episode/22124/untuk-lola"),
            Some(("episode".into(), "22124".into(), "untuk-lola".into()))
        );
        assert_eq!(
            video("https://www.rctiplus.com/missed-event/2507/mou-signing-ceremony-27-juli-2021-1400-wib").map(|v| v.0),
            Some("missed-event".into())
        );
        assert_eq!(video("https://www.rctiplus.com/live-event/1/rcti").map(|v| v.1), Some("1".into()));
        assert_eq!(series("https://www.rctiplus.com/programs/829/putri-untuk-pangeran"), Some(("829".into(), "putri-untuk-pangeran".into(), None)));
        assert_eq!(series("https://www.rctiplus.com/programs/615/inews-pagi/clips").and_then(|s| s.2), Some("clips".into()));
        assert_eq!(series("https://www.rctiplus.com/programs/316/cahaya-terindah/clip/3921/make-a-wish"), None);
        assert_eq!(tv("https://www.rctiplus.com/tv/rcti").as_deref(), Some("rcti"));
        assert_eq!(tv("https://www.rctiplus.com/live-event").as_deref(), Some("live-event"));
        assert_eq!(tv("https://www.rctiplus.com/missed-event").as_deref(), Some("missed-event"));
        assert!(!matches("https://www.rctiplus.com/"));
    }
}
