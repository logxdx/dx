//! Prima (Czech TV): a programme on any `*.iprima.cz` site (`prima.iprima.cz/...`, `zoom.iprima.cz/...`,
//! `www.iprima.cz/filmy/...`) and a CNN Prima News video (`cnn.iprima.cz/...`). The page names a product id
//! (`p123456`), and the play backend gives its HLS and DASH manifests. Most programmes play only in Czechia and many
//! only for signed-in viewers: those answer GEO_BLOCKED or LOGIN_REQUIRED (an account's session comes from
//! `--cookies`).

use super::common::search;
use crate::extract::util::{host, json_ld, jstr, meta, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

fn is_cnn(url: &str) -> bool {
    host(url) == "cnn.iprima.cz"
}

pub fn matches(url: &str) -> bool {
    let h = host(url);
    if !(h.ends_with(".iprima.cz") || h == "iprima.cz") || h == "iprima.cz" && path_parts(url).is_empty() {
        return false;
    }
    // Account, API and asset hosts are not programme pages.
    if matches!(h.as_str(), "ucet.iprima.cz" | "api.play-backend.iprima.cz" | "auth.iprima.cz") || h.starts_with("assets.") {
        return false;
    }
    !path_parts(url).is_empty()
}

fn product_id(page: &str, cnn: bool) -> Option<String> {
    let mut pats = vec![
        r#"initPlayerLauncher\(\s*\d+\s*,\s*['"](p\d+)['"]"#,
        r#"productId\s*=\s*['"](p\d+)['"]"#,
        r#"pproduct_id\s*=\s*['"](p\d+)['"]"#,
        r#"let\s+videos\s*=\s*['"](p\d+)['"]"#,
        r#""videoPlayId"\s*:\s*"(p\d+)""#,
    ];
    if cnn {
        pats.extend([
            r#"<iframe[^>]+\bsrc=["'](?:https?:)?//(?:api\.play-backend\.iprima\.cz/prehravac/embedded|prima\.iprima\.cz/[^/]+/[^/]+)\?[^"']*?\bid=(p\d+)"#,
            r#"data-product="(p\d+)">"#,
            r#"id=["']player-(p\d+)""#,
            r#"playerId\s*:\s*["']player-(p\d+)"#,
            r#"\bvideos\s*=\s*["'](p\d+)"#,
        ]);
    }
    search(page, &pats).or_else(|| {
        let nuxt = search(page, &[r#"(?s)<script[^>]+\bid=["']__NUXT_DATA__["'][^>]*>(.*?)</script>"#])?;
        search(&nuxt, &[r#""(p\d+)""#])
    })
}

/// The session token of a signed-in viewer, from the site's own cookie (when `--cookies` gives one).
fn access_token(http: &Http) -> Option<String> {
    let c = http.cookie_header("https://www.iprima.cz/")?;
    c.split(';').map(str::trim).find_map(|kv| kv.strip_prefix("prima_sso_token=")).map(str::to_string).filter(|t| !t.is_empty())
}

fn stream_formats(d: &Value) -> Result<Vec<Format>> {
    let mut out = Vec::new();
    let mut drm = false;
    for s in d["streamInfos"].as_array().into_iter().flatten() {
        let Some(u) = jstr(s, &["url"]) else { continue };
        if s.as_object().is_some_and(|o| o.iter().any(|(k, v)| k.to_ascii_lowercase().contains("drm") && !v.is_null() && v != &Value::Bool(false))) {
            drm = true;
            continue;
        }
        let ty = jstr(s, &["type"]).unwrap_or_default();
        let mut f = if ty == "HLS" || u.contains(".m3u8") {
            Format::hls("hls", &u)
        } else if ty == "DASH" || u.contains(".mpd") {
            Format::dash("dash", &u)
        } else {
            continue;
        };
        f.language = jstr(s, &["lang", "key"]);
        out.push(f);
    }
    if out.is_empty() && drm {
        return Err(ExtractError::drm("iPrima"));
    }
    super::common::unique_ids(&mut out);
    Ok(out)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let cnn = is_cnn(url);
    let (_, page) = http.get_text(url, &[]).await?;
    let pid = product_id(&page, cnn).ok_or_else(|| ExtractError::unavailable("iPrima: no video on this page"))?;
    let token = access_token(http);
    let mut headers = Vec::new();
    if let Some(t) = &token {
        headers.push(("X-OTT-Access-Token", t.as_str()));
    }
    let (status, d) = http.get_json_status(&format!("https://api.play-backend.iprima.cz/api/v1//products/id-{pid}/play"), &headers).await?;
    if let Some(code) = jstr(&d, &["errorCode"]) {
        return Err(match code.as_str() {
            "PLAY_GEOIP_DENIED" => ExtractError::new("GEO_BLOCKED", "iPrima: this programme plays only in Czechia (try --proxy)"),
            _ if token.is_none() => ExtractError::login(format!(
                "iPrima: {} ({code}); signed-in viewers may play it (use --cookies)",
                jstr(&d, &["userMessage"]).unwrap_or_else(|| "access refused".into())
            )),
            _ => ExtractError::unavailable(format!("iPrima: {} ({code})", jstr(&d, &["userMessage"]).unwrap_or_else(|| "access refused".into()))),
        });
    }
    if status >= 400 {
        return Err(ExtractError::new("HTTP_STATUS", format!("iPrima: the play API answered {status}")));
    }
    let formats = stream_formats(&d)?;
    if formats.is_empty() {
        return Err(ExtractError::unavailable("iPrima: no streams for this programme"));
    }
    let ld = json_ld(&page).into_iter().find(|v| jstr(v, &["@type"]).is_some_and(|t| t == "VideoObject"));
    let title = if cnn {
        meta(&page, &["og:title"]).or_else(|| search(&page, &[r"<h1>([^<]+)"]))
    } else {
        ld.as_ref()
            .and_then(|l| jstr(l, &["name"]))
            .or_else(|| crate::extract::util::html_title(&page))
            .or_else(|| meta(&page, &["og:title", "twitter:title"]))
    };
    Ok(Extracted::Video(Media {
        id: pid.clone(),
        title: title.unwrap_or_else(|| pid.clone()),
        extractor: if cnn { "IPrimaCNN" } else { "IPrima" }.into(),
        webpage_url: url.into(),
        description: meta(&page, &["description", "og:description", "twitter:description"]),
        thumbnail: meta(&page, &["thumbnail", "og:image", "twitter:image"]),
        duration: ld.as_ref().and_then(|l| jstr(l, &["duration"])).and_then(|d| crate::extract::util::parse_duration(&d)),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_ids() {
        assert!(matches("https://prima.iprima.cz/particka/92-epizoda"));
        assert!(matches("https://zoom.iprima.cz/porady/krasy-kanarskych-ostrovu/tenerife-v-risi-ohne"));
        assert!(matches("http://www.iprima.cz/filmy/desne-rande"));
        assert!(matches("https://cnn.iprima.cz/porady/strunc/24072020-koronaviru"));
        assert!(is_cnn("https://cnn.iprima.cz/porady/strunc/24072020-koronaviru"));
        assert!(!matches("https://www.iprima.cz/"));
        assert!(!matches("https://ucet.iprima.cz/prihlaseni"));
        assert_eq!(product_id("pp.onReady(() => { initPlayerLauncher(773774751, 'p1412199', true); });", false).as_deref(), Some("p1412199"));
        assert_eq!(product_id(r#"<div data-product="p716177">"#, true).as_deref(), Some("p716177"));
        assert_eq!(product_id(r#"<div data-product="p716177">"#, false), None);
        assert_eq!(product_id(r#"<script id="__NUXT_DATA__" type="application/json">[1,"x","p42"]</script>"#, false).as_deref(), Some("p42"));
    }
}
