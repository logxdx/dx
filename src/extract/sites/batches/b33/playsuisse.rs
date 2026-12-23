//! Play Suisse, the SRG SSR streaming service (`playsuisse.ch/watch/<id>`, `/detail/<id>`,
//! `/watch/<series>?episodeId=<id>`): metadata from the site's public GraphQL API (`?locale=` picks its language); a
//! series is a playlist of its episodes. Playback needs a signed-in account: the HLS link is called with the
//! account's OpenID `id_token`, which dx takes from an `id_token` cookie for playsuisse.ch in `--cookies` (yt-dlp
//! gets it by logging in with a password). Without it every video answers LOGIN_REQUIRED.

use super::common::cookie;
use crate::extract::util::{enc, jnum, jstr, query_param};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Thumbnail};
use serde_json::{json, Value};

const QUERY: &str = "query AssetWatch($assetId: ID!) {\n    assetV2(id: $assetId) {\n        ...Asset\n        episodes {\n            ...Asset\n        }\n    }\n}\nfragment Asset on AssetV2 {\n    id\n    name\n    description\n    descriptionLong\n    year\n    contentTypes\n    directors\n    mainCast\n    productionCountries\n    duration\n    episodeNumber\n    seasonNumber\n    seriesName\n    medias {\n        type\n        url\n    }\n    thumbnail16x9 {\n        ...ImageDetails\n    }\n    thumbnail2x3 {\n        ...ImageDetails\n    }\n    thumbnail16x9WithTitle {\n        ...ImageDetails\n    }\n    thumbnail2x3WithTitle {\n        ...ImageDetails\n    }\n}\nfragment ImageDetails on AssetImage {\n    id\n    url\n}";

fn media_id(url: &str) -> Option<String> {
    let c = crate::extract::util::regex_cached(r"^https?://(?:www\.)?playsuisse\.ch/(?:watch|detail)/(?:[^#]*[?&]episodeId=)?([0-9]+)").ok()?.captures(url)?;
    Some(c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    media_id(url).is_some()
}

fn single(a: &Value, token: Option<&str>) -> Media {
    let id = jstr(a, &["id"]).unwrap_or_default();
    let mut formats = Vec::new();
    if let Some(tok) = token {
        for m in a["medias"].as_array().into_iter().flatten().filter(|m| m["type"] == "HLS") {
            if let Some(u) = jstr(m, &["url"]) {
                let sep = if u.contains('?') { '&' } else { '?' };
                formats.push(Format::hls("HLS", &format!("{u}{sep}id_token={}", enc(tok))));
            }
        }
    }
    let thumbnails: Vec<Thumbnail> = a
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(k, _)| k.starts_with("thumbnail"))
        .filter_map(|(_, v)| Some(Thumbnail { url: jstr(v, &["url"])?, width: None, height: None }))
        .collect();
    Media {
        id: id.clone(),
        title: jstr(a, &["name"]).unwrap_or(id.clone()),
        extractor: "PlaySuisse".into(),
        webpage_url: format!("https://www.playsuisse.ch/watch/{id}"),
        description: jstr(a, &["descriptionLong"]).or_else(|| jstr(a, &["description"])),
        duration: jnum(a, &["duration"]),
        thumbnail: thumbnails.first().map(|t| t.url.clone()),
        thumbnails,
        formats,
        ..Default::default()
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = media_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let locale = query_param(url, "locale").unwrap_or_else(|| "de".into());
    let body = json!({"operationName": "AssetWatch", "query": QUERY, "variables": {"assetId": id}});
    let d = http.post_json("https://www.playsuisse.ch/api/graphql", &body, &[("locale", &locale)]).await?;
    let a = &d["data"]["assetV2"];
    if !a.is_object() {
        return Err(ExtractError::unavailable("Play Suisse: no such title"));
    }
    let token = cookie(http, "https://www.playsuisse.ch/", "id_token");
    if let Some(eps) = a["episodes"].as_array().filter(|e| !e.is_empty()) {
        let entries = eps
            .iter()
            .filter_map(|e| {
                let eid = jstr(e, &["id"])?;
                Some(Entry { url: format!("https://www.playsuisse.ch/watch/{eid}?locale={locale}"), id: Some(eid), title: jstr(e, &["name"]), duration: jnum(e, &["duration"]), ..Default::default() })
            })
            .collect();
        return Ok(Extracted::Playlist(Playlist {
            id: id.clone(),
            title: jstr(a, &["name"]).unwrap_or(id),
            extractor: "PlaySuisse".into(),
            webpage_url: url.to_string(),
            uploader: None,
            entries,
        }));
    }
    if token.is_none() {
        return Err(ExtractError::login(
            "Play Suisse needs a signed-in account: add the account's id_token as a cookie named id_token for playsuisse.ch to the --cookies file",
        ));
    }
    let m = single(a, token.as_deref());
    if m.formats.is_empty() {
        return Err(ExtractError::unavailable("Play Suisse: no HLS stream for this title"));
    }
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(media_id("https://www.playsuisse.ch/watch/763211/0").as_deref(), Some("763211"));
        assert_eq!(media_id("https://www.playsuisse.ch/watch/763182?episodeId=763211").as_deref(), Some("763211"));
        assert_eq!(media_id("https://www.playsuisse.ch/detail/2573198").as_deref(), Some("2573198"));
        assert!(!matches("https://www.playsuisse.ch/"));
    }

    #[test]
    fn asset() {
        let a = json!({"id": "763211", "name": "Knochen", "duration": 3000, "medias": [{"type": "DASH", "url": "https://p/x?a=1"}, {"type": "HLS", "url": "https://p/x?a=1"}],
            "thumbnail16x9": {"id": "t", "url": "https://i/t.jpg"}, "thumbnail2x3": null});
        let m = single(&a, Some("tok+en"));
        assert_eq!(m.formats.len(), 1);
        assert_eq!(m.formats[0].url, "https://p/x?a=1&id_token=tok%2Ben");
        assert_eq!(m.thumbnails.len(), 1);
        assert!(single(&a, None).formats.is_empty());
    }
}
