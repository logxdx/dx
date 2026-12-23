//! Stream.cz / Televize Seznam episodes (`stream.cz/<show>/<slug>-<id>`, `televizeseznam.cz/video/<show>/<slug>-<id>`):
//! the GraphQL API names the episode's SDN playlist (`spl`), which lists MP4 renditions (preferred) and segmented TS
//! streams, and subtitles.

use super::common::{media, rx};
use crate::extract::util::{jnum, jstr, ju64, split_codecs, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Result, Subtitle};
use serde_json::{json, Value};

const QUERY: &str = "query LoadEpisode($urlName : String){ episode(urlName: $urlName){ ...VideoDetailFragmentOnEpisode } }
fragment VideoDetailFragmentOnEpisode on Episode { id spl urlName name perex duration views }";

fn ids(url: &str) -> Option<(String, String)> {
    let c = rx(r"^https?://(?:www\.)?(?:stream|televizeseznam)\.cz/[^?#]+/([^?#]+)-([0-9]+)(?:[?#]|$)").captures(url)?;
    Some((c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    ids(url).is_some()
}

fn formats(spl_url: &str, video: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for (ext, pref, streams) in [("ts", -1, &video["http_stream"]["qualities"]), ("mp4", 1, &video["mp4"])] {
        for (fid, s) in streams.as_object().into_iter().flatten() {
            let Some(u) = jstr(s, &["url"]) else { continue };
            let mut f = Format::http(&format!("{fid}-{ext}"), &url_join(spl_url, &u), ext);
            f.preference = Some(pref);
            f.tbr = jnum(s, &["bandwidth"]).map(|b| b / 1000.0);
            f.width = ju64(s, &["resolution", "0"]).map(|w| w as u32);
            f.height = ju64(s, &["resolution", "1"]).map(|h| h as u32).or_else(|| fid.trim_end_matches('p').parse().ok());
            if let Some(c) = jstr(s, &["codec"]) {
                let (v, a) = split_codecs(&c);
                f.vcodec = v;
                f.acodec = a;
            }
            out.push(f);
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (display_id, id) = ids(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let gql = http
        .post_json(
            "https://www.televizeseznam.cz/api/graphql",
            &json!({"variables": {"urlName": id}, "query": QUERY}),
            &[("Content-Type", "application/json;charset=UTF-8")],
        )
        .await?;
    let ep = &gql["data"]["episode"];
    let spl = jstr(ep, &["spl"]).ok_or_else(|| ExtractError::unavailable("Stream.cz: no such episode"))?;
    let mut spl_url = format!("{spl}spl2,3");
    let mut meta = http.get_json(&spl_url, &[]).await?;
    if meta.get("data").is_none() {
        if let Some(loc) = jstr(&meta, &["Location"]) {
            spl_url = loc;
            meta = http.get_json(&spl_url, &[]).await?;
        }
    }
    let video = &meta["data"];
    let formats = formats(&spl_url, video);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Stream.cz: the episode has no video"));
    }
    let title = jstr(ep, &["name"]).unwrap_or_else(|| display_id.clone());
    let mut m = media("StreamCZ", &id, &title, url);
    m.formats = formats;
    m.description = jstr(ep, &["perex"]);
    m.duration = jnum(ep, &["duration"]);
    m.view_count = ju64(ep, &["views"]);
    for s in video["subtitles"].as_object().into_iter().flatten().map(|(_, s)| s) {
        let Some(lang) = jstr(s, &["language"]) else { continue };
        for (ext, u) in s["urls"].as_object().into_iter().flatten() {
            if let Some(u) = u.as_str() {
                m.subtitles.entry(lang.clone()).or_default().push(Subtitle { url: url_join(&spl_url, u), ext: ext.clone(), name: None });
            }
        }
    }
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_formats() {
        assert_eq!(ids("https://www.televizeseznam.cz/video/lajna/buh-57953890"), Some(("buh".into(), "57953890".into())));
        assert_eq!(
            ids("https://www.stream.cz/kdo-to-mluvi/kdo-to-mluvi-velke-odhaleni-64087937"),
            Some(("kdo-to-mluvi-velke-odhaleni".into(), "64087937".into()))
        );
        assert!(ids("https://www.stream.cz/kdo-to-mluvi").is_none());
        let v = json!({"http_stream": {"qualities": {"720p": {"url": "/http-streamer/x?fl=a"}}},
            "mp4": {"1080p": {"bandwidth": 6480000, "codec": "avc1.4d401f,mp4a.40.2", "resolution": [1920, 1080], "url": "../vd/h264_1080p_mp4/a.mp4"}}});
        let f = formats("https://v11-a.sdn.cz/~SEC1~x/v_11/vmd/100?fl=mdk|spl2,3", &v);
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].height, Some(720));
        assert_eq!(f[1].url, "https://v11-a.sdn.cz/~SEC1~x/v_11/vd/h264_1080p_mp4/a.mp4");
        assert_eq!(f[1].tbr, Some(6480.0));
    }
}
