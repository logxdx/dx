//! El Trece TV (`eltrecetv.com.ar/<show>/capitulos/temporada-<n>/<slug>`): the Arc `Fusion.globalContent` names the
//! episode's HLS master; besides it, each variant served as `.../<file>.mp4/tracks-v1a1/index.m3u8` is also a plain
//! MP4 file (as yt-dlp lists them; 1080p excepted).

use super::common::{cap, hls_variants};
use crate::extract::util::{json_after, jstr};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

fn slug(url: &str) -> Option<String> {
    cap(r"^https?://(?:www\.)?eltrecetv\.com\.ar/[\w-]+/capitulos/temporada-\d+/([\w-]+)", url, "")
}

pub fn matches(url: &str) -> bool {
    slug(url).is_some()
}

/// The direct MP4 files behind a master's `tracks-v1a1` variants.
fn progressive(master: &str, base: &str) -> Vec<Format> {
    hls_variants(master, base)
        .into_iter()
        .filter(|(u, _, h, _)| u.split('?').next().unwrap_or(u).ends_with("/tracks-v1a1/index.m3u8") && *h != Some(1080))
        .map(|(u, w, h, bw)| {
            let path = u.split('?').next().unwrap_or(&u);
            let file = &path[..path.len() - "/tracks-v1a1/index.m3u8".len()];
            let mut f = Format::http(&format!("http-{}", h.map(|h| h.to_string()).unwrap_or_default()), file, "mp4");
            f.width = w;
            f.height = h;
            f.tbr = bw;
            f
        })
        .collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let s = slug(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await?;
    let content = json_after(&html, "Fusion.globalContent=")
        .or_else(|| json_after(&html, "Fusion.globalContent ="))
        .ok_or_else(|| ExtractError::parse("El Trece: no page data"))?;
    let cfg = &content["promo_items"]["basic"]["embed"]["config"];
    let m3u8 = jstr(cfg, &["m3u8"]).filter(|u| u.starts_with("http")).ok_or_else(|| ExtractError::unavailable("El Trece: this page has no video"))?;
    let id = cap(r"/(\w+)\.m3u8", &m3u8, "").unwrap_or_else(|| s.clone());
    let mut formats = vec![Format::hls("hls", &m3u8)];
    if let Ok((_, master)) = http.get_text(&m3u8, &[]).await {
        formats.extend(progressive(&master, &m3u8));
    }
    Ok(Extracted::Video(Media {
        id,
        title: jstr(cfg, &["title"]).or_else(|| jstr(&content, &["headlines", "basic"])).unwrap_or(s),
        extractor: "ElTreceTV".into(),
        webpage_url: url.to_string(),
        thumbnail: jstr(cfg, &["thumbnail"]),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsing() {
        assert_eq!(
            slug("https://www.eltrecetv.com.ar/ahora-caigo/capitulos/temporada-2023/programa-del-061023/").as_deref(),
            Some("programa-del-061023")
        );
        assert!(!matches("https://www.eltrecetv.com.ar/ahora-caigo/"));
        let m = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=640x360\nhttps://v/a_360.mp4/tracks-v1a1/index.m3u8?t=1\n#EXT-X-STREAM-INF:BANDWIDTH=5000000,RESOLUTION=1920x1080\nhttps://v/a_1080.mp4/tracks-v1a1/index.m3u8\n";
        let f = progressive(m, "https://v/m.m3u8");
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].url, "https://v/a_360.mp4");
        assert_eq!(f[0].height, Some(360));
    }
}
