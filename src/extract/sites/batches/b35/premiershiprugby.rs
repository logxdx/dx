//! Premiership Rugby (`premiershiprugby.com/watch/<slug>`): the article API names the hero video: an HLS stream on
//! StreamAMG (older videos; that host no longer resolves) or a YouTube video (newer ones).

use super::common::re;
use crate::extract::util::{jnum, jstr};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use std::sync::OnceLock;

fn slug(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:\w+\.)premiershiprugby\.com/watch/([\w-]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    slug(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let slug = slug(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let api = format!("https://article-cms-api.incrowdsports.com/v2/articles/slug/{slug}?clientId=PRL");
    let d = http.get_json(&api, &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("Premiership Rugby: no such video"),
        _ => e,
    })?;
    let a = &d["data"]["article"];
    let hero = &a["heroMedia"];
    // Newer videos are YouTube videos (the hero names the YouTube id), handed to dx's YouTube extractor.
    if hero["content"]["sourceSystem"] == "YOUTUBE" {
        if let Some(yt) = jstr(hero, &["content", "sourceSystemId"]) {
            return Ok(Extracted::Url { url: format!("https://www.youtube.com/watch?v={yt}") });
        }
    }
    let link = jstr(hero, &["content", "videoLink"]).ok_or_else(|| ExtractError::unavailable("Premiership Rugby: this article has no video"))?;
    let thumb = jstr(hero, &["content", "videoThumbnail"]);
    Ok(Extracted::Video(Media {
        id: jstr(hero, &["content", "sourceSystemId"]).unwrap_or(slug.clone()),
        title: jstr(hero, &["title"]).or_else(|| jstr(a, &["heading"])).unwrap_or(slug),
        extractor: "PremiershipRugby".into(),
        webpage_url: url.into(),
        duration: jnum(hero, &["content", "metadata", "msDuration"]).map(|d| (d / 1000.0).floor()),
        thumbnail: thumb,
        tags: a["tags"].as_array().into_iter().flatten().filter_map(|t| t.as_str().map(str::to_string)).collect(),
        formats: vec![Format::hls("hls", &link)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn links() {
        assert_eq!(super::slug("https://www.premiershiprugby.com/watch/full-match-harlequins-v-newcastle-falcons").as_deref(), Some("full-match-harlequins-v-newcastle-falcons"));
        assert!(!super::matches("https://www.premiershiprugby.com/news/x"));
    }
}
