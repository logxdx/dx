//! Radio-Canada media (`ici.radio-canada.ca/widgets/mediaconsole/<app>/<id>`, `radiocanada:<app>:<id>`, and the
//! `.../media-<id>/<slug>` pages): metadata and HLS from Radio-Canada's media services. Some media plays only in
//! Canada (GEO_BLOCKED) or only for premium members (LOGIN_REQUIRED).

use crate::extract::util::{jstr, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

const CLIENT_KEY: &str = "773aea60-0e80-41bb-9c7f-e6d7c3ad17fb";

fn media_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(?:radiocanada:|https?://ici\.radio-canada\.ca/widgets/mediaconsole/)(?P<app>[^:/]+)[:/](?P<id>[0-9]+)").unwrap())
}
fn page_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^https?://ici\.radio-canada\.ca/(?:[^/]+/)*media-(?P<id>[0-9]+)").unwrap())
}

pub fn matches(url: &str) -> bool {
    media_re().is_match(url) || page_re().is_match(url)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (app, id) = if let Some(c) = media_re().captures(url) {
        (c["app"].to_string(), c["id"].to_string())
    } else if let Some(c) = page_re().captures(url) {
        ("medianet".to_string(), c["id"].to_string())
    } else {
        return Err(ExtractError::unsupported(url));
    };
    let call = |path: &str, extra: &str| format!("https://services.radio-canada.ca/media/{path}?client_key={CLIENT_KEY}&output=json&appCode={app}&idMedia={id}{extra}");
    let (status, meta) = http.get_json_status(&call("meta/v1/index.ashx", ""), &[]).await?;
    if status >= 400 {
        return Err(api_error(&meta));
    }
    let metas = meta["Metas"].as_array().cloned().unwrap_or_default();
    let (status, v) = http.get_json_status(&call("validation/v2/", "&connectionType=hd&deviceType=ipad&multibitrate=true"), &[]).await?;
    if status >= 400 {
        return Err(api_error(&v));
    }
    let Some(stream) = jstr(&v, &["url"]).filter(|u| u.starts_with("http")) else {
        let msg = jstr(&v, &["message"]).unwrap_or_default();
        return Err(validation_error(&msg));
    };
    media(&metas, &id, url, stream).map(Extracted::Video)
}

fn api_error(v: &Value) -> ExtractError {
    let msg = jstr(v, &["error_description"]).or(jstr(v, &["errorMessage", "text"])).unwrap_or_else(|| "request refused".into());
    ExtractError::unavailable(format!("Radio-Canada: {msg}"))
}

fn validation_error(msg: &str) -> ExtractError {
    if msg.contains("pas disponible dans votre pays") {
        ExtractError::new("GEO_BLOCKED", format!("Radio-Canada: {msg} (Canada only)"))
    } else if msg.contains("seulement en premium") {
        ExtractError::login(format!("Radio-Canada: {msg}"))
    } else {
        ExtractError::unavailable(format!("Radio-Canada said: {}", if msg.is_empty() { "no stream" } else { msg }))
    }
}

fn get_meta(metas: &[Value], name: &str) -> Option<String> {
    metas.iter().find(|m| jstr(m, &["name"]).as_deref() == Some(name)).and_then(|m| jstr(m, &["text"])).filter(|t| !t.is_empty())
}

fn media(metas: &[Value], id: &str, url: &str, stream: String) -> Result<Media> {
    let mut subtitles = BTreeMap::new();
    if let Some(cc) = get_meta(metas, "closedCaption").or_else(|| get_meta(metas, "closedCaptionHTML5")) {
        let ext = url_ext(&cc).unwrap_or_else(|| "vtt".into());
        subtitles.insert("fr".to_string(), vec![Subtitle { url: cc, ext, name: None }]);
    }
    let title = get_meta(metas, "Title").or_else(|| get_meta(metas, "AV-nomEmission")).unwrap_or_else(|| id.to_string());
    Ok(Media {
        id: id.to_string(),
        title,
        extractor: "radiocanada".into(),
        webpage_url: url.into(),
        description: get_meta(metas, "Description"),
        thumbnail: get_meta(metas, "imageHR").or_else(|| get_meta(metas, "imageMR")).or_else(|| get_meta(metas, "imageBR")),
        duration: get_meta(metas, "length").and_then(|l| l.parse::<f64>().ok()),
        channel: get_meta(metas, "Emission"),
        subtitles,
        formats: vec![Format::hls("hls", &stream)],
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls() {
        let c = media_re().captures("http://ici.radio-canada.ca/widgets/mediaconsole/medianet/7184272").unwrap();
        assert_eq!((&c["app"], &c["id"]), ("medianet", "7184272"));
        assert!(matches("http://ici.radio-canada.ca/widgets/mediaconsole/medianet/7754998/"));
        assert_eq!(&media_re().captures("radiocanada:toutv:140872").unwrap()["app"], "toutv");
        assert_eq!(&page_re().captures("http://ici.radio-canada.ca/audio-video/media-7527184/barack-obama-au-vietnam").unwrap()["id"], "7527184");
        assert!(matches("https://ici.radio-canada.ca/info/videos/media-7527184/barack-obama-au-vietnam"));
        assert!(!matches("https://ici.radio-canada.ca/nouvelle/123/x"));
    }

    #[test]
    fn metas() {
        let m = vec![json!({"name": "Title", "text": ""}), json!({"name": "AV-nomEmission", "text": "letelejournal22h"}), json!({"name": "closedCaptionHTML5", "text": "https://a/c.vtt"})];
        let media = media(&m, "7754998", "u", "https://a/m.m3u8".into()).unwrap();
        assert_eq!(media.title, "letelejournal22h");
        assert_eq!(media.subtitles["fr"][0].ext, "vtt");
        assert_eq!(validation_error("Le contenu sélectionné n'est pas disponible dans votre pays").code, "GEO_BLOCKED");
        assert_eq!(validation_error("Le contenu sélectionné est disponible seulement en premium").code, "LOGIN_REQUIRED");
    }
}
