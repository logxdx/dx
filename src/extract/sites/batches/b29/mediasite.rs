//! Sonic Foundry Mediasite, on any host (universities run their own): a presentation
//! (`<host>/Mediasite/Play/<id>`, `<host>/Mediasite/Showcase/<name>/Presentation/<id>`) through the player service's
//! `GetPlayerOptions` (its MP4 and HLS streams, the main video preferred over secondary ones; slide streams and
//! Smooth Streaming manifests are left out), a catalog (`<host>/Mediasite/Catalog/Full/<id>[/<folder>/<root>]`) as a
//! playlist of its presentations, and a named catalog (`<host>/Mediasite/Catalog/catalogs/<name>`).

use super::common::{post_json_status, re};
use crate::extract::util::{date_from_unix, html_unescape, jnum, jstr, unsmuggle_referer, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Thumbnail};
use serde_json::{json, Value};
use std::sync::OnceLock;

const ID: &str = r"(?:[0-9a-f]{32,34}|[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12,14})";

#[derive(Debug, PartialEq)]
enum Page {
    /// (presentation id, query string with its `?`).
    Play(String, String),
    /// (Mediasite root, catalog id, current folder, root dynamic folder).
    Catalog(String, String, Option<String>, Option<String>),
    /// (Mediasite root, catalog name).
    Named(String, String),
}

fn page(url: &str) -> Option<Page> {
    static PLAY: OnceLock<regex::Regex> = OnceLock::new();
    static CAT: OnceLock<regex::Regex> = OnceLock::new();
    static NAMED: OnceLock<regex::Regex> = OnceLock::new();
    let url = unsmuggle_referer(url).0;
    if let Some(c) = re(&PLAY, &format!(r"(?i)^https?://[^/]+/Mediasite/(?:Play|Showcase/[^/#?]+/Presentation)/({ID})(\?[^#]+)?")).captures(&url) {
        return Some(Page::Play(c[1].to_string(), c.get(2).map(|m| m.as_str().to_string()).unwrap_or_default()));
    }
    if let Some(c) = re(&CAT, &format!(r"(?i)^(https?://[^/]+/Mediasite)/Catalog/Full/({ID})(?:/({ID})/({ID}))?")).captures(&url) {
        return Some(Page::Catalog(c[1].to_string(), c[2].to_string(), c.get(3).map(|m| m.as_str().to_string()), c.get(4).map(|m| m.as_str().to_string())));
    }
    let c = re(&NAMED, r"(?i)^(https?://[^/]+/Mediasite)/Catalog/catalogs/([^/?#&]+)").captures(&url)?;
    Some(Page::Named(c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    page(url).is_some()
}

fn stream_name(t: i64) -> String {
    match t {
        0 => "video1".into(),
        2 => "slide".into(),
        3 => "presentation".into(),
        4 => "video2".into(),
        5 => "video3".into(),
        n => format!("type{n}"),
    }
}

fn parse(options: &Value, id: &str, base: &str, url: &str) -> Result<Media> {
    let p = &options["Presentation"];
    if !p.is_object() {
        let msg = jstr(options, &["PlayerPresentationStatusMessage"]).unwrap_or_else(|| "this presentation isn't available".into());
        let low = msg.to_ascii_lowercase();
        return Err(if low.contains("sign in") || low.contains("log in") || low.contains("permission") || low.contains("authenticat") {
            ExtractError::login(format!("Mediasite says: {msg}"))
        } else {
            ExtractError::unavailable(format!("Mediasite says: {msg}"))
        });
    }
    let mut formats = Vec::new();
    let mut thumbnails = Vec::new();
    for (snum, s) in p["Streams"].as_array().into_iter().flatten().enumerate() {
        let Some(t) = s["StreamType"].as_i64() else { continue };
        let name = stream_name(t);
        for (unum, v) in s["VideoUrls"].as_array().into_iter().flatten().enumerate() {
            let Some(loc) = jstr(v, &["Location"]).filter(|u| u.starts_with("http")) else { continue };
            let fid = format!("{name}-{snum}.{unum}");
            let media_type = jstr(v, &["MediaType"]).unwrap_or_default();
            let mime = jstr(v, &["MimeType"]).unwrap_or_default().to_ascii_lowercase();
            let mut f = if media_type == "SS" {
                continue; // Smooth Streaming, which dx doesn't read.
            } else if media_type == "Dash" {
                Format::dash(&fid, &loc)
            } else if mime.contains("mpegurl") {
                Format::hls(&fid, &loc)
            } else {
                let ext = crate::extract::util::mime_ext(&mime).map(str::to_string).or_else(|| crate::extract::util::url_ext(&loc)).unwrap_or_else(|| "mp4".into());
                Format::http(&fid, &loc, &ext)
            };
            if t != 0 {
                f.preference = Some(-10);
            }
            formats.push(f);
        }
        if let Some(th) = jstr(s, &["ThumbnailUrl"]) {
            thumbnails.push((t == 0, Thumbnail { url: url_join(base, &th), width: None, height: None }));
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Mediasite: this presentation has no stream dx can read (slides or Smooth Streaming only)"));
    }
    let ts = jnum(p, &["UnixTime"]).map(|t| (t / 1000.0) as i64);
    thumbnails.sort_by_key(|(main, _)| !*main);
    Ok(Media {
        id: id.to_string(),
        title: jstr(p, &["Title"]).unwrap_or_else(|| id.to_string()),
        extractor: "Mediasite".into(),
        webpage_url: url.to_string(),
        description: jstr(p, &["Description"]),
        duration: jnum(p, &["Duration"]).map(|d| d / 1000.0),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: thumbnails.first().map(|(_, t)| t.url.clone()),
        thumbnails: thumbnails.into_iter().map(|(_, t)| t).collect(),
        formats,
        ..Default::default()
    })
}

async fn presentation(http: &Http, url: &str, id: &str, query: &str) -> Result<Extracted> {
    let (clean, referrer) = unsmuggle_referer(url);
    let (final_url, html) = http.get_text(&clean, &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("Mediasite: no such presentation"),
        _ => e,
    })?;
    static SP: OnceLock<regex::Regex> = OnceLock::new();
    let service = re(&SP, r#"<div[^>]+\bid=["']ServicePath[^>]+>(.+?)</div>"#)
        .captures(&html)
        .map(|c| html_unescape(c[1].trim()))
        .unwrap_or_else(|| "/Mediasite/PlayerService/PlayerService.svc/json".into());
    let service = url_join(&final_url, &service);
    let body = json!({ "getPlayerOptionsRequest": {
        "ResourceId": id, "QueryString": query, "UrlReferrer": referrer.unwrap_or_default(), "UseScreenReader": false } });
    let (status, v) = post_json_status(
        http,
        &format!("{service}/GetPlayerOptions"),
        &body,
        &[("Content-Type", "application/json; charset=utf-8"), ("X-Requested-With", "XMLHttpRequest"), ("Referer", &final_url)],
    )
    .await?;
    if status >= 400 || v["d"].is_null() {
        if final_url.to_ascii_lowercase().contains("/login") {
            return Err(ExtractError::login("Mediasite: this presentation needs a signed-in viewer; try --cookies"));
        }
        return Err(ExtractError::new("HTTP_STATUS", format!("Mediasite's player service answered {status}")));
    }
    Ok(Extracted::Video(parse(&v["d"], id, &final_url, &clean)?))
}

async fn catalog(http: &Http, url: &str, root: &str, catalog_id: &str, folder: Option<String>, dynamic: Option<String>) -> Result<Extracted> {
    let (final_url, html) = http.get_text(url, &[]).await?;
    if final_url.contains("/Mediasite/Channel/") {
        return Err(ExtractError::unavailable(
            "Mediasite: this catalog now redirects to a Mediasite Channel page, which has no public catalog service; open its presentations' Play links",
        ));
    }
    static TOKEN: OnceLock<regex::Regex> = OnceLock::new();
    static HEADER: OnceLock<regex::Regex> = OnceLock::new();
    let token = re(&TOKEN, r#"AntiForgeryToken\s*:\s*["']([^"']+)["']"#).captures(&html).map(|c| c[1].to_string());
    let header = re(&HEADER, r#"AntiForgeryHeaderName\s*:\s*["']([^"']+)["']"#)
        .captures(&html)
        .map(|c| c[1].to_string())
        .unwrap_or_else(|| "X-SOFO-AntiForgeryHeader".into());
    let body = json!({
        "IsViewPage": true, "IsNewFolder": true, "AuthTicket": null, "CatalogId": catalog_id,
        "CurrentFolderId": folder.clone().unwrap_or_else(|| catalog_id.to_string()), "RootDynamicFolderId": dynamic,
        "ItemsPerPage": 1000, "PageIndex": 0, "PermissionMask": "Execute", "CatalogSearchType": "SearchInFolder",
        "SortBy": "Date", "SortDirection": "Descending", "StartDate": null, "EndDate": null, "StatusFilterList": null,
        "PreviewKey": null, "Tags": [] });
    let mut h: Vec<(&str, &str)> = vec![("Content-Type", "application/json; charset=UTF-8"), ("Referer", url), ("X-Requested-With", "XMLHttpRequest")];
    if let Some(t) = &token {
        h.push((header.as_str(), t.as_str()));
    }
    let (status, v) = post_json_status(http, &format!("{root}/Catalog/Data/GetPresentationsForFolder"), &body, &h).await?;
    if status >= 400 || !v.is_object() {
        return Err(ExtractError::new("HTTP_STATUS", format!("Mediasite's catalog service answered {status}")));
    }
    let entries = v["PresentationDetailsList"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let id = jstr(p, &["Id"])?;
            Some(Entry {
                url: format!("{root}/Play/{id}"),
                title: jstr(p, &["Name"]),
                duration: jnum(p, &["Duration"]).map(|d| d / 1000.0),
                id: Some(id),
                ..Default::default()
            })
        })
        .collect();
    Ok(Extracted::Playlist(Playlist {
        id: catalog_id.to_string(),
        title: jstr(&v, &["CurrentFolder", "Name"]).unwrap_or_else(|| catalog_id.to_string()),
        extractor: "mediasite:catalog".into(),
        webpage_url: url.to_string(),
        uploader: None,
        entries,
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match page(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Page::Play(id, query) => presentation(http, url, &id, &query).await,
        Page::Catalog(root, id, folder, dynamic) => catalog(http, url, &root, &id, folder, dynamic).await,
        Page::Named(root, name) => {
            let (_, html) = http.get_text(url, &[]).await?;
            let re = regex::Regex::new(&format!(r#"CatalogId\s*:\s*["']({ID})"#)).expect("catalog id pattern");
            let id = re.captures(&html).map(|c| c[1].to_string()).ok_or_else(|| ExtractError::unavailable(format!("Mediasite: no catalog named {name}")))?;
            Ok(Extracted::Url { url: format!("{root}/Catalog/Full/{id}") })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(
            page("https://hitsmediaweb.h-its.org/mediasite/Play/2db6c271681e4f199af3c60d1f82869b1d"),
            Some(Page::Play("2db6c271681e4f199af3c60d1f82869b1d".into(), String::new()))
        );
        assert_eq!(
            page("http://mediasite.uib.no/Mediasite/Play/90bb363295d945d6b548c867d01181361d?catalog=a452b7df-9ae1-46b7-a3ba-aceeb285f3eb"),
            Some(Page::Play("90bb363295d945d6b548c867d01181361d".into(), "?catalog=a452b7df-9ae1-46b7-a3ba-aceeb285f3eb".into()))
        );
        assert!(matches("https://collegerama.tudelft.nl/Mediasite/Showcase/livebroadcast/Presentation/ada7020854f743c49fbb45c9ec7dbb351d"));
        assert!(matches("https://hitsmediaweb.h-its.org/mediasite/Play/2db6c271-681e-4f19-9af3-c60d1f82869b1d"));
        assert_eq!(
            page("https://medaudio.medicine.iu.edu/Mediasite/Catalog/Full/9518c4a6c5cf4993b21cbd53e828a92521/97a9db45f7ab47428c77cd2ed74bb98f14/9518c4a6c5cf4993b21cbd53e828a92521"),
            Some(Page::Catalog(
                "https://medaudio.medicine.iu.edu/Mediasite".into(),
                "9518c4a6c5cf4993b21cbd53e828a92521".into(),
                Some("97a9db45f7ab47428c77cd2ed74bb98f14".into()),
                Some("9518c4a6c5cf4993b21cbd53e828a92521".into())
            ))
        );
        assert!(matches("http://events7.mediasite.com/Mediasite/Catalog/Full/631f9e48-530d-4543-8154-9f955d08c75e"));
        assert_eq!(
            page("https://msite.misis.ru/Mediasite/Catalog/catalogs/2016-industrial-management-skriabin-o-o"),
            Some(Page::Named("https://msite.misis.ru/Mediasite".into(), "2016-industrial-management-skriabin-o-o".into()))
        );
        assert!(!matches("https://example.com/Mediasite/Play/xyz"));
    }

    #[test]
    fn options() {
        let d = json!({"Presentation": {"Title": "Een nieuwe wereld", "Duration": 7713088, "UnixTime": 1413309600000i64, "Streams": [
            {"StreamType": 2, "HasSlideContent": true, "ThumbnailUrl": "/Mediasite/FileServer/a.jpg"},
            {"StreamType": 0, "ThumbnailUrl": "/Mediasite/FileServer/b.jpg", "VideoUrls": [
                {"MediaType": "SS", "MimeType": "audio/x-mpegurl", "Location": "https://v/ss/manifest"},
                {"MediaType": "MP4", "MimeType": "video/mp4", "Location": "https://v/a.mp4?t=1"},
                {"MediaType": "MP4", "MimeType": "audio/x-mpegurl", "Location": "https://v/a.mp4/manifest(format=m3u8-aapl)"}]}]}});
        let m = parse(&d, "585a", "https://collegerama.tudelft.nl/Mediasite/Play/585a", "https://u").unwrap();
        assert_eq!(m.formats.len(), 2);
        assert_eq!(m.formats[0].format_id, "video1-1.1");
        assert_eq!(m.formats[1].protocol, crate::extract::Protocol::M3u8);
        assert_eq!(m.duration, Some(7713.088));
        assert_eq!(m.upload_date.as_deref(), Some("20141014"));
        assert_eq!(m.thumbnail.as_deref(), Some("https://collegerama.tudelft.nl/Mediasite/FileServer/b.jpg"));
        assert!(parse(&json!({"Presentation": null, "PlayerPresentationStatusMessage": "Not found"}), "x", "https://a/", "https://a/").is_err());
    }
}
