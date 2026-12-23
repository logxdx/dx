//! Beeg videos (`beeg.com/-<id>`, `beeg.com/<id>`, `beeg.com/video/<id>`): metadata from `store.externulls.com/facts`,
//! the HLS master from the player's `video/play_url` (a signed path on `video.beeg.com`; older files list per-height
//! HLS links in `hls_resources` instead).

use super::common::get_status;
use crate::extract::util::{date_from_unix, host, jnum, jstr, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn video_id(url: &str) -> Option<String> {
    if host(url) != "beeg.com" {
        return None;
    }
    let p = path_parts(url);
    let seg = match p.as_slice() {
        [s] => s.as_str(),
        [v, s] if v == "video" => s.as_str(),
        _ => return None,
    };
    let id = seg.strip_prefix('-').unwrap_or(seg);
    (id.len() >= 6 && id.chars().all(|c| c.is_ascii_digit())).then(|| id.to_string())
}

/// The `sf_name`/`sf_story` style fields: from `file.stuff`, or the `file.data` list of `{cd_column, cd_value}`.
fn file_field(file: &Value, name: &str) -> Option<String> {
    jstr(file, &["stuff", name]).or_else(|| {
        file["data"].as_array()?.iter().find(|d| d["cd_column"].as_str() == Some(name)).and_then(|d| jstr(d, &["cd_value"]))
    })
}

fn first_fact(v: &Value) -> Value {
    v["fc_facts"]
        .as_array()
        .and_then(|a| a.iter().filter(|f| f["id"].as_i64().is_some()).min_by_key(|f| f["id"].as_i64()).or(a.first()))
        .cloned()
        .unwrap_or(Value::Null)
}

fn resource_formats(res: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for (k, v) in res.as_object().into_iter().flatten() {
        let Some(path) = v.as_str().filter(|s| !s.is_empty()) else { continue };
        let height: Option<u32> = k.strip_prefix("fl_cdn_").and_then(|h| h.parse().ok());
        let mut f = Format::hls(&height.map(|h| format!("hls-{h}")).unwrap_or_else(|| k.clone()), &format!("https://video.beeg.com/{}", path.trim_start_matches('/')));
        f.height = height;
        out.push(f);
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let v = http.get_json(&format!("https://store.externulls.com/facts/file/{id}"), &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("Beeg: no such video"),
        _ => e,
    })?;
    let file = &v["file"];
    let fact = first_fact(&v);
    let mut formats = Vec::new();
    let mut refusal = None;
    if let Ok((status, _, text)) = get_status(http, &format!("https://store.externulls.com/video/play_url/{id}"), &[("Referer", "https://beeg.com/")]).await {
        let path = text.trim().trim_matches('"').replace("\\/", "/");
        if status < 400 && path.contains(".m3u8") && !path.starts_with('<') {
            formats.push(Format::hls("hls", &format!("https://video.beeg.com/{}", path.trim_start_matches('/'))));
        } else if status >= 400 {
            refusal = serde_json::from_str::<Value>(&text).ok().and_then(|v| jstr(&v, &["message"]));
        }
    }
    if formats.is_empty() {
        let res = if file["hls_resources"].is_object() { &file["hls_resources"] } else { &fact["hls_resources"] };
        formats = resource_formats(res);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable(match refusal {
            Some(m) => format!("Beeg: {m}"),
            None => "Beeg gave no stream for this video".into(),
        }));
    }
    let ts = jstr(&fact, &["fc_created"]).and_then(|t| unix_from_iso(&t));
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: file_field(file, "sf_name").unwrap_or_else(|| id.clone()),
        extractor: "Beeg".into(),
        webpage_url: format!("https://beeg.com/-{id}"),
        description: file_field(file, "sf_story"),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(file, &["fl_duration"]),
        view_count: fact["fc_st_views"].as_u64(),
        tags: v["tags"].as_array().into_iter().flatten().filter_map(|t| jstr(t, &["tg_name"])).collect(),
        age_limit: Some(18),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links() {
        assert_eq!(video_id("https://beeg.com/-0983946056129650").as_deref(), Some("0983946056129650"));
        assert_eq!(video_id("https://beeg.com/-0599050563103750?t=4-861").as_deref(), Some("0599050563103750"));
        assert_eq!(video_id("https://beeg.com/1941093077?t=911-1391").as_deref(), Some("1941093077"));
        assert_eq!(video_id("https://beeg.com/video/1277207756").as_deref(), Some("1277207756"));
        assert_eq!(video_id("https://beeg.com/tag/abc"), None);
        assert_eq!(video_id("https://beeg.com/"), None);
    }

    #[test]
    fn parsing() {
        let file = json!({"data": [{"cd_column": "sf_name", "cd_value": "Title"}]});
        assert_eq!(file_field(&file, "sf_name").as_deref(), Some("Title"));
        assert_eq!(file_field(&json!({"stuff": {"sf_story": "S"}}), "sf_story").as_deref(), Some("S"));
        let v = json!({"fc_facts": [{"id": 9, "fc_created": "b"}, {"id": 3, "fc_created": "a"}]});
        assert_eq!(first_fact(&v)["fc_created"], "a");
        let f = resource_formats(&json!({"fl_cdn_720": "key=x/720.m3u8", "fl_cdn_480": null}));
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].height, Some(720));
        assert_eq!(f[0].url, "https://video.beeg.com/key=x/720.m3u8");
    }
}
