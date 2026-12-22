//! Shared pieces of the file-host extractors (Drive, Dropbox, MediaFire, Pixeldrain, ...): a file as a one-format
//! media item that keeps the host's file name, and share links read to the file behind them with the engine's own
//! share-link reader (`http_dl::share_link`), which the download then uses again.

use crate::extract::util::mime_ext;
use crate::extract::{ExtractError, Format, Http, Media, Result};
use crate::http_dl::client::Client;
use crate::http_dl::share_link::{self, ResolveFail, ShareProblem};

/// The extension of a file name, lower-case (`""` when it has none).
pub fn ext_of(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((stem, e)) if !stem.is_empty() && !e.is_empty() && e.len() <= 10 && e.chars().all(|c| c.is_ascii_alphanumeric()) => {
            e.to_ascii_lowercase()
        }
        _ => String::new(),
    }
}

/// A downloadable file as a media item: titled after the file name, its one format named `file`.
pub fn file_media(extractor: &str, id: &str, webpage_url: &str, url: &str, filename: Option<String>, size: Option<u64>, mime: Option<&str>) -> Media {
    let filename = filename.map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
    let ext = match &filename {
        Some(n) => ext_of(n),
        None => mime
            .and_then(|m| mime_ext(m).or_else(|| crate::http_dl::content_disposition::extension_for_content_type(m)))
            .map(str::to_string)
            .unwrap_or_else(|| "bin".into()),
    };
    let title = match &filename {
        Some(n) if !ext.is_empty() => n[..n.len() - ext.len() - 1].to_string(),
        Some(n) => n.clone(),
        None => id.to_string(),
    };
    let mut f = Format::http("file", url, &ext);
    f.filesize = size;
    if is_audio_ext(&ext) {
        f.vcodec = Some("none".into());
    }
    Media {
        id: id.to_string(),
        title,
        extractor: extractor.to_string(),
        webpage_url: webpage_url.to_string(),
        formats: vec![f],
        filename,
        ..Default::default()
    }
}

fn is_audio_ext(e: &str) -> bool {
    matches!(e, "mp3" | "m4a" | "aac" | "flac" | "ogg" | "opus" | "wav" | "wma" | "alac" | "aiff")
}

/// What a share link (Drive, MediaFire, OneDrive) leads to: the file's own address and the cookie to send with it.
pub async fn read_share(http: &Http, url: &str) -> Result<share_link::Resolved> {
    let link = share_link::recognise(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let client = Client::plain(http.no_redirect_client().clone());
    share_link::resolve(&client, &link, Some(&http.user_agent), None).await.map_err(|f| match f {
        ResolveFail::Problem(p, msg) => match p {
            ShareProblem::Private => ExtractError::login(msg),
            ShareProblem::Quota => ExtractError::new("RATE_LIMITED", msg),
            ShareProblem::Gone => ExtractError::new("NOT_FOUND", msg),
            ShareProblem::NotAFile | ShareProblem::Folder => ExtractError::unavailable(msg),
            ShareProblem::Changed => ExtractError::parse(msg),
        },
        ResolveFail::Status(s, _) => ExtractError::new("HTTP_STATUS", format!("{url} answered {s}")),
        ResolveFail::TimedOut => ExtractError::new("NETWORK", format!("{url}: timed out")),
        ResolveFail::Send(e) => {
            let mut s = e.to_string();
            let mut src = std::error::Error::source(&e);
            while let Some(inner) = src {
                s = format!("{s}: {inner}");
                src = inner.source();
            }
            ExtractError::new("NETWORK", format!("{url}: {s}"))
        }
    })
}

/// A share link as a file: read to the file to learn its name and size; the download keeps the share link, which the
/// engine reads again (its signed address runs out).
pub async fn share_media(http: &Http, extractor: &str, id: &str, url: &str) -> Result<Media> {
    let found = read_share(http, url).await?;
    let cookie = found.cookie.clone();
    let headers: Vec<(&str, &str)> = cookie.as_deref().map(|c| vec![("Cookie", c)]).unwrap_or_default();
    let p = http.peek(&found.url, &headers).await?;
    let name = p.filename.clone().or_else(|| crate::http_dl::content_disposition::filename_from_url(&p.url));
    Ok(file_media(extractor, id, url, url, name, p.size, p.content_type.as_deref()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn names() {
        assert_eq!(super::ext_of("Big Buck Bunny.mp4"), "mp4");
        assert_eq!(super::ext_of("a.tar.GZ"), "gz");
        assert_eq!(super::ext_of("README"), "");
        assert_eq!(super::ext_of(".bashrc"), "");
        let m = super::file_media("x", "id1", "https://h/p", "https://h/f", Some("Big Buck Bunny.mp4".into()), Some(5), None);
        assert_eq!((m.title.as_str(), m.formats[0].ext.as_str(), m.filename.as_deref()), ("Big Buck Bunny", "mp4", Some("Big Buck Bunny.mp4")));
        let m = super::file_media("x", "id1", "https://h/p", "https://h/f", None, None, Some("application/zip"));
        assert_eq!((m.title.as_str(), m.formats[0].ext.as_str()), ("id1", "zip"));
    }
}
