//! TrueID (yt-dlp's TrueID): `trueid.id`, `trueid.ph` and `vn.trueid.net` `/movie/<id>/...` and
//! `/series/<series>/<id>/...`. Details come from the page's Next.js data (`initialContentData`), the stream from
//! `/cmsPostProxy/contents/video/<id>/streamer?os=android` (POST), which explains a refusal in `meta.message` (a
//! country block answers GEO_BLOCKED).

use super::common::{next_data, rx, search};
use crate::extract::util::{date_from_unix, jnum, jstr, unix_from_iso, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use serde_json::Value;

fn parse(url: &str) -> Option<(String, String)> {
    let c = rx(r"^https?://(vn\.trueid\.net|trueid\.(?:id|ph))/(?:movie|series/[^/]+)/([^/?#&]+)").captures(url)?;
    Some((c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    parse(url).is_some()
}

fn age_limit(rate: &str) -> Option<u32> {
    match rate.trim().to_ascii_uppercase().as_str() {
        "PG" => Some(7),
        "G" | "U" | "SU" | "ALL" => Some(0),
        "PG-13" | "13+" | "R13" => Some(13),
        "R" | "17+" | "D" | "R18" | "18+" | "NC-17" => Some(if rate.contains("17") { 17 } else { 18 }),
        r => r.trim_end_matches('+').parse().ok().filter(|n: &u32| *n <= 21),
    }
}

fn stream_format(stream_url: &str) -> Format {
    match url_ext(stream_url).as_deref() {
        Some("m3u8") => Format::hls("hls", stream_url),
        Some("mpd") => Format::dash("dash", stream_url),
        e => {
            let ext = e.unwrap_or("mp4");
            Format::http(ext, stream_url, ext)
        }
    }
}

fn title_from_page(html: &str) -> Option<String> {
    search(html, &[r"Nonton (.+) Gratis", r"Xem (.+) Miễn phí", r"Watch (.+) Free"])
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (domain, id) = parse(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await?;
    let data = next_data(&html).map(|d| d["props"]["pageProps"]["initialContentData"].clone()).filter(Value::is_object).unwrap_or_default();
    let api = format!("https://{domain}/cmsPostProxy/contents/video/{id}/streamer?os=android");
    let r = http
        .client()
        .post(&api)
        .header("User-Agent", &http.user_agent)
        .header("Content-Length", "0")
        .body("")
        .send()
        .await
        .map_err(|e| ExtractError::new("NETWORK", format!("{api}: {e}")))?;
    let status = r.status().as_u16();
    let body: Value = r.json().await.unwrap_or_default();
    if status >= 400 {
        let msg = jstr(&body, &["meta", "message"]).unwrap_or_else(|| format!("the stream API answered {status}"));
        return Err(if msg.contains("country") {
            ExtractError::new("GEO_BLOCKED", format!("TrueID: {msg}"))
        } else {
            ExtractError::unavailable(format!("TrueID: {msg}"))
        });
    }
    let stream = jstr(&body, &["data", "stream", "stream_url"]).ok_or_else(|| ExtractError::unavailable("TrueID: no stream for this video"))?;
    let thumbnails = data["thumb_list"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(_, u)| u.as_str().filter(|u| u.starts_with("http")).map(|u| Thumbnail { url: u.into(), ..Default::default() }))
        .collect();
    let ts = jstr(&data, &["create_date"]).and_then(|d| unix_from_iso(&d));
    Ok(Extracted::Video(Media {
        title: jstr(&data, &["title"]).or_else(|| title_from_page(&html)).unwrap_or_else(|| id.clone()),
        id,
        extractor: "TrueID".into(),
        webpage_url: url.into(),
        description: jstr(&data, &["synopsis"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnails,
        age_limit: jstr(&data, &["rate"]).and_then(|r| age_limit(&r)),
        view_count: jnum(&data, &["count_views"]).map(|v| v as u64),
        like_count: jnum(&data, &["count_likes"]).map(|v| v as u64),
        tags: data["article_category_details"].as_array().into_iter().flatten().filter_map(|c| jstr(c, &["name"])).collect(),
        formats: vec![stream_format(&stream)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_helpers() {
        assert_eq!(parse("https://trueid.id/movie/XYNlDOZZJzL6/pengabdi-setan/"), Some(("trueid.id".into(), "XYNlDOZZJzL6".into())));
        assert_eq!(parse("https://vn.trueid.net/series/7DNPM7Bpa9wv/pwLgEQ4Xbda2/haikyu-vua-bong-chuyen-phan-1/"), Some(("vn.trueid.net".into(), "pwLgEQ4Xbda2".into())));
        assert_eq!(parse("https://trueid.ph/series/l8rvvAw7Jwv8/l8rvvAw7Jwv8/naruto-trailer/").map(|p| p.1), Some("l8rvvAw7Jwv8".into()));
        assert!(!matches("https://trueid.id/"));
        assert_eq!(age_limit("PG"), Some(7));
        assert_eq!(age_limit("13+"), Some(13));
        assert_eq!(stream_format("https://a/x.m3u8?t=1").protocol, crate::extract::Protocol::M3u8);
        assert_eq!(title_from_page("<title>Nonton Pengabdi Setan Gratis | TrueID</title>").as_deref(), Some("Pengabdi Setan"));
    }
}
