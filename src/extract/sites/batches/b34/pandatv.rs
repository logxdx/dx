//! PandaTV live channels (`pandalive.co.kr/play/<user>`): the live API's watch call gives the channel's HLS stream
//! (Amazon IVS) and the broadcast's title, start, viewers and likes. An ended broadcast is NOT_LIVE; adult, sign-in,
//! coin, ticket and password walls are reported as the site states them.

use super::common::{media, post_any_status, search};
use crate::extract::util::{date_from_unix, jstr, ju64, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};
use serde_json::Value;

const ORIGIN: &str = "https://www.pandalive.co.kr";

fn channel(url: &str) -> Option<String> {
    search(url, &[r"^https?://(?:www\.|m\.)?pandalive\.co\.kr/play/(\w+)"])
}

pub fn matches(url: &str) -> bool {
    channel(url).is_some()
}

/// The refusal the API's `errorData.code` stands for.
fn api_error(code: &str, id: &str, message: Option<String>) -> ExtractError {
    match code {
        "castEnd" => ExtractError::new("NOT_LIVE", format!("PandaTV: {id} is not live now")),
        "needAdult" => ExtractError::login("PandaTV: adult verification is required for this stream (use --cookies)"),
        "needLogin" => ExtractError::login("PandaTV: sign-in is required for this stream (use --cookies)"),
        "needCoinPurchase" => ExtractError::login("PandaTV: a coin purchase is required for this stream"),
        "needUnlimitItem" => ExtractError::login("PandaTV: a ticket purchase is required for this stream"),
        "needPw" => ExtractError::login("PandaTV: this stream is password-protected"),
        "wrongPw" => ExtractError::login("PandaTV: wrong password"),
        // The API's "automatic connection prevention" check: a reCAPTCHA, which dx doesn't solve.
        "recaptcha" => ExtractError::blocked("pandalive.co.kr"),
        _ => ExtractError::parse(format!(
            "PandaTV: API returned error code {code}{}",
            message.map(|m| format!(" with error message: {m}")).unwrap_or_default()
        )),
    }
}

/// `2026-12-23 12:04:11` (KST) as seconds since 1970.
fn start_time(s: &str) -> Option<i64> {
    unix_from_iso(&format!("{}+09:00", s.trim().replacen(' ', "T", 1))).filter(|t| *t > 0)
}

fn media_of(id: &str, url: &str, v: &Value) -> Result<crate::extract::Media> {
    let hls = jstr(v, &["PlayList", "hls", "0", "url"]).ok_or_else(|| ExtractError::parse("PandaTV: no stream link in the answer"))?;
    let info = &v["media"];
    let title = jstr(info, &["title"]).unwrap_or_else(|| id.to_string());
    let mut m = media("PandaTv", id, &title, url);
    m.formats = vec![Format::hls("hls", &hls).header("Origin", ORIGIN)];
    m.http_headers.insert("Origin".into(), ORIGIN.into());
    m.is_live = Some(true);
    m.channel = jstr(info, &["userNick"]);
    m.channel_id = Some(id.to_string());
    m.thumbnail = jstr(info, &["ivsThumbnail"]).filter(|u| u.starts_with("http"));
    m.like_count = ju64(info, &["likeCnt"]);
    m.timestamp = jstr(info, &["startTime"]).and_then(|t| start_time(&t));
    m.upload_date = m.timestamp.map(date_from_unix);
    if info["isAdult"].as_bool() == Some(true) {
        m.age_limit = Some(19);
    }
    Ok(m)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = channel(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, v) = post_any_status(
        http,
        "https://api.pandalive.co.kr/v1/live/play",
        &[("action", "watch"), ("userId", &id)],
        None,
        &[("Origin", ORIGIN), ("Referer", &format!("{ORIGIN}/"))],
    )
    .await?;
    if let Some(code) = jstr(&v, &["errorData", "code"]) {
        return Err(api_error(&code, &id, jstr(&v, &["message"])));
    }
    Ok(Extracted::Video(media_of(&id, url, &v)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls_and_answers() {
        assert_eq!(channel("https://www.pandalive.co.kr/play/bebenim").as_deref(), Some("bebenim"));
        assert_eq!(channel("https://m.pandalive.co.kr/play/bebenim?x=1").as_deref(), Some("bebenim"));
        assert!(channel("https://www.pandalive.co.kr/").is_none());
        assert_eq!(api_error("castEnd", "x", None).code, "NOT_LIVE");
        assert_eq!(api_error("needAdult", "x", None).code, "LOGIN_REQUIRED");
        assert_eq!(api_error("recaptcha", "x", None).code, "BLOCKED");
        assert_eq!(start_time("2026-12-23 12:04:11"), Some(1797995051));
        let v = json!({"PlayList": {"hls": [{"url": "https://ivs/x.m3u8"}]}, "media": {"title": "T", "userNick": "N", "likeCnt": 5}});
        let m = media_of("u", "https://www.pandalive.co.kr/play/u", &v).unwrap();
        assert_eq!(m.title, "T");
        assert_eq!(m.formats[0].http_headers["Origin"], ORIGIN);
    }
}
