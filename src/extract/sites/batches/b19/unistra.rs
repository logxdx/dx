//! UTV, the Université de Strasbourg's video site (`utv.unistra.fr/video.php?id_video=<n>`): the player's SD and HD
//! MP4 files.

use super::common::{find_all, search, search_html};
use crate::extract::util::query_param;
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

fn video_id(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    if !matches!(u.scheme(), "http" | "https") || u.host_str() != Some("utv.unistra.fr") || !matches!(u.path(), "/index.php" | "/video.php") {
        return None;
    }
    query_param(url, "id_video").filter(|i| !i.is_empty() && i.chars().all(|c| c.is_ascii_digit()))
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn formats(html: &str) -> Vec<Format> {
    let mut files = find_all(html, r#"file\s*:\s*"(/[^"]+)""#);
    files.sort();
    files.dedup();
    files
        .iter()
        .map(|p| {
            let hd = p.ends_with("-HD.mp4");
            let mut f = Format::http(if hd { "HD" } else { "SD" }, &format!("http://vod-flash.u-strasbg.fr:8080{p}"), "mp4");
            f.preference = Some(if hd { 1 } else { 0 });
            f
        })
        .collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await?;
    let formats = formats(&html);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("UTV: no video on this page"));
    }
    Ok(Extracted::Video(Media {
        title: search_html(&html, &[r"<title>UTV - (.*?)</"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: "Unistra".into(),
        webpage_url: url.to_string(),
        description: search_html(&html, &[r#"(?s)<meta name="Description" content="(.*?)""#]),
        thumbnail: search(&html, &[r#"image: "(.*?)""#]),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_files() {
        assert_eq!(video_id("http://utv.unistra.fr/video.php?id_video=154").as_deref(), Some("154"));
        assert_eq!(video_id("http://utv.unistra.fr/index.php?id_video=437").as_deref(), Some("437"));
        assert!(video_id("http://utv.unistra.fr/video.php?id=1").is_none());
        let f = formats(r#"file: "/a/154.mp4", x, file : "/a/154-HD.mp4", file: "/a/154.mp4""#);
        assert_eq!(f.len(), 2);
        let hd = f.iter().find(|x| x.format_id == "HD").unwrap();
        assert_eq!(hd.url, "http://vod-flash.u-strasbg.fr:8080/a/154-HD.mp4");
    }
}
