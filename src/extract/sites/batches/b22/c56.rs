//! 56.com videos (`56.com/u<n>/v_<id>.html`, `play_album-...-<id>.html`), as yt-dlp's 56.com: a page that carries
//! `sohuVideoInfo` is handed to Sohu; else the `vxml.56.com` JSON lists the files.

use super::common::{rx, search};
use crate::extract::util::{jnum, jstr, ju64};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

fn text_id(url: &str) -> Option<String> {
    rx(r"^https?://(?:(?:www|player)\.)?56\.com/(?:.+?/)?(?:v_|(?:play_album.+-))(.+?)\.(?:html|swf)")
        .captures(url)
        .map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    text_id(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let tid = text_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, page) = http.get_text(url, &[]).await?;
    if final_url.contains("/404.html") {
        return Err(ExtractError::unavailable("56.com: this video was deleted"));
    }
    if let Some(info) = search(&page, &[r"var\s+sohuVideoInfo\s*=\s*(\{[^}]+\});"]) {
        if let Some(u) = search(&info, &[r#"\burl\s*:\s*['"]([^'"]+)"#]) {
            return Ok(Extracted::Url { url: u });
        }
    }
    let v = http.get_json(&format!("http://vxml.56.com/json/{tid}/"), &[]).await?;
    let info = match v.get("info") {
        Some(i) if i.is_object() => i,
        _ => {
            let msg = jstr(&v, &["msg"]).unwrap_or_else(|| "no video info".into());
            return Err(ExtractError::unavailable(format!("56.com: {msg}")));
        }
    };
    let mut formats = Vec::new();
    for f in info.get("rfiles").and_then(|a| a.as_array()).into_iter().flatten() {
        let Some(u) = jstr(f, &["url"]) else { continue };
        let ty = jstr(f, &["type"]).unwrap_or_else(|| "http".into());
        let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| "flv".into());
        let mut fmt = Format::http(&ty, &u, &ext);
        fmt.filesize = ju64(f, &["filesize"]).or_else(|| jstr(f, &["filesize"])?.parse().ok());
        formats.push(fmt);
    }
    let id = jstr(info, &["vid"]).or_else(|| ju64(info, &["vid"]).map(|n| n.to_string())).unwrap_or(tid);
    Ok(Extracted::Video(Media {
        title: jstr(info, &["Subject"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: "56.com".into(),
        webpage_url: final_url,
        duration: jnum(info, &["duration"]).or_else(|| jstr(info, &["duration"])?.parse().ok()).map(|ms| ms / 1000.0),
        thumbnail: jstr(info, &["bimg"]).or_else(|| jstr(info, &["img"])),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(text_id("http://www.56.com/u39/v_OTM0NDA3MTY.html").as_deref(), Some("OTM0NDA3MTY"));
        assert_eq!(text_id("http://www.56.com/u47/v_MTM5NjQ5ODc2.html").as_deref(), Some("MTM5NjQ5ODc2"));
        assert!(matches("http://player.56.com/v_OTM0NDA3MTY.swf"));
        assert!(!matches("http://www.56.com/"));
    }
}
