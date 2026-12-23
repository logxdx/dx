//! Copied from batch 23 (private there; itself a copy of batch 20's), for BET and VH1.
//!
//! Paramount's MTV Networks sites (MTV, Comedy Central, the South Park sites), yt-dlp's `MTVServicesBaseIE`: the
//! page asked for as JSON (`?json=true`) holds the player's `videoDetail`; its `videoServiceUrl` (Topaz) answers the
//! stitched HLS or DASH stream, or a region refusal (most clips play only in the US). Videos behind a TV-provider
//! sign-in take a media token from `auth.mtvnservices.com`; the free-access part of that flow is done here, the TV
//! provider sign-in is not (answered LOGIN_REQUIRED).

use super::common::{get_status, jwt_payload};
use crate::extract::util::{date_from_unix, enc, jnum, jstr, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use serde_json::{json, Map, Value};

/// The children of `v` of type `ty`.
fn children<'a>(v: &'a Value, ty: &'a str) -> impl Iterator<Item = &'a Value> + 'a {
    v["children"].as_array().into_iter().flatten().filter(move |c| c["type"] == ty)
}

/// The `FlexWrapper` that holds the player (directly in the main container, or inside an `AviaWrapper`).
fn flex_wrapper(data: &Value) -> Option<&Value> {
    children(data, "MainContainer")
        .flat_map(|mc| std::iter::once(mc).chain(children(mc, "AviaWrapper")))
        .flat_map(|w| children(w, "FlexWrapper"))
        .find(|v| v.is_object())
}

/// The player's `videoDetail`.
fn video_detail(data: &Value) -> Option<&Value> {
    let from_flex = flex_wrapper(data).and_then(|fw| {
        std::iter::once(fw)
            .chain(children(fw, "AuthSuiteWrapper"))
            .flat_map(|w| children(w, "Player"))
            .map(|p| &p["props"]["videoDetail"])
            .find(|v| v.is_object())
    });
    from_flex.or_else(|| {
        data["children"].as_array().into_iter().flatten().find_map(|c| {
            [&c["handleTVEAuthRedirection"]["videoDetail"], &c["videoDetail"]].into_iter().find(|v| v.is_object())
        })
    })
}

/// A link without its query (the service URL carries `{placeholder}` parameters).
fn strip_query(u: &str) -> &str {
    u.split(['?', '#']).next().unwrap_or(u)
}

/// The error a Topaz answer without a stream stands for.
fn stream_error(d: &Value, site: &str) -> ExtractError {
    let msg = jstr(d, &["error", "errormessage"]).unwrap_or_else(|| "no stream for this video".into());
    if msg.contains("Region") || msg.to_ascii_lowercase().contains("geo") {
        let region = jstr(d, &["error", "requestregion"]).map(|r| format!(" (asked from {r})")).unwrap_or_default();
        ExtractError::new("GEO_BLOCKED", format!("{site}: this video doesn't play in your country{region}; try --proxy"))
    } else {
        ExtractError::unavailable(format!("{site}: {msg}"))
    }
}

const AUTH_HEADERS: [(&str, &str); 3] = [
    ("Accept", "application/json"),
    ("Client-Description", "deviceName=Chrome Windows;deviceType=desktop;system=Windows NT 10.0"),
    ("Api-Version", "2025-07-09"),
];

/// The media token a provider-locked video needs, when the site grants it without a TV provider sign-in.
async fn media_token(http: &Http, data: &Value, flex: Option<&Value>, site: &str) -> Result<String> {
    let config = &data["props"]["authSuiteConfig"];
    let video_config = flex
        .and_then(|fw| children(fw, "AuthSuiteWrapper").map(|w| &w["props"]["videoConfig"]).find(|v| v.is_object()))
        .ok_or_else(|| ExtractError::parse(format!("{site}: no video config")))?;
    let query = format!(
        "clientId={}&countryCode={}",
        enc(&jstr(config, &["clientId"]).unwrap_or_default()),
        enc(&jstr(config, &["countryCode"]).unwrap_or_default())
    );
    let resource = jstr(config, &["resourceId"]).ok_or_else(|| ExtractError::parse(format!("{site}: no auth resource")))?;
    let tokens = http.post_empty(&format!("https://auth.mtvnservices.com/accessToken?{query}"), &AUTH_HEADERS).await?;
    let access = jstr(&tokens, &["applicationAccessToken"]).ok_or_else(|| ExtractError::parse(format!("{site}: no access token")))?;
    let free = jwt_payload(&access).is_some_and(|p| p["accessMethods"].as_array().is_some_and(|a| !a.is_empty()));
    if !free {
        return Err(ExtractError::login(format!(
            "{site}: this video is only available to subscribers of participating TV providers (sign-in through a TV provider isn't supported)"
        )));
    }
    let content: Map<String, Value> = video_config
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| (if k == "videoId" { "id".to_string() } else { k.clone() }, v.clone()))
        .collect();
    let bearer = format!("Bearer {access}");
    let mut h = AUTH_HEADERS.to_vec();
    h.push(("Authorization", &bearer));
    let r = http
        .post_json(&format!("https://auth.mtvnservices.com/mediaToken?{query}"), &json!({"content": content, "resourceId": resource}), &h)
        .await?;
    jstr(&r, &["mediaToken"]).ok_or_else(|| ExtractError::parse(format!("{site}: no media token")))
}

/// Extracts an MTV Networks page: `site` names it in messages, `suitable` tells whether a link is this site's (a 404
/// after a redirect to another site is a geo redirect).
pub async fn extract(http: &Http, url: &str, site: &str, suitable: fn(&str) -> bool) -> Result<Extracted> {
    let page = strip_query(url).to_string();
    let (status, final_url, body) = get_status(http, &format!("{page}?json=true"), &[("Accept", "application/json")]).await?;
    // Nick.com sends other countries to its `/global` page with a 200.
    if status < 400 && !suitable(&final_url) {
        return Err(ExtractError::new("GEO_BLOCKED", format!("{site}: this site redirects your country elsewhere (try --proxy)")));
    }
    if status == 404 {
        if !suitable(&final_url) {
            return Err(ExtractError::new("GEO_BLOCKED", format!("{site}: this site redirects your country elsewhere (try --proxy)")));
        }
        return Err(ExtractError::unavailable(format!("{site}: video not found")));
    }
    if status >= 400 {
        return Err(ExtractError::new("HTTP_STATUS", format!("{site}: the page answered {status}")));
    }
    let data: Value = serde_json::from_str(&body).map_err(|_| ExtractError::parse(format!("{site}: the page gave no player data")))?;
    let detail = video_detail(&data).ok_or_else(|| ExtractError::unavailable(format!("{site}: no video on this page")))?;
    let mgid = jstr(detail, &["mgid"]).ok_or_else(|| ExtractError::parse(format!("{site}: no video id")))?;
    let video_id = mgid.rsplit(':').next().unwrap_or(&mgid).to_string();
    let service = jstr(detail, &["videoServiceUrl"])
        .filter(|u| u.starts_with("http"))
        .ok_or_else(|| ExtractError::unavailable(format!("{site}: this content is no longer available")))?;
    let mut headers: Vec<(&str, String)> = Vec::new();
    if detail["authRequired"].as_bool() == Some(true) {
        headers.push(("X-VIA-TVE-MEDIATOKEN", media_token(http, &data, flex_wrapper(&data), site).await?));
    }
    let h: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let stream_info = http.get_json(&format!("{}?clientPlatform=desktop", strip_query(&service)), &h).await?;
    let stream = &stream_info["stitchedstream"];
    let src = jstr(stream, &["source"]).filter(|s| s.starts_with("http")).ok_or_else(|| stream_error(&stream_info, site))?;
    let formats = match jstr(stream, &["manifesttype"]).as_deref() {
        Some("hls") => vec![Format::hls("hls", &src)],
        Some("dash") => vec![Format::dash("dash", &src)],
        other => return Err(ExtractError::unavailable(format!("{site}: unsupported manifest type {other:?}"))),
    };
    let thumbnails: Vec<Thumbnail> = detail["images"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| {
            Some(Thumbnail { url: jstr(i, &["url"])?, width: i["width"].as_u64().map(|w| w as u32), height: i["height"].as_u64().map(|h| h as u32) })
        })
        .collect();
    let ts = jstr(detail, &["originalPublishDate"]).and_then(|d| unix_from_iso(&d)).or_else(|| jnum(detail, &["publishDate", "timestamp"]).map(|t| t as i64));
    Ok(Extracted::Video(Media {
        id: video_id.clone(),
        title: jstr(detail, &["title"]).unwrap_or(video_id),
        extractor: site.into(),
        webpage_url: url.to_string(),
        description: jstr(detail, &["fullDescription"]).or_else(|| jstr(detail, &["description"])),
        channel: jstr(detail, &["channel", "name"]),
        uploader: jstr(detail, &["parentEntity", "title"]),
        duration: jnum(detail, &["duration", "milliseconds"]).map(|ms| ms / 1000.0),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: thumbnails.first().map(|t| t.url.clone()),
        thumbnails,
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_data() {
        let d = json!({"children":[{"type":"MainContainer","children":[{"type":"FlexWrapper","children":[
            {"type":"Player","props":{"videoDetail":{"mgid":"mgid:arc:showvideo:ws.mtv.com:213ea7f8","title":"T"}}}]}]}]});
        assert_eq!(video_detail(&d).unwrap()["title"], "T");
        let d2 = json!({"children":[{"type":"MainContainer","children":[{"type":"AviaWrapper","children":[{"type":"FlexWrapper","children":[
            {"type":"AuthSuiteWrapper","props":{"videoConfig":{"videoId":"x"}},"children":[{"type":"Player","props":{"videoDetail":{"mgid":"m:a"}}}]}]}]}]}]});
        assert_eq!(video_detail(&d2).unwrap()["mgid"], "m:a");
        assert!(flex_wrapper(&d2).is_some());
        let d3 = json!({"children":[{"handleTVEAuthRedirection":{"videoDetail":{"mgid":"m:b"}}}]});
        assert_eq!(video_detail(&d3).unwrap()["mgid"], "m:b");
        assert_eq!(strip_query("https://topaz.paramount.tech/topaz/api/x/mica.json?clientPlatform={clientPlatform}"), "https://topaz.paramount.tech/topaz/api/x/mica.json");
        let geo = json!({"error":{"errormessage":"Region: IN not found in any policy rules","requestregion":"IN"}});
        assert_eq!(stream_error(&geo, "MTV").code, "GEO_BLOCKED");
        assert_eq!(stream_error(&json!({}), "MTV").code, "VIDEO_UNAVAILABLE");
    }
}
