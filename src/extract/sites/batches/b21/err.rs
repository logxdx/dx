//! ERR, Estonian public broadcasting: Jupiter / Jupiter+ / Lasteekraan programmes (`jupiter.err.ee/<id>/...`,
//! `jupiterpluss.err.ee/<id>/...`, `lasteekraan.err.ee/<id>/...`) through the VOD content API, and the ERR archive
//! (`arhiiv.err.ee/video/[vaata/]<slug>`).

use super::common::clean;
use crate::extract::hls;
use crate::extract::util::{abs_url, date_from_unix, enc, host, jnum, jstr, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

#[derive(Debug, PartialEq)]
enum Kind {
    Jupiter(String),
    Arhiiv(String),
}

fn kind(url: &str) -> Option<Kind> {
    let h = host(url);
    let p = path_parts(url);
    match h.as_str() {
        "jupiter.err.ee" | "jupiterpluss.err.ee" | "lasteekraan.err.ee" => {
            let id = p.first()?;
            (id.chars().all(|c| c.is_ascii_digit()) && !id.is_empty()).then(|| Kind::Jupiter(id.clone()))
        }
        "arhiiv.err.ee" if url.starts_with("https://") => match p.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
            ["video", "vaata", id, ..] | ["video", id, ..] if *id != "vaata" => Some(Kind::Arhiiv(id.to_string())),
            _ => None,
        },
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// HLS and DASH formats (and HLS subtitles) from the given manifest links, each link once.
async fn formats_from(http: &Http, hls_urls: &[String], dash_urls: &[String], m: &mut Media) {
    let mut seen: Vec<String> = Vec::new();
    for u in hls_urls {
        if seen.contains(u) {
            continue;
        }
        seen.push(u.clone());
        m.formats.push(Format::hls("hls", u));
        for (k, v) in hls::subtitles(http, u, &[]).await {
            m.subtitles.entry(k).or_default().extend(v);
        }
    }
    for u in dash_urls {
        if seen.contains(u) {
            continue;
        }
        seen.push(u.clone());
        m.formats.push(Format::dash("dash", u));
    }
    super::common::unique_ids(&mut m.formats);
}

fn links(src: &Value, keys: &[&str]) -> Vec<String> {
    keys.iter().filter_map(|k| jstr(src, &[k])).map(|u| abs_url(&u)).filter(|u| u.starts_with("http")).collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Jupiter(id) => {
            let d = http
                .get_json(&format!("https://services.err.ee/api/v2/vodContent/getContentPageData?contentId={}", enc(&id)), &[])
                .await?;
            let data = &d["data"]["mainContent"];
            if !data.is_object() {
                return Err(ExtractError::unavailable("ERR: no programme with this id"));
            }
            let media = data["medias"].as_array().and_then(|a| a.iter().find(|m| m.is_object())).cloned().unwrap_or(Value::Null);
            if media["restrictions"]["drm"].as_bool() == Some(true) {
                return Err(ExtractError::drm("ERR Jupiter"));
            }
            let src = &media["src"];
            let mut m = Media { id: id.clone(), extractor: "ERRJupiter".into(), webpage_url: url.into(), ..Default::default() };
            formats_from(http, &links(src, &["hls", "hls2", "hlsNew"]), &links(src, &["dash", "dashNew"]), &mut m).await;
            if let Some(f) = jstr(src, &["file"]).map(|u| abs_url(&u)).filter(|u| u.starts_with("http")) {
                let mut f = Format::http("http", &f, "mp4");
                f.preference = Some(-1);
                m.formats.push(f);
            }
            if m.formats.is_empty() {
                if media["restrictions"]["geoBlock"].as_bool() == Some(true) {
                    return Err(ExtractError::new("GEO_BLOCKED", "ERR: this programme plays only in Estonia (try --proxy)"));
                }
                return Err(ExtractError::unavailable("ERR: no media for this programme (expired or not yet online)"));
            }
            m.title = jstr(data, &["heading"]).unwrap_or(id.clone());
            m.description = ["lead", "body"].iter().find_map(|k| jstr(data, &[k]).and_then(|s| clean(&s)));
            m.timestamp = jnum(data, &["created"]).map(|t| t as i64);
            m.upload_date = m.timestamp.map(date_from_unix);
            m.channel = jstr(data, &["heading"]);
            m.duration = jnum(&media, &["duration"]);
            Ok(Extracted::Video(m))
        }
        Kind::Arhiiv(id) => {
            let d = http.get_json(&format!("https://arhiiv.err.ee/api/v1/content/video/{}", enc(&id)), &[]).await?;
            let src = &d["media"]["src"];
            let mut m = Media { id: id.clone(), extractor: "ERRArhiiv".into(), webpage_url: url.into(), ..Default::default() };
            formats_from(http, &links(src, &["hls"]), &links(src, &["dash"]), &mut m).await;
            if m.formats.is_empty() {
                return Err(ExtractError::unavailable("ERR archive: no media for this recording"));
            }
            let info = &d["info"];
            m.title = jstr(info, &["title"]).unwrap_or(id);
            m.description = jstr(info, &["synopsis"]).and_then(|s| clean(&s));
            m.channel = jstr(info, &["seriesTitle"]);
            m.timestamp = jstr(info, &["uploadDate"]).and_then(|s| unix_from_iso(&s));
            m.upload_date = m.timestamp.map(date_from_unix);
            Ok(Extracted::Video(m))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(kind("https://jupiter.err.ee/1211107/siin-me-oleme"), Some(Kind::Jupiter("1211107".into())));
        assert_eq!(kind("https://jupiterpluss.err.ee/1609180445/bolee-zelenyj-tallinn"), Some(Kind::Jupiter("1609180445".into())));
        assert_eq!(kind("https://lasteekraan.err.ee/1092243/patu"), Some(Kind::Jupiter("1092243".into())));
        assert_eq!(kind("https://arhiiv.err.ee/video/kontsertpalad"), Some(Kind::Arhiiv("kontsertpalad".into())));
        assert_eq!(
            kind("https://arhiiv.err.ee/video/vaata/koalitsioonileppe-allkirjastamine"),
            Some(Kind::Arhiiv("koalitsioonileppe-allkirjastamine".into()))
        );
        assert!(!matches("https://jupiter.err.ee/seriaalid"));
        assert!(!matches("https://www.err.ee/1609145945/x"));
    }
}
