//! Corus Entertainment sites (Global TV, ET Canada, Séries+, W Network, YTV, HGTV, Food Network, Slice, History,
//! Showcase, Big Brother Canada, ABC Spark, Disney Channel / La Chaîne Disney in Canada; `<site>/.../video/<id>` or
//! `.../video.html?v=<id>`): the Corus content playlist gives a video's ThePlatform SMIL links, read with batch 4's
//! ThePlatform helpers. Streams play only in Canada (GEO_BLOCKED elsewhere); DRM-only videos answer DRM_PROTECTED.

use crate::extract::sites::batches::b04::theplatform::{exception_error, parse_smil, smil_formats};
use crate::extract::util::{jnum, jstr, query_param};
use crate::extract::{ExtractError, Extracted, Http, Media, Result, Subtitle};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

fn re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?x)^https?://(?:www\.)?
            (?P<domain>(?:globaltv|etcanada|seriesplus|wnetwork|ytv)\.com|(?:hgtv|foodnetwork|slice|history|showcase|bigbrothercanada|abcspark|disney(?:channel|lachaine))\.ca)
            /(?:[^/]+/)*
            (?:video\.html\?.*?\bv=|videos?/(?:[^/]+/)*(?:[a-z0-9-]+-)?)
            (?P<id>[\da-f]{8}-[\da-f]{4}-[\da-f]{4}-[\da-f]{4}-[\da-f]{12}|(?:[A-Z]{4})?\d{12,20})",
        )
        .expect("valid regex")
    })
}

/// (site, video id).
fn ids(url: &str) -> Option<(String, String)> {
    let c = re().captures(url)?;
    let site = c["domain"].split('.').next()?.to_string();
    let mut id = c["id"].to_string();
    // `video.html?...&v=<id>`: the regex may stop inside a longer query value; take the parameter itself.
    if let Some(v) = query_param(url, "v").filter(|v| v.starts_with(&id)) {
        id = v;
    }
    Some((site, id))
}

pub fn matches(url: &str) -> bool {
    ids(url).is_some()
}

fn template(site: &str) -> String {
    let path = match site {
        "globaltv" | "etcanada" | "bigbrothercanada" => "series",
        "foodnetwork" => "food",
        "disneychannel" => "disneyen",
        "disneylachaine" => "disneyfr",
        other => other,
    };
    if path == "series" {
        path.to_string()
    } else {
        format!("migration/{path}")
    }
}

fn number(video: &Value, key: &str) -> Option<String> {
    jstr(video, &[&format!("pl1${key}")]).or_else(|| jnum(&video["metadata"], &[&format!("{key}Number")]).map(|n| n.to_string()))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (site, id) = ids(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let list = http
        .get_json(&format!("https://globalcontent.corusappservices.com/templates/{}/playlist/?byId={id}", template(&site)), &[("Accept", "application/json")])
        .await?;
    let video = list.get(0).cloned().ok_or_else(|| ExtractError::unavailable("Corus: this video is no longer available"))?;
    let title = jstr(&video, &["title"]).unwrap_or_else(|| id.clone());
    let mut formats = Vec::new();
    for s in video["sources"].as_array().into_iter().flatten() {
        let Some(smil_url) = jstr(s, &["file"]) else { continue };
        let Ok((_, body)) = http.get_text(&smil_url, &[]).await else { continue };
        if let Ok(err) = serde_json::from_str::<Value>(&body) {
            if err["exception"].as_str() == Some("GeoLocationBlocked") {
                return Err(ExtractError::new("GEO_BLOCKED", "Corus: this video plays only in Canada"));
            }
            return Err(ExtractError::unavailable(format!("Corus: {}", jstr(&err, &["description"]).unwrap_or_else(|| "error".into()))));
        }
        let Ok(smil) = parse_smil(&body) else { continue };
        if let Some((exc, text)) = &smil.exception {
            return Err(exception_error("Corus", exc, text));
        }
        formats.extend(smil_formats(&smil));
    }
    if formats.is_empty() {
        return Err(if video["drm"].as_bool() == Some(true) { ExtractError::drm("Corus") } else { ExtractError::unavailable("Corus: no playable source") });
    }
    let lang = if site == "disneylachaine" || site == "seriesplus" { "fr" } else { "en" };
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for t in video["tracks"].as_array().into_iter().flatten() {
        if let Some(u) = jstr(t, &["file"]) {
            let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| "vtt".into());
            subtitles.entry(lang.into()).or_default().push(Subtitle { url: u, ext, name: None });
        }
    }
    let ts = jnum(&video, &["availableDate"]).map(|t| (t / 1000.0) as i64);
    let series = jstr(&video, &["show"]).or_else(|| jstr(&video, &["pl1$show"]));
    let mut full_title = title;
    if let (Some(s), Some(e)) = (number(&video, "season"), number(&video, "episode")) {
        full_title = format!("{full_title} (S{s} E{e})");
    }
    Ok(Extracted::Video(Media {
        id,
        title: full_title,
        extractor: "Corus".into(),
        webpage_url: url.to_string(),
        description: jstr(&video, &["description"]),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        duration: jnum(&video["metadata"], &["duration"]),
        channel: series,
        formats,
        subtitles,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(ids("https://www.hgtv.ca/video/bryan-inc/movie-night-popcorn-with-bryan/870923331648/"), Some(("hgtv".into(), "870923331648".into())));
        assert_eq!(ids("http://www.foodnetwork.ca/shows/chopped/video/episode/chocolate-obsession/video.html?v=872683587753").map(|x| x.1).as_deref(), Some("872683587753"));
        assert_eq!(ids("http://etcanada.com/video/873675331955/meet-the-survivor-game-changers-castaways-part-2/").map(|x| x.0).as_deref(), Some("etcanada"));
        assert!(matches("http://www.showcase.ca/eyewitness/video/eyewitness++106/video.html?v=955070531919&p=1&s=da#video"));
        assert!(matches("https://www.bigbrothercanada.ca/video/big-brother-canada-704/1457812035894/"));
        assert_eq!(
            ids("https://www.seriesplus.com/emissions/dre-mary-mort-sur-ordonnance/videos/deux-coeurs-battant/SERP0055626330000200/").map(|x| x.1).as_deref(),
            Some("SERP0055626330000200")
        );
        assert_eq!(
            ids("https://www.disneychannel.ca/shows/gabby-duran-the-unsittables/video/crybaby-duran-clip/2f557eec-0588-11ea-ae2b-e2c6776b770e/").map(|x| x.1).as_deref(),
            Some("2f557eec-0588-11ea-ae2b-e2c6776b770e")
        );
        assert!(!matches("https://www.hgtv.ca/shows/"));
        assert_eq!(template("foodnetwork"), "migration/food");
        assert_eq!(template("globaltv"), "series");
        assert_eq!(template("hgtv"), "migration/hgtv");
    }
}
