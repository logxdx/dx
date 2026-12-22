//! Google Drive files shared with anyone who has the link (`drive.google.com/file/d/<id>`, `open?id=`, `uc?id=`,
//! `drive.usercontent.google.com/download?id=`). The file comes from Drive's download address; a file too large for
//! Drive's virus scan answers a warning page whose download form leads on to it (`http_dl::share_link` reads both).
//! The file keeps its own name. Folders, and Docs/Sheets/Slides (which have no file), say so.

use super::filehost;
use crate::extract::{ExtractError, Extracted, Http, Result};
use crate::http_dl::share_link::{self, ShareLink};

pub fn matches(url: &str) -> bool {
    matches!(share_link::recognise(url), Some(ShareLink::DriveFile(..)) | Some(ShareLink::NoFile(..)))
        && crate::extract::util::host(url).ends_with("google.com")
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = match share_link::recognise(url) {
        Some(ShareLink::DriveFile(id, ..)) => id,
        Some(ShareLink::NoFile(_, msg)) => return Err(ExtractError::unavailable(msg)),
        _ => return Err(ExtractError::unsupported(url)),
    };
    let mut m = filehost::share_media(http, "googledrive", &id, url).await?;
    m.webpage_url = format!("https://drive.google.com/file/d/{id}/view");
    m.thumbnail = Some(format!("https://drive.google.com/thumbnail?id={id}&sz=w1280"));
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    #[test]
    fn links() {
        assert!(super::matches("https://drive.google.com/file/d/0ByeS4oOUV-49Zzh4R1J6R09zazQ/edit?pli=1"));
        assert!(super::matches("https://drive.google.com/uc?id=1IP0o8dHcQrIHGgVyp0Ofvx2cGfLzyO1x"));
        assert!(super::matches("https://drive.usercontent.google.com/download?id=0ByeS4oOUV-49Zzh4R1J6R09zazQ"));
        assert!(super::matches("https://drive.google.com/drive/folders/1dQ4sx0-__Nvg65rxTSgQrl7VyW_FZ9QI"));
        assert!(!super::matches("https://www.google.com/search?q=x"));
        assert!(!super::matches("https://mediafire.com/file/k4makp2pk726bmb/Fonts.zip/file"));
    }
}
