//! TV2 Play (Hungary): a video (`tv2play.hu/<show>/<episode>`, `tv2play.hu/<film>`) through the site's search API and
//! its streaming-url service (HLS); a show page as a playlist of its ribbons; and a ribbon (`tv2play.hu/szalag/<id>`,
//! yt-dlp's TV2HuSeries) as a playlist of its videos. Geo-blocked videos answer GEO_BLOCKED outside Hungary.

use super::common::{captures, media};
use crate::extract::util::{abs_url, html_unescape, jnum, jstr};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Playlist, Result};

const VIDEO: &str = r"^https?://(?:www\.)?tv2play\.hu/([^#&?]+)";
const SERIES: &str = r"^https?://(?:www\.)?tv2play\.hu/szalag/([^#&?]+)";

pub fn matches(url: &str) -> bool {
    captures(VIDEO, url).is_some_and(|c| c[1].as_deref().is_some_and(|p| p.len() > 1 && !p.starts_with("api/")))
}

fn playlist(id: &str, title: Option<String>, extractor: &str, url: &str, entries: Vec<Entry>) -> Extracted {
    Extracted::Playlist(Playlist {
        id: id.into(),
        title: title.unwrap_or_else(|| id.into()),
        extractor: extractor.into(),
        webpage_url: url.into(),
        uploader: None,
        entries,
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(id) = captures(SERIES, url).and_then(|c| c[1].clone()) {
        let id = id.trim_end_matches('/').to_string();
        let d = http.get_json(&format!("https://tv2play.hu/api/ribbons/{id}/0?size=100000"), &[]).await?;
        let entries = d["cards"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| {
                let slug = jstr(c, &["slug"])?;
                Some(Entry {
                    url: format!("https://tv2play.hu/{slug}"),
                    id: Some(slug),
                    title: jstr(c, &["title"]),
                    duration: jnum(c, &["contentLength"]),
                    uploader: None,
                })
            })
            .collect();
        return Ok(playlist(&id, jstr(&d, &["title"]), "tv2playseries.hu", url, entries));
    }
    let slug = captures(VIDEO, url).and_then(|c| c[1].clone()).ok_or_else(|| ExtractError::unsupported(url))?;
    let slug = slug.trim_end_matches('/').to_string();
    let d = http.get_json(&format!("https://tv2play.hu/api/search/{slug}"), &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("TV2 Play: no such video or show"),
        _ => e,
    })?;
    match jstr(&d, &["contentType"]).as_deref() {
        Some("showpage") => {
            let ribbons = d["pages"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|p| p["tabs"].as_array().into_iter().flatten())
                .find_map(|t| t["ribbonIds"].as_array().filter(|a| !a.is_empty()))
                .cloned()
                .unwrap_or_default();
            let entries = ribbons
                .iter()
                .filter_map(|r| jstr(r, &[]).or_else(|| r.as_i64().map(|n| n.to_string())))
                .map(|r| Entry { url: format!("https://tv2play.hu/szalag/{r}"), id: Some(r), ..Default::default() })
                .collect();
            return Ok(playlist(&slug, jstr(&d, &["title"]), "tv2play.hu", url, entries));
        }
        Some("video") => {}
        _ => return Err(ExtractError::unsupported(url)),
    }
    let id = jstr(&d, &["id"]).unwrap_or(slug);
    let player = jstr(&d, &["playerId"]).ok_or_else(|| ExtractError::unavailable("TV2 Play: this video has no player"))?;
    let s = http.get_json(&format!("https://tv2play.hu/api/streaming-url?playerId={player}"), &[]).await?;
    let Some(json_url) = jstr(&s, &["url"]) else {
        if s["geoBlocked"].as_bool() == Some(true) {
            return Err(ExtractError::new("GEO_BLOCKED", "TV2 Play: this video plays only in Hungary (try --proxy)"));
        }
        if d["registrationRequired"].as_bool() == Some(true) {
            return Err(ExtractError::login("TV2 Play: this video needs a signed-in account (--cookies)"));
        }
        return Err(ExtractError::unavailable("TV2 Play: no stream for this video"));
    };
    let v = http.get_json(&json_url, &[]).await?;
    let hls = jstr(&v, &["bitrates", "hls"]).map(|u| abs_url(&u)).ok_or_else(|| ExtractError::unavailable("TV2 Play: no stream for this video"))?;
    let mut formats = vec![Format::hls("hls", &hls)];
    if let Some(b) = jstr(&v, &["backupBitrates", "hls"]).map(|u| abs_url(&u)).filter(|b| *b != hls) {
        let mut f = Format::hls("hls-backup", &b);
        f.preference = Some(-10);
        formats.push(f);
    }
    let mut m = media(&id, &jstr(&d, &["title"]).unwrap_or_else(|| id.clone()), "tv2play.hu", url, formats);
    m.description = jstr(&d, &["description"]).map(|s| strip_tags(&unescape(&s))).filter(|s| !s.is_empty());
    m.duration = jnum(&d, &["length"]);
    m.upload_date = jstr(&d, &["uploadedAt"]).map(|s| s.replace('.', "")).filter(|s| s.len() == 8);
    m.channel = jstr(&d, &["seriesTitle"]);
    m.age_limit = jnum(&d, &["ageRestriction"]).map(|n| n as u32);
    Ok(Extracted::Video(m))
}

/// Text without its HTML tags, trimmed.
fn strip_tags(s: &str) -> String {
    crate::extract::util::regex_cached(r"<[^>]+>").unwrap().replace_all(s, "").replace('\u{a0}', " ").trim().to_string()
}

/// The named entities of Hungarian accented letters (the description is written with them), then the common ones.
fn unescape(s: &str) -> String {
    const NAMED: [(&str, &str); 20] = [
        ("aacute", "á"), ("Aacute", "Á"), ("eacute", "é"), ("Eacute", "É"), ("iacute", "í"), ("Iacute", "Í"),
        ("oacute", "ó"), ("Oacute", "Ó"), ("ouml", "ö"), ("Ouml", "Ö"), ("odblac", "ő"), ("Odblac", "Ő"),
        ("uacute", "ú"), ("Uacute", "Ú"), ("uuml", "ü"), ("Uuml", "Ü"), ("udblac", "ű"), ("Udblac", "Ű"),
        ("ndash", "–"), ("hellip", "…"),
    ];
    let mut out = s.to_string();
    for (name, ch) in NAMED {
        out = out.replace(&format!("&{name};"), ch);
    }
    html_unescape(&out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert!(matches("https://tv2play.hu/mintaapak/mintaapak_213_epizod_resz"));
        assert!(matches("https://tv2play.hu/taxi_2"));
        assert!(matches("https://tv2play.hu/szalag/59?rendezes=nepszeruseg"));
        assert_eq!(captures(SERIES, "https://tv2play.hu/szalag/59?rendezes=nepszeruseg").unwrap()[1].as_deref(), Some("59"));
        assert!(!matches("https://tv2play.hu/"));
        assert_eq!(strip_tags("<p>Új részek</p>\n<p>\u{a0}</p>"), "Új részek");
        assert_eq!(unescape("&Uacute;j r&eacute;szek &amp; &odblac;"), "Új részek & ő");
    }
}
