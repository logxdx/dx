//! GIPHY GIFs, stickers and clips (`giphy.com/gifs/<slug>-<id>`, `/stickers/...`, `/clips/...`, `/embed/<id>`,
//! `media.giphy.com/media/<id>/giphy.gif`, `i.giphy.com/<id>.gif`). Every GIF has an MP4 rendition at a fixed address;
//! the page's `og:video` (a clip's, with sound) comes first when there is one.

use crate::extract::util::{host, meta, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

pub fn matches(url: &str) -> bool {
    target(url).is_some()
}

/// (id, page kind: "gifs", "stickers" or "clips").
fn target(url: &str) -> Option<(String, &'static str)> {
    let h = host(url);
    let p = path_parts(url);
    let ok = |id: &str| id.len() >= 8 && id.len() <= 40 && id.chars().all(|c| c.is_ascii_alphanumeric());
    let last_dash = |s: &str| s.rsplit('-').next().unwrap_or(s).to_string();
    let (id, kind) = if h == "giphy.com" {
        match p.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
            ["gifs", .., slug] => (last_dash(slug), "gifs"),
            ["stickers", .., slug] => (last_dash(slug), "stickers"),
            ["clips", .., slug] => (last_dash(slug), "clips"),
            ["embed", id, ..] => (id.to_string(), "gifs"),
            _ => return None,
        }
    } else if h.ends_with(".giphy.com") && h.starts_with("media") || h == "i.giphy.com" {
        // media*.giphy.com/media/[v1.<token>/]<id>/giphy.gif, i.giphy.com/<id>.gif
        let id = if h == "i.giphy.com" { p.first()?.split('.').next()?.to_string() } else { p.get(p.len().checked_sub(2)?)?.clone() };
        (id, "gifs")
    } else {
        return None;
    };
    ok(&id).then_some((id, kind))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (id, kind) = target(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let page = format!("https://giphy.com/{kind}/{id}");
    let (final_url, html) = http.get_text(&page, &[]).await?;
    let mut formats = Vec::new();
    let w = meta(&html, &["og:video:width"]).and_then(|x| x.parse().ok());
    let h = meta(&html, &["og:video:height"]).and_then(|x| x.parse().ok());
    if let Some(v) = meta(&html, &["og:video:secure_url", "og:video"]).filter(|v| v.contains(".mp4")) {
        let mut f = Format::http("mp4", &v, "mp4");
        f.width = w;
        f.height = h;
        f.preference = Some(1);
        if kind != "clips" {
            f.acodec = Some("none".into());
        }
        formats.push(f);
    }
    if formats.is_empty() {
        let mut f = Format::http("mp4", &format!("https://media.giphy.com/media/{id}/giphy.mp4"), "mp4");
        f.acodec = Some("none".into());
        formats.push(f);
    }
    if kind != "clips" {
        let mut g = Format::http("gif", &format!("https://media.giphy.com/media/{id}/giphy.gif"), "gif");
        g.vcodec = Some("gif".into());
        g.acodec = Some("none".into());
        g.preference = Some(-10);
        formats.push(g);
    }
    let title = meta(&html, &["og:title", "twitter:title"])
        .map(|t| t.trim_end_matches(" - Find & Share on GIPHY").trim_end_matches(" - Find &amp; Share on GIPHY").to_string())
        .unwrap_or_else(|| id.clone());
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title,
        extractor: "giphy".into(),
        webpage_url: final_url,
        description: meta(&html, &["og:description", "description"]),
        thumbnail: meta(&html, &["og:image"]),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn ids() {
        let t = |u: &str| super::target(u).map(|(i, k)| (i, k));
        assert_eq!(t("https://giphy.com/gifs/cat-funny-JIX9t2j0ZTN9S"), Some(("JIX9t2j0ZTN9S".into(), "gifs")));
        assert_eq!(t("https://giphy.com/gifs/JIX9t2j0ZTN9S"), Some(("JIX9t2j0ZTN9S".into(), "gifs")));
        assert_eq!(t("https://giphy.com/clips/some-user-hello-AbCdEf12345"), Some(("AbCdEf12345".into(), "clips")));
        assert_eq!(t("https://media1.giphy.com/media/v1.Y2lk/JIX9t2j0ZTN9S/giphy.gif"), Some(("JIX9t2j0ZTN9S".into(), "gifs")));
        assert_eq!(t("https://i.giphy.com/JIX9t2j0ZTN9S.gif"), Some(("JIX9t2j0ZTN9S".into(), "gifs")));
        assert_eq!(t("https://giphy.com/explore/cats"), None);
    }
}
