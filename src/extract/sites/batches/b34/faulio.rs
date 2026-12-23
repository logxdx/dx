//! Faulio-powered services (Aloula `aloula.sba.sa`, Bahry `bahry.com`, Maraya `maraya.sba.net.ae`, SAT-7 PLUS
//! `sat7plus.org`): an episode (`/[<lang>/]episode/<id>`, `/media/<id>`) or a live channel (`/[<lang>/]live/<id>`).
//! The page's Nuxt config names the Faulio API, whose player settings (or channel list) give the HLS and DASH links;
//! the media CDN wants the page as Referer and Origin.

use super::common::{js_object_after, media, rx};
use crate::extract::util::{host, jstr, ju64, origin};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

#[derive(Debug, PartialEq)]
enum Kind {
    Video(String),
    Live(String),
}

fn kind(url: &str) -> Option<Kind> {
    let c = rx(r"^https?://(?:aloula\.sba\.sa|bahry\.com|maraya\.sba\.net\.ae|sat7plus\.org)/(?:(?:ar|en|fa)/)?(episode|media|live)/([a-zA-Z0-9-]+)").captures(url)?;
    let id = c[2].to_string();
    Some(if &c[1] == "live" { Kind::Live(id) } else { Kind::Video(id) })
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The Faulio API base the page's `window.__NUXT__.config` names (`public.TRANSLATIONS_API_URL`).
fn api_base(page: &str) -> Option<String> {
    let cfg = js_object_after(page, r"window\.__NUXT__\.config=")?;
    jstr(&cfg, &["public", "TRANSLATIONS_API_URL"]).map(|u| u.trim_end_matches('/').to_string())
}

fn formats(hls: Option<String>, dash: Option<String>, url: &str) -> Vec<Format> {
    let o = origin(url).unwrap_or_default();
    let mut out = Vec::new();
    if let Some(h) = hls.filter(|u| u.starts_with("http")) {
        out.push(Format::hls("hls", &h).header("Referer", url).header("Origin", &o));
    }
    if let Some(d) = dash.filter(|u| u.starts_with("http")) {
        out.push(Format::dash("dash", &d).header("Referer", url).header("Origin", &o));
    }
    out
}

fn with_headers(mut m: Media, url: &str) -> Media {
    m.http_headers.insert("Referer".into(), url.into());
    if let Some(o) = origin(url) {
        m.http_headers.insert("Origin".into(), o);
    }
    m
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let k = kind(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await?;
    let api = api_base(&page).ok_or_else(|| ExtractError::parse("Faulio: no API address in the page config"))?;
    let api_host = host(&api);
    match k {
        Kind::Video(id) => {
            let info = http.get_json(&format!("{api}/video/{id}"), &[]).await.ok().unwrap_or_default();
            let player = http.get_json(&format!("{api}/video/{id}/player"), &[("Referer", url)]).await.map_err(|e| match e.code {
                "HTTP_FORBIDDEN" => ExtractError::login("Faulio: this episode needs a signed-in account (use --cookies)"),
                "NOT_FOUND" => ExtractError::unavailable("Faulio: no such episode"),
                _ => e,
            })?;
            let p = &player["settings"]["protocols"];
            let fmts = formats(jstr(p, &["hls"]), jstr(p, &["dash"]), url);
            if fmts.is_empty() {
                if player["settings"]["drm"].is_object() || player["settings"]["drm"].as_bool() == Some(true) {
                    return Err(ExtractError::drm("Faulio"));
                }
                return Err(ExtractError::unavailable("Faulio: no stream for this episode"));
            }
            let b: &Value = info["blocks"].get(0).unwrap_or(&Value::Null);
            let title = jstr(b, &["title"]).unwrap_or_else(|| id.clone());
            let mut m = media("Faulio", &format!("{api_host}_{id}"), &title, url);
            m.formats = fmts;
            m.description = jstr(b, &["description"]);
            m.channel = jstr(b, &["program_title"]);
            m.duration = ju64(b, &["duration", "total"]).map(|d| d as f64);
            m.age_limit = ju64(b, &["age_rating"]).map(|a| a as u32);
            m.thumbnail = jstr(&player, &["settings", "image"]);
            Ok(Extracted::Video(with_headers(m, url)))
        }
        Kind::Live(id) => {
            let chans = http.get_json(&format!("{api}/channels"), &[]).await?;
            let ch = chans.as_array().into_iter().flatten().find(|c| jstr(c, &["url"]).as_deref() == Some(&id)).ok_or_else(|| ExtractError::unavailable("Faulio: no such live channel"))?;
            let fmts = formats(jstr(ch, &["streams", "hls"]), jstr(ch, &["streams", "mpd"]), url);
            if fmts.is_empty() {
                return Err(ExtractError::new("NOT_LIVE", "Faulio: the channel offers no stream now (it may be limited to its home region)"));
            }
            let title = jstr(ch, &["title"]).unwrap_or_else(|| id.clone());
            let mut m = media("FaulioLive", &format!("{api_host}_{id}"), &title, url);
            m.formats = fmts;
            m.description = jstr(ch, &["description"]);
            m.is_live = Some(true);
            Ok(Extracted::Video(with_headers(m, url)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_config() {
        assert_eq!(kind("https://aloula.sba.sa/en/episode/29102"), Some(Kind::Video("29102".into())));
        assert_eq!(kind("https://bahry.com/en/media/1191"), Some(Kind::Video("1191".into())));
        assert_eq!(kind("https://maraya.sba.net.ae/episode/127735"), Some(Kind::Video("127735".into())));
        assert_eq!(kind("https://sat7plus.org/fa/live/arabic"), Some(Kind::Live("arabic".into())));
        assert_eq!(kind("https://aloula.sba.sa/live/saudiatv"), Some(Kind::Live("saudiatv".into())));
        assert!(kind("https://aloula.sba.sa/en/program/1").is_none());
        let p = r#"<script>window.__NUXT__={};window.__NUXT__.config={public:{A:"1",TRANSLATIONS_API_URL:"https://aloula.faulio.com/api/v1",B:""},app:{}}</script>"#;
        assert_eq!(api_base(p).as_deref(), Some("https://aloula.faulio.com/api/v1"));
    }
}
