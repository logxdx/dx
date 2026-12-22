//! RedGifs clips (`redgifs.com/watch/<id>`, `/ifr/<id>`, `v3.redgifs.com/watch/<id>`, `thumbs2.redgifs.com/<Id>.mp4`),
//! through the public API with the temporary token the site's own player fetches. All of it is adult content.

use crate::extract::util::{date_from_unix, host, jnum, jstr, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

const API: &str = "https://api.redgifs.com/v2";

fn gif_id(url: &str) -> Option<String> {
    let h = host(url);
    let p = path_parts(url);
    let raw = match (h.as_str(), p.as_slice()) {
        ("redgifs.com" | "v3.redgifs.com", [w, id, ..]) if w == "watch" || w == "ifr" => id.clone(),
        ("thumbs2.redgifs.com" | "thumbs3.redgifs.com" | "thumbs4.redgifs.com" | "media.redgifs.com", [file]) => {
            file.split(['.', '-']).next()?.to_string()
        }
        _ => return None,
    };
    let id = raw.to_ascii_lowercase();
    (id.len() >= 3 && id.chars().all(|c| c.is_ascii_alphanumeric())).then_some(id)
}

pub fn matches(url: &str) -> bool {
    gif_id(url).is_some()
}

fn formats_of(g: &Value) -> Vec<Format> {
    let height = jnum(g, &["height"]).map(|h| h as u32);
    let width = jnum(g, &["width"]).map(|w| w as u32);
    let mut out = Vec::new();
    for (id, cap, pref) in [("sd", Some(480u32), -1), ("hd", None, 0)] {
        let Some(u) = jstr(g, &["urls", id]) else { continue };
        let mut f = Format::http(id, &u, "mp4");
        f.height = match (height, cap) {
            (Some(h), Some(c)) => Some(h.min(c)),
            (h, _) => h,
        };
        f.width = match (width, height, f.height) {
            (Some(w), Some(h), Some(fh)) if h > 0 => Some((w as u64 * fh as u64 / h as u64) as u32),
            _ => width,
        };
        if g["hasAudio"].as_bool() == Some(false) {
            f.acodec = Some("none".into());
        }
        f.preference = Some(pref);
        out.push(f);
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = gif_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let auth = http.get_json(&format!("{API}/auth/temporary"), &[("Referer", "https://www.redgifs.com/")]).await?;
    let token = jstr(&auth, &["token"]).ok_or_else(|| ExtractError::parse("RedGifs: no temporary token"))?;
    let bearer = format!("Bearer {token}");
    let page = format!("https://www.redgifs.com/watch/{id}");
    let (status, d) = http
        .get_json_status(
            &format!("{API}/gifs/{id}?views=yes"),
            &[("Authorization", &bearer), ("Referer", "https://www.redgifs.com/"), ("Origin", "https://www.redgifs.com"), ("x-customheader", &page)],
        )
        .await?;
    if status == 404 || status == 410 {
        return Err(ExtractError::unavailable(format!("RedGifs: {id} was removed or does not exist")));
    }
    if let Some(e) = d.get("error") {
        let msg = jstr(e, &["description"]).or_else(|| jstr(e, &["message"])).or_else(|| e.as_str().map(str::to_string)).unwrap_or_default();
        return Err(ExtractError::unavailable(format!("RedGifs: {msg}")));
    }
    let g = &d["gif"];
    let formats = formats_of(g);
    if formats.is_empty() {
        return Err(ExtractError::unavailable(format!("RedGifs: {id} has no video")));
    }
    let ts = jnum(g, &["createDate"]).map(|t| t as i64);
    let tags: Vec<String> = g["tags"].as_array().into_iter().flatten().filter_map(|t| t.as_str().map(str::to_string)).collect();
    let user = jstr(g, &["userName"]);
    Ok(Extracted::Video(Media {
        id: jstr(g, &["id"]).unwrap_or(id.clone()),
        title: jstr(g, &["description"])
            .and_then(|d| crate::extract::util::title_from_text(&d, 80))
            .or_else(|| (!tags.is_empty()).then(|| tags.iter().take(5).cloned().collect::<Vec<_>>().join(", ")))
            .unwrap_or_else(|| id.clone()),
        extractor: "redgifs".into(),
        webpage_url: page,
        uploader: user.clone(),
        uploader_id: user,
        description: jstr(g, &["description"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(g, &["duration"]),
        view_count: jnum(g, &["views"]).map(|x| x as u64),
        like_count: jnum(g, &["likes"]).map(|x| x as u64),
        thumbnail: jstr(g, &["urls", "poster"]).or_else(|| jstr(g, &["urls", "thumbnail"])),
        tags,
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
    fn ids() {
        assert_eq!(gif_id("https://www.redgifs.com/watch/squeakyhelplesswisent").as_deref(), Some("squeakyhelplesswisent"));
        assert_eq!(gif_id("https://redgifs.com/ifr/SqueakyHelplessWisent?x=1").as_deref(), Some("squeakyhelplesswisent"));
        assert_eq!(gif_id("https://thumbs2.redgifs.com/SqueakyHelplessWisent-mobile.mp4").as_deref(), Some("squeakyhelplesswisent"));
        assert_eq!(gif_id("https://www.redgifs.com/users/someone"), None);
    }

    #[test]
    fn formats() {
        let g = json!({"width": 608, "height": 1080, "hasAudio": false, "urls": {"sd": "https://m/x-mobile.mp4", "hd": "https://m/x.mp4"}});
        let f = formats_of(&g);
        assert_eq!(f.len(), 2);
        assert_eq!((f[0].width, f[0].height), (Some(270), Some(480)));
        assert_eq!((f[1].width, f[1].height), (Some(608), Some(1080)));
        assert_eq!(f[1].acodec.as_deref(), Some("none"));
    }
}
