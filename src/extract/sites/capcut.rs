//! CapCut templates (`capcut.com/template-detail/<slug>/<id>`, `capcut.com/<lang>/template-detail/...`): the preview
//! video of the template, from the page's router data (`__MODERN_ROUTER_DATA__`).

use crate::extract::util::{date_from_unix, host, jnum, jstr, meta, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

fn template_id(url: &str) -> Option<String> {
    if host(url) != "capcut.com" {
        return None;
    }
    let p = path_parts(url);
    let i = p.iter().position(|s| s == "template-detail")?;
    let id = p.get(i + 2).or_else(|| p.get(i + 1))?;
    (id.len() >= 10 && id.bytes().all(|b| b.is_ascii_digit())).then(|| id.clone())
}

pub fn matches(url: &str) -> bool {
    template_id(url).is_some()
}

fn router_data(html: &str) -> Option<Value> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"(?s)<script[^>]*id="__MODERN_ROUTER_DATA__"[^>]*>(.*?)</script>"#).expect("valid regex"));
    serde_json::from_str(re.captures(html)?.get(1)?.as_str()).ok()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = template_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page, html) = http.get_text(url, &[]).await?;
    let t = router_data(&html).map(|d| d["loaderData"]["$"]["templateDetail"].clone()).unwrap_or(Value::Null);
    let src = jstr(&t, &["videoUrl"])
        .or_else(|| meta(&html, &["og:video:url", "og:video"]))
        .ok_or_else(|| ExtractError::unavailable("CapCut: this template was removed or has no preview video"))?;
    let mut f = Format::http("mp4", &src, "mp4");
    f.width = jnum(&t, &["videoWidth"]).map(|x| x as u32);
    f.height = jnum(&t, &["videoHeight"]).map(|x| x as u32);
    let ts = jnum(&t, &["createTime"]).map(|x| x as i64).filter(|x| *x > 0);
    Ok(Extracted::Video(Media {
        id: jstr(&t, &["templateId"]).unwrap_or(id),
        title: jstr(&t, &["title"])
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| meta(&html, &["og:title"]).map(|s| s.trim_start_matches("CapCut template:").trim().to_string()))
            .unwrap_or_else(|| "CapCut template".into()),
        extractor: "capcut:template".into(),
        webpage_url: meta(&html, &["og:url"]).unwrap_or(page),
        uploader: jstr(&t, &["author", "name"]),
        description: jstr(&t, &["desc"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(&t, &["templateDuration"]).filter(|d| *d > 0.0).map(|d| d / 1000.0),
        view_count: jnum(&t, &["playAmount"]).map(|x| x as u64),
        like_count: jnum(&t, &["likeAmount"]).map(|x| x as u64),
        thumbnail: jstr(&t, &["coverUrl"]).or_else(|| meta(&html, &["og:image"])),
        formats: vec![f],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_data() {
        assert_eq!(template_id("https://www.capcut.com/template-detail/11-Clips-cinematic-trend-viral-fyp/7611979026944527669").as_deref(), Some("7611979026944527669"));
        assert_eq!(template_id("https://www.capcut.com/id-id/template-detail/7611979026944527669").as_deref(), Some("7611979026944527669"));
        assert_eq!(template_id("https://www.capcut.com/template"), None);
        let html = r#"<script type="application/json" id="__MODERN_ROUTER_DATA__" nonce="x">{"loaderData":{"$":{"templateDetail":{"title":"Cinematic trailer ","videoUrl":"https://v16-vod.capcutvod.com/a/?x=1","videoWidth":"720"}}}}</script>"#;
        let t = &router_data(html).unwrap()["loaderData"]["$"]["templateDetail"];
        assert_eq!(jstr(t, &["videoUrl"]).as_deref(), Some("https://v16-vod.capcutvod.com/a/?x=1"));
        assert_eq!(jnum(t, &["videoWidth"]), Some(720.0));
    }
}
