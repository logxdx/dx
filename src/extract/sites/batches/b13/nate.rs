//! Nate TV (`tv.nate.com`): clips (`/clip/<n>`, MP4 files in 270p to 2160p from the clip API) and a programme's clips
//! (`/program/clips/<n>`, paged through the programme API).

use super::common::cap;
use crate::extract::util::{jnum, jstr, ju64};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

fn clip_id(url: &str) -> Option<String> {
    cap(r"^https?://tv\.nate\.com/clip/([0-9]+)", url, "")
}

fn program_id(url: &str) -> Option<String> {
    cap(r"^https?://tv\.nate\.com/program/clips/([0-9]+)", url, "")
}

pub fn matches(url: &str) -> bool {
    clip_id(url).is_some() || program_id(url).is_some()
}

/// The height of a quality code (the link's last two characters, `itemtypeid=3x`).
fn height(code: &str) -> Option<u32> {
    Some(match code {
        "36" => 2160,
        "35" => 1080,
        "34" => 720,
        "33" => 480,
        "32" => 360,
        "31" => 270,
        _ => return None,
    })
}

fn num_str(v: &Value, k: &str) -> Option<String> {
    match &v[k] {
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        _ => None,
    }
}

async fn clip(http: &Http, id: &str) -> Result<Extracted> {
    let d = http.get_json(&format!("https://tv.nate.com/api/v1/clip/{id}"), &[]).await.map_err(|e| match e.code {
        // A clip that is gone redirects to an error page.
        "EXTRACT_FAILED" => ExtractError::unavailable(format!("Nate TV: clip {id} not found")),
        _ => e,
    })?;
    let mut formats: Vec<Format> = Vec::new();
    for u in d["smcUriList"].as_array().into_iter().flatten().filter_map(|u| u.as_str()) {
        let code: String = u.chars().rev().take(2).collect::<Vec<_>>().into_iter().rev().collect();
        let mut f = Format::http(&code, u, "mp4");
        f.height = height(&code);
        f.preference = code.parse().ok();
        formats.push(f);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable(format!("Nate TV: clip {id} has no files")));
    }
    let date = jstr(&d, &["broadDate"]).or_else(|| jstr(&d, &["regDate"])).map(|s| s.chars().take(8).collect::<String>()).filter(|s| s.len() == 8);
    let program = jstr(&d, &["programTitle"]);
    let seq = num_str(&d, "programSeq");
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: jstr(&d, &["clipTitle"]).map(|t| t.trim().to_string()).unwrap_or_else(|| id.to_string()),
        extractor: "Nate".into(),
        webpage_url: format!("https://tv.nate.com/clip/{id}"),
        description: jstr(&d, &["synopsis"]),
        thumbnail: jstr(&d, &["contentImg"]),
        upload_date: date,
        age_limit: ju64(&d, &["targetAge"]).map(|a| a as u32),
        duration: jnum(&d, &["playTime"]),
        view_count: ju64(&d, &["playCount"]),
        uploader: program.clone(),
        channel: program,
        uploader_id: seq.clone(),
        channel_id: seq,
        tags: jstr(&d, &["hashTag"]).map(|t| t.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()).unwrap_or_default(),
        formats,
        ..Default::default()
    }))
}

async fn program(http: &Http, id: &str) -> Result<Extracted> {
    let mut entries = Vec::new();
    let mut title = None;
    for page in 1..=500 {
        let d = http.get_json(&format!("https://tv.nate.com/api/v1/program/{id}/clip/ranking?size=20&page={page}"), &[]).await?;
        for c in d["content"].as_array().into_iter().flatten() {
            let Some(seq) = num_str(c, "clipSeq") else { continue };
            if title.is_none() {
                title = jstr(c, &["programTitle"]);
            }
            entries.push(Entry {
                url: format!("https://tv.nate.com/clip/{seq}"),
                id: Some(seq),
                title: jstr(c, &["clipTitle"]).map(|t| t.trim().to_string()),
                duration: jnum(c, &["playTime"]),
                uploader: None,
            });
        }
        if d["last"].as_bool() != Some(false) {
            break;
        }
    }
    Ok(Extracted::Playlist(Playlist {
        id: id.to_string(),
        title: title.unwrap_or_else(|| id.to_string()),
        extractor: "NateProgram".into(),
        webpage_url: format!("https://tv.nate.com/program/clips/{id}"),
        uploader: None,
        entries,
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(id) = clip_id(url) {
        return clip(http, &id).await;
    }
    let id = program_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    program(http, &id).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(clip_id("https://tv.nate.com/clip/1848976").as_deref(), Some("1848976"));
        assert_eq!(program_id("https://tv.nate.com/program/clips/27987").as_deref(), Some("27987"));
        assert!(!matches("https://tv.nate.com/"));
        assert!(!matches("https://news.nate.com/view/20241010n1"));
        assert_eq!(height("35"), Some(1080));
        assert_eq!(height("xx"), None);
    }
}
