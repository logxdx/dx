//! TuneIn: short links (`tun.in/<code>`, resolved to the page they lead to), radio stations (`tunein.com/radio/<name>-s<id>/`, live), podcast episodes
//! (`tunein.com/podcasts/.../<name>-p<id>/?topicId=<id>`), podcasts as playlists of their free episodes, and the
//! embed player (`tunein.com/embed/player/<id>/`). Streams come from `opml.radiotime.com/Tune.ashx` (plain MP3/AAC
//! links, HLS, or `.pls`/`.m3u` lists that name the stream), metadata from `api.tunein.com/profiles`.

use crate::extract::util::{date_from_unix, host, jnum, jstr, path_parts, query_param, unix_from_iso, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

pub fn matches(url: &str) -> bool {
    (host(url) == "tunein.com" && guide_id(url).is_some()) || short_id(url).is_some()
}

/// The code of a TuneIn short link (`tun.in/<code>`).
fn short_id(url: &str) -> Option<String> {
    if host(url) != "tun.in" {
        return None;
    }
    match path_parts(url).as_slice() {
        [code] if code.chars().all(|c| c.is_ascii_alphanumeric()) => Some(code.clone()),
        _ => None,
    }
}

/// Where a `tun.in` short link leads (it answers GET only, through `linkshortener.platform.tunein.com`).
async fn resolve_short(http: &Http, url: &str) -> Result<Extracted> {
    let (final_url, _) = http.get_text(url, &[]).await?;
    let mut u = url::Url::parse(&final_url).map_err(|_| ExtractError::unsupported(url))?;
    let _ = u.set_port(None);
    let target = u.to_string();
    if short_id(&target).is_some() || !(host(&target) == "tunein.com" && guide_id(&target).is_some()) {
        return Err(ExtractError::unsupported(&target));
    }
    Ok(Extracted::Url { url: target })
}

/// The guide id: `s123` (station), `t123` (episode), `p123` (podcast).
fn guide_id(url: &str) -> Option<String> {
    let p = path_parts(url);
    let tail_id = |seg: &str, kind: char| -> Option<String> {
        let id = seg.rsplit('-').next()?;
        (id.len() > 1 && id.starts_with(kind) && id[1..].chars().all(|c| c.is_ascii_digit())).then(|| id.to_string())
    };
    match p.first()?.as_str() {
        "radio" => p.get(1).and_then(|s| tail_id(s, 's')),
        "podcasts" => {
            let prog = p.iter().skip(1).find_map(|s| tail_id(s, 'p'))?;
            let topic = query_param(url, "topicId").or_else(|| query_param(url, "topicid")).filter(|t| t.chars().all(|c| c.is_ascii_digit()) && !t.is_empty());
            Some(topic.map(|t| format!("t{t}")).unwrap_or(prog))
        }
        "embed" if p.get(1).map(String::as_str) == Some("player") => {
            let id = p.get(2)?;
            (id.len() > 1 && matches!(id.as_bytes()[0], b's' | b't' | b'p') && id[1..].chars().all(|c| c.is_ascii_digit())).then(|| id.clone())
        }
        _ => None,
    }
}

async fn profile(http: &Http, id: &str) -> Value {
    http.get_json(&format!("https://api.tunein.com/profiles/{id}"), &[]).await.map(|d| d["Item"].clone()).unwrap_or(Value::Null)
}

/// The stream a `.pls` or `.m3u` playlist names.
async fn from_playlist_file(http: &Http, url: &str) -> Option<String> {
    let (_, text) = http.get_text(url, &[]).await.ok()?;
    text.lines()
        .map(str::trim)
        .find_map(|l| {
            let v = l.split_once('=').filter(|(k, _)| k.to_ascii_lowercase().starts_with("file")).map(|(_, v)| v).unwrap_or(l);
            v.starts_with("http").then(|| v.to_string())
        })
}

async fn formats(http: &Http, id: &str) -> Result<Vec<Format>> {
    // The bitrate given for an episode is often not the file's.
    let live = id.starts_with('s');
    let d = http.get_json(&format!("https://opml.radiotime.com/Tune.ashx?id={id}&formats=mp3,aac,ogg,hls&render=json"), &[]).await?;
    let mut out = Vec::new();
    for (i, s) in d["body"].as_array().into_iter().flatten().enumerate() {
        let Some(mut u) = jstr(s, &["url"]) else { continue };
        if u.starts_with("//") {
            u = format!("https:{u}");
        }
        let kind = jstr(s, &["media_type"]).unwrap_or_default();
        let ext = url_ext(&u).unwrap_or_default();
        if matches!(ext.as_str(), "pls" | "m3u") {
            match from_playlist_file(http, &u).await {
                Some(x) => u = x,
                None => continue,
            }
        }
        let abr = jnum(s, &["bitrate"]).filter(|b| *b > 0.0 && live);
        let mut f = if kind == "hls" || url_ext(&u).as_deref() == Some("m3u8") {
            let mut f = Format::hls(&format!("hls-{i}"), &u);
            f.ext = "m4a".into();
            f.audio_only("aac")
        } else {
            let (codec, ext) = match kind.as_str() {
                "aac" => ("aac", "aac"),
                "ogg" => ("vorbis", "ogg"),
                _ => ("mp3", "mp3"),
            };
            Format::http(&format!("{kind}-{i}"), &u, ext).audio_only(codec)
        };
        f.abr = abr;
        f.tbr = abr;
        // TuneIn lists the most reliable stream first.
        f.preference = Some(-(i as i32));
        out.push(f);
    }
    Ok(out)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if short_id(url).is_some() {
        return resolve_short(http, url).await;
    }
    let id = guide_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    if id.starts_with('p') {
        let item = profile(http, &id).await;
        let mut entries = Vec::new();
        let mut next = Some(format!("https://api.tunein.com/profiles/{id}/contents?filter=t:free&limit=100&offset=0"));
        let page = url.split(['?', '#']).next().unwrap_or(url).to_string();
        for _ in 0..50 {
            let Some(n) = next.take() else { break };
            let d = http.get_json(&n, &[]).await?;
            for it in d["Items"].as_array().into_iter().flatten() {
                let Some(gid) = jstr(it, &["GuideId"]).filter(|g| g.starts_with('t')) else { continue };
                entries.push(Entry {
                    url: format!("{page}?topicId={}", &gid[1..]),
                    id: Some(gid[1..].to_string()),
                    title: jstr(it, &["Title"]),
                    duration: jnum(it, &["Actions", "Play", "Duration"]),
                    uploader: None,
                });
            }
            next = jstr(&d, &["Paging", "Next"]).map(|n| n.replace("api.radiotime.com", "api.tunein.com"));
        }
        if page.contains("/embed/") {
            // Embed links of a podcast: episodes get the podcast page form.
            for e in &mut entries {
                e.url = format!("https://tunein.com/podcasts/x-{id}/?topicId={}", e.id.as_deref().unwrap_or(""));
            }
        }
        return Ok(Extracted::Playlist(Playlist {
            id: id.clone(),
            title: jstr(&item, &["Title"]).unwrap_or(id),
            extractor: "tunein:podcast:program".into(),
            webpage_url: page,
            uploader: None,
            entries,
        }));
    }
    let item = profile(http, &id).await;
    let formats = formats(http, &id).await?;
    if formats.is_empty() {
        return Err(ExtractError::unavailable("TuneIn offers no stream for this here (it may be region-locked or need TuneIn Premium)"));
    }
    let live = id.starts_with('s') || item["Actions"]["Play"]["IsLive"].as_bool() == Some(true);
    let ts = jstr(&item, &["Actions", "Play", "PublishTime"]).and_then(|t| unix_from_iso(&t)).filter(|_| !live);
    let title = jstr(&item, &["Title"]).unwrap_or_else(|| id.clone());
    Ok(Extracted::Video(Media {
        id: id.trim_start_matches(['s', 't']).to_string(),
        title,
        extractor: if live { "tunein:station" } else { "tunein:podcast" }.into(),
        webpage_url: url.to_string(),
        description: jstr(&item, &["Properties", "Description", "Text"]).or_else(|| jstr(&item, &["Description"])),
        duration: jnum(&item, &["Actions", "Play", "Duration"]).filter(|_| !live),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        uploader: jstr(&item, &["Properties", "ParentProgram", "Hosts"]),
        channel_id: jstr(&item, &["Properties", "ParentProgram", "GuideId"]),
        thumbnail: jstr(&item, &["Image"]).map(|u| u.replacen("http://", "https://", 1)),
        is_live: Some(live),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::guide_id;

    #[test]
    fn links() {
        assert_eq!(guide_id("https://tunein.com/radio/Jazz24-885-s34682/").as_deref(), Some("s34682"));
        assert_eq!(guide_id("https://tunein.com/podcasts/Technology-Podcasts/Artificial-Intelligence-p1153019/?topicId=236404354").as_deref(), Some("t236404354"));
        assert_eq!(guide_id("https://tunein.com/podcasts/World-News/BBC-News-p14/").as_deref(), Some("p14"));
        assert_eq!(guide_id("https://tunein.com/embed/player/s6404/").as_deref(), Some("s6404"));
        assert_eq!(guide_id("https://tunein.com/radio/home/"), None);
    }

    #[test]
    fn short_links() {
        assert_eq!(super::short_id("http://tun.in/ser7s").as_deref(), Some("ser7s"));
        assert_eq!(super::short_id("http://tun.in/tqeeFw").as_deref(), Some("tqeeFw"));
        assert_eq!(super::short_id("http://tun.in/"), None);
        assert_eq!(super::short_id("https://tunein.com/ser7s"), None);
        assert!(super::matches("http://tun.in/pei6i"));
    }
}
