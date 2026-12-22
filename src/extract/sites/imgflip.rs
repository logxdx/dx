//! Imgflip GIFs (`imgflip.com/gif/<id>`, `i.imgflip.com/<id>.gif|.mp4`): every GIF is also stored as an MP4 next to
//! it; the page gives the title.

use crate::extract::util::{host, meta, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

fn gif_id(url: &str) -> Option<String> {
    let h = host(url);
    let p = path_parts(url);
    let id = match (h.as_str(), p.as_slice()) {
        ("imgflip.com", [g, id]) if g == "gif" => id.clone(),
        ("i.imgflip.com", [file]) if file.ends_with(".gif") || file.ends_with(".mp4") => file.rsplit_once('.')?.0.to_string(),
        _ => return None,
    };
    (!id.is_empty() && id.len() <= 12 && id.chars().all(|c| c.is_ascii_alphanumeric())).then_some(id)
}

pub fn matches(url: &str) -> bool {
    gif_id(url).is_some()
}

fn formats(id: &str) -> Vec<Format> {
    let mut mp4 = Format::http("mp4", &format!("https://i.imgflip.com/{id}.mp4"), "mp4");
    mp4.acodec = Some("none".into());
    let mut gif = Format::http("gif", &format!("https://i.imgflip.com/{id}.gif"), "gif");
    gif.acodec = Some("none".into());
    gif.vcodec = Some("gif".into());
    gif.preference = Some(-1);
    vec![mp4, gif]
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = gif_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let page = format!("https://imgflip.com/gif/{id}");
    let (_, html) = match http.get_text(&page, &[]).await {
        Ok(x) => x,
        Err(e) if e.code == "NOT_FOUND" => return Err(ExtractError::unavailable(format!("Imgflip: GIF {id} not found"))),
        Err(e) => return Err(e),
    };
    if meta(&html, &["og:video"]).is_none() {
        return Err(ExtractError::unavailable(format!("Imgflip: {id} is an image, not a GIF")));
    }
    let mut fs = formats(&id);
    let w = meta(&html, &["og:video:width"]).and_then(|x| x.parse().ok());
    let h = meta(&html, &["og:video:height"]).and_then(|x| x.parse().ok());
    for f in &mut fs {
        f.width = w;
        f.height = h;
    }
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: meta(&html, &["og:title"]).filter(|t| !t.trim().is_empty()).unwrap_or_else(|| id.clone()),
        extractor: "imgflip".into(),
        webpage_url: page,
        thumbnail: Some(format!("https://i.imgflip.com/2/{id}.jpg")),
        formats: fs,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids() {
        assert_eq!(gif_id("https://imgflip.com/gif/b8jsst").as_deref(), Some("b8jsst"));
        assert_eq!(gif_id("https://i.imgflip.com/b8jsst.mp4").as_deref(), Some("b8jsst"));
        assert_eq!(gif_id("https://imgflip.com/i/b8m5pc"), None);
        assert_eq!(gif_id("https://imgflip.com/memegenerator"), None);
        assert_eq!(formats("b8jsst")[0].url, "https://i.imgflip.com/b8jsst.mp4");
    }
}
