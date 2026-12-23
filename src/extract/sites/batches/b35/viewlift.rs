//! ViewLift, the white-label SVOD platform behind SnagFilms, Hoichoi, Chorki, Marquee TV, Monumental Sports and
//! others: player embeds (`<site>/embed/player?filmId=<uuid>`) and site pages (films, shows, videos). The API wants the
//! site's `token` cookie (a visitor's or a member's, from `--cookies`); a show page lists its episodes.

use super::common::{age_limit, get_json_status, re};
use crate::extract::util::{jnum, jstr};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

const DOMAINS: &str = r"(?:(?:main\.)?snagfilms|snagxtreme|funnyforfree|kiddovid|winnersview|(?:monumental|lax)sportsnetwork|vayafilm|failarmy|ftfnext|lnppass\.legapallacanestro|moviespree|app\.myoutdoortv|neoufitness|pflmma|theidentitytb|chorki)\.com|(?:hoichoi|app\.horseandcountry|kronon|marquee|supercrosslive)\.tv";

/// (domain, film id).
fn embed(url: &str) -> Option<(String, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, &format!(r"^https?://(?:(?:www|embed)\.)?(?P<d>{DOMAINS})/embed/player\?.*\bfilmId=(?P<id>[\da-f]{{8}}-(?:[\da-f]{{4}}-){{3}}[\da-f]{{12}})")).captures(url)?;
    Some((c["d"].to_string(), c["id"].to_string()))
}

/// (domain, path, display id).
fn page(url: &str) -> Option<(String, String, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, &format!(r"^https?://(?:www\.)?(?P<d>{DOMAINS})(?P<path>(?:/(?:films/title|show|(?:news/)?videos?|watch))?/(?P<id>[^?#]+))")).captures(url)?;
    Some((c["d"].to_string(), c["path"].to_string(), c["id"].to_string()))
}

pub fn matches(url: &str) -> bool {
    embed(url).is_some() || page(url).is_some_and(|(_, _, id)| !id.starts_with("embed/"))
}

fn site(domain: &str) -> String {
    let parts: Vec<&str> = domain.split('.').collect();
    let s = parts.get(parts.len().saturating_sub(2)).copied().unwrap_or(domain);
    match s {
        "ftfnext" | "laxsportsnetwork" => "lax",
        "funnyforfree" | "kiddovid" | "snagxtreme" | "vayafilm" => "snagfilms",
        "hoichoi" => "hoichoitv",
        "legapallacanestro" => "lnp",
        "marquee" => "marquee-tv",
        "monumentalsportsnetwork" => "monumental-network",
        "moviespree" => "bingeflix",
        "pflmma" => "pfl",
        "theidentitytb" => "tampabay",
        "chorki" => "prothomalo",
        other => other,
    }
    .to_string()
}

/// The API token inside the site's `token` cookie (`...%22authorizationToken%22:%22<token>%22...`).
fn token(http: &Http, url: &str) -> Option<String> {
    let header = http.cookie_header(url)?;
    let value = header.split(';').map(str::trim).find_map(|kv| kv.strip_prefix("token="))?;
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"22authorizationToken%22:%22([^%]+)%22").captures(value).map(|c| c[1].to_string())
}

async fn call(http: &Http, url: &str, api: &str) -> Result<Value> {
    let tok = token(http, url).ok_or_else(|| ExtractError::login("ViewLift: the site's cookies (not necessarily signed in) are needed; pass --cookies"))?;
    let (status, v) = get_json_status(http, api, &[("Authorization", &tok)]).await?;
    if status < 400 {
        return Ok(v);
    }
    let msg = jstr(&v, &["errorMessage"]).or_else(|| jstr(&v, &["message"])).unwrap_or_else(|| format!("answered {status}"));
    if msg.contains("has not purchased") {
        return Err(ExtractError::login(format!("ViewLift: {msg} (sign in with an account that has it)")));
    }
    Err(ExtractError::unavailable(format!("ViewLift: {msg}")))
}

async fn film(http: &Http, url: &str, film_id: &str) -> Result<Media> {
    let d = call(http, url, &format!("https://prod-api.viewlift.com/entitlement/video/status?id={film_id}")).await?;
    let v = &d["video"];
    let gist = &v["gist"];
    let assets = &v["streamingInfo"]["videoAssets"];
    let mut formats = Vec::new();
    if let Some(h) = jstr(assets, &["hls"]) {
        formats.push(Format::hls("hls", &h));
    }
    for a in assets["mpeg"].as_array().into_iter().flatten() {
        let Some(u) = jstr(a, &["url"]) else { continue };
        let br = jnum(a, &["bitrate"]);
        let mut f = Format::http(&br.map(|b| format!("http-{b}")).unwrap_or_else(|| "http".into()), &u, "mp4");
        f.tbr = br;
        f.height = jstr(a, &["renditionValue"]).and_then(|r| r.trim_start_matches('_').trim_end_matches(['p', 'P']).parse().ok());
        f.vcodec = jstr(a, &["codec"]);
        formats.push(f);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("ViewLift: no stream for this film"));
    }
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for s in v["contentDetails"]["closedCaptions"].as_array().into_iter().flatten() {
        let Some(u) = jstr(s, &["url"]) else { continue };
        let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| "srt".into());
        subtitles.entry(jstr(s, &["language"]).unwrap_or_else(|| "English".into())).or_default().push(Subtitle { url: u, ext, name: None });
    }
    let ts = jnum(gist, &["publishDate"]).map(|t| (t / 1000.0) as i64);
    Ok(Media {
        id: film_id.into(),
        title: jstr(gist, &["title"]).unwrap_or_else(|| film_id.into()),
        extractor: "ViewLiftEmbed".into(),
        webpage_url: url.into(),
        description: jstr(gist, &["description"]),
        duration: jnum(gist, &["runtime"]),
        age_limit: jstr(v, &["parentalRating"]).and_then(|r| age_limit(&r)),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        tags: v["tags"].as_array().into_iter().flatten().filter_map(|t| jstr(t, &["title"])).collect(),
        formats,
        subtitles,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some((_, id)) = embed(url) {
        return film(http, url, &id).await.map(Extracted::Video);
    }
    let (domain, path, display) = page(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let s = site(&domain);
    let api = format!(
        "https://prod-api-cached-2.viewlift.com/content/pages?includeContent=true&moduleOffset=1&path={}&site={}",
        crate::extract::util::enc(&path),
        crate::extract::util::enc(&s)
    );
    let d = call(http, url, &api).await?;
    let modules = d["modules"].as_array().cloned().unwrap_or_default();
    if let Some(seasons) = modules.iter().find(|m| m["moduleType"] == "ShowDetailModule").and_then(|m| m["contentData"][0]["seasons"].as_array()) {
        let entries = seasons
            .iter()
            .flat_map(|s| s["episodes"].as_array().cloned().unwrap_or_default())
            .filter_map(|e| {
                let p = jstr(&e, &["gist", "permalink"])?;
                Some(Entry { url: format!("https://www.{domain}{p}"), title: jstr(&e, &["gist", "title"]), ..Default::default() })
            })
            .collect();
        return Ok(Extracted::Playlist(Playlist { id: display.clone(), title: display, extractor: "ViewLift".into(), webpage_url: url.into(), uploader: None, entries }));
    }
    let film_id = modules
        .iter()
        .find(|m| m["moduleType"] == "VideoDetailModule")
        .and_then(|m| jstr(&m["contentData"][0], &["gist", "id"]))
        .ok_or_else(|| ExtractError::unavailable("ViewLift: no video on this page"))?;
    let mut m = film(http, url, &film_id).await?;
    m.extractor = "ViewLift".into();
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(
            embed("http://embed.snagfilms.com/embed/player?filmId=74849a00-85a9-11e1-9660-123139220831&w=500"),
            Some(("snagfilms.com".into(), "74849a00-85a9-11e1-9660-123139220831".into()))
        );
        assert_eq!(page("http://www.snagfilms.com/show/the_world_cut_project/india").unwrap().1, "/show/the_world_cut_project/india");
        assert_eq!(page("https://www.chorki.com/bn/videos/bangla-movie-bikkhov").unwrap().2, "bn/videos/bangla-movie-bikkhov");
        assert!(matches("http://main.snagfilms.com/augie_alone/s_2_ep_12_love"));
        assert!(matches("https://www.marquee.tv/watch/sadlerswells-sacredmonsters"));
        assert_eq!(site("www.hoichoi.tv"), "hoichoitv");
        assert_eq!(site("main.snagfilms.com"), "snagfilms");
        assert_eq!(site("lnppass.legapallacanestro.com"), "lnp");
        assert!(!matches("https://www.snagfilms.com/"));
    }
}
