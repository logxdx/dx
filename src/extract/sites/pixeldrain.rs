//! Pixeldrain files and lists (`pixeldrain.com/u/<id>`, `/l/<id>`, `/api/file/<id>`) through its public API: a file's
//! info names it, `/api/file/<id>?download` serves it. A list is a playlist (`#item=N` picks one of it). A file the
//! host holds back behind a captcha (hotlink protection after heavy use) says so; dx doesn't solve captchas.

use super::filehost;
use crate::extract::util::{date_from_unix, host, path_parts, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};
use serde_json::Value;

pub fn matches(url: &str) -> bool {
    target(url).is_some()
}

fn is_host(h: &str) -> bool {
    matches!(h, "pixeldrain.com" | "pixeldrain.net" | "pixeldra.in")
}

/// ("u" or "l", id).
fn target(url: &str) -> Option<(&'static str, String)> {
    if !is_host(&host(url)) {
        return None;
    }
    let p = path_parts(url);
    let (kind, id) = match p.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["u", id, ..] | ["api", "file", id, ..] => ("u", id.to_string()),
        ["l", id, ..] | ["api", "list", id, ..] => ("l", id.to_string()),
        _ => return None,
    };
    (id.len() >= 4 && id.chars().all(|c| c.is_ascii_alphanumeric())).then_some((kind, id))
}

fn check(d: &Value) -> Result<()> {
    if d["success"].as_bool() == Some(false) {
        return Err(match d["value"].as_str() {
            Some("not_found") => ExtractError::new("NOT_FOUND", "Pixeldrain: this file was deleted, or the link is wrong"),
            _ => ExtractError::unavailable(format!("Pixeldrain: {}", d["message"].as_str().unwrap_or("unavailable"))),
        });
    }
    Ok(())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (kind, id) = target(url).ok_or_else(|| ExtractError::unsupported(url))?;
    if kind == "l" {
        let (_, d) = http.get_json_status(&format!("https://pixeldrain.com/api/list/{id}"), &[]).await?;
        check(&d)?;
        let files = d["files"].as_array().cloned().unwrap_or_default();
        let pick = url.split_once("#item=").and_then(|(_, n)| n.parse::<usize>().ok());
        if let Some(f) = pick.and_then(|i| files.get(i)) {
            let fid = f["id"].as_str().unwrap_or_default();
            return Ok(Extracted::Url { url: format!("https://pixeldrain.com/u/{fid}") });
        }
        return Ok(Extracted::Playlist(Playlist {
            id: id.clone(),
            title: d["title"].as_str().unwrap_or(&id).to_string(),
            extractor: "pixeldrain".into(),
            webpage_url: format!("https://pixeldrain.com/l/{id}"),
            uploader: None,
            entries: files
                .iter()
                .filter_map(|f| {
                    let fid = f["id"].as_str()?;
                    Some(Entry {
                        url: format!("https://pixeldrain.com/u/{fid}"),
                        id: Some(fid.to_string()),
                        title: f["name"].as_str().map(str::to_string),
                        ..Default::default()
                    })
                })
                .collect(),
        }));
    }
    let (_, d) = http.get_json_status(&format!("https://pixeldrain.com/api/file/{id}/info"), &[]).await?;
    check(&d)?;
    let availability = d["availability"].as_str().unwrap_or("");
    if availability.contains("captcha") {
        return Err(ExtractError::new(
            "RATE_LIMITED",
            format!("Pixeldrain wants a captcha for this file now ({availability}), which dx doesn't solve; try later"),
        ));
    }
    if d["can_download"].as_bool() == Some(false) {
        return Err(ExtractError::unavailable(format!("Pixeldrain: {}", d["availability_message"].as_str().unwrap_or("this file can't be downloaded"))));
    }
    let name = d["name"].as_str().map(str::to_string);
    let mut m = filehost::file_media(
        "pixeldrain",
        &id,
        &format!("https://pixeldrain.com/u/{id}"),
        &format!("https://pixeldrain.com/api/file/{id}?download"),
        name,
        d["size"].as_u64(),
        d["mime_type"].as_str(),
    );
    m.timestamp = d["date_upload"].as_str().and_then(unix_from_iso);
    m.upload_date = m.timestamp.map(date_from_unix);
    m.view_count = d["views"].as_u64();
    m.thumbnail = Some(format!("https://pixeldrain.com/api/file/{id}/thumbnail"));
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    #[test]
    fn links() {
        assert_eq!(super::target("https://pixeldrain.com/u/QfmACJAG"), Some(("u", "QfmACJAG".into())));
        assert_eq!(super::target("https://pixeldrain.com/api/file/QfmACJAG?download"), Some(("u", "QfmACJAG".into())));
        assert_eq!(super::target("https://pixeldrain.com/l/abcd1234#item=2"), Some(("l", "abcd1234".into())));
        assert_eq!(super::target("https://pixeldrain.com/about"), None);
    }
}
