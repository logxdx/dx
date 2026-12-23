//! Skeb (`skeb.jp/@<creator>/works/<n>`): a commissioned work's video or voice previews through the site's API. A
//! work with one preview is that video or audio; a work with several is a playlist of them
//! (`<work link>#dx-item=<n>`). Skeb answers new visitors with a "Loading app..." cookie check (a script that sets a
//! `request_key` cookie), which dx doesn't run: pass `--cookies` from a browser that opened skeb.jp.

use crate::extract::util::{host, jnum, jstr, path_parts};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use serde_json::Value;

/// (creator, work number, preview index from a `#dx-item=` fragment).
fn parts(url: &str) -> Option<(String, String, Option<usize>)> {
    if host(url) != "skeb.jp" {
        return None;
    }
    let p = path_parts(url);
    match p.as_slice() {
        [u, w, n, ..] if u.starts_with('@') && u.len() > 1 && w == "works" && !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) => {
            let item = url.split_once("#dx-item=").and_then(|(_, i)| i.parse().ok());
            Some((u[1..].to_string(), n.clone(), item))
        }
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    parts(url).is_some()
}

fn clean(s: &str) -> String {
    let no_tags = crate::extract::util::regex_cached(r"<[^>]+>").map(|r| r.replace_all(s, "").into_owned()).unwrap_or_else(|_| s.to_string());
    crate::extract::util::html_unescape(no_tags.trim())
}

/// The previews Skeb serves as media (mp4, mp3, wav), with their 1-based position among all previews.
fn previews(works: &Value) -> Vec<(usize, &Value)> {
    works["previews"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| jstr(p, &["url"]).is_some_and(|u| u.starts_with("http")))
        .enumerate()
        .map(|(i, p)| (i + 1, p))
        .filter(|(_, p)| matches!(p["information"]["extension"].as_str(), Some("mp3" | "mp4" | "wav")))
        .collect()
}

fn media(works: &Value, preview: &Value, idx: usize, user: &str, work: &str, page: &str) -> Media {
    let ext = preview["information"]["extension"].as_str().unwrap_or("mp4").to_string();
    let mut f = Format::http(&ext, preview["url"].as_str().unwrap_or_default(), &ext);
    if ext != "mp4" {
        f = f.audio_only(&ext);
    }
    let info = &preview["information"];
    f.width = jnum(info, &["width"]).map(|x| x as u32);
    f.height = jnum(info, &["height"]).map(|x| x as u32);
    f.fps = jnum(info, &["frame_rate"]);
    let mut subtitles = std::collections::BTreeMap::new();
    if let Some(vtt) = jstr(preview, &["vtt_url"]).filter(|u| u.starts_with("http")) {
        subtitles.insert("ja".to_string(), vec![Subtitle { url: vtt, ext: "vtt".into(), name: None }]);
    }
    Media {
        id: jstr(preview, &["id"]).unwrap_or_else(|| format!("{work}-{idx}")),
        title: format!("{work}-{idx}"),
        extractor: "Skeb".into(),
        webpage_url: page.to_string(),
        uploader: jstr(works, &["creator", "name"]),
        uploader_id: Some(user.to_string()),
        description: jstr(works, &["source_body"]).or_else(|| jstr(works, &["body"])).map(|b| clean(&b)).filter(|b| !b.is_empty()),
        tags: works["tag_list"].as_array().map(|a| a.iter().filter_map(|t| t.as_str().filter(|s| !s.is_empty()).map(str::to_string)).collect()).unwrap_or_default(),
        formats: vec![f],
        subtitles,
        ..Default::default()
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (user, work, item) = parts(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let api = format!("https://skeb.jp/api/users/{user}/works/{work}");
    let (status, works) = match http.get_json_status(&api, &[("Accept", "application/json"), ("Authorization", "Bearer null")]).await {
        Ok(r) => r,
        // The cookie check answers 429 with an HTML page.
        Err(e) if e.message.contains("429") || e.code == "EXTRACT_FAILED" => return Err(ExtractError::blocked("skeb.jp")),
        Err(e) => return Err(e),
    };
    if status == 429 {
        return Err(ExtractError::blocked("skeb.jp"));
    }
    if status == 404 {
        return Err(ExtractError::unavailable("Skeb: no such work"));
    }
    if status >= 400 {
        return Err(ExtractError::new("HTTP_STATUS", format!("Skeb answered {status}")));
    }
    let page = format!("https://skeb.jp/@{user}/works/{work}");
    let list = previews(&works);
    if let Some(i) = item {
        let (idx, p) = list.iter().find(|(idx, _)| *idx == i).ok_or_else(|| ExtractError::unavailable("Skeb: no such preview"))?;
        return Ok(Extracted::Video(media(&works, p, *idx, &user, &work, url)));
    }
    match list.as_slice() {
        [] => Err(ExtractError::unavailable("Skeb: this work has no video or audio preview")),
        [(idx, p)] => Ok(Extracted::Video(media(&works, p, *idx, &user, &work, &page))),
        many => Ok(Extracted::Playlist(Playlist {
            id: work.clone(),
            title: work.clone(),
            extractor: "Skeb".into(),
            webpage_url: page.clone(),
            uploader: jstr(&works, &["creator", "name"]),
            entries: many
                .iter()
                .map(|(idx, p)| Entry { url: format!("{page}#dx-item={idx}"), id: jstr(p, &["id"]), title: Some(format!("{work}-{idx}")), ..Default::default() })
                .collect(),
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls() {
        assert_eq!(parts("https://skeb.jp/@riiru_wm/works/10"), Some(("riiru_wm".into(), "10".into(), None)));
        assert_eq!(parts("https://skeb.jp/@Rizu_panda_cube/works/626#dx-item=2"), Some(("Rizu_panda_cube".into(), "626".into(), Some(2))));
        assert!(!matches("https://skeb.jp/@riiru_wm"));
        assert!(!matches("https://skeb.jp/works/10"));
    }

    #[test]
    fn preview_list() {
        let w = json!({"previews": [
            {"id": 1, "url": "https://si.skeb.jp/a.png", "information": {"extension": "png"}},
            {"id": 2, "url": "https://si.skeb.jp/b.mp4", "information": {"extension": "mp4", "width": 1280, "height": 720, "frame_rate": 30}},
            {"id": 3, "url": "https://si.skeb.jp/c.wav", "vtt_url": "https://si.skeb.jp/c.vtt", "information": {"extension": "wav"}}
        ], "creator": {"name": "N"}, "body": "<p>Hi &amp; bye</p>", "tag_list": ["a", ""]});
        let l = previews(&w);
        assert_eq!(l.iter().map(|x| x.0).collect::<Vec<_>>(), vec![2, 3]);
        let m = media(&w, l[1].1, l[1].0, "u", "13", "https://skeb.jp/@u/works/13");
        assert_eq!(m.title, "13-3");
        assert_eq!(m.id, "3");
        assert!(m.formats[0].is_audio_only());
        assert_eq!(m.description.as_deref(), Some("Hi & bye"));
        assert_eq!(m.tags, vec!["a".to_string()]);
        assert!(m.subtitles.contains_key("ja"));
    }
}
