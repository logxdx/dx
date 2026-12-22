//! DR TV (`dr.dk/drtv/episode/<slug>_<id>`, `/drtv/program/...`, `/drtv/se/...`): the item's metadata from DR's
//! catalogue API and its streams from the account API with the anonymous token DR's apps use. The standard picture
//! ranks first; audio description, spoken subtitles and sign language versions follow. Programmes DR may only show in
//! Denmark answer GEO_BLOCKED from elsewhere.

use crate::extract::util::{date_from_unix, host, jnum, jstr, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use serde_json::{json, Value};

fn item_id(url: &str) -> Option<String> {
    if !matches!(host(url).as_str(), "dr.dk" | "dr-massive.com") {
        return None;
    }
    let p = path_parts(url);
    if p.first().map(String::as_str) != Some("drtv") || !matches!(p.get(1).map(String::as_str), Some("se" | "episode" | "program")) {
        return None;
    }
    let (_, id) = p.get(2)?.rsplit_once('_')?;
    (!id.is_empty() && id.chars().all(|c| c.is_ascii_digit())).then(|| id.to_string())
}

pub fn matches(url: &str) -> bool {
    item_id(url).is_some()
}

/// A random version-4 UUID for the anonymous sign-in (DR wants a device id).
fn device_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut bytes = [0u8; 16];
    for (i, chunk) in bytes.chunks_mut(8).enumerate() {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_usize(i);
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
        chunk.copy_from_slice(&h.finish().to_le_bytes());
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

fn sub_lang(lang: &str) -> &str {
    match lang {
        "DanishLanguageSubtitles" => "da",
        "ForeignLanguageSubtitles" => "da_foreign",
        "CombinedLanguageSubtitles" => "da_combined",
        l => l,
    }
}

fn formats_and_subs(streams: &[Value]) -> (Vec<Format>, std::collections::BTreeMap<String, Vec<Subtitle>>) {
    let mut formats = Vec::new();
    let mut subs: std::collections::BTreeMap<String, Vec<Subtitle>> = std::collections::BTreeMap::new();
    for s in streams {
        let Some(u) = jstr(s, &["url"]) else { continue };
        let service = jstr(s, &["accessService"]).unwrap_or_default();
        let special = matches!(service.as_str(), "SpokenSubtitles" | "SignLanguage" | "VisuallyInterpreted");
        let kind = jstr(s, &["format"]).unwrap_or_else(|| "hls".into());
        let kind = kind.rsplit('/').next().unwrap_or("hls");
        let mut f = Format::hls(&if service.is_empty() || service == "StandardVideo" { kind.to_string() } else { format!("{kind}-{service}") }, &u);
        f.preference = Some(match service.as_str() {
            "StandardVideo" | "" => 0,
            _ if special => -2,
            _ => -1,
        });
        f.format_note = (!service.is_empty()).then(|| service.clone());
        formats.push(f);
        let suffix = if special { format!("-{service}") } else { String::new() };
        for t in s["subtitles"].as_array().into_iter().flatten() {
            let Some(link) = jstr(t, &["link"]) else { continue };
            let key = format!("{}{suffix}", sub_lang(&jstr(t, &["language"]).unwrap_or_else(|| "da".into())));
            let list = subs.entry(key).or_default();
            if !list.iter().any(|x| x.url == link) {
                list.push(Subtitle { url: link, ext: "vtt".into(), name: None });
            }
        }
    }
    (formats, subs)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = item_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let item: Value = http
        .get_json(
            &format!(
                "https://production-cdn.dr-massive.com/api/items/{id}?device=web_browser&expand=all&ff=idp,ldp,rpt&geoLocation=dk&isDeviceAbroad=false&lang=da&segments=drtv,optedout&sub=Anonymous"
            ),
            &[],
        )
        .await?;
    let tokens = http
        .post_json(
            "https://isl.dr-massive.com/api/authorization/anonymous-sso?device=phone_android&lang=da&supportFallbackToken=true",
            &json!({"deviceId": device_id(), "scopes": ["Catalog"], "optout": true}),
            &[],
        )
        .await?;
    let token = tokens
        .as_array()
        .into_iter()
        .flatten()
        .find(|t| t["type"].as_str() == Some("UserAccount"))
        .and_then(|t| jstr(t, &["value"]))
        .ok_or_else(|| ExtractError::parse("DR TV: no anonymous token"))?;
    let streams = http
        .get_json_status(
            &format!("https://production.dr-massive.com/api/account/items/{id}/videos?delivery=stream&device=web_browser&ff=idp,ldp,rpt&lang=da&resolution=HD-1080&sub=Anonymous"),
            &[("authorization", &format!("Bearer {token}"))],
        )
        .await
        .map(|(_, v)| v)?;
    let (formats, subtitles) = formats_and_subs(streams.as_array().map(Vec::as_slice).unwrap_or(&[]));
    let geo = item["season"]["customFields"]["IsGeoRestricted"].as_bool() == Some(true)
        || item["customFields"]["IsGeoRestricted"].as_bool() == Some(true);
    if formats.is_empty() {
        if geo {
            return Err(ExtractError::new("GEO_BLOCKED", "DR TV: this programme plays only in Denmark (try --proxy)"));
        }
        let msg = jstr(&streams, &["message"]).unwrap_or_else(|| "no streams for this programme".into());
        return Err(ExtractError::unavailable(format!("DR TV: {msg}")));
    }
    if geo {
        if let Err(e) = http.get_text(&formats[0].url, &[]).await {
            if e.code == "HTTP_FORBIDDEN" {
                return Err(ExtractError::new("GEO_BLOCKED", "DR TV: this programme plays only in Denmark (try --proxy)"));
            }
        }
    }
    let ts = jstr(&item, &["customFields", "AvailableFrom"]).and_then(|s| unix_from_iso(&s));
    let thumb = jstr(&item, &["images", "wallpaper"]);
    let vid = jstr(&item, &["customId"]).map(|c| c.rsplit(':').next().unwrap_or(&c).to_string()).unwrap_or(id.clone());
    Ok(Extracted::Video(Media {
        id: vid,
        title: jstr(&item, &["title"]).unwrap_or(id.clone()),
        extractor: "drtv".into(),
        webpage_url: url.to_string(),
        description: jstr(&item, &["description"]),
        channel: jstr(&item, &["season", "show", "title"]),
        duration: jnum(&item, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        formats,
        subtitles,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_streams() {
        assert_eq!(item_id("https://www.dr.dk/drtv/episode/matador_-vi-vil-fred-her-til-lands_540746").as_deref(), Some("540746"));
        assert_eq!(item_id("https://www.dr.dk/drtv/serie/matador_1234"), None);
        let d = device_id();
        assert_eq!((d.len(), &d[14..15]), (36, "4"));
        let s = serde_json::json!([
            {"format": "video/hls", "accessService": "StandardVideo", "url": "https://x/master.m3u8",
             "subtitles": [{"link": "https://x/da.vtt", "language": "CombinedLanguageSubtitles"}]},
            {"format": "video/hls", "accessService": "SignLanguage", "url": "https://x/sl.m3u8", "subtitles": []}]);
        let (f, subs) = formats_and_subs(s.as_array().unwrap());
        assert_eq!((f[0].format_id.as_str(), f[0].preference), ("hls", Some(0)));
        assert_eq!((f[1].format_id.as_str(), f[1].preference), ("hls-SignLanguage", Some(-2)));
        assert!(subs.contains_key("da_combined"));
    }
}
