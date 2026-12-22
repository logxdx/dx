//! MediaFire file pages (`mediafire.com/file/<key>/<name>/file`, `mediafire.com/?<key>`): the page's download button
//! holds the file's address (`http_dl::share_link` reads it). The file keeps its own name.

use super::filehost;
use crate::extract::{ExtractError, Extracted, Http, Result};
use crate::http_dl::share_link::{self, ShareLink};

pub fn matches(url: &str) -> bool {
    let h = crate::extract::util::host(url);
    (h == "mediafire.com" || h.ends_with(".mediafire.com") && !h.starts_with("download"))
        && matches!(share_link::recognise(url), Some(ShareLink::MediaFire(_)) | Some(ShareLink::NoFile(..)))
}

fn key(url: &str) -> Option<String> {
    let p = crate::extract::util::path_parts(url);
    match p.first().map(String::as_str) {
        Some("file" | "file_premium" | "download" | "view") => p.get(1).cloned(),
        None => url.split_once('?').map(|(_, q)| q.split('&').next().unwrap_or("").to_string()),
        _ => None,
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(ShareLink::NoFile(_, msg)) = share_link::recognise(url) {
        return Err(ExtractError::unavailable(msg));
    }
    let id = key(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let m = filehost::share_media(http, "mediafire", &id, url).await?;
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    #[test]
    fn links() {
        assert!(super::matches("https://www.mediafire.com/file/k4makp2pk726bmb/Fonts.zip/file"));
        assert!(super::matches("https://mediafire.com/?k4makp2pk726bmb"));
        assert!(!super::matches("https://download850.mediafire.com/abc/k4makp2pk726bmb/Fonts.zip"));
        assert_eq!(super::key("https://www.mediafire.com/file/k4makp2pk726bmb/Fonts.zip/file").as_deref(), Some("k4makp2pk726bmb"));
        assert_eq!(super::key("https://mediafire.com/?k4makp2pk726bmb").as_deref(), Some("k4makp2pk726bmb"));
    }
}
