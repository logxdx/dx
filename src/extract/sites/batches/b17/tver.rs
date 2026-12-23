//! TVer (`tver.jp/episodes/<id>`, `/series/<id>`, and the `lp|corner|feature` pages that point at an episode) and its
//! Olympic pages (`tver.jp/olympic/milanocortina2026/live|video/play/<id>`). Episodes play through STREAKS with the
//! API key TVer's player publishes (`streaks_info_v2.json`, one per month); metadata from TVer's platform API and
//! `statics.tver.jp`. TVer plays only in Japan: STREAKS answers GEO_BLOCKED elsewhere.

use crate::extract::util::{date_from_unix, jstr, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};
use serde_json::Value;

const HEADERS: [(&str, &str); 3] = [("x-tver-platform-type", "web"), ("Origin", "https://tver.jp"), ("Referer", "https://tver.jp/")];

#[derive(Debug, PartialEq)]
enum Kind {
    /// (`lp|corner|series|episode|episodes|feature`, id).
    Page(String, String),
    /// (`live|video`, id).
    Olympic(String, String),
}

fn kind(url: &str) -> Option<Kind> {
    if let Some(c) = crate::extract::util::regex_cached(r"^https?://(?:www\.)?tver\.jp/olympic/milanocortina2026/(live|video)/play/(\w+)").ok()?.captures(url) {
        return Some(Kind::Olympic(c[1].to_string(), c[2].to_string()));
    }
    let c = crate::extract::util::regex_cached(r"^https?://(?:www\.)?tver\.jp/(?:(lp|corner|series|episodes?|feature)/)+([a-zA-Z0-9]+)").ok()?.captures(url)?;
    Some(Kind::Page(c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The month index of the STREAKS key to use (`key0<n>`, 1..=6), from the month in Japan.
fn key_index(now: u64) -> u32 {
    let d = date_from_unix((now + 9 * 3600) as i64);
    let month: u32 = d[4..6].parse().unwrap_or(1);
    match month % 6 {
        0 => 6,
        n => n,
    }
}

struct Session {
    query: String,
}

async fn session(http: &Http) -> Result<Session> {
    let text = http.post_form("https://platform-api.tver.jp/v2/api/platform_users/browser/create", &[("device_type", "pc")], &[]).await?;
    let s: Value = serde_json::from_str(&text).map_err(|_| ExtractError::parse("TVer: bad session answer"))?;
    let uid = jstr(&s, &["result", "platform_uid"]).unwrap_or_default();
    let tok = jstr(&s, &["result", "platform_token"]).unwrap_or_default();
    Ok(Session { query: format!("platform_uid={uid}&platform_token={tok}") })
}

async fn platform(http: &Http, s: &Session, path: &str, query: &str) -> Result<Value> {
    let sep = if query.is_empty() { "" } else { "&" };
    http.get_json(&format!("https://platform-api.tver.jp/service/api/{path}?{}{sep}{query}", s.query), &HEADERS).await
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Olympic(ty, id) => olympic(http, url, &ty, &id).await,
        Kind::Page(ty, id) if ty == "series" => series(http, url, &id).await,
        Kind::Page(ty, id) => {
            let id = if ty == "episodes" {
                id
            } else {
                let (_, html) = http.get_text(url, &[]).await?;
                let re = crate::extract::util::regex_cached(r#"canonical"\s*href="(https?://tver\.jp/[^"]+)"|&link=(https?://tver\.jp/[^?&]+)[?&]"#).unwrap();
                let c = re.captures(&html).ok_or_else(|| ExtractError::unavailable("TVer: this page points at no episode"))?;
                let target = c.get(1).or(c.get(2)).map(|m| m.as_str().to_string()).unwrap_or_default();
                match kind(&target) {
                    Some(Kind::Page(t, i)) if t == "episodes" => i,
                    Some(Kind::Page(t, i)) if t == "series" => return series(http, &target, &i).await,
                    _ => return Err(ExtractError::unavailable("TVer: this page points at no episode")),
                }
            };
            episode(http, &id).await
        }
    }
}

async fn episode(http: &Http, id: &str) -> Result<Extracted> {
    let s = session(http).await?;
    let info = platform(http, &s, &format!("v1/callEpisode/{id}"), "require_data=mylist,later%5Bepefy106ur%5D,good%5Bepefy106ur%5D,resume%5Bepefy106ur%5D")
        .await
        .unwrap_or_default();
    let ec = &info["result"]["episode"]["content"];
    let version = jstr(ec, &["version"]).unwrap_or_else(|| "5".into());
    let vi = http.get_json(&format!("https://statics.tver.jp/content/episode/{id}.json?v={version}"), &[("Referer", "https://tver.jp/")]).await?;
    let episode = jstr(ec, &["title"]).map(|t| t.trim().to_string());
    let series = jstr(ec, &["seriesTitle"]);
    let title = [series.clone(), episode].into_iter().flatten().collect::<Vec<_>>().join(" ");
    let title = if title.is_empty() { jstr(&vi, &["title"]).unwrap_or_else(|| id.to_string()) } else { title };
    let project = jstr(&vi, &["streaks", "projectID"]);
    let reference = jstr(&vi, &["streaks", "videoRefID"]).map(|r| if r.starts_with("ref:") { r } else { format!("ref:{r}") });
    let (Some(project), Some(reference)) = (project, reference) else {
        return Err(ExtractError::unavailable("TVer: this episode has no STREAKS stream (the old Brightcove player is gone)"));
    };
    let keys = http.get_json("https://player.tver.jp/player/streaks_info_v2.json", &[]).await?;
    let key = jstr(&keys, &[&project, "api_key", &format!("key0{}", key_index(super::common::now()))])
        .ok_or_else(|| ExtractError::parse("TVer: no STREAKS API key for this project"))?;
    let mut m = super::streaks::streaks(http, &project, &reference, &[("Origin", "https://tver.jp"), ("Referer", "https://tver.jp/"), ("X-Streaks-Api-Key", &key)]).await?;
    m.id = id.to_string();
    m.title = title;
    m.extractor = "TVer".into();
    m.webpage_url = format!("https://tver.jp/episodes/{id}");
    m.channel = jstr(ec, &["productionProviderName"]).or(m.channel);
    m.description = jstr(&vi, &["description"]).or(m.description);
    m.thumbnail = Some(format!("https://statics.tver.jp/images/content/thumbnail/episode/xlarge/{id}.jpg?v={version}"));
    if let Some(ts) = vi["viewStatus"]["startAt"].as_i64() {
        m.timestamp = Some(ts);
        m.upload_date = Some(date_from_unix(ts));
    }
    Ok(Extracted::Video(m))
}

async fn series(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let s = session(http).await?;
    let info = platform(http, &s, &format!("v2/callSeries/{id}"), "").await.unwrap_or_default();
    let seasons = http.get_json(&format!("https://service-api.tver.jp/api/v1/callSeriesSeasons/{id}"), &HEADERS).await?;
    let mut entries = Vec::new();
    for c in seasons["result"]["contents"].as_array().into_iter().flatten().filter(|c| c["type"] == "season") {
        let Some(sid) = jstr(c, &["content", "id"]) else { continue };
        let eps = platform(http, &s, &format!("v1/callSeasonEpisodes/{sid}"), "").await?;
        for e in eps["result"]["contents"].as_array().into_iter().flatten().filter(|e| e["type"] == "episode") {
            if let Some(eid) = jstr(e, &["content", "id"]) {
                entries.push(Entry { url: format!("https://tver.jp/episodes/{eid}"), id: Some(eid), title: jstr(e, &["content", "title"]), ..Default::default() });
            }
        }
    }
    Ok(Extracted::Playlist(Playlist {
        id: id.to_string(),
        title: jstr(&info, &["result", "content", "content", "title"]).unwrap_or_else(|| id.to_string()),
        extractor: "TVer".into(),
        webpage_url: url.to_string(),
        entries,
        ..Default::default()
    }))
}

/// A `2026-02-10 18:00:00` time in Japan, as Unix time.
fn jst(s: &str) -> Option<i64> {
    unix_from_iso(&format!("{}+09:00", s.trim().replace(' ', "T").replace('/', "-")))
}

async fn olympic(http: &Http, url: &str, ty: &str, id: &str) -> Result<Extracted> {
    const API: &str = "https://olympic-data.tver.jp/api";
    let (project, key, media, data, live) = if ty == "live" {
        let d = http.get_json(&format!("{API}/live/{id}"), &[]).await?["contents"]["live"].clone();
        let mut media = jstr(&d, &["video_id"]).ok_or_else(|| ExtractError::parse("TVer: no live media id"))?;
        let now = super::common::now() as i64;
        let start = jstr(&d, &["onair_start_date"]).and_then(|t| jst(&t)).ok_or_else(|| ExtractError::parse("TVer: no on-air start time"))?;
        let end = jstr(&d, &["onair_end_date"]).and_then(|t| jst(&t)).ok_or_else(|| ExtractError::parse("TVer: no on-air end time"))?;
        let live = if now < start {
            return Err(ExtractError::unavailable(format!("TVer: this programme is scheduled to start at {} JST", jstr(&d, &["onair_start_date"]).unwrap_or_default())));
        } else if now < end {
            true
        } else {
            let dvr_end = jstr(&d, &["dvr_end_date"]).and_then(|t| jst(&t));
            if !dvr_end.is_some_and(|e| now < e) {
                return Err(ExtractError::unavailable("TVer: this programme is no longer available"));
            }
            media.push_str("_dvr");
            false
        };
        ("tver-olympic-live", "a35ebb1ca7d443758dc7fcc5d99b1f72", media, d, live)
    } else {
        let d = http.get_json(&format!("{API}/video/{id}"), &[]).await?["contents"]["video"].clone();
        ("tver-olympic", "4b55a4db3cce4ad38df6dd8543e3e46a", id.to_string(), d, false)
    };
    let mut m = super::streaks::streaks(http, project, &format!("ref:{media}"), &[("Origin", "https://tver.jp"), ("Referer", "https://tver.jp/"), ("X-Streaks-Api-Key", key)]).await?;
    let clean = |k: &str| jstr(&data, &[k]).map(|s| super::common::clean_html(&s)).filter(|s| !s.is_empty());
    m.id = id.to_string();
    m.title = clean("title").unwrap_or(m.title);
    m.extractor = "tver:olympic".into();
    m.webpage_url = url.to_string();
    m.channel = clean("channel");
    m.channel_id = clean("channel_id");
    m.description = clean("description").or_else(|| clean("description_l")).or_else(|| clean("description_s")).or(m.description);
    m.thumbnail = ["picture_l_url", "picture_m_url", "picture_s_url"].iter().find_map(|k| jstr(&data, &[k])).or(m.thumbnail);
    if let Some(ts) = jstr(&data, &["onair_start_date"]).and_then(|t| jst(&t)) {
        m.timestamp = Some(ts);
        m.upload_date = Some(date_from_unix(ts));
    }
    m.is_live = Some(live);
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        assert_eq!(kind("https://tver.jp/episodes/epc1hdugbk"), Some(Kind::Page("episodes".into(), "epc1hdugbk".into())));
        assert_eq!(kind("https://tver.jp/corner/f0103888"), Some(Kind::Page("corner".into(), "f0103888".into())));
        assert_eq!(kind("https://tver.jp/lp/f0033031"), Some(Kind::Page("lp".into(), "f0033031".into())));
        assert_eq!(kind("https://tver.jp/series/srtxft431v"), Some(Kind::Page("series".into(), "srtxft431v".into())));
        assert_eq!(
            kind("https://tver.jp/olympic/milanocortina2026/video/play/3b1d4462150b42558d9cc8aabb5238d0/"),
            Some(Kind::Olympic("video".into(), "3b1d4462150b42558d9cc8aabb5238d0".into()))
        );
        assert_eq!(kind("https://tver.jp/olympic/milanocortina2026/live/play/glts313itwvj/"), Some(Kind::Olympic("live".into(), "glts313itwvj".into())));
        assert_eq!(kind("https://tver.jp/"), None);
    }

    #[test]
    fn helpers() {
        // 2026-12-23 in Japan: December, 12 % 6 == 0 -> key06.
        assert_eq!(key_index(1_798_000_000), 6);
        // 2026-01-31 20:00 UTC is February 1st in Japan -> key02.
        assert_eq!(key_index(1_769_889_600), 2);
        assert_eq!(jst("2026-02-10 18:00:00"), Some(1_770_714_000));
    }
}
