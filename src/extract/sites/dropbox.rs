//! Dropbox shared links (`dropbox.com/s/<id>/<name>`, `/scl/fi/<id>/<name>?rlkey=`, `/sh/...` and `/scl/fo/...`
//! folders): the link with `dl=1` answers with the file (a folder comes as a zip of it), named by
//! `Content-Disposition`. A link whose owner turned downloads off, or that wants a password, answers a page instead.

use super::filehost;
use crate::extract::util::{host, path_parts};
use crate::extract::{ExtractError, Extracted, Http, Result};

pub fn matches(url: &str) -> bool {
    link_id(url).is_some()
}

fn link_id(url: &str) -> Option<String> {
    if host(url) != "dropbox.com" {
        return None;
    }
    let p = path_parts(url);
    let p: Vec<&str> = p.iter().map(String::as_str).skip_while(|s| *s == "e").collect();
    let id = match p.as_slice() {
        ["s" | "sh", id, ..] => id,
        ["scl", "fi" | "fo", id, ..] => id,
        _ => return None,
    };
    (id.len() >= 6 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')).then(|| id.to_string())
}

/// The link with `dl=1` (keeping `rlkey` and the rest) and without the embed prefix.
fn download_url(url: &str) -> Option<String> {
    let mut u = url::Url::parse(url).ok()?;
    if u.path().starts_with("/e/") {
        let p = u.path()[2..].to_string();
        u.set_path(&p);
    }
    let kept: Vec<(String, String)> = u.query_pairs().filter(|(k, _)| k != "dl" && k != "raw").map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
    u.set_query(None);
    u.set_fragment(None);
    {
        let mut q = u.query_pairs_mut();
        for (k, v) in &kept {
            q.append_pair(k, v);
        }
        q.append_pair("dl", "1");
    }
    Some(u.to_string())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = link_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let dl = download_url(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let p = http.peek(&dl, &[]).await?;
    if let Some(body) = &p.body {
        if body.contains("/sm/password") || p.url.contains("/sm/password") {
            return Err(ExtractError::login("this Dropbox link is protected by a password"));
        }
        return Err(ExtractError::unavailable("Dropbox shows a page instead of the file: the owner may have turned downloads off, or the link was removed"));
    }
    let name = p.filename.clone().or_else(|| crate::http_dl::content_disposition::filename_from_url(url));
    let mut m = filehost::file_media("dropbox", &id, url, &dl, name, p.size, p.content_type.as_deref());
    m.webpage_url = url.to_string();
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    #[test]
    fn links() {
        assert_eq!(super::link_id("https://www.dropbox.com/s/nelirfsxnmcfbfh/youtube-dl%20test.mp4?dl=0").as_deref(), Some("nelirfsxnmcfbfh"));
        assert_eq!(
            super::link_id("https://www.dropbox.com/e/scl/fi/r2kd2skcy5ylbbta5y1pz/DJI_0003.MP4?dl=0&rlkey=wcdg").as_deref(),
            Some("r2kd2skcy5ylbbta5y1pz")
        );
        assert_eq!(super::link_id("https://www.dropbox.com/sh/2mgpiuq7kv8nqdf/AABy-fW4dkydT4GmWi2mdOUDa?dl=0").as_deref(), Some("2mgpiuq7kv8nqdf"));
        assert_eq!(super::link_id("https://www.dropbox.com/home"), None);
        assert_eq!(
            super::download_url("https://www.dropbox.com/e/scl/fi/r2kd/DJI.MP4?dl=0&rlkey=wc").as_deref(),
            Some("https://www.dropbox.com/scl/fi/r2kd/DJI.MP4?rlkey=wc&dl=1")
        );
    }
}
