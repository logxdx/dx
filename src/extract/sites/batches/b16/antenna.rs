//! ANT1 (Greece): `antenna.gr/watch/<id>/...` and `ant1news.gr/watch/<id>/...` through the site's player data
//! (`/templates/data/player?cid=<id>`), the embedded player (`/templates/pages/player?cid=<cid>`, through
//! `/templates/data/jsonPlayer`) and ant1news.gr articles (`/<section>/article/<id>/...`) as playlists of their player
//! iframes. Outside Greece the API hands out a `noGR.mp4` placeholder: GEO_BLOCKED.

use crate::extract::util::{html_unescape, json_ld, jstr, meta, query_param, url_ext, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

#[derive(Debug, PartialEq)]
enum Target {
    /// Host (with `www.` if given) and video id.
    Watch(String, String),
    Article(String),
    Embed(String),
}

const PLAYER_RE: &str = r"(?:https?:)?//(?:[a-zA-Z0-9\-]+\.)?(?:antenna|ant1news)\.gr/templates/pages/player";

fn target(url: &str) -> Option<Target> {
    static WATCH: OnceLock<Regex> = OnceLock::new();
    static ARTICLE: OnceLock<Regex> = OnceLock::new();
    static EMBED: OnceLock<Regex> = OnceLock::new();
    let watch = WATCH.get_or_init(|| Regex::new(r"^https?://((?:www\.)?(?:antenna|ant1news)\.gr)/watch/(\d+)/").unwrap());
    if let Some(c) = watch.captures(url) {
        return Some(Target::Watch(c[1].to_string(), c[2].to_string()));
    }
    let article = ARTICLE.get_or_init(|| Regex::new(r"^https?://(?:www\.)?ant1news\.gr/[^/]+/article/(\d+)/").unwrap());
    if let Some(c) = article.captures(url) {
        return Some(Target::Article(c[1].to_string()));
    }
    let embed = EMBED.get_or_init(|| Regex::new(&format!(r"^{PLAYER_RE}\?([^#]+&)?cid=([^#&]+)")).unwrap());
    embed.captures(url).filter(|_| url.starts_with("http")).map(|c| Target::Embed(c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    target(url).is_some()
}

/// The player data, read past the junk some answers start with (`CFCID --> 5771{...}`).
fn parse_player(text: &str) -> Option<Value> {
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    serde_json::from_str(&text[start..=end]).ok()
}

fn media_from(info: &Value, id: &str, page: &str) -> Result<Media> {
    let u = jstr(info, &["url"]).filter(|u| !u.is_empty()).ok_or_else(|| ExtractError::unavailable(format!("ANT1: no source found for {id}")))?;
    if u.contains("/noGR.") || jstr(info, &["title"]).as_deref() == Some("NO GR") {
        return Err(ExtractError::new("GEO_BLOCKED", "ANT1: this video is only available in Greece"));
    }
    let ext = url_ext(&u).unwrap_or_else(|| "mp4".into());
    let f = if ext == "m3u8" { Format::hls("hls", &u) } else { Format::http(&ext, &u, &ext) };
    Ok(Media {
        id: id.to_string(),
        title: jstr(info, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "antenna".into(),
        webpage_url: page.to_string(),
        thumbnail: jstr(info, &["thumb"]).filter(|t| !t.ends_with("/imgHandler/1000/")),
        formats: vec![f],
        ..Default::default()
    })
}

async fn api(http: &Http, netloc: &str, path: &str, cid: &str, id: &str, page: &str) -> Result<Media> {
    let (_, text) = http.get_text(&format!("https://{netloc}{path}?cid={}", crate::extract::util::enc(cid)), &[("Referer", page)]).await?;
    let info = parse_player(&text).ok_or_else(|| ExtractError::parse("ANT1: unreadable player data"))?;
    media_from(&info, id, page)
}

fn player_iframes(html: &str, base: &str) -> Vec<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(&format!(r#"<iframe[^>]+?src=["']({PLAYER_RE}\?[^"']+)["']"#)).unwrap());
    let mut seen = std::collections::HashSet::new();
    re.captures_iter(html).map(|c| url_join(base, &html_unescape(&c[1]))).filter(|u| seen.insert(u.clone())).collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match target(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Target::Watch(netloc, id) => {
            let description = match http.get_text(url, &[]).await {
                Ok((_, html)) => meta(&html, &["og:description"]),
                Err(_) => None,
            };
            let mut m = api(http, &netloc, "/templates/data/player", &id, &id, url).await?;
            m.description = description;
            m.extractor = "antenna:watch".into();
            Ok(Extracted::Video(m))
        }
        Target::Embed(id) => {
            // The player link redirects to its canonical host and `cid`.
            let (canonical, _) = http.get_text(url, &[]).await.unwrap_or_else(|_| (url.to_string(), String::new()));
            let netloc = url::Url::parse(&canonical).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_else(|| "www.antenna.gr".into());
            let cid = query_param(&canonical, "cid").unwrap_or_else(|| id.clone());
            let mut m = api(http, &netloc, "/templates/data/jsonPlayer", &cid, &id, url).await?;
            m.extractor = "ant1newsgr:embed".into();
            Ok(Extracted::Video(m))
        }
        Target::Article(id) => {
            let (page, html) = http.get_text(url, &[]).await?;
            let embeds = player_iframes(&html, &page);
            if embeds.is_empty() {
                return Err(ExtractError::unavailable(format!("ANT1: no videos found for {id}")));
            }
            let title = json_ld(&html)
                .iter()
                .find(|v| jstr(v, &["@type"]).as_deref() == Some("NewsArticle"))
                .and_then(|v| jstr(v, &["headline"]))
                .or_else(|| meta(&html, &["og:title"]))
                .unwrap_or_else(|| id.clone());
            Ok(Extracted::Playlist(Playlist {
                id,
                title,
                extractor: "ant1newsgr:article".into(),
                webpage_url: page,
                uploader: None,
                entries: embeds.into_iter().map(|u| Entry { id: query_param(&u, "cid"), url: u, ..Default::default() }).collect(),
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(
            target("https://www.ant1news.gr/watch/1506168/ant1-news-09112021-stis-18-45"),
            Some(Target::Watch("www.ant1news.gr".into(), "1506168".into()))
        );
        assert_eq!(target("https://www.antenna.gr/watch/1643812/oi-prodotes-epeisodio-01"), Some(Target::Watch("www.antenna.gr".into(), "1643812".into())));
        assert_eq!(
            target("https://www.ant1news.gr/afieromata/article/549468/o-tzeims-mpont-sta-meteora-oi-apeiles-kai-o-xesikomos-ton-kalogeron"),
            Some(Target::Article("549468".into()))
        );
        assert_eq!(target("https://www.antenna.gr/templates/pages/player?cid=3f_li_c_az_jw_y_u=&w=670&h=377"), Some(Target::Embed("3f_li_c_az_jw_y_u=".into())));
        assert_eq!(target("https://www.antenna.gr/"), None);
    }

    #[test]
    fn player_data() {
        let geo = r#"CFCID --> 5771{"title": "NO GR","url": "https://antennavodgcp.antenna.gr/VODS2/noGR.mp4","thumb":"https://www.antenna.gr/imgHandler/1000/"}"#;
        let v = parse_player(geo).unwrap();
        assert_eq!(media_from(&v, "1", "p").unwrap_err().code, "GEO_BLOCKED");
        let ok = r#"{"title": "Οι Προδότες","url": "https://antennavod.antenna.gr/x/master.m3u8","thumb":"https://www.antenna.gr/imgHandler/640/abc.jpg"}"#;
        let m = media_from(&parse_player(ok).unwrap(), "1643812", "p").unwrap();
        assert_eq!(m.formats[0].format_id, "hls");
        assert_eq!(m.title, "Οι Προδότες");
        let html = r#"<iframe width="1" src="https://www.antenna.gr/templates/pages/player?cid=abc&amp;w=670"></iframe>"#;
        assert_eq!(player_iframes(html, "https://www.ant1news.gr/a/article/1/x"), vec!["https://www.antenna.gr/templates/pages/player?cid=abc&w=670"]);
    }
}
