//! NRL.com Watch (`nrl.com/watch/.../<slug>`): the page's player data (`q-data="{...}"`) gives the HLS manifest,
//! title, summary and dates. A page that first asks for the site's anonymous sign-in gets it (the form's own hidden
//! fields posted back, as the browser does). Locked videos (full matches outside Australia, Watch subscriptions)
//! answer LOGIN_REQUIRED: pass `--cookies` from a signed-in browser.

use super::common::{find_all, search};
use crate::extract::util::{date_from_unix, html_unescape, json_at, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

const SIGNIN: &str = "https://www.nrl.com/account/signin-nrl";

fn video_id(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    if !matches!(u.host_str()?, "nrl.com" | "www.nrl.com") {
        return None;
    }
    let segs: Vec<&str> = u.path().trim_start_matches('/').split('/').collect();
    if segs.first() != Some(&"watch") {
        return None;
    }
    let rest: Vec<&str> = segs[1..].iter().copied().filter(|s| !s.is_empty()).collect();
    rest.last().map(|s| s.to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// The hidden fields of the page's anonymous sign-in form, if it shows one.
fn signin_form(html: &str) -> Option<Vec<(String, String)>> {
    let form = search(html, &[&format!(r#"(?is)(<form\b[^>]*\baction\s*=\s*["']{}["'][^>]*>.*?</form>)"#, regex::escape(SIGNIN))])?;
    let mut out = Vec::new();
    for input in find_all(&form, r"(?is)(<input\b[^>]*>)") {
        let name = search(&input, &[r#"\sname\s*=\s*["']([^"']+)["']"#]);
        let value = search(&input, &[r#"\svalue\s*=\s*["']([^"']+)["']"#]);
        if let (Some(n), Some(v)) = (name, value) {
            out.push((html_unescape(&n), html_unescape(&v)));
        }
    }
    Some(out)
}

/// The player's `q-data` JSON.
fn q_data(html: &str) -> Option<serde_json::Value> {
    let raw = search(html, &[r#"q-data="([^"]+)""#])?;
    let text = html_unescape(&raw);
    json_at(&text, 0)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page_url, mut html) = http.get_text(url, &[]).await?;
    if let Some(fields) = signin_form(&html) {
        let form: Vec<(&str, &str)> = fields.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        html = http.post_form(SIGNIN, &form, &[("Referer", page_url.as_str())]).await?;
    }
    if html.contains("locked-content-video-wrapper") {
        return Err(ExtractError::login("NRL: this video needs a signed-in NRL account (pass --cookies from a signed-in browser)"));
    }
    let q = q_data(&html).ok_or_else(|| ExtractError::unavailable("NRL: no video player on this page"))?;
    let hls = q["streams"]["hls"].as_str().ok_or_else(|| ExtractError::unavailable("NRL: the player has no stream"))?;
    let ts = q["published"].as_str().and_then(unix_from_iso);
    let thumb = q["imageUrl"].as_str().map(|u| crate::extract::util::url_join("https://www.nrl.com/", u));
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: q["name"].as_str().map(str::to_string).unwrap_or(id),
        extractor: "nrlwatch".into(),
        webpage_url: page_url,
        description: q["summary"].as_str().map(str::to_string),
        duration: q["duration"].as_f64(),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: thumb,
        formats: vec![Format::hls("hls", hls)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_page() {
        assert_eq!(video_id("https://www.nrl.com/watch/news/match-highlights-titans-v-knights-862805/").as_deref(), Some("match-highlights-titans-v-knights-862805"));
        assert_eq!(
            video_id("https://www.nrl.com/watch/matches/telstra-premiership/2025/grand-final/full-match-replay-storm-v-broncos---grand-final-2025/").as_deref(),
            Some("full-match-replay-storm-v-broncos---grand-final-2025")
        );
        assert!(!matches("https://www.nrl.com/watch/"));
        assert!(!matches("https://www.nrl.com/news/2019/04/21/x/"));
        let html = r#"<form method="post" action="https://www.nrl.com/account/signin-nrl"><input type="hidden" name="a" value="1"><input name="b" value="x&amp;y"/><input name="c"></form>"#;
        assert_eq!(signin_form(html), Some(vec![("a".into(), "1".into()), ("b".into(), "x&y".into())]));
        let page = r#"<div q-data="{&quot;name&quot;:&quot;Match Highlights&quot;,&quot;streams&quot;:{&quot;hls&quot;:&quot;https://x/a.m3u8&quot;},&quot;duration&quot;:270.0}"></div>"#;
        let q = q_data(page).unwrap();
        assert_eq!(q["streams"]["hls"], "https://x/a.m3u8");
        assert_eq!(q["duration"], 270.0);
    }
}
