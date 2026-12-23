//! Canal+ (`mycanal.fr/.../<slug>/p/<id>`, `piwiplus.fr/...<slug>.html?vid=<id>`) through the old video service
//! (`service.canal-plus.com`): HLS and the direct MP4s (with the player's `secret` query), France only.

use super::common::{get_json_status, re};
use crate::extract::util::{jnum, jstr};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use serde_json::Value;
use std::sync::OnceLock;

/// The player's public query string for direct files (from `canalPlayer.js`).
const PLAYER_SECRET: &str = "pqzerjlsmdkjfoiuerhsdlfknaes";

/// (site id, display id, video id).
fn ids(url: &str) -> Option<(&'static str, String, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(?:www\.)?(mycanal|piwiplus)\.fr/(?:[^/]+/)*([^?/]+)(?:\.html\?.*\bvid=|/p/)(\d+)").captures(url)?;
    let site = if &c[1] == "mycanal" { "cplus" } else { "teletoon" };
    Some((site, c[2].to_string(), c[3].to_string()))
}

pub fn matches(url: &str) -> bool {
    ids(url).is_some()
}

fn preference(id: &str) -> i32 {
    ["MOBILE", "BAS_DEBIT", "HAUT_DEBIT", "HD"].iter().position(|q| *q == id).map(|p| p as i32).unwrap_or(-1)
}

fn formats(media: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for (fid, u) in media["VIDEOS"].as_object().into_iter().flatten() {
        let Some(u) = u.as_str().filter(|u| u.starts_with("http")) else { continue };
        match fid.as_str() {
            "HLS" => out.push(Format::hls("HLS", u)),
            "HDS" => {}
            _ => {
                let mut f = Format::http(fid, &format!("{u}?secret={PLAYER_SECRET}"), "mp4");
                f.preference = Some(preference(fid));
                out.push(f);
            }
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (site, _display, id) = ids(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (status, d) = get_json_status(http, &format!("http://service.canal-plus.com/video/rest/getVideosLiees/{site}/{id}?format=json"), &[]).await?;
    if status == 403 {
        return Err(ExtractError::new("GEO_BLOCKED", "Canal+: the video service refused this request (it serves France only)"));
    }
    if status >= 400 || d.is_null() {
        return Err(ExtractError::unavailable(format!("Canal+: the old video service gave no data for this video (answered {status}; it has been shut down)")));
    }
    let v = match &d {
        Value::Array(a) => a.iter().find(|v| jstr(v, &["ID"]).as_deref() == Some(id.as_str())).cloned().unwrap_or(Value::Null),
        _ => d.clone(),
    };
    let media = &v["MEDIA"];
    let infos = &v["INFOS"];
    let formats = formats(media);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Canal+: no stream for this video"));
    }
    let t = &infos["TITRAGE"];
    let title = [jstr(t, &["TITRE"]), jstr(t, &["SOUS_TITRE"])].into_iter().flatten().collect::<Vec<_>>().join(" - ");
    let date = jstr(infos, &["PUBLICATION", "DATE"]).and_then(|d| {
        let p: Vec<&str> = d.split('/').collect();
        (p.len() == 3).then(|| format!("{}{}{}", p[2], p[1], p[0]))
    });
    Ok(Extracted::Video(Media {
        title: if title.is_empty() { id.clone() } else { title },
        id,
        extractor: "Canalplus".into(),
        webpage_url: url.into(),
        description: jstr(infos, &["DESCRIPTION"]),
        duration: jnum(infos, &["DURATION"]),
        view_count: jnum(infos, &["NB_VUES"]).map(|n| n as u64),
        like_count: jnum(infos, &["NB_LIKES"]).map(|n| n as u64),
        upload_date: date,
        thumbnails: media["images"].as_object().into_iter().flatten().filter_map(|(_, u)| Some(Thumbnail { url: u.as_str()?.to_string(), width: None, height: None })).collect(),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_formats() {
        assert_eq!(ids("https://www.mycanal.fr/d17-emissions/lolywood/p/1397061"), Some(("cplus", "lolywood".into(), "1397061".into())));
        assert_eq!(
            ids("http://www.piwiplus.fr/videos-piwi/pid1405-le-labyrinthe-boing-super-ranger.html?vid=1108190"),
            Some(("teletoon", "pid1405-le-labyrinthe-boing-super-ranger".into(), "1108190".into()))
        );
        let f = formats(&json!({"VIDEOS": {"HD": "http://v/hd.mp4", "HLS": "http://v/m.m3u8", "HDS": "http://v/f4m", "MOBILE": ""}}));
        assert_eq!(f.len(), 2);
        let hd = f.iter().find(|f| f.format_id == "HD").unwrap();
        assert_eq!((hd.url.as_str(), hd.preference), ("http://v/hd.mp4?secret=pqzerjlsmdkjfoiuerhsdlfknaes", Some(3)));
    }
}
