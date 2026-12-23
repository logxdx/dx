//! Vísir (`visir.is/k/<id>[/<slug>]`, and `visir.is/player/<id>`, which points at the `/k/` page): the page's
//! `App.Player.Init({...})` names the HLS playlist on vod.visir.is, with title, category, duration and image.

use super::common::{clean_html, element_by_class, element_html_by_class, js_object_after, media, search};
use crate::extract::util::{html_unescape, jnum, jstr, meta, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};

#[derive(Debug, PartialEq)]
struct Ref {
    player: bool,
    id: String,
}

fn parse(url: &str) -> Option<Ref> {
    let c = super::common::rx(r"^https?://(?:www\.)?visir\.is/(k|player)/([\da-f-]+)(?:/([\w.-]+))?").captures(url)?;
    Some(Ref { player: &c[1] == "player", id: c[2].to_string() })
}

pub fn matches(url: &str) -> bool {
    parse(url).is_some()
}

/// `21. janúar 2026` -> `20260121`.
fn upload_date(text: &str) -> Option<String> {
    const MONTHS: [&str; 12] = ["janúar", "febrúar", "mars", "apríl", "maí", "júní", "júlí", "ágúst", "september", "október", "nóvember", "desember"];
    let parts: Vec<&str> = text.split_whitespace().collect();
    let [day, month, year] = parts.as_slice() else { return None };
    let day: u32 = day.trim_end_matches('.').parse().ok()?;
    let month = MONTHS.iter().position(|m| m.eq_ignore_ascii_case(&month.to_lowercase()))? + 1;
    (year.len() == 4 && year.chars().all(|c| c.is_ascii_digit()) && (1..=31).contains(&day)).then(|| format!("{year}{month:02}{day:02}"))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let r = parse(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await?;
    if r.player {
        let real = meta(&page, &["og:url"]).ok_or_else(|| ExtractError::unsupported(url))?;
        return match parse(&real) {
            Some(x) if !x.player => Ok(Extracted::Url { url: real }),
            _ => Err(ExtractError::unsupported(&real)),
        };
    }
    let player = js_object_after(&page, r"App\.Player\.Init\(").ok_or_else(|| ExtractError::parse("Vísir: no player in the page"))?;
    let file = jstr(&player, &["File"]).ok_or_else(|| ExtractError::unavailable("Vísir: the player has no file"))?;
    let m3u8 = url_join("https://vod.visir.is/", &file);
    let title = jstr(&player, &["Title"]).map(|t| clean_html(&t)).filter(|t| !t.is_empty()).unwrap_or_else(|| r.id.clone());
    let mut m = media("Visir", &r.id, &title, url);
    let article = element_html_by_class(&page, "article-item press-ads").or_else(|| element_html_by_class(&page, "press-ads"));
    if let Some(a) = &article {
        m.description = element_by_class(a, "-large").map(|d| clean_html(&d)).filter(|d| !d.is_empty());
        m.view_count = element_by_class(a, "article-item__viewcount").and_then(|v| clean_html(&v).trim().parse().ok());
    }
    m.upload_date = element_by_class(&page, "article-item__date").and_then(|d| upload_date(&html_unescape(&clean_html(&d))));
    m.duration = jnum(&player, &["MediaDuration"]);
    m.thumbnail = jstr(&player, &["Image"]).filter(|u| u.starts_with("http"));
    m.tags = jstr(&player, &["Categoryname"]).map(|c| clean_html(&c)).filter(|c| !c.is_empty()).into_iter().collect();
    if jstr(&player, &["GeoBlock"]).as_deref() == Some("True") {
        tracing::debug!("Vísir: the video is marked geo-blocked to Iceland");
    }
    m.formats = vec![Format::hls("hls", &m3u8)];
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_dates() {
        let r = parse("https://www.visir.is/k/b0a88e02-eceb-4270-855c-8328b76b9d81-1763979306704/tonlistarborgin-reykjavik").unwrap();
        assert_eq!(r, Ref { player: false, id: "b0a88e02-eceb-4270-855c-8328b76b9d81-1763979306704".into() });
        assert!(parse("https://www.visir.is/player/0cd5709e-6870-46d0-aaaf-0ae637de94f1-1770060083580").unwrap().player);
        assert!(parse("https://www.visir.is/g/20262837896d/segir").is_none());
        assert_eq!(upload_date("21. janúar 2026").as_deref(), Some("20260121"));
        assert_eq!(upload_date("2. Febrúar 2026").as_deref(), Some("20260202"));
        assert_eq!(upload_date("í gær"), None);
        let page = "App.Player.Init({\n Element: 'v',\n File: '/hls/x/hls-1.m3u8',\n Title: `Sveppi og Siggi`,\n MediaDuration: '792',\n Embed: true, AutoStart: true\n })";
        let p = js_object_after(page, r"App\.Player\.Init\(").unwrap();
        assert_eq!(jstr(&p, &["File"]).as_deref(), Some("/hls/x/hls-1.m3u8"));
        assert_eq!(jstr(&p, &["Title"]).as_deref(), Some("Sveppi og Siggi"));
        assert_eq!(jnum(&p, &["MediaDuration"]), Some(792.0));
    }
}
