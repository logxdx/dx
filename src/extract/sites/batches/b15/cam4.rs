//! CAM4 live rooms (`cam4.com/<room>`, also on the country subdomains): the room's live HLS from
//! `rest/v1.0/profile/<room>/streamInfo`. A room that is not broadcasting answers NOT_LIVE.

use crate::extract::util::{host, jstr, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

/// Site pages that look like room names.
const PAGES: [&str; 20] = [
    "directory", "female", "male", "couple", "couples", "trans", "tags", "tag", "login", "signup", "rest", "api",
    "terms", "privacy", "help", "support", "affiliate", "about", "broadcast", "search",
];

pub fn matches(url: &str) -> bool {
    room(url).is_some()
}

fn room(url: &str) -> Option<String> {
    let h = host(url);
    let sub_ok = h == "cam4.com" || h.strip_suffix(".cam4.com").is_some_and(|s| !s.contains('.') && !s.is_empty());
    if !sub_ok {
        return None;
    }
    match path_parts(url).as_slice() {
        [name] if !name.is_empty()
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            && !PAGES.contains(&name.to_ascii_lowercase().as_str()) =>
        {
            Some(name.clone())
        }
        _ => None,
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let name = room(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let api = format!("https://www.cam4.com/rest/v1.0/profile/{name}/streamInfo");
    // CAM4's API drops about every other fresh connection; a couple of retries get through.
    let mut tries = 0;
    let (status, info) = loop {
        tries += 1;
        match http.get_json_status(&api, &[("Referer", "https://www.cam4.com/")]).await {
            Ok(x) => break x,
            // An offline room answers 204 with no body.
            Err(e) if e.code == "EXTRACT_FAILED" => break (204, serde_json::Value::Null),
            Err(e) if e.code == "NETWORK" && tries < 4 => continue,
            Err(e) => return Err(e),
        }
    };
    if status == 404 {
        return Err(ExtractError::unavailable(format!("CAM4: no room named {name}")));
    }
    let Some(hls) = jstr(&info, &["cdnURL"]).filter(|u| u.starts_with("http")) else {
        return Err(ExtractError::new("NOT_LIVE", format!("CAM4: {name} is not live now")));
    };
    Ok(Extracted::Video(Media {
        id: name.clone(),
        title: name.clone(),
        extractor: "CAM4".into(),
        webpage_url: format!("https://www.cam4.com/{name}"),
        uploader: Some(name.clone()),
        is_live: Some(true),
        age_limit: Some(18),
        thumbnail: Some(format!("https://snapshots.xcdnpro.com/thumbnails/{name}")),
        formats: vec![Format::hls("hls", &hls)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::room;

    #[test]
    fn links() {
        assert_eq!(room("https://www.cam4.com/foxynesss").as_deref(), Some("foxynesss"));
        assert_eq!(room("https://de.cam4.com/Cosmic_Secret").as_deref(), Some("Cosmic_Secret"));
        assert_eq!(room("https://www.cam4.com/female"), None);
        assert_eq!(room("https://www.cam4.com/rest/v1.0/profile/x/streamInfo"), None);
        assert_eq!(room("https://www.cam4.com/"), None);
        assert_eq!(room("https://cam4.com.evil.example/x"), None);
    }
}
