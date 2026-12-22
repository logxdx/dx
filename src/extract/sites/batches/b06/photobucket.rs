//! Photobucket video pages (`photobucket.com/.../<name>_<id>.mp4.html`, `...?current=<id>.mp4`), as yt-dlp's
//! Photobucket extractor: the page's `Pb.Data.Shared.put(Pb.Data.Shared.MEDIA, {...})` call holds the file link,
//! title, uploader and date. (The site has since moved to an app whose old media pages answer 404.)

use super::common::{rx, search};
use crate::extract::util::{date_from_unix, jstr};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

fn ids(url: &str) -> Option<(String, String)> {
    let c = rx(r"^https?://(?:[a-z0-9]+\.)?photobucket\.com/.*(?:[?&]current=|_)(.*)\.(flv|mp4)").captures(url)?;
    Some((c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    ids(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (id, ext) = ids(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, page) = http.get_text(url, &[]).await?;
    let info: Value = search(&page, &[r"Pb\.Data\.Shared\.put\(Pb\.Data\.Shared\.MEDIA, (.*?)\);"])
        .and_then(|j| serde_json::from_str(&j).ok())
        .ok_or_else(|| ExtractError::parse("Photobucket: no media data in the page"))?;
    let html = jstr(&info, &["linkcodes", "html"]).unwrap_or_default();
    let file = search(&html, &[r"file=(.+\.mp4)"]).ok_or_else(|| ExtractError::parse("Photobucket: no file link"))?;
    let file: String = url::form_urlencoded::parse(format!("f={}", file.replace('+', "%2B")).as_bytes())
        .next()
        .map(|(_, v)| v.into_owned())
        .unwrap_or(file);
    let ts = info["creationDate"].as_i64().or_else(|| info["creationDate"].as_str().and_then(|s| s.parse().ok()));
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(&info, &["title"]).unwrap_or(id),
        extractor: "photobucket".into(),
        webpage_url: final_url,
        uploader: jstr(&info, &["username"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: jstr(&info, &["thumbUrl"]),
        formats: vec![Format::http(&ext, &file, &ext)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        let u = "http://media.photobucket.com/user/rachaneronas/media/TiredofLinkBuildingTryBacklinkMyDomaincom_zpsc0c3b9fa.mp4.html?filters[term]=search&filters[primary]=videos&filters[secondary]=images&sort=1&o=0";
        assert_eq!(ids(u), Some(("zpsc0c3b9fa".into(), "mp4".into())));
        assert_eq!(ids("http://s123.photobucket.com/albums/x/user/?action=view&current=myvideo.flv"), Some(("myvideo".into(), "flv".into())));
        assert!(!matches("https://photobucket.com/u/someone"));
    }
}
