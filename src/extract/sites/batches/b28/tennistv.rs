//! Tennis TV (`tennistv.com/videos/<slug>`): a subscription service. With a signed-in browser's cookies
//! (`--cookies`, which hold the site's `access_token` and `refresh_token`) the page's `data-entry-id` is exchanged for
//! a StreamAMG Kaltura session (refreshing the token once when the first answer has none), which unlocks the entry's
//! HLS playlist. Without those cookies: LOGIN_REQUIRED. dx doesn't sign in with a password.

use super::common::{page, re, set_time};
use crate::extract::util::{enc, meta, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

const PARTNER: u32 = 3001482;
const AUTH: &str = "https://sso.tennistv.com/auth/realms/TennisTV/protocol/openid-connect";
const HEADERS: [(&str, &str); 2] = [("Origin", "https://www.tennistv.com"), ("Referer", "https://www.tennistv.com/")];

fn slug(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?tennistv\.com/videos/([-a-z0-9]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    slug(url).is_some()
}

/// The value of cookie `name` in a `Cookie` header.
fn cookie(header: &str, name: &str) -> Option<String> {
    header.split(';').filter_map(|p| p.trim().split_once('=')).find(|(k, _)| *k == name).map(|(_, v)| v.to_string()).filter(|v| !v.is_empty())
}

fn attr(html: &str, name: &str) -> Option<String> {
    let re = regex::Regex::new(&format!(r#"{}\s*?=\s*?["']([^"']*)["']"#, regex::escape(name))).ok()?;
    re.captures(html).map(|c| crate::extract::util::html_unescape(&c[1])).filter(|s| !s.is_empty())
}

fn itemprop(html: &str, prop: &str) -> Option<String> {
    let re = regex::Regex::new(&format!(r#"<span itemprop="{prop}" content=["']([^"']+)["']>"#)).ok()?;
    re.captures(html).map(|c| crate::extract::util::html_unescape(&c[1]))
}

async fn ksession(http: &Http, token: &str, entry: &str) -> Result<Value> {
    let u = format!("https://atppayments.streamamg.com/api/v1/session/ksession/?lang=en&apijwttoken={}&entryId={}", enc(token), enc(entry));
    http.get_json(&u, &HEADERS).await
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = slug(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let cookies = http.cookie_header("https://www.tennistv.com/").unwrap_or_default();
    let (Some(access), Some(refresh)) = (cookie(&cookies, "access_token"), cookie(&cookies, "refresh_token")) else {
        return Err(ExtractError::login("Tennis TV: videos are for subscribers; pass --cookies from a signed-in browser session"));
    };
    let (page_url, html) = page(http, url, "Tennis TV").await?;
    let entry = attr(&html, "data-entry-id").ok_or_else(|| ExtractError::parse("Tennis TV: no video entry on this page"))?;
    let mut session = ksession(http, &access, &entry).await?;
    if session["KSession"].as_str().is_none() {
        let form = [("grant_type", "refresh_token"), ("refresh_token", refresh.as_str()), ("client_id", "tennis-tv-web")];
        let tokens: Value = serde_json::from_str(&http.post_form(&format!("{AUTH}/token"), &form, &HEADERS).await?)
            .map_err(|_| ExtractError::login("Tennis TV: the sign-in has expired; export fresh cookies"))?;
        let fresh = tokens["access_token"].as_str().map(str::to_string).unwrap_or(access);
        session = ksession(http, &fresh, &entry).await?;
    }
    let ks = session["KSession"]
        .as_str()
        .ok_or_else(|| ExtractError::login("Tennis TV: no playback session for this video (a premium video, or the subscription has lapsed)"))?;
    let hls = format!(
        "https://open.http.mp.streamamg.com/p/{PARTNER}/sp/{PARTNER}00/playManifest/entryId/{entry}/format/applehttp/protocol/https/a.m3u8?ks={ks}"
    );
    let mut m = Media {
        title: meta(&html, &["og:title", "twitter:title"]).or_else(|| crate::extract::util::html_title(&html)).unwrap_or_else(|| id.clone()),
        id,
        extractor: "TennisTV".into(),
        webpage_url: page_url,
        description: itemprop(&html, "description").or_else(|| meta(&html, &["og:description", "description"])),
        channel: attr(&html, "data-series"),
        formats: vec![Format::hls("hls", &hls)],
        ..Default::default()
    };
    set_time(&mut m, itemprop(&html, "uploadDate").and_then(|d| unix_from_iso(&d)));
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_page() {
        assert_eq!(slug("https://www.tennistv.com/videos/indian-wells-2018-verdasco-fritz").as_deref(), Some("indian-wells-2018-verdasco-fritz"));
        assert_eq!(slug("https://www.tennistv.com/videos/2650480/best-matches-of-2022-part-5").as_deref(), Some("2650480"));
        assert!(!matches("https://www.tennistv.com/tournaments"));
        assert_eq!(cookie("a=1; access_token=xyz; refresh_token=r", "access_token").as_deref(), Some("xyz"));
        assert_eq!(cookie("a=1", "access_token"), None);
        let h = r#"<div data-entry-id="0_abc" data-series = "ATP"><span itemprop="uploadDate" content="2018-03-14T09:29:41Z">"#;
        assert_eq!(attr(h, "data-entry-id").as_deref(), Some("0_abc"));
        assert_eq!(attr(h, "data-series").as_deref(), Some("ATP"));
        assert_eq!(itemprop(h, "uploadDate").as_deref(), Some("2018-03-14T09:29:41Z"));
    }
}
