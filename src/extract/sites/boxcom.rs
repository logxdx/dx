//! Box shared links to a video (`<company>.app.box.com/s/<shared name>`, `.../s/<shared name>/file/<id>`, also
//! `ent.box.com`): the shared page's `Box.postStreamData` names the file, its size and whether the owner allows
//! downloading; the original file then comes from Box's shared-file download link. A file the owner only lets people
//! preview is streamed by Box as DASH with an access token on every segment, which dx's DASH downloader doesn't add,
//! so it answers UNSUPPORTED_URL with that reason. Password-protected links answer LOGIN_REQUIRED.

use crate::extract::util::{enc, host, json_after, jnum, jstr, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

pub fn matches(url: &str) -> bool {
    parse_ref(url).is_some()
}

/// (host, shared name, file id if the link names one).
fn parse_ref(url: &str) -> Option<(String, String, Option<String>)> {
    let u = url::Url::parse(url).ok()?;
    let h = u.host_str()?.to_ascii_lowercase();
    let b = host(url);
    if !(b == "app.box.com" || b == "ent.box.com" || b.ends_with(".app.box.com") || b.ends_with(".ent.box.com")) {
        return None;
    }
    let p = path_parts(url);
    if p.first().map(String::as_str) != Some("s") {
        return None;
    }
    let name = p.get(1).filter(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric()))?.clone();
    let file = match (p.get(2).map(String::as_str), p.get(3)) {
        (Some("file"), Some(id)) if id.chars().all(|c| c.is_ascii_digit()) => Some(id.clone()),
        _ => None,
    };
    Some((h, name, file))
}

/// The file item in the page data: the one the link names, or the shared item when it is a file.
fn file_item<'a>(data: &'a Value, file_id: Option<&str>) -> Option<&'a Value> {
    let shared = &data["/app-api/enduserapp/shared-item"];
    let id = match file_id {
        Some(id) => id.to_string(),
        None if jstr(shared, &["itemType"]).as_deref() == Some("file") => {
            shared["itemID"].as_u64().map(|n| n.to_string()).or_else(|| jstr(shared, &["itemID"]))?
        }
        None => return None,
    };
    let key = format!("/app-api/enduserapp/item/f_{id}");
    data[&key]["items"].as_array()?.iter().find(|i| i["id"].as_u64().map(|n| n.to_string()).as_deref() == Some(&id) || jstr(i, &["typedID"]).as_deref() == Some(&format!("f_{id}")))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (url, _) = crate::extract::util::unsmuggle_referer(url);
    let (h, name, file_id) = parse_ref(&url).ok_or_else(|| ExtractError::unsupported(&url))?;
    let (page_url, html) = http.get_text(&url, &[]).await?;
    let data = json_after(&html, "Box.postStreamData =").or_else(|| json_after(&html, "Box.postStreamData="));
    let Some(data) = data else {
        if html.contains("password") {
            return Err(ExtractError::login("Box: this shared link is password-protected"));
        }
        return Err(ExtractError::unavailable("Box: the shared link is gone or not public"));
    };
    let shared = &data["/app-api/enduserapp/shared-item"];
    let item = file_item(&data, file_id.as_deref()).ok_or_else(|| {
        if file_id.is_none() && jstr(shared, &["itemType"]).as_deref() == Some("folder") {
            ExtractError::new("UNSUPPORTED_URL", "Box: this link is a folder; open the video in it and pass that link (.../file/<id>)")
        } else {
            ExtractError::unavailable("Box: the file isn't in the shared page")
        }
    })?;
    let id = item["id"].as_u64().map(|n| n.to_string()).unwrap_or_default();
    let fname = jstr(item, &["name"]).unwrap_or_else(|| format!("{id}.mp4"));
    let can_download = item["grantedPermissions"]["itemDownload"].as_bool() == Some(true)
        && item["isDownloadBlockedByShieldAccessPolicy"].as_bool() != Some(true);
    if !can_download {
        return Err(ExtractError::new(
            "UNSUPPORTED_URL",
            "Box: the owner allows only previewing this file; Box streams previews as DASH with an access token on every segment, which dx doesn't add",
        ));
    }
    let dl = format!("https://{h}/index.php?rm=box_download_shared_file&shared_name={}&file_id=f_{id}", enc(&name));
    let ext = jstr(item, &["extension"]).unwrap_or_else(|| "mp4".into());
    let mut f = Format::http("source", &dl, &ext);
    f.filesize = jnum(item, &["itemSize"]).map(|s| s as u64);
    if matches!(ext.as_str(), "mp3" | "m4a" | "wav" | "flac" | "ogg" | "aac") {
        f = f.audio_only(&ext);
    }
    let title = fname.rsplit_once('.').map(|(t, _)| t.trim().to_string()).unwrap_or_else(|| fname.clone());
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title,
        extractor: "box".into(),
        webpage_url: page_url,
        description: jstr(item, &["description"]).filter(|d| !d.is_empty()),
        filename: Some(fname),
        formats: vec![f],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn refs_and_page_data() {
        let (h, n, f) = parse_ref("https://mlssoccer.app.box.com/s/0evd2o3e08l60lr4ygukepvnkord1o1x/file/510727257538").unwrap();
        assert_eq!((h.as_str(), n.as_str(), f.as_deref()), ("mlssoccer.app.box.com", "0evd2o3e08l60lr4ygukepvnkord1o1x", Some("510727257538")));
        assert!(parse_ref("https://utexas.app.box.com/s/2x6vanv85fdl8j2eqlcxmv0gp1wvps6e").is_some());
        assert!(parse_ref("https://thejacksonlaboratory.ent.box.com/s/2x09dm6vcg6y28o0oox1so4l0t8wzt6l/file/1536173056065").is_some());
        assert!(parse_ref("https://www.box.com/pricing").is_none());
        let d = json!({"/app-api/enduserapp/shared-item":{"itemID":98765,"itemType":"file"},
            "/app-api/enduserapp/item/f_98765":{"items":[{"typedID":"f_98765","id":98765,"name":"talk.mp4","itemSize":1234,"grantedPermissions":{"itemDownload":true}}]}});
        assert_eq!(jstr(file_item(&d, None).unwrap(), &["name"]).as_deref(), Some("talk.mp4"));
        assert!(file_item(&d, Some("1")).is_none());
    }
}
