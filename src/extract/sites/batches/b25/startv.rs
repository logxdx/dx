//! Star TV (Turkey) episodes, trailers and extras (`startv.com.tr/dizi|program/<show>/bolumler|fragmanlar|ekstralar/<x>`,
//! `startv.com.tr/video/arsiv/dizi|program/<show>/<x>`), as yt-dlp reads them: the page's `"videoUrl": "..."` names a
//! JSON with the HLS flavor. (The site's current Next.js pages no longer carry `videoUrl`; those answer
//! EXTRACTOR_FAILED with that reason.)

use super::common::{clean_html, media, search};
use crate::extract::util::{abs_url, jnum, jstr, meta};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};

fn display_id(url: &str) -> Option<String> {
    search(
        url,
        &[r"^https?://(?:www\.)?startv\.com\.tr/(?:(?:dizi|program)/[^/?#&]+/(?:bolumler|fragmanlar|ekstralar)|video/arsiv/(?:dizi|program)/[^/?#&]+)/([^/?#&]+)"],
    )
}

pub fn matches(url: &str) -> bool {
    display_id(url).is_some()
}

fn info_url(page: &str) -> Option<String> {
    search(page, &[r#""videoUrl"\s*:\s*"([^"]+)"\s*"#, r#"'videoUrl'\s*:\s*'([^']+)'\s*"#]).map(|u| u.replace("\\/", "/"))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let display = display_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await?;
    let info_url = info_url(&page).ok_or_else(|| {
        ExtractError::new("EXTRACTOR_FAILED", "Star TV: the page has no videoUrl (the site's new player is not supported yet)")
    })?;
    let info = http.get_json(&abs_url(&info_url), &[("Referer", url)]).await?;
    let d = &info["data"];
    if !d.is_object() {
        return Err(ExtractError::parse("Star TV: failed to extract API data"));
    }
    let id = jstr(d, &["id"]).unwrap_or_else(|| display.clone());
    let title = jstr(d, &["title"]).or_else(|| meta(&page, &["og:title"])).unwrap_or_else(|| display.clone());
    let hls = jstr(d, &["flavors", "hls"]).ok_or_else(|| ExtractError::unavailable("Star TV: no HLS stream"))?;
    let mut m = media("StarTV", &id, &title, url);
    m.description = jstr(d, &["description"]).map(|s| clean_html(&s)).filter(|s| !s.is_empty()).or_else(|| meta(&page, &["og:description"]));
    m.thumbnail = meta(&page, &["og:image"]).map(|t| abs_url(&t));
    m.timestamp = jnum(d, &["release_date"]).map(|t| t as i64);
    m.upload_date = m.timestamp.map(crate::extract::util::date_from_unix);
    m.formats = vec![Format::hls("hls", &hls)];
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        for (u, id) in [
            ("https://www.startv.com.tr/dizi/cocuk/bolumler/3-bolum", "3-bolum"),
            ("https://www.startv.com.tr/video/arsiv/dizi/avlu/44-bolum", "44-bolum"),
            ("https://www.startv.com.tr/dizi/cocuk/fragmanlar/5-bolum-fragmani", "5-bolum-fragmani"),
            ("https://www.startv.com.tr/program/burcu-ile-haftasonu/bolumler/1-bolum", "1-bolum"),
            ("https://www.startv.com.tr/video/arsiv/program/buyukrisk/14-bolumde-hangi-unlu-ne-sordu-", "14-bolumde-hangi-unlu-ne-sordu-"),
        ] {
            assert_eq!(display_id(u).as_deref(), Some(id), "{u}");
        }
        assert!(display_id("https://www.startv.com.tr/dizi/cocuk").is_none());
        assert_eq!(
            info_url(r#"var player = {"videoUrl" : "https:\/\/api.startv.com.tr\/videos\/904972" , "x": 1}"#).as_deref(),
            Some("https://api.startv.com.tr/videos/904972")
        );
    }
}
