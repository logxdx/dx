//! Disney's TV sites on the go.com platform: ABC, Freeform, DisneyNOW, FX (`fxnow.fxnetworks.com`) and National
//! Geographic TV (`<site>/episode|video|movies-and-specials/<uuid>`). The page names the `VDKA…` video; its HLS needs
//! an entitlement session from ABC's gatekeeper, which answers only US visitors, and episodes locked behind a TV
//! provider need an Adobe Pass sign-in dx doesn't do.

use crate::extract::util::{json_at, jstr, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

const PATH: &str = r"(?:video|episode|movies-and-specials)/(?P<id>[\da-f]{8}-(?:[\da-f]{4}-){3}[\da-f]{12})";

fn res() -> &'static Vec<Regex> {
    static RE: OnceLock<Vec<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        [
            r"^https?://(?:www\.)?(?P<site>abc)\.com/",
            r"^https?://(?:www\.)?(?P<site>freeform)\.com/",
            r"^https?://(?:www\.)?(?P<site>disneynow)\.com/",
            r"^https?://fxnow\.(?P<site>fxnetworks)\.com/",
            r"^https?://(?:www\.)?(?P<site>nationalgeographic)\.com/tv/",
        ]
        .iter()
        .map(|p| Regex::new(&format!("{p}{PATH}")).unwrap())
        .collect()
    })
}

/// (site, page id) of a link.
fn parse(url: &str) -> Option<(String, String)> {
    res().iter().find_map(|r| r.captures(url)).map(|c| (c["site"].to_string(), c["id"].to_string()))
}

pub fn matches(url: &str) -> bool {
    parse(url).is_some()
}

fn brand(site: &str) -> &'static str {
    match site {
        "abc" => "001",
        "freeform" => "002",
        "disneynow" => "011",
        "fxnetworks" => "025",
        _ => "026",
    }
}

/// The JSON a page assigns to `window['<name>']`.
fn global_var(page: &str, name: &str) -> Option<Value> {
    let re = Regex::new(&format!(r#"window\[["']{}["']\]\s*="#, regex::escape(name))).ok()?;
    json_at(page, re.find(page)?.end())
}

/// The `VDKA…` id a page names.
fn video_id(page: &str) -> Option<String> {
    if let Some(cfg) = global_var(page, "__CONFIG__") {
        if let Some(data) = jstr(&cfg, &["globalVar"]).and_then(|g| global_var(page, &g)) {
            let layout = &data["page"]["content"]["video"]["layout"];
            if let Some(id) = jstr(layout, &["video", "id"]).or(jstr(layout, &["videoid"])) {
                return Some(id);
            }
        }
    }
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"(?:data-(?:track-)?video[_-]id(?:_code)?=["']*|\bvideoIdCode["']\s*:\s*["'])((?:vdka|VDKA)\d+)"#).unwrap());
    re.captures(page).map(|c| c[1].to_string())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (site, display_id) = parse(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await?;
    let vid = video_id(&page).ok_or_else(|| ExtractError::unavailable(format!("{site}: no video on this page ({display_id})")))?;
    let brand = brand(&site);
    let api = format!("https://api.contents.watchabc.go.com/vp2/ws/contents/3000/videos/{brand}/001/-1/-1/-1/{vid}/-1/-1.json");
    let r = http.client().get(&api).header("User-Agent", &http.user_agent).send().await.map_err(|e| ExtractError::new("NETWORK", format!("{site}: {e}")))?;
    let status = r.status().as_u16();
    let body = r.text().await.unwrap_or_default();
    if status >= 400 {
        return Err(if body.contains("GATEKEEPER") || status == 403 {
            ExtractError::new("GEO_BLOCKED", format!("{site}: Disney's video API answers only US visitors"))
        } else {
            ExtractError::new("HTTP_STATUS", format!("{site}: the video API answered {status}"))
        });
    }
    let v: Value = serde_json::from_str(&body).map_err(|_| ExtractError::parse(format!("{site}: odd video API answer")))?;
    let video = match &v["video"] {
        Value::Array(a) => a.first().cloned(),
        o @ Value::Object(_) => Some(o.clone()),
        _ => None,
    }
    .ok_or_else(|| ExtractError::drm(&site))?;
    let id = jstr(&video, &["id"]).unwrap_or(vid);
    let title = jstr(&video, &["title"]).unwrap_or_else(|| id.clone());

    let mut formats = Vec::new();
    for asset in list(&video["assets"]["asset"]) {
        let Some(asset_url) = jstr(&asset, &["value"]).filter(|u| u.starts_with("http")) else { continue };
        let fid = jstr(&asset, &["format"]);
        if url_ext(&asset_url).as_deref() == Some("m3u8") {
            if jstr(&video, &["accesslevel"]).as_deref() == Some("1") {
                return Err(ExtractError::login(format!("{site}: this video needs a TV provider sign-in (Adobe Pass), which dx doesn't do")));
            }
            let vtype = jstr(&video, &["type"]).unwrap_or_default();
            let form = [("video_id", id.as_str()), ("video_type", vtype.as_str()), ("brand", brand), ("device", "001"), ("app_name", "webplayer-abc")];
            let text = http
                .post_form("https://prod.gatekeeper.us-abc.symphony.edgedatg.go.com/vp2/ws-secure/entitlement/2020/playmanifest_secure.json", &form, &[])
                .await
                .map_err(|e| match e.code {
                    "HTTP_FORBIDDEN" => ExtractError::new("GEO_BLOCKED", format!("{site}: this video plays only in the US")),
                    _ => e,
                })?;
            let ent: Value = serde_json::from_str(&text).map_err(|_| ExtractError::parse(format!("{site}: odd entitlement answer")))?;
            let errors = list(&ent["errors"]["errors"]);
            if !errors.is_empty() {
                if errors.iter().any(|e| e["code"].as_i64() == Some(1002) || jstr(e, &["code"]).as_deref() == Some("1002")) {
                    return Err(ExtractError::new("GEO_BLOCKED", format!("{site}: this video plays only in the US")));
                }
                let msg: Vec<String> = errors.iter().filter_map(|e| jstr(e, &["message"])).collect();
                return Err(ExtractError::unavailable(format!("{site} said: {}", msg.join(", "))));
            }
            let key = jstr(&ent, &["entitlement", "uplynkData", "sessionKey"]).ok_or_else(|| ExtractError::parse(format!("{site}: no session key")))?;
            formats.push(Format::hls(fid.as_deref().unwrap_or("hls"), &format!("{asset_url}?{key}")));
        } else {
            let ext = url_ext(&asset_url).unwrap_or_else(|| "mp4".into());
            let mut f = Format::http(fid.as_deref().unwrap_or("http"), &asset_url, &ext);
            let (fid, w, h) = http_format_info(&asset_url, fid.as_deref());
            f.format_id = fid;
            f.width = w;
            f.height = h;
            formats.push(f);
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable(format!("{site}: no stream for this video")));
    }
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for cc in list(&video["closedcaption"]["src"]) {
        let Some(u) = jstr(&cc, &["value"]).filter(|u| u.starts_with("http")) else { continue };
        let ext = match url_ext(&u).as_deref() {
            Some("xml") | None => "ttml".to_string(),
            Some(e) => e.to_string(),
        };
        subtitles.entry(jstr(&cc, &["lang"]).unwrap_or_else(|| "en".into())).or_default().push(Subtitle { url: u, ext, name: None });
    }
    let thumbnails: Vec<Thumbnail> = list(&video["thumbnails"]["thumbnail"])
        .iter()
        .filter_map(|t| {
            Some(Thumbnail {
                url: jstr(t, &["value"])?,
                width: jstr(t, &["width"]).and_then(|w| w.parse().ok()),
                height: jstr(t, &["height"]).and_then(|h| h.parse().ok()),
            })
        })
        .collect();
    Ok(Extracted::Video(Media {
        id,
        title,
        extractor: "Go".into(),
        webpage_url: url.into(),
        description: jstr(&video, &["longdescription"]).or(jstr(&video, &["description"])),
        duration: crate::extract::util::jnum(&video, &["duration", "value"]).map(|d| d / 1000.0),
        channel: jstr(&video, &["show", "title"]),
        thumbnail: thumbnails.iter().max_by_key(|t| t.width.unwrap_or(0)).map(|t| t.url.clone()),
        thumbnails,
        subtitles,
        formats,
        ..Default::default()
    }))
}

/// A one-element or many-element list in the API's XML-to-JSON answers.
fn list(v: &Value) -> Vec<Value> {
    match v {
        Value::Array(a) => a.clone(),
        Value::Object(_) => vec![v.clone()],
        _ => Vec::new(),
    }
}

/// (format id, width, height) of a progressive asset, from its link (`/1280x720/`, `_source.mp4`).
fn http_format_info(u: &str, fid: Option<&str>) -> (String, Option<u32>, Option<u32>) {
    static SRC: OnceLock<Regex> = OnceLock::new();
    static DIM: OnceLock<Regex> = OnceLock::new();
    let prefix = fid.map(|f| format!("{f}-")).unwrap_or_default();
    if SRC.get_or_init(|| Regex::new(r"(?:/mp4/source/|_source\.mp4)").unwrap()).is_match(u) {
        return (format!("{prefix}SOURCE"), None, None);
    }
    if let Some(c) = DIM.get_or_init(|| Regex::new(r"/(\d+)x(\d+)/").unwrap()).captures(u) {
        return (format!("{prefix}{}P", &c[2]), c[1].parse().ok(), c[2].parse().ok());
    }
    (fid.unwrap_or("http").to_string(), None, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(parse("https://abc.com/episode/4192c0e6-26e5-47a8-817b-ce8272b9e440/playlist/PL551127435").unwrap().0, "abc");
        assert_eq!(parse("https://disneynow.com/episode/21029660-ba06-4406-adb0-a9a78f6e265e/playlist/PL553044961").unwrap().0, "disneynow");
        assert_eq!(parse("https://fxnow.fxnetworks.com/episode/09f4fa6f-c293-469e-aebe-32c9ca5842a7/playlist/PL554408064").unwrap().0, "fxnetworks");
        assert_eq!(parse("https://www.freeform.com/movies-and-specials/c38281fc-9f8f-47c7-8220-22394f9df2e1").unwrap().0, "freeform");
        assert_eq!(parse("https://www.nationalgeographic.com/tv/episode/df0e5bd8-f9bb-4c92-9f94-74dec4dad8a7/playlist/PL553044961").unwrap().0, "nationalgeographic");
        assert_eq!(parse("https://abc.com/video/219a454a-172c-41bf-878a-d169e6bc0bdc/playlist/PL5523098420").unwrap().1, "219a454a-172c-41bf-878a-d169e6bc0bdc");
        assert!(!matches("https://abc.com/shows/abc-news"));
        assert!(!matches("https://www.nationalgeographic.com/animals/article/x"));
    }

    #[test]
    fn page_ids() {
        let page = r#"<script>window['__CONFIG__']={"globalVar":"__abc-com__"};window['__abc-com__']={"page":{"content":{"video":{"layout":{"video":{"id":"VDKA10805898"}}}}}};</script>"#;
        assert_eq!(video_id(page).as_deref(), Some("VDKA10805898"));
        assert_eq!(video_id(r#"<div data-track-video_id="VDKA39492078">"#).as_deref(), Some("VDKA39492078"));
        assert_eq!(video_id(r#"{"videoIdCode":"vdka3609139"}"#).as_deref(), Some("vdka3609139"));
        assert_eq!(http_format_info("https://x/1280x720/a.mp4", Some("mp4")), ("mp4-720P".into(), Some(1280), Some(720)));
        assert_eq!(http_format_info("https://x/a_source.mp4", None).0, "SOURCE");
    }
}
