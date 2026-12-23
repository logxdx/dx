//! Telecinco, Cuatro and Mediaset España pages (`telecinco.es|cuatro.com|mediaset.es/.../<slug>.html`). The page's
//! Astro islands carry the article (props serialized as `[type, value]` pairs); each video names a player config,
//! whose `caronte` service gives the stream and `cerbero` the CDN token (Spain only: GEO_BLOCKED elsewhere). An article
//! page lists its videos as a playlist (`<page>#dx-item=<n>` opens one). Akamai's "Access Denied" answers BLOCKED.

use crate::extract::util::{html_unescape, origin};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::{json, Value};

pub fn matches(url: &str) -> bool {
    display_id(url).is_some()
}

fn display_id(url: &str) -> Option<String> {
    let re = crate::extract::util::regex_cached(r"^https?://(?:www\.)?(?:telecinco\.es|cuatro\.com|mediaset\.es)/(?:[^/?#]+/)+([^?#]+?)\.html").ok()?;
    re.captures(url).map(|c| c[1].to_string())
}

/// Every Astro island's `props`, parsed.
fn islands(html: &str) -> Vec<Value> {
    let tag = crate::extract::util::regex_cached(r"<astro-island\b[^>]+>").unwrap();
    let props = crate::extract::util::regex_cached(r#"\sprops="([^"]*)""#).unwrap();
    tag.find_iter(html)
        .filter_map(|m| props.captures(m.as_str()))
        .filter_map(|c| serde_json::from_str(&html_unescape(&c[1])).ok())
        .collect()
}

/// The value of an Astro `[type, value]` pair.
fn v1(v: &Value) -> &Value {
    &v[1]
}

fn s1(v: &Value, key: &str) -> Option<String> {
    v1(&v[key]).as_str().map(str::to_string)
}

/// The videos of an article, in page order: the opening's, then the body's (paragraphs add to the description).
fn article_videos(props: &[Value]) -> (Vec<Value>, String) {
    let mut out = Vec::new();
    let mut desc = String::new();
    for p in props {
        let ad = v1(&p["articleData"]);
        let mut parts: Vec<&Value> = Vec::new();
        if ad["opening"].is_array() {
            parts.push(v1(&ad["opening"]));
        }
        if let Some(body) = v1(&ad["body"]).as_array() {
            parts.extend(body.iter().map(v1));
        }
        for part in parts.into_iter().filter(|p| p.is_object()) {
            match v1(&part["type"]).as_str() {
                Some("paragraph") => {
                    if let Some(t) = v1(&part["content"]).as_str() {
                        desc.push_str(t);
                    }
                }
                Some("video") if v1(&part["content"]).is_object() => out.push(v1(&part["content"]).clone()),
                _ => {}
            }
        }
    }
    (out, desc)
}

fn main_content(props: &[Value]) -> Option<Value> {
    props.iter().find_map(|p| {
        let c = v1(&p["content"]);
        if c.is_object() {
            return Some(c.clone());
        }
        let o = v1(&v1(&p["articleData"])["opening"]);
        o.is_object().then(|| o.clone())
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let page = url.split('#').next().unwrap_or(url);
    let item: Option<usize> = url.split_once("#dx-item=").and_then(|(_, n)| n.parse().ok());
    let id = display_id(page).ok_or_else(|| ExtractError::unsupported(url))?;
    let html = match http.get_text(page, &[]).await {
        Ok((_, h)) => h,
        Err(e) if e.code == "HTTP_FORBIDDEN" => return Err(ExtractError::blocked("telecinco.es (Akamai)")),
        Err(e) => return Err(e),
    };
    if html.contains("<TITLE>Access Denied</TITLE>") {
        return Err(ExtractError::blocked("telecinco.es (Akamai)"));
    }
    let props = islands(&html);
    let lead = props.iter().find_map(|p| v1(&p["leadParagraph"]).as_str().map(super::common::clean_html)).filter(|d| !d.is_empty());
    let is_video = props.iter().find_map(|p| v1(&p["editorialType"]).as_str()) == Some("VID");
    if !is_video {
        let (videos, _) = article_videos(&props);
        if let Some(n) = item {
            let c = videos.get(n.wrapping_sub(1)).ok_or_else(|| ExtractError::unavailable("Telecinco: no such video on this page"))?;
            return parse_content(http, c, page).await.map(Extracted::Video);
        }
        let title = main_content(&props).and_then(|c| s1(&c, "dataTitle")).unwrap_or_else(|| id.clone());
        let pid = props.iter().find_map(|p| v1(&p["id"]).as_i64()).map(|n| n.to_string()).unwrap_or(id);
        let entries = videos
            .iter()
            .enumerate()
            .map(|(i, c)| Entry {
                url: format!("{page}#dx-item={}", i + 1),
                id: s1(c, "dataMediaId"),
                title: s1(c, "dataTitle"),
                duration: v1(&c["dataDuration"]).as_f64(),
                ..Default::default()
            })
            .collect();
        return Ok(Extracted::Playlist(Playlist { id: pid, title, extractor: "Telecinco".into(), webpage_url: page.to_string(), entries, ..Default::default() }));
    }
    let c = main_content(&props).ok_or_else(|| ExtractError::parse("Telecinco: no video data on this page"))?;
    let mut m = parse_content(http, &c, page).await?;
    m.description = lead;
    Ok(Extracted::Video(m))
}

async fn parse_content(http: &Http, content: &Value, url: &str) -> Result<Media> {
    let id = s1(content, "dataMediaId").ok_or_else(|| ExtractError::parse("Telecinco: no media id"))?;
    let cfg_url = s1(content, "dataConfig").ok_or_else(|| ExtractError::parse("Telecinco: no player config"))?;
    let config = http.get_json(&cfg_url, &[]).await?;
    let services = &config["services"];
    let caronte_url = services["caronte"].as_str().ok_or_else(|| ExtractError::parse("Telecinco: no caronte service"))?;
    let caronte = http.get_json(caronte_url, &[]).await?;
    if caronte["dls"][0]["drm"].as_bool() == Some(true) {
        return Err(ExtractError::drm("Telecinco"));
    }
    let stream = caronte["dls"][0]["stream"].as_str().ok_or_else(|| ExtractError::unavailable("Telecinco: no stream"))?;
    let org = origin(url).unwrap_or_else(|| "https://www.telecinco.es".into());
    let headers = [("Referer", url), ("Origin", org.as_str())];
    let gbx_url = services["gbx"].as_str().ok_or_else(|| ExtractError::parse("Telecinco: no gbx service"))?;
    let gbx = http.get_json(gbx_url, &headers).await?;
    let cerbero = caronte["cerbero"].as_str().ok_or_else(|| ExtractError::parse("Telecinco: no cerbero service"))?;
    let body = json!({"bbx": caronte["bbx"], "gbx": gbx["gbx"]});
    let (status, tok) = post_json_status(http, cerbero, &body, &headers).await?;
    if status == 403 {
        if matches!(tok["code"].as_i64(), Some(4036 | 4038 | 40313)) {
            return Err(ExtractError::new("GEO_BLOCKED", "Telecinco: this video plays only in Spain"));
        }
        return Err(ExtractError::new("HTTP_FORBIDDEN", "Telecinco: the CDN token was refused"));
    }
    let cdn = match &tok["tokens"]["1"]["cdn"] {
        Value::String(s) => s.clone(),
        Value::Object(o) => o
            .iter()
            .map(|(k, v)| format!("{k}={}", crate::extract::util::enc(&v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()))))
            .collect::<Vec<_>>()
            .join("&"),
        _ => return Err(ExtractError::parse("Telecinco: no CDN token")),
    };
    let base = stream.split('?').next().unwrap_or(stream);
    let hls = format!("{base}?{}", cdn.trim_start_matches('?'));
    let f = Format::hls("hls", &hls).header("Referer", url).header("Origin", &org);
    Ok(Media {
        id,
        title: config["info"]["title"].as_str().unwrap_or_default().to_string(),
        extractor: "Telecinco".into(),
        webpage_url: url.to_string(),
        thumbnail: s1(content, "dataPoster").filter(|u| u.starts_with("http")).or_else(|| config["poster"]["imageUrl"].as_str().map(str::to_string)),
        duration: v1(&content["dataDuration"]).as_f64().or_else(|| s1(content, "dataDuration")?.parse().ok()),
        formats: vec![f],
        http_headers: [("Referer".to_string(), url.to_string()), ("Origin".to_string(), org.clone())].into_iter().collect(),
        ..Default::default()
    })
}

/// POST JSON, the answer read as JSON whatever the status.
async fn post_json_status(http: &Http, url: &str, body: &Value, headers: &[(&str, &str)]) -> Result<(u16, Value)> {
    let mut rb = http.client().post(url).header("Content-Type", "application/json").header("User-Agent", &http.user_agent).body(body.to_string());
    for (k, v) in headers {
        rb = rb.header(*k, *v);
    }
    let r = rb.send().await.map_err(|e| ExtractError::new("NETWORK", format!("{url}: {e}")))?;
    let status = r.status().as_u16();
    let text = r.text().await.map_err(|e| ExtractError::new("NETWORK", e.to_string()))?;
    Ok((status, serde_json::from_str(&text).unwrap_or_default()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids() {
        assert_eq!(
            display_id("http://www.telecinco.es/robinfood/temporada-01/t01xp14/Bacalao-cocochas-pil-pil_0_1876350223.html").as_deref(),
            Some("Bacalao-cocochas-pil-pil_0_1876350223")
        );
        assert!(matches("http://www.cuatro.com/chesterinlove/a-carta/chester-chester_in_love-chester_edu_2_2331030022.html"));
        assert!(matches("http://www.mediaset.es/12meses/campanas/doylacara/conlatratanohaytrato/Ayudame-dar-cara-trata-trato_2_1986630220.html"));
        assert!(!matches("https://www.telecinco.es/index.html"));
    }

    #[test]
    fn astro_props() {
        let html = r#"<astro-island uid="a" props="{&quot;editorialType&quot;:[0,&quot;ART&quot;],&quot;articleData&quot;:[0,{&quot;opening&quot;:[0,{&quot;type&quot;:[0,&quot;video&quot;],&quot;content&quot;:[0,{&quot;dataMediaId&quot;:[0,&quot;Tp1&quot;],&quot;dataConfig&quot;:[0,&quot;https://x/c.json&quot;]}]}],&quot;body&quot;:[1,[[0,{&quot;type&quot;:[0,&quot;paragraph&quot;],&quot;content&quot;:[0,&quot;Hi&quot;]}]]]}]}"></astro-island>"#;
        let p = islands(html);
        assert_eq!(p.len(), 1);
        let (v, d) = article_videos(&p);
        assert_eq!(v.len(), 1);
        assert_eq!(s1(&v[0], "dataMediaId").as_deref(), Some("Tp1"));
        assert_eq!(d, "Hi");
    }
}
