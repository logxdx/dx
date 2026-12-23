//! RTL Nederland (`rtlxl.nl/programma/<show>/<uuid>`, `rtl.nl/video/<uuid>`, the `rtl.nl` and `embed.rtl.nl`
//! embeds) through its video facts API, and RTL Luxembourg: a Télé episode (`rtl.lu/tele/<show>/v/<id>.html`,
//! `rtl.lu/video/<id>`), an article (`rtl.lu/<section>/<sub>/a/<id>.html`, also 5minutes. and today.), a radio
//! episode (`rtl.lu/radio/<show>/s/<id>.html`) and the live channels (`rtl.lu/tele/live`, `/radio/lauschteren`).

use super::common::search;
use crate::extract::hls;
use crate::extract::util::{abs_url, date_from_unix, jnum, jstr, meta, parse_duration};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};

#[derive(Debug, PartialEq)]
enum Kind {
    Nl(String),
    Lu(String, &'static str),
}

fn kind(url: &str) -> Option<Kind> {
    let nl = crate::extract::util::regex_cached(
        r"^https?://(?:(?:www|static)\.)?(?:rtlxl\.nl/(?:[^#]*#!|programma)/[^/]+/|rtl\.nl/(?:(?:system/videoplayer/(?:[^/]+/)+(?:video_)?embed\.html|embed)\b.+?\buuid=|video/)|embed\.rtl\.nl/#uuid=)([0-9a-f-]+)",
    )
    .ok()?;
    if let Some(c) = nl.captures(url) {
        return Some(Kind::Nl(c[1].to_string()));
    }
    let lu: [(&str, &'static str); 4] = [
        (r"^https?://(?:www\.)?rtl\.lu/(?:tele/[\w-]+/v/|video/)(\d+)(?:\.html)?", "rtl.lu:tele-vod"),
        (r"^https?://(?:www|5minutes|today)\.rtl\.lu/[\w-]+/[\w-]+/a/(\d+)\.html", "rtl.lu:article"),
        (r"^https?://www\.rtl\.lu/(?:tele|radio)/(live(?:-\d+)?|lauschteren)", "RTLLuLive"),
        (r"^https?://www\.rtl\.lu/radio/[\w-]+/s/(\d+)(?:\.html)?", "RTLLuRadio"),
    ];
    lu.iter().find_map(|(p, name)| crate::extract::util::regex_cached(p).ok()?.captures(url).map(|c| Kind::Lu(c[1].to_string(), name)))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

async fn nl(http: &Http, uuid: &str, url: &str) -> Result<Extracted> {
    let info = http.get_json(&format!("https://www.rtl.nl/system/s4m/vfd/version=2/uuid={uuid}/fmt=adaptive/"), &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" | "EXTRACT_FAILED" => ExtractError::unavailable("RTL: this video is no longer available (RTL XL moved to Videoland)"),
        _ => e,
    })?;
    let material = &info["material"][0];
    let mut title = jstr(&info, &["abstracts", "0", "name"]).unwrap_or_else(|| uuid.to_string());
    if let Some(s) = jstr(material, &["title"]) {
        title = format!("{title} - {s}");
    }
    let path = jstr(material, &["videopath"]).ok_or_else(|| ExtractError::unavailable("RTL: no stream for this video"))?;
    let host = jstr(&info, &["meta", "videohost"]).unwrap_or_else(|| "http://manifest.us.rtl.nl".into());
    let mut thumbnails = Vec::new();
    for p in ["poster_base_url", "thumb_base_url"] {
        let Some(base) = jstr(&info, &["meta", p]) else { continue };
        thumbnails.push(Thumbnail {
            url: abs_url(&format!("{base}{uuid}")),
            width: search(&base, &[r"/sz=([0-9]+)"]).and_then(|w| w.parse().ok()),
            height: search(&base, &[r"/sz=[0-9]+x([0-9]+)"]).and_then(|h| h.parse().ok()),
        });
    }
    let ts = jnum(material, &["original_date"]).map(|t| t as i64);
    Ok(Extracted::Video(Media {
        id: uuid.to_string(),
        title,
        extractor: "rtl.nl".into(),
        webpage_url: url.into(),
        description: jstr(material, &["synopsis"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jstr(material, &["duration"]).and_then(|d| parse_duration(&d)),
        thumbnail: thumbnails.first().map(|t| t.url.clone()),
        thumbnails,
        formats: vec![Format::hls("hls", &format!("{host}{path}"))],
        ..Default::default()
    }))
}

async fn lu(http: &Http, id: &str, extractor: &str, url: &str) -> Result<Extracted> {
    let (_, page) = http.get_text(url, &[]).await?;
    let video = search(&page, &[r#"<rtl-player\s[^>]*\bhls\s*=\s*"([^"]+)"#]).map(|u| crate::extract::util::html_unescape(&u));
    let audio = search(&page, &[r#"<rtl-audioplayer\s[^>]*\bsrc\s*=\s*"([^"]+)"#]).map(|u| crate::extract::util::html_unescape(&u));
    let mut m = Media {
        id: id.to_string(),
        title: meta(&page, &["og:title"]).unwrap_or_else(|| id.to_string()),
        extractor: extractor.into(),
        webpage_url: url.into(),
        description: meta(&page, &["og:description"]),
        thumbnail: search(&page, &[r#"<rtl-player\s[^>]*\bposter\s*=\s*"([^"]+)"#]).or_else(|| meta(&page, &["og:image"])),
        is_live: Some(matches!(id, "live" | "live-2" | "lauschteren")),
        ..Default::default()
    };
    if let Some(v) = video {
        m.formats.push(Format::hls("hls", &v));
        m.subtitles = hls::subtitles(http, &v, &[]).await;
    }
    if let Some(a) = audio {
        m.formats.push(Format::http("mp3", &a, "mp3").audio_only("mp3"));
    }
    if m.formats.is_empty() {
        return Err(ExtractError::unavailable("RTL.lu: no video or audio player on this page"));
    }
    Ok(Extracted::Video(m))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Nl(uuid) => nl(http, &uuid, url).await,
        Kind::Lu(id, name) => lu(http, &id, name, url).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        let nl = |u: &str| match kind(u) {
            Some(Kind::Nl(id)) => id,
            other => panic!("{u}: {other:?}"),
        };
        assert_eq!(nl("https://www.rtlxl.nl/programma/rtl-nieuws/0bd1384d-d970-3086-98bb-5c104e10c26f"), "0bd1384d-d970-3086-98bb-5c104e10c26f");
        assert_eq!(nl("http://www.rtlxl.nl/#!/rtl-nieuws-132237/82b1aad1-4a14-3d7b-b554-b0aed1b2c416"), "82b1aad1-4a14-3d7b-b554-b0aed1b2c416");
        assert_eq!(
            nl("http://www.rtl.nl/system/videoplayer/derden/rtlnieuws/video_embed.html#uuid=84ae5571-ac25-4225-ae0c-ef8d9efb2aed/autoplay=false"),
            "84ae5571-ac25-4225-ae0c-ef8d9efb2aed"
        );
        assert_eq!(nl("http://www.rtl.nl/system/videoplayer/derden/embed.html#!/uuid=bb0353b0-d6a4-1dad-90e9-18fe75b8d1f0"), "bb0353b0-d6a4-1dad-90e9-18fe75b8d1f0");
        assert_eq!(nl("https://www.rtl.nl/video/c603c9c2-601d-4b5e-8175-64f1e942dc7d/"), "c603c9c2-601d-4b5e-8175-64f1e942dc7d");
        assert_eq!(nl("https://static.rtl.nl/embed/?uuid=1a2970fc-5c0b-43ff-9fdc-927e39e6d1bc&autoplay=false"), "1a2970fc-5c0b-43ff-9fdc-927e39e6d1bc");
        assert_eq!(nl("https://embed.rtl.nl/#uuid=84ae5571-ac25-4225-ae0c-ef8d9efb2aed/autoplay=false"), "84ae5571-ac25-4225-ae0c-ef8d9efb2aed");
        assert_eq!(kind("https://www.rtl.lu/tele/de-journal-vun-der-tele/v/3266757.html"), Some(Kind::Lu("3266757".into(), "rtl.lu:tele-vod")));
        assert_eq!(kind("https://www.rtl.lu/video/3295215"), Some(Kind::Lu("3295215".into(), "rtl.lu:tele-vod")));
        assert_eq!(kind("https://5minutes.rtl.lu/espace-frontaliers/frontaliers-en-questions/a/1853173.html"), Some(Kind::Lu("1853173".into(), "rtl.lu:article")));
        assert_eq!(kind("https://www.rtl.lu/tele/live-2"), Some(Kind::Lu("live-2".into(), "RTLLuLive")));
        assert_eq!(kind("https://www.rtl.lu/radio/lauschteren"), Some(Kind::Lu("lauschteren".into(), "RTLLuLive")));
        assert_eq!(kind("https://www.rtl.lu/radio/5-vir-12/s/4033058.html"), Some(Kind::Lu("4033058".into(), "RTLLuRadio")));
        assert!(!matches("https://www.rtl.nl/nieuws"));
    }
}
