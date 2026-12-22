//! Naver TV and clips (`tv.naver.com/v/<n>`, `m.naver.com/shorts/?seedMediaId=...&serviceType=...`, Naver TV embeds):
//! the clip viewer's card API gives the metadata and a DASH description (as JSON) whose representations are plain MP4
//! files or HLS playlists. `tv.naver.com` links redirect to the shorts viewer, which names the media id.

use crate::extract::util::{host, jnum, jpath, jstr, path_parts, query_param, split_codecs, unix_from_iso, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

pub fn matches(url: &str) -> bool {
    match host(url).as_str() {
        // `m.naver.com` (host() drops the `m.`)
        "naver.com" => path_parts(url).first().map(String::as_str) == Some("shorts") && query_param(url, "seedMediaId").is_some(),
        "tv.naver.com" => {
            let p = path_parts(url);
            matches!(p.first().map(String::as_str), Some("v" | "embed")) && p.get(1).is_some_and(|id| id.chars().all(|c| c.is_ascii_digit()))
        }
        _ => false,
    }
}

/// The card API's name for a `serviceType` link parameter.
fn service_type(s: &str) -> Option<&'static str> {
    Some(match s {
        "BLOG" | "MOMENT" => "BLOG",
        "CHZZK" => "CHZZK",
        "CLIP" => "CLIP",
        "ENTER" => "ENTER",
        "KNOWLEDGE" => "KNOWLEDGE",
        "KNOWLEDGE_PLUS" => "KNOWLEDGE_PLUS",
        "MYPLACE" | "MY_PLACE" => "MY_PLACE",
        "NAVER_TV" | "NOW" | "NTV" => "NAVER_TV",
        "NEWS" => "NEWS",
        "SHOPPING" | "SHOPPINGLIVE" => "SHOPPING",
        "SPORTS" => "SPORTS",
        _ => return None,
    })
}

fn formats_from(content: &Value) -> Vec<Format> {
    let mut out: Vec<Format> = Vec::new();
    let arr = |v: &Value| v.as_array().cloned().unwrap_or_default();
    for mpd in arr(&content["vod"]["playback"]["MPD"]) {
        for period in arr(&mpd["Period"]) {
            for set in arr(&period["AdaptationSet"]) {
                for r in arr(&set["Representation"]) {
                    let base = jpath(&r, &["BaseURL", "0"]).and_then(Value::as_str).map(str::to_string);
                    let rid = jstr(&r, &["@id"]).unwrap_or_default();
                    let (vcodec, acodec) = jstr(&r, &["@codecs"]).map(|c| split_codecs(&c)).unwrap_or((None, None));
                    let audio_only = vcodec.as_deref() == Some("none");
                    let mut f = match base.as_deref().map(|b| (b, url_ext(b))) {
                        Some((b, Some(ext))) if matches!(ext.as_str(), "mp4" | "m4v" | "m4a") => {
                            Format::http(&format!("http-{rid}"), b, if ext == "m4a" { "m4a" } else { "mp4" })
                        }
                        _ => match jstr(&r, &["@nvod:m3u"]) {
                            Some(m3u) => {
                                let mut f = Format::hls(&format!("hls-{rid}"), &m3u);
                                if audio_only {
                                    f.ext = "m4a".into();
                                }
                                f
                            }
                            None => continue,
                        },
                    };
                    f.vcodec = vcodec;
                    f.acodec = acodec;
                    f.width = jnum(&r, &["@width"]).map(|x| x as u32);
                    f.height = jnum(&r, &["@height"]).map(|x| x as u32);
                    f.fps = jnum(&r, &["@frameRate"]);
                    f.asr = jnum(&r, &["@audioSamplingRate"]).map(|x| x as u32);
                    f.tbr = jnum(&r, &["@bandwidth"]).map(|b| b / 1000.0);
                    if !out.iter().any(|o| o.url == f.url) {
                        out.push(f);
                    }
                }
            }
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let mut link = url.to_string();
    if host(url) == "tv.naver.com" {
        let id = path_parts(url).get(1).cloned().unwrap_or_default();
        let (final_url, _) = http.get_text(&format!("https://tv.naver.com/v/{id}"), &[]).await?;
        if query_param(&final_url, "seedMediaId").is_none() {
            return Err(ExtractError::unavailable(format!("Naver TV: clip {id} not found")));
        }
        link = final_url;
    }
    let media_id = query_param(&link, "seedMediaId").filter(|m| m.chars().all(|c| c.is_ascii_hexdigit()) && !m.is_empty())
        .ok_or_else(|| ExtractError::unsupported(url))?;
    let st = query_param(&link, "serviceType").and_then(|s| service_type(&s)).ok_or_else(|| ExtractError::parse("Naver: missing or unsupported serviceType"))?;
    let card = http
        .get_json(&format!("https://creatorhub-api.naver.com/api/v9.0/clipviewer/card?seedMediaId={media_id}&serviceType={st}"), &[])
        .await?;
    let content = &card["body"]["card"]["content"];
    if let Some(err) = content.get("error").filter(|e| e.is_object()) {
        let msg = [jstr(err, &["errorCode"]), jstr(err, &["errorTitle"])].into_iter().flatten().collect::<Vec<_>>().join(": ");
        return Err(ExtractError::unavailable(format!("Naver: {msg}")));
    }
    if !content.is_object() {
        return Err(ExtractError::unavailable("Naver: clip not found"));
    }
    let formats = formats_from(content);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Naver returned no streams"));
    }
    let ts = jstr(content, &["publishedTime"]).and_then(|t| unix_from_iso(&insert_colon(&t)));
    let title = jstr(content, &["title"])
        .or_else(|| jstr(content, &["description"]).and_then(|d| crate::extract::util::title_from_text(&d, 72)))
        .unwrap_or_else(|| media_id.clone());
    let channel = jstr(content, &["channel", "channelName"]).or_else(|| jstr(content, &["profile", "nickname"]));
    let channel_id = jstr(content, &["channel", "channelId"]).or_else(|| jstr(content, &["profile", "clipId"]));
    Ok(Extracted::Video(Media {
        id: media_id.clone(),
        title,
        extractor: "naver".into(),
        webpage_url: jstr(content, &["endUrl"]).unwrap_or_else(|| link.clone()),
        description: jstr(content, &["description"]).map(|d| d.trim().to_string()).filter(|d| !d.is_empty()),
        uploader: channel.clone(),
        channel,
        channel_id,
        duration: jnum(content, &["videoQuality", "duration"]),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        view_count: jnum(content, &["count"]).map(|x| x as u64),
        thumbnail: jstr(content, &["thumbnailImageUrl"]),
        formats,
        ..Default::default()
    }))
}

/// `2013-09-03T18:32:34.000+0900` with the offset written `+09:00`, which [`unix_from_iso`] reads.
fn insert_colon(t: &str) -> String {
    let b = t.as_bytes();
    if b.len() > 5 && matches!(b[b.len() - 5], b'+' | b'-') && b[b.len() - 4..].iter().all(u8::is_ascii_digit) {
        format!("{}:{}", &t[..t.len() - 2], &t[t.len() - 2..])
    } else {
        t.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_mpd() {
        assert!(matches("https://m.naver.com/shorts/?seedMediaId=4B40C2B7F4BC7C7BBA5237C5E3CED1ADEAF5&serviceType=NTV"));
        assert!(matches("https://tv.naver.com/v/81652"));
        assert!(matches("https://tv.naver.com/embed/81652"));
        assert!(!matches("https://tv.naver.com/megastudy"));
        assert!(!matches("https://www.naver.com/"));
        assert_eq!(unix_from_iso(&insert_colon("2013-09-03T18:32:34.000+0900")), Some(1378200754));
        let c = serde_json::json!({"vod": {"playback": {"MPD": [{"Period": [{"AdaptationSet": [{"Representation": [
            {"BaseURL": ["https://a/x_720P.mp4?hdnts=1"], "@id": "PD_720P", "@bandwidth": "2227822", "@width": "1280", "@height": "548", "@codecs": "avc1.4d401f,mp4a.40.2"},
            {"BaseURL": ["https://a/x/playlist"], "@nvod:m3u": "https://a/x.m3u8", "@id": "A1", "@codecs": "mp4a.40.2"}
        ]}]}]}]}}});
        let f = formats_from(&c);
        assert_eq!(f[0].format_id, "http-PD_720P");
        assert_eq!(f[0].height, Some(548));
        assert_eq!(f[1].format_id, "hls-A1");
        assert_eq!(f[1].ext, "m4a");
    }
}
