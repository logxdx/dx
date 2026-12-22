//! Nintendo Direct presentations (`nintendo.com/[<locale>/]nintendo-direct/<slug>/`): the page's Next.js Apollo state
//! (or, failing that, Nintendo's GraphQL API that yt-dlp's NintendoIE queries) names the Cloudinary video asset, whose
//! HLS master is served from `assets.nintendo.com`. A Direct that only ran as a YouTube live stream is handed to
//! dx's YouTube extractor.

use super::common::{next_data, youtube_watch};
use crate::extract::util::{date_from_unix, enc, host, jstr, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::{json, Value};

pub fn matches(url: &str) -> bool {
    target(url).is_some()
}

/// (locale as given, slug).
fn target(url: &str) -> Option<(Option<String>, String)> {
    if host(url) != "nintendo.com" {
        return None;
    }
    let p = path_parts(url);
    let locale_ok = |l: &str| {
        let (a, b) = l.split_once('-').unwrap_or((l, ""));
        a.len() == 2 && (b.is_empty() || b.len() == 2) && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    };
    match p.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["nintendo-direct", slug, ..] => Some((None, slug.to_string())),
        [loc, "nintendo-direct", slug, ..] if locale_ok(loc) => Some((Some(loc.to_string()), slug.to_string())),
        _ => None,
    }
}

/// `en-ca` → `en_CA`, nothing → `en_US` (yt-dlp's locale rule).
fn api_locale(locale: Option<&str>) -> String {
    let l = locale.unwrap_or("US");
    let (lang, country) = l.rsplit_once('-').unwrap_or(("", l));
    format!("{}_{}", if lang.is_empty() { "en".to_string() } else { lang.to_lowercase() }, country.to_uppercase())
}

/// Percent-encodes an asset path, keeping `/` (Python's `urllib.parse.quote`).
fn quote(path: &str) -> String {
    path.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn asset_url(path: &str) -> String {
    format!("https://assets.nintendo.com/{}", quote(path.trim_start_matches('/')))
}

/// The plain text of a rich-text description (Contentful JSON) or of `{text}`.
fn rich_text(v: &Value) -> Option<String> {
    if let Some(t) = jstr(v, &["text"]) {
        return Some(t);
    }
    fn walk(v: &Value, out: &mut String) {
        match v {
            Value::Object(m) => {
                if let Some(Value::String(s)) = m.get("value") {
                    out.push_str(s);
                }
                if let Some(c) = m.get("content") {
                    walk(c, out);
                }
                if m.get("nodeType").and_then(Value::as_str) == Some("paragraph") {
                    out.push('\n');
                }
            }
            Value::Array(a) => a.iter().for_each(|x| walk(x, out)),
            _ => {}
        }
    }
    let mut out = String::new();
    walk(v.get("json").unwrap_or(v), &mut out);
    let t = out.trim().to_string();
    (!t.is_empty()).then_some(t)
}

/// The Direct's record in the page's Apollo cache, with `__ref` links resolved one level down.
fn from_page(html: &str, slug: &str) -> Option<Value> {
    let nd = next_data(html)?;
    let state = nd.pointer("/props/pageProps/initialApolloState")?.as_object()?;
    let direct = state
        .values()
        .filter(|v| v["__typename"] == "NintendoDirect")
        .max_by_key(|v| (v["slug"] == slug) as u8 + v.get("video").is_some() as u8)?;
    let resolve = |v: &Value| -> Value {
        match jstr(v, &["__ref"]) {
            Some(r) => state.get(&r).cloned().unwrap_or(Value::Null),
            None => v.clone(),
        }
    };
    let mut d = direct.clone();
    if let Some(r) = d.get("contentRating").map(resolve) {
        d["contentRating"] = r;
    }
    if let Some(a) = d.get("contentDescriptors").and_then(Value::as_array).map(|a| a.iter().map(resolve).collect::<Vec<_>>()) {
        d["contentDescriptors"] = Value::Array(a);
    }
    Some(d)
}

async fn from_api(http: &Http, locale: &str, slug: &str) -> Result<Value> {
    let vars = json!({"locale": locale, "slug": slug}).to_string();
    let ext = json!({"persistedQuery": {"version": 1, "sha256Hash": "969b16fe9f08b686fa37bc44d1fd913b6188e65794bb5e341c54fa683a8004cb"}}).to_string();
    let d = http
        .get_json(&format!("https://graph.nintendo.com/?operationName=NintendoDirect&variables={}&extensions={}", enc(&vars), enc(&ext)), &[])
        .await?;
    if let Some(direct) = d.pointer("/data/direct").filter(|v| v.is_object()) {
        return Ok(direct.clone());
    }
    let errors: Vec<String> = d["errors"].as_array().into_iter().flatten().filter_map(|e| jstr(e, &["message"])).collect();
    if !errors.is_empty() {
        return Err(ExtractError::parse(format!("Nintendo GraphQL API error: {}", errors.join(", "))));
    }
    Err(ExtractError::unavailable(format!("Nintendo: no Nintendo Direct with id {slug} exists")))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (locale, slug) = target(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let page = http.get_text(url, &[]).await.ok();
    let d = match page.as_ref().and_then(|(_, html)| from_page(html, &slug)) {
        Some(d) => d,
        None => from_api(http, &api_locale(locale.as_deref()), &slug).await?,
    };
    let ts = jstr(&d, &["startDate"]).and_then(|t| unix_from_iso(&t));
    let tags: Vec<String> = d["contentDescriptors"].as_array().into_iter().flatten().filter_map(|c| jstr(c, &["label"])).collect();
    let Some(asset) = jstr(&d, &["video", "publicId"]) else {
        if let Some(y) = jstr(&d, &["liveStream"]).and_then(|y| youtube_watch(&y)) {
            return Ok(Extracted::Url { url: y });
        }
        return Err(ExtractError::unavailable("Nintendo: this Direct has no video"));
    };
    Ok(Extracted::Video(Media {
        id: jstr(&d, &["id"]).unwrap_or_else(|| slug.clone()),
        title: jstr(&d, &["name"]).unwrap_or_else(|| slug.clone()),
        extractor: "Nintendo".into(),
        webpage_url: url.to_string(),
        description: d.get("description").and_then(rich_text),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        age_limit: d.pointer("/contentRating/order").and_then(Value::as_u64).map(|o| o as u32),
        thumbnail: jstr(&d, &["thumbnail", "publicId"]).or_else(|| jstr(&d, &["thumbnail"])).map(|p| asset_url(&p)),
        tags,
        formats: vec![Format::hls("hls", &asset_url(&format!("video/upload/sp_full_hd/v1/{asset}.m3u8")))],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_locales() {
        assert_eq!(target("https://www.nintendo.com/nintendo-direct/09-04-2019/"), Some((None, "09-04-2019".into())));
        assert_eq!(target("https://www.nintendo.com/en-ca/nintendo-direct/08-31-2023/"), Some((Some("en-ca".into()), "08-31-2023".into())));
        assert_eq!(target("https://www.nintendo.com/us/nintendo-direct/50-fact-extravaganza/"), Some((Some("us".into()), "50-fact-extravaganza".into())));
        assert_eq!(target("https://www.nintendo.com/us/store/"), None);
        assert_eq!(api_locale(None), "en_US");
        assert_eq!(api_locale(Some("en-ca")), "en_CA");
        assert_eq!(api_locale(Some("us")), "en_US");
        assert_eq!(
            asset_url("video/upload/sp_full_hd/v1/Legacy Videos/J2b.m3u8"),
            "https://assets.nintendo.com/video/upload/sp_full_hd/v1/Legacy%20Videos/J2b.m3u8"
        );
    }

    #[test]
    fn page_state() {
        let html = r#"<script id="__NEXT_DATA__" type="application/json">{"props":{"pageProps":{"initialApolloState":{
            "ContentRating:1":{"__typename":"ContentRating","order":17},
            "NintendoDirect:x":{"__typename":"NintendoDirect","id":"2oP","slug":"09-04-2019","name":"Nintendo Direct 9.4.2019",
              "description":{"json":{"content":[{"nodeType":"paragraph","content":[{"value":"Roughly 40 minutes"}]}]}},
              "contentRating":{"__ref":"ContentRating:1"},"contentDescriptors":[],"video":{"publicId":"Legacy Videos/J2b"}}}}}}</script>"#;
        let d = from_page(html, "09-04-2019").unwrap();
        assert_eq!(d["contentRating"]["order"], 17);
        assert_eq!(rich_text(&d["description"]).as_deref(), Some("Roughly 40 minutes"));
    }
}
