//! OneDrive and SharePoint links shared with anyone (`1drv.ms/u/...`, `onedrive.live.com/...?resid=`,
//! `<tenant>.sharepoint.com/:u:/...`): the link with `download=1` redirects to the file when the cookies its hops set go
//! along (`http_dl::share_link` follows them). The file keeps its own name.

use super::filehost;
use crate::extract::{ExtractError, Extracted, Http, Result};
use crate::http_dl::share_link::{self, ShareLink};

pub fn matches(url: &str) -> bool {
    let h = crate::extract::util::host(url);
    (h == "1drv.ms" || h == "onedrive.live.com" || h.ends_with(".sharepoint.com"))
        && matches!(share_link::recognise(url), Some(ShareLink::OneDrive(_)) | Some(ShareLink::NoFile(..)))
}

/// A stable id: the share token of a short link, else the `resid`, else the path's last part.
fn id_of(url: &str) -> String {
    if let Some(r) = crate::extract::util::query_param(url, "resid") {
        return r;
    }
    crate::extract::util::path_parts(url).last().cloned().unwrap_or_else(|| "onedrive".into())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(ShareLink::NoFile(_, msg)) = share_link::recognise(url) {
        return Err(ExtractError::unavailable(msg));
    }
    let m = filehost::share_media(http, "onedrive", &id_of(url), url).await?;
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    #[test]
    fn links() {
        assert!(super::matches("https://1drv.ms/u/s!AkSxI62eEcpbiHLweuem6riY6lVK"));
        assert!(super::matches("https://1drv.ms/f/s!AkSxI62eEcpbgQB3Zx9d4yXQnOqR"));
        assert!(super::matches("https://onedrive.live.com/download?resid=5BCA119EAD23B144%211138&authkey=%21AB"));
        assert!(!super::matches("https://onedrive.live.com/about/en-us/"));
        assert_eq!(super::id_of("https://1drv.ms/u/s!AkSxI62eEcpbiHLweuem6riY6lVK?e=abc"), "s!AkSxI62eEcpbiHLweuem6riY6lVK");
    }
}
