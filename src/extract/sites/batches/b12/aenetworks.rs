//! A+E Networks (A&E, History, Lifetime, FYI, Lifetime Movie Club, History Vault, Biography): episodes, movies,
//! specials and clips (`aetv.com/shows/<show>/season-<n>/episode-<m>`, `/movies/<slug>`, `/videos/<slug>`), show and
//! collection playlists, History topics and players. The site's GraphQL API names the ThePlatform release, whose
//! links the player signs (`sig=`); releases behind the TV-provider wall need an Adobe Pass sign-in dx doesn't do.

use super::theplatform::{media_from_preview_json, now, sign_url, smil, smil_subtitles};
use crate::extract::sites::batches::b04::theplatform::{self as tp, smil_formats};
use crate::extract::util::{html_unescape, jstr, meta};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Playlist, Result};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::OnceLock;

const TP_KEY: &str = "43jXaGRQud";
const TP_SECRET: &str = "S10BPXHMlb";
const API: &str = "https://yoga.appsvcs.aetnd.com/";
const BASE: &str = r"^https?://(?:(?:www|play|watch)\.)?(?P<domain>(?:history(?:vault)?|aetv|mylifetime|lifetimemovieclub)\.com|fyi\.tv)/";

/// The API brand of a site.
fn brand(domain: &str) -> Option<&'static str> {
    Some(match domain {
        "history.com" => "history",
        "aetv.com" => "aetv",
        "mylifetime.com" => "lifetime",
        "fyi.tv" => "fyi",
        "lifetimemovieclub.com" => "lmc",
        "historyvault.com" => "historyvault",
        "biography.com" => "biography",
        _ => return None,
    })
}

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).unwrap())
}

fn video_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    re(&RE, &format!(r"{BASE}(?P<id>shows/[^/?#]+/season-\d+/episode-\d+|(?P<type>movie|special)s/[^/?#]+(?P<extra>/[^/?#]+)?|(?:shows/[^/?#]+/)?videos/[^/?#]+)"))
}
fn collection_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    re(&RE, &format!(r"{BASE}(?:[^/]+/)*(?:list|collections)/(?P<id>[^/?#&]+)/?(?:[?#&]|$)"))
}
fn show_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    re(&RE, &format!(r"{BASE}shows/(?P<id>[^/?#&]+)/?(?:[?#&]|$)"))
}
fn topic_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?history\.com/topics/[^/]+/(?P<id>[\w+-]+?)-video")
}
fn player_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?(?P<domain>(?:history|biography)\.com)/player/(?P<id>\d+)")
}
fn biography_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?biography\.com/video/(?P<id>[^/?#&]+)")
}

pub fn matches(url: &str) -> bool {
    video_re().is_match(url) || collection_re().is_match(url) || show_re().is_match(url) || topic_re().is_match(url) || player_re().is_match(url) || biography_re().is_match(url)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(c) = collection_re().captures(url) {
        return list(http, url, &c["domain"], &c["id"], true).await;
    }
    if let Some(c) = show_re().captures(url) {
        return list(http, url, &c["domain"], &c["id"], false).await;
    }
    if let Some(c) = video_re().captures(url) {
        let mut canonical = format!("/{}", &c["id"]);
        if let (Some(t), None) = (c.name("type"), c.name("extra")) {
            canonical.push_str(&format!("/full-{}", t.as_str()));
        }
        let domain = c["domain"].to_string();
        let gid = graphql_id_from_page(http, url).await;
        let gid = match gid {
            Some(g) => g,
            None => graphql_id_from_series(http, &domain, &canonical).await?,
        };
        return aetn_info(http, &domain, &gid, url).await.map(Extracted::Video);
    }
    if let Some(c) = topic_re().captures(url) {
        return Ok(Extracted::Url { url: format!("https://www.history.com/videos/{}", &c["id"]) });
    }
    if let Some(c) = player_re().captures(url) {
        return aetn_info(http, &c["domain"], &c["id"], url).await.map(Extracted::Video);
    }
    if biography_re().is_match(url) {
        let (_, page) = http.get_text(url, &[]).await?;
        static RE: OnceLock<Regex> = OnceLock::new();
        let r = re(&RE, r#"<phoenix-iframe[^>]+src="(https?://(?:www\.)?(?:history|biography)\.com/player/\d+)"#);
        let player = r.captures(&page).map(|c| c[1].to_string()).ok_or_else(|| ExtractError::unavailable("Biography: no video player on this page"))?;
        return Ok(Extracted::Url { url: player });
    }
    Err(ExtractError::unsupported(url))
}

/// The GraphQL video id a page names (`.../tpid/<id>` or the `videoId` meta tag).
async fn graphql_id_from_page(http: &Http, url: &str) -> Option<String> {
    let (_, page) = http.get_text(url, &[]).await.ok()?;
    page_graphql_id(&page)
}

fn page_graphql_id(page: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let r = re(&RE, r#"<meta\b[^>]+\bcontent="[^"]*\btpid/(\d+)""#);
    r.captures(page).map(|c| c[1].to_string()).or_else(|| meta(page, &["videoid"]))
}

async fn gql(http: &Http, brand: &str, body: &Value) -> Result<Value> {
    http.post_json(&format!("{API}?brand={brand}&mode=live&platform=web"), body, &[]).await
}

/// The video id of an episode, from its show's episode list (the site's pages no longer name it).
async fn graphql_id_from_series(http: &Http, domain: &str, canonical: &str) -> Result<String> {
    let brand = brand(domain).unwrap_or("history");
    let slug = canonical.trim_start_matches("/shows/").split('/').next().unwrap_or_default();
    if !canonical.starts_with("/shows/") || slug.is_empty() || !canonical.contains("/episode-") {
        return Err(ExtractError::unavailable("A+E Networks: this page names no video"));
    }
    let q = format!("{{ series(slug: \"{slug}\") {{ episodes {{ canonical video {{ id }} }} }} }}");
    let v = gql(http, brand, &json!({ "query": q })).await?;
    v["data"]["series"]["episodes"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|e| jstr(e, &["canonical"]).as_deref() == Some(canonical))
        .and_then(|e| jstr(e, &["video", "id"]))
        .ok_or_else(|| ExtractError::unavailable("A+E Networks: this episode is not in the show's feed (too new, or gone)"))
}

const VIDEO_QUERY: &str = "query getUserVideo($videoId: ID!) { video(id: $videoId) { title publicUrl programId tvSeasonNumber tvSeasonEpisodeNumber series { title } } }";

async fn aetn_info(http: &Http, domain: &str, gid: &str, url: &str) -> Result<crate::extract::Media> {
    let brand = brand(domain).unwrap_or("history");
    let body = json!({"operationName": "getUserVideo", "variables": {"videoId": gid}, "query": VIDEO_QUERY});
    let v = gql(http, brand, &body).await?;
    let video = &v["data"]["video"];
    let media_url = jstr(video, &["publicUrl"])
        .filter(|u| u.starts_with("http"))
        .ok_or_else(|| ExtractError::unavailable("A+E Networks: show not found in the feed (too new?)"))?;
    let id = jstr(video, &["programId"]).unwrap_or_else(|| gid.to_string());
    let path = media_url.split("link.theplatform.com/s/").nth(1).map(|p| p.split('?').next().unwrap_or(p).to_string());
    let path = path.ok_or_else(|| ExtractError::parse("A+E Networks: odd release link"))?;
    let raw = tp::preview(http, &path).await;
    if raw["AETN$isBehindWall"].as_bool() == Some(true) {
        return Err(ExtractError::login("A+E Networks: this video needs a TV provider sign-in (Adobe Pass), which dx doesn't do"));
    }
    let mut m = media_from_preview_json(&raw, &id, "aenetworks", url);
    if let Some(t) = jstr(video, &["title"]) {
        m.title = html_unescape(&t);
    }
    let (formats, subs) = aen_smil(http, &media_url).await?;
    m.formats = formats;
    for (lang, list) in subs {
        let dst = m.subtitles.entry(lang).or_default();
        for s in list {
            if !dst.iter().any(|x| x.url == s.url) {
                dst.push(s);
            }
        }
    }
    if let Some(series) = jstr(video, &["series", "title"]).filter(|s| !s.is_empty()) {
        m.channel = Some(series);
    }
    Ok(m)
}

/// The formats of a release over its three CDN switches, each link signed.
async fn aen_smil(http: &Http, smil_url: &str) -> Result<(Vec<Format>, BTreeMap<String, Vec<crate::extract::Subtitle>>)> {
    let queries: [&[(&str, &str)]; 3] =
        [&[("assetTypes", "high_video_ak"), ("switch", "hls_high_ak")], &[("assetTypes", "high_video_s3")], &[("assetTypes", "high_video_s3"), ("switch", "hls_high_fastly")]];
    let mut formats: Vec<Format> = Vec::new();
    let mut subs = BTreeMap::new();
    let mut last = None;
    for (i, q) in queries.iter().enumerate() {
        let mut all: Vec<(&str, &str)> = q.to_vec();
        all.extend([("mbr", "true"), ("formats", "M3U+none,MPEG-DASH+none,MPEG4,MP3")]);
        let u = sign_url(&super::common::set_query(smil_url, &all), TP_KEY, TP_SECRET, now());
        match smil(http, "A+E Networks", &u).await {
            Ok(s) => {
                for mut f in smil_formats(&s) {
                    if formats.iter().any(|x| x.url == f.url) {
                        continue;
                    }
                    let tag = q.iter().find(|(k, _)| *k == "switch").or(q.first()).map(|(_, v)| *v).unwrap_or("x");
                    f.format_id = format!("{}-{}", f.format_id, tag.trim_start_matches("hls_").trim_start_matches("high_video_"));
                    f.preference = Some(-(i as i32));
                    formats.push(f);
                }
                smil_subtitles(&s, &mut subs);
            }
            Err(e) if e.code == "GEO_BLOCKED" || e.code == "LOGIN_REQUIRED" => return Err(e),
            Err(e) => last = Some(e),
        }
    }
    if formats.is_empty() {
        return Err(last.unwrap_or_else(|| ExtractError::unavailable("A+E Networks: no media for this video")));
    }
    Ok((formats, subs))
}

async fn list(http: &Http, url: &str, domain: &str, slug: &str, collection: bool) -> Result<Extracted> {
    let brand = brand(domain).unwrap_or("history");
    let q = if collection {
        format!("{{ list(slug: \"{slug}\") {{ id display_title items {{ ... on ListVideoItem {{ doc {{ canonical id }} }} }} }} }}")
    } else {
        format!("{{ series(slug: \"{slug}\") {{ description id title episodes {{ canonical id }} }} }}")
    };
    let v = gql(http, brand, &json!({ "query": q })).await?;
    let p = &v["data"][if collection { "list" } else { "series" }];
    if p.is_null() {
        return Err(ExtractError::unavailable(format!("A+E Networks: no {} called {slug}", if collection { "list" } else { "show" })));
    }
    let items = p[if collection { "items" } else { "episodes" }].as_array().cloned().unwrap_or_default();
    let entries = items
        .iter()
        .filter_map(|it| {
            let doc = if collection { &it["doc"] } else { it };
            let canonical = jstr(doc, &["canonical"])?;
            Some(Entry { url: format!("https://watch.{domain}{canonical}"), id: jstr(doc, &["id"]), ..Default::default() })
        })
        .collect();
    Ok(Extracted::Playlist(Playlist {
        id: jstr(p, &["id"]).unwrap_or_else(|| slug.to_string()),
        title: jstr(p, &[if collection { "display_title" } else { "title" }]).unwrap_or_else(|| slug.to_string()),
        extractor: if collection { "aenetworks:collection" } else { "aenetworks:show" }.into(),
        webpage_url: url.into(),
        entries,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        for u in [
            "https://www.history.com/shows/mountain-men/season-1/episode-1",
            "https://www.aetv.com/shows/duck-dynasty/season-9/episode-1",
            "https://play.mylifetime.com/movies/v-c-andrews-web-of-dreams",
            "https://www.aetv.com/specials/hunting-jonbenets-killer-the-untold-story",
            "http://www.fyi.tv/shows/tiny-house-nation/season-1/episode-8",
            "http://www.mylifetime.com/movies/center-stage-on-pointe/full-movie",
            "https://watch.lifetimemovieclub.com/movies/10-year-reunion/full-movie",
            "http://www.history.com/videos/history-of-valentines-day",
            "https://play.aetv.com/shows/duck-dynasty/videos/best-of-duck-dynasty-getting-quack-in-shape",
        ] {
            assert!(video_re().is_match(u), "{u}");
        }
        let c = video_re().captures("https://play.mylifetime.com/movies/v-c-andrews-web-of-dreams").unwrap();
        assert_eq!((&c["domain"], &c["id"], c.name("type").map(|m| m.as_str())), ("mylifetime.com", "movies/v-c-andrews-web-of-dreams", Some("movie")));
        assert!(collection_re().is_match("https://watch.historyvault.com/list/america-the-story-of-us"));
        assert!(collection_re().is_match("https://watch.historyvault.com/shows/america-the-story-of-us-2/season-1/list/america-the-story-of-us"));
        assert!(collection_re().is_match("https://www.historyvault.com/collections/mysteryquest"));
        assert!(show_re().is_match("http://www.history.com/shows/ancient-aliens"));
        assert!(!show_re().is_match("https://www.history.com/shows/mountain-men/season-1/episode-1"));
        assert!(topic_re().is_match("https://www.history.com/topics/valentines-day/history-of-valentines-day-video"));
        assert_eq!(&topic_re().captures("https://www.history.com/topics/valentines-day/history-of-valentines-day-video").unwrap()["id"], "history-of-valentines-day");
        assert!(player_re().is_match("https://www.biography.com/player/123456"));
        assert!(biography_re().is_match("https://www.biography.com/video/vincent-van-gogh-full-episode-2075049808"));
        assert!(!matches("https://www.history.com/news/some-article"));
    }

    #[test]
    fn page_ids() {
        assert_eq!(page_graphql_id(r#"<meta property="og:video" content="https://x/tpid/600587331957"/>"#).as_deref(), Some("600587331957"));
        assert_eq!(page_graphql_id(r#"<meta name="videoId" content="1234"/>"#).as_deref(), Some("1234"));
        assert_eq!(page_graphql_id("<html></html>"), None);
    }
}
