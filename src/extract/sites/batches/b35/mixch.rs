//! MIXCH (`mixch.tv`): a user's live broadcast (`/u/<user id>[/live]`, HLS while on air), a paid archive
//! (`/archive/<id>`, needs a signed-in session) and a short movie (`/m/<id>`, one MP4).

use super::common::{get_json_status, re};
use crate::extract::util::{date_from_unix, jnum, jstr};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use std::sync::OnceLock;

#[derive(Debug, PartialEq)]
enum Kind {
    Live(String),
    Archive(String),
    Movie(String),
}

fn kind(url: &str) -> Option<Kind> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://mixch\.tv/(u|archive|m)/(\w+)").captures(url)?;
    let id = c[2].to_string();
    match &c[1] {
        "u" if id.chars().all(|c| c.is_ascii_digit()) => Some(Kind::Live(id)),
        "archive" if id.chars().all(|c| c.is_ascii_digit()) => Some(Kind::Archive(id)),
        "m" => Some(Kind::Movie(id)),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Live(id) => {
            let d = http.get_json(&format!("https://mixch.tv/api-web/users/{id}/live"), &[]).await?;
            let info = &d["liveInfo"];
            let hls = jstr(info, &["hls"]).filter(|_| info.is_object()).ok_or_else(|| ExtractError::unavailable(format!("MIXCH: user {id} is not live now")))?;
            let ts = jnum(info, &["created"]).map(|t| t as i64);
            Ok(Extracted::Video(Media {
                title: jstr(info, &["title"]).unwrap_or(id.clone()),
                uploader_id: Some(id.clone()),
                uploader: jstr(&d, &["broadcasterInfo", "name"]),
                view_count: jnum(info, &["visitor"]).map(|v| v as u64),
                timestamp: ts,
                upload_date: ts.map(date_from_unix),
                is_live: Some(true),
                id,
                extractor: "Mixch".into(),
                webpage_url: url.into(),
                formats: vec![Format::hls("hls", &hls)],
                ..Default::default()
            }))
        }
        Kind::Archive(id) => {
            let (status, d) = get_json_status(http, &format!("https://mixch.tv/api-web/archive/{id}"), &[]).await?;
            if status == 401 {
                return Err(ExtractError::login("MIXCH: this archive is for signed-in (paying) viewers; pass --cookies"));
            }
            if status >= 400 {
                return Err(ExtractError::unavailable(format!("MIXCH: no such archive ({status})")));
            }
            let a = &d["archive"];
            let link = jstr(a, &["archiveURL"]).ok_or_else(|| ExtractError::unavailable("MIXCH: this archive has no stream"))?;
            Ok(Extracted::Video(Media {
                title: jstr(a, &["title"]).unwrap_or(id.clone()),
                id,
                extractor: "MixchArchive".into(),
                webpage_url: url.into(),
                formats: vec![Format::hls("hls", &link)],
                ..Default::default()
            }))
        }
        Kind::Movie(id) => {
            let d = http.get_json(&format!("https://mixch.tv/api-web/movies/{id}"), &[]).await.map_err(|e| match e.code {
                "NOT_FOUND" => ExtractError::unavailable("MIXCH: no such movie"),
                _ => e,
            })?;
            let m = &d["movie"];
            let file = jstr(m, &["file"]).ok_or_else(|| ExtractError::unavailable("MIXCH: this movie has no file"))?;
            let owner = jstr(&d, &["ownerInfo", "id"]);
            let ts = jnum(m, &["published"]).map(|t| t as i64);
            Ok(Extracted::Video(Media {
                title: jstr(m, &["title"]).unwrap_or(id.clone()),
                id,
                extractor: "MixchMovie".into(),
                webpage_url: url.into(),
                uploader: jstr(&d, &["ownerInfo", "name"]),
                uploader_id: owner,
                like_count: jnum(m, &["favCount"]).map(|n| n as u64),
                view_count: jnum(&d, &["ownerInfo", "view"]).map(|n| n as u64),
                timestamp: ts,
                upload_date: ts.map(date_from_unix),
                thumbnail: jstr(m, &["thumbnailUrl"]),
                is_live: Some(false),
                formats: vec![Format::http("mp4", &file, "mp4")],
                ..Default::default()
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(kind("https://mixch.tv/u/16943797/live"), Some(Kind::Live("16943797".into())));
        assert_eq!(kind("https://mixch.tv/archive/421"), Some(Kind::Archive("421".into())));
        assert_eq!(kind("https://mixch.tv/m/Ve8KNkJ5"), Some(Kind::Movie("Ve8KNkJ5".into())));
        assert!(!matches("https://mixch.tv/u/abc"));
    }
}
