//! ownCloud public share links on the instances yt-dlp knows (`<x>.sciebo.de/s/<token>`, `sciebo.de/s/<token>`,
//! `cloud.uni-koblenz-landau.de/s/<token>`): the share page's hidden inputs give the file's name and its download link
//! (else `<share>/download`). A share protected by a password answers LOGIN_REQUIRED (dx has no `--video-password`).

use super::common::{attrs, media, rx, search};
use crate::extract::util::url_ext;
use crate::extract::{ExtractError, Extracted, Format, Http, Result};
use std::collections::BTreeMap;

fn token(url: &str) -> Option<String> {
    search(url, &[r"^https?://(?:(?:[^./]+\.)?sciebo\.de|cloud\.uni-koblenz-landau\.de)/s/([\w.-]+)"])
}

pub fn matches(url: &str) -> bool {
    token(url).is_some()
}

/// The page's `<input type="hidden">` fields by name (or id).
fn hidden_inputs(page: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for t in rx(r"(?is)<input\b[^>]*>").find_iter(page) {
        let a = attrs(t.as_str());
        if !a.get("type").is_some_and(|t| t.eq_ignore_ascii_case("hidden")) {
            continue;
        }
        if let (Some(name), Some(v)) = (a.get("name").or(a.get("id")), a.get("value")) {
            out.insert(name.clone(), v.clone());
        }
    }
    out
}

/// The share link's `download` sibling (`.../s/<token>` -> `.../s/<token>/download`), query and fragment dropped.
fn download_link(url: &str) -> String {
    let base = url.split(['?', '#']).next().unwrap_or(url);
    format!("{}/download", base.trim_end_matches('/'))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = token(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("ownCloud: this share does not exist or has expired"),
        _ => e,
    })?;
    if rx(r#"<label[^>]+for="password""#).is_match(&page) {
        return Err(ExtractError::login("ownCloud: this share is protected by a password, which dx can't send (no --video-password)"));
    }
    let inputs = hidden_inputs(&page);
    let name = inputs.get("filename").cloned().filter(|n| !n.is_empty());
    let dl = inputs.get("downloadURL").filter(|u| u.starts_with("http")).cloned().unwrap_or_else(|| download_link(url));
    let title = name.clone().unwrap_or_else(|| id.clone());
    let ext = name.as_deref().and_then(|n| n.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase())).or_else(|| url_ext(&dl)).unwrap_or_else(|| "mp4".into());
    let mut m = media("OwnCloud", &id, &title, url);
    let mut f = Format::http(&ext, &dl, &ext);
    f.filesize = inputs.get("filesize").and_then(|s| s.parse().ok());
    if inputs.get("mimetype").is_some_and(|t| t.starts_with("audio/")) {
        f.vcodec = Some("none".into());
    }
    m.formats = vec![f];
    m.filename = name;
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_inputs() {
        assert_eq!(token("https://ruhr-uni-bochum.sciebo.de/s/wWhqZzh9jTumVFN").as_deref(), Some("wWhqZzh9jTumVFN"));
        assert_eq!(token("https://cloud.uni-koblenz-landau.de/s/abc.d-e").as_deref(), Some("abc.d-e"));
        assert!(token("https://nextcloud.example.com/s/abc").is_none());
        let page = r#"<input type="hidden" name="filename" value="CmvpJST.mp4"><input type="hidden" id="downloadURL" value="https://x.sciebo.de/s/t/download"><input type="text" name="q" value="z">"#;
        let h = hidden_inputs(page);
        assert_eq!(h["filename"], "CmvpJST.mp4");
        assert_eq!(h["downloadURL"], "https://x.sciebo.de/s/t/download");
        assert!(!h.contains_key("q"));
        assert_eq!(download_link("https://x.sciebo.de/s/tok?dir=/"), "https://x.sciebo.de/s/tok/download");
    }
}
