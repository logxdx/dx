//! MediaKlikk, M4 Sport and Híradó (Hungarian public media, MTVA): a video article (`mediaklikk.hu/.../video/
//! [<y>/<m>/<d>/]<slug>`, `m4sport.hu/video/...`, `hirado.hu/<section>/video/...`, `.../cikk/...`). The page's
//! `loadPlayer(...)` call carries the player's parameters and an encrypted token; MTVA's player page, given them back,
//! sets up JW Player with the HLS link (and subtitles).

use super::common::{captures, media, og_title, search_html};
use crate::extract::util::{enc, json_after, jstr};
use crate::extract::{ExtractError, Extracted, Format, Http, Result, Subtitle};
use serde_json::Value;

const VALID: &str = r"^https?://(?:www\.)?(?:mediaklikk|m4sport|hirado)\.hu/.*?(?:videok?|cikk)/(?:([0-9]{4})/([0-9]{1,2})/([0-9]{1,2})/)?([^/#?_]+)";

pub fn matches(url: &str) -> bool {
    captures(VALID, url).is_some()
}

/// The player page's query from the page's `loadPlayer` parameters: the token (URL-decoded) as `video`, scalar values
/// as they are (Python's spelling of booleans, as the site's own player sends them), a list by its first item.
fn player_query(data: &Value) -> Option<String> {
    let obj = data.as_object()?;
    let token = obj.get("token")?.as_str()?;
    let token = url::form_urlencoded::parse(format!("t={}", token.replace('+', "%2B")).as_bytes()).next()?.1.into_owned();
    let mut parts = Vec::new();
    for (k, v) in obj {
        let val = match v {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            Value::Bool(b) => if *b { "True".into() } else { "False".into() },
            Value::Array(a) => match a.first() {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Number(n)) => n.to_string(),
                _ => continue,
            },
            _ => continue,
        };
        if k == "token" || k.starts_with("adVast") {
            continue;
        }
        parts.push(format!("{}={}", enc(k), enc(&val)));
    }
    parts.push(format!("video={}", enc(&token)));
    Some(parts.join("&"))
}

/// `YYYYMMDD` from the article date (`2025. augusztus 9.` or `2025.08.09.`).
fn page_date(html: &str) -> Option<String> {
    let raw = search_html(html, &[r#"<p+\b[^>]+\bclass="article_date">([^<]+)<"#])?;
    let nums: Vec<u32> = crate::extract::util::regex_cached(r"\d+").ok()?.find_iter(&raw).filter_map(|m| m.as_str().parse().ok()).collect();
    const MONTHS: [&str; 12] =
        ["január", "február", "március", "április", "május", "június", "július", "augusztus", "szeptember", "október", "november", "december"];
    let low = raw.to_lowercase();
    match (nums.as_slice(), MONTHS.iter().position(|n| low.contains(n))) {
        ([y, d, ..], Some(m)) if *y > 1900 => Some(format!("{y:04}{:02}{d:02}", m + 1)),
        ([y, m, d, ..], None) if *y > 1900 && *m <= 12 => Some(format!("{y:04}{m:02}{d:02}")),
        _ => None,
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let c = captures(VALID, url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page_url, html) = http.get_text(url, &[]).await?;
    let marker = crate::extract::util::regex_cached(r#"loadPlayer\((?:\s*["'][^"']+["']\s*,)?"#).unwrap();
    let data = crate::extract::util::json_after_re(&html, &marker)
        .ok_or_else(|| ExtractError::unavailable("MediaKlikk: no video on this page"))?;
    let id = jstr(&data, &["contentId"]).ok_or_else(|| ExtractError::unavailable("MediaKlikk: no video on this page"))?;
    let title = jstr(&data, &["title"])
        .or_else(|| og_title(&html))
        .or_else(|| search_html(&html, &[r#"<h\d+\b[^>]+\bclass="article_title">([^<]+)<"#]))
        .unwrap_or_else(|| id.clone());
    let query = player_query(&data).ok_or_else(|| ExtractError::parse("MediaKlikk: no player token"))?;
    let (_, player) = http.get_text(&format!("https://player.mediaklikk.hu/playernew/player.php?{query}"), &[("Referer", &page_url)]).await?;
    let setup = json_after(&player, "pl.setup(").ok_or_else(|| ExtractError::parse("MediaKlikk: no player setup"))?;
    let item = setup["playlist"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|p| jstr(p, &["type"]).as_deref() == Some("hls") && jstr(p, &["file"]).is_some_and(|f| f.starts_with("http")))
        .ok_or_else(|| ExtractError::unavailable("MediaKlikk: the player gave no stream (geo-limited or expired)"))?;
    let hls = jstr(item, &["file"]).unwrap_or_default();
    let mut m = media(&id, &title, "MediaKlikk", &page_url, vec![Format::hls("hls", &hls)]);
    m.upload_date = match (&c[1], &c[2], &c[3]) {
        (Some(y), Some(mo), Some(d)) => Some(format!("{y}{:0>2}{:0>2}", mo, d)),
        _ => page_date(&html),
    };
    m.thumbnail = jstr(&data, &["bgImage"]);
    m.channel = jstr(&data, &["series"]);
    for t in item["tracks"].as_array().into_iter().flatten() {
        let Some(f) = jstr(t, &["file"]).filter(|f| f.starts_with("http") && !f.contains("['")) else { continue };
        let ext = if f.contains(".vtt") { "vtt" } else { "srt" };
        m.subtitles.entry("hu".into()).or_default().push(Subtitle { url: f, ext: ext.into(), name: jstr(t, &["label"]) });
    }
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_query() {
        let c = captures(VALID, "https://mediaklikk.hu/ajanlo/video/2025/08/04/heviz-dzsungel-a-viz-alatt-ajanlo-08-10/").unwrap();
        assert_eq!((c[1].as_deref(), c[4].as_deref()), (Some("2025"), Some("heviz-dzsungel-a-viz-alatt-ajanlo-08-10")));
        assert!(matches("https://mediaklikk.hu/video/hazajaro-bilo-hegyseg-verocei-barangolas-a-drava-menten/"));
        assert!(matches("https://m4sport.hu/video/2025/08/07/holnap-kezdodik-a-12-vilagjatekok/"));
        assert!(matches("https://hirado.hu/belfold/video/2025/08/09/nyitott-porta-napok-2025/"));
        assert!(!matches("https://hirado.hu/belfold/"));
        let d: Value = serde_json::from_str(r#"{"token":"U2F%2FN%3D","blogId":10,"autostart":false,"contentId":1,"subtitlePath":["/a.srt"],"recommendationSettings":{"x":1}}"#).unwrap();
        let q = player_query(&d).unwrap();
        assert!(q.contains("autostart=False") && q.contains("contentId=1") && q.contains("subtitlePath=%2Fa.srt"));
        assert!(q.ends_with("video=U2F%2FN%3D") && !q.contains("recommendation"));
        assert_eq!(page_date(r#"<p class="article_date">2025. július 3. 12:00</p>"#).as_deref(), Some("20250703"));
    }
}
