//! The Masters golf tournament's videos (`masters.com/en_US/watch/<YYYY-MM-DD>/<id>/...`): the related-content API
//! names the HLS ladder, the captions and the thumbnails.

use super::common::{re, search};
use crate::extract::util::{jstr, parse_duration};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use std::collections::BTreeMap;
use std::sync::OnceLock;

fn parse_url(url: &str) -> Option<(String, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(?:www\.)?masters\.com/en_US/watch/(\d{4})-(\d{2})-(\d{2})/(\d+)").captures(url)?;
    Some((c[4].to_string(), format!("{}{}{}", &c[1], &c[2], &c[3])))
}

pub fn matches(url: &str) -> bool {
    parse_url(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (id, date) = parse_url(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let api = format!("https://www.masters.com/relatedcontent/rest/v2/masters_v1/en/content/masters_v1_{id}_en");
    let v = http.get_json(&api, &[]).await?;
    let m3u8 = jstr(&v, &["media", "m3u8"]).ok_or_else(|| ExtractError::unavailable("Masters: this video has no stream"))?;
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for c in v["metadata"]["captions"].as_array().into_iter().flatten() {
        if let Some(u) = jstr(c, &["url"]) {
            let lang = jstr(c, &["lang"]).unwrap_or_else(|| "en".into());
            subtitles.entry(lang).or_default().push(Subtitle { url: u, ext: "vtt".into(), name: None });
        }
    }
    let mut thumbnails: Vec<Thumbnail> = Vec::new();
    for u in v["images"][0].as_object().into_iter().flat_map(|o| o.values()).filter_map(|u| u.as_str()) {
        if !thumbnails.iter().any(|t| t.url == u) {
            thumbnails.push(Thumbnail { url: u.into(), width: None, height: None });
        }
    }
    let mut formats = vec![Format::hls("hls", &m3u8)];
    if let Some(mp4) = jstr(&v, &["media", "mp4"]) {
        let mut f = Format::http("http", &mp4, "mp4");
        f.height = search(&mp4, &[r"_\d+x(\d+)_"]).and_then(|h| h.parse().ok());
        f.preference = Some(-10);
        formats.push(f);
    }
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(&v, &["title"]).unwrap_or(id),
        extractor: "masters".into(),
        webpage_url: url.to_string(),
        description: jstr(&v, &["description"]),
        duration: jstr(&v, &["metadata", "duration"]).and_then(|d| parse_duration(&d)),
        upload_date: Some(date),
        thumbnail: thumbnails.first().map(|t| t.url.clone()),
        thumbnails,
        formats,
        subtitles,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(
            parse_url("https://www.masters.com/en_US/watch/2022-04-07/16493755593805191/sungjae_im_thursday_interview_2022.html"),
            Some(("16493755593805191".into(), "20220407".into()))
        );
        assert!(!matches("https://www.masters.com/en_US/news/index.html"));
    }
}
