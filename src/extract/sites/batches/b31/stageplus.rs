//! STAGE+ (Deutsche Grammophon, `stage-plus.com/video/vod_concert_<id>`): the audience GraphQL API lists a concert's
//! performance works, each an HLS stream signed with the viewer's token. Needs a signed-in subscriber: the
//! `dgplus_access_token` cookie of a stage-plus.com session (`--cookies`); without it, LOGIN_REQUIRED. dx does not do
//! yt-dlp's password login. A concert is a playlist whose works point back at the page (`#dx-item=<work id>`).

use super::common::cookie;
use crate::extract::util::{enc, jnum, jstr, path_parts, unix_from_iso};
use crate::extract::{Chapter, Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::{json, Value};

const ITEM: &str = "#dx-item=";

const QUERY: &str = "query videoDetailPage($videoId: ID!) {
  node(id: $videoId) {
    __typename
    ... on VodConcert {
      id
      title
      subtitle
      shortDescription
      archiveReleaseDate
      productionDate
      pictures { id url type }
      artists { edges { node { id name } } }
      performanceWorks {
        id
        duration
        artists { edges { node { id name } } }
        work { id title composers { id name } genre { id title } }
        stream { url }
        cuePoints { mark title }
      }
    }
  }
}";

fn concert_id(url: &str) -> Option<String> {
    let base = url.split('#').next().unwrap_or(url);
    let u = url::Url::parse(base).ok()?;
    if u.host_str()?.trim_start_matches("www.") != "stage-plus.com" {
        return None;
    }
    match path_parts(base).as_slice() {
        [v, id, ..] if v == "video" && id.starts_with("vod_concert_") && id.len() > 12 => Some(id.clone()),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    concert_id(url).is_some()
}

fn names(v: &Value) -> Vec<String> {
    v["edges"].as_array().into_iter().flatten().filter_map(|e| jstr(e, &["node", "name"])).collect()
}

fn work_media(node: &Value, w: &Value, index: usize, page: &str, token: &str) -> Option<Media> {
    let id = jstr(w, &["id"])?;
    let stream = jstr(w, &["stream", "url"]).filter(|u| u.starts_with("http"))?;
    let sep = if stream.contains('?') { '&' } else { '?' };
    let f = Format::hls("hls", &format!("{stream}{sep}token={}", enc(token)));
    let duration = jnum(w, &["duration"]);
    let mut marks: Vec<(f64, String)> = w["cuePoints"].as_array().into_iter().flatten().filter_map(|c| Some((jnum(c, &["mark"])?, jstr(c, &["title"]).unwrap_or_default()))).collect();
    marks.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let chapters = (0..marks.len())
        .map(|i| Chapter { start_time: marks[i].0, end_time: marks.get(i + 1).map(|m| m.0).or(duration).unwrap_or(marks[i].0), title: marks[i].1.clone() })
        .collect();
    let ts = jstr(node, &["archiveReleaseDate"]).and_then(|t| unix_from_iso(&t));
    let mut artists = names(&w["artists"]);
    if artists.is_empty() {
        artists = names(&node["artists"]);
    }
    let composers: Vec<String> = w["work"]["composers"].as_array().into_iter().flatten().filter_map(|c| jstr(c, &["name"])).collect();
    let work = jstr(w, &["work", "title"]).unwrap_or_else(|| format!("Part {index}"));
    Some(Media {
        id,
        title: if composers.is_empty() { work } else { format!("{}: {work}", composers.join(", ")) },
        extractor: "StagePlusVODConcert".into(),
        webpage_url: page.to_string(),
        description: jstr(node, &["shortDescription"]),
        uploader: (!artists.is_empty()).then(|| artists.join(", ")),
        duration,
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        playlist: jstr(node, &["title"]),
        playlist_index: Some(index),
        chapters,
        formats: vec![f],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = concert_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let token = cookie(http, "https://www.stage-plus.com/", "dgplus_access_token")
        .ok_or_else(|| ExtractError::login("STAGE+: concerts need a signed-in subscriber (use --cookies from a stage-plus.com session)"))?;
    let auth = format!("Bearer {token}");
    let v = http
        .post_json(
            "https://audience.api.stageplus.io/graphql",
            &json!({"query": QUERY, "variables": {"videoId": id}, "operationName": "videoDetailPage"}),
            &[("authorization", &auth), ("Origin", "https://www.stage-plus.com")],
        )
        .await?;
    if let Some(msg) = v["errors"][0]["message"].as_str() {
        if v["data"]["node"].is_null() {
            return Err(ExtractError::unavailable(format!("STAGE+: {msg}")));
        }
    }
    let node = &v["data"]["node"];
    if !node.is_object() {
        return Err(ExtractError::unavailable("STAGE+: this concert does not exist"));
    }
    let page = url.split('#').next().unwrap_or(url);
    let works: Vec<&Value> = node["performanceWorks"].as_array().map(|a| a.iter().collect()).unwrap_or_default();
    let medias: Vec<Media> = works.iter().enumerate().filter_map(|(i, w)| work_media(node, w, i + 1, page, &token)).collect();
    if medias.is_empty() {
        return Err(ExtractError::login("STAGE+: no stream for this concert; the account may lack a subscription"));
    }
    if let Some(want) = url.split_once(ITEM).map(|(_, w)| w.to_string()) {
        let m = medias.into_iter().find(|m| m.id == want).ok_or_else(|| ExtractError::unavailable("STAGE+: no such work in this concert"))?;
        return Ok(Extracted::Video(m));
    }
    Ok(Extracted::Playlist(Playlist {
        id,
        title: jstr(node, &["title"]).unwrap_or_default(),
        extractor: "StagePlusVODConcert".into(),
        webpage_url: page.to_string(),
        uploader: (!names(&node["artists"]).is_empty()).then(|| names(&node["artists"]).join(", ")),
        entries: medias
            .iter()
            .map(|m| Entry { url: format!("{page}{ITEM}{}", m.id), id: Some(m.id.clone()), title: Some(m.title.clone()), duration: m.duration, ..Default::default() })
            .collect(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(concert_id("https://www.stage-plus.com/video/vod_concert_APNM8GRFDPHMASJKBSPJACG").as_deref(), Some("vod_concert_APNM8GRFDPHMASJKBSPJACG"));
        assert_eq!(concert_id("https://www.stage-plus.com/video/vod_concert_APNM8GRFDPHMASJKBSPJACG#dx-item=x").as_deref(), Some("vod_concert_APNM8GRFDPHMASJKBSPJACG"));
        assert!(!matches("https://www.stage-plus.com/video/live_concert_X"));
    }

    #[test]
    fn works() {
        let node: Value = serde_json::from_str(r#"{"title":"Yuja Wang","archiveReleaseDate":"2023-05-25T20:00:00Z","artists":{"edges":[{"node":{"name":"Yuja Wang"}}]},"performanceWorks":[{"id":"performance_work_A1","duration":1000,"work":{"title":"Piano Concerto","composers":[{"name":"Rachmaninoff"}]},"stream":{"url":"https://s/a.m3u8"},"cuePoints":[{"mark":0,"title":"I"},{"mark":400,"title":"II"}]}]}"#).unwrap();
        let m = work_media(&node, &node["performanceWorks"][0], 1, "p", "t").unwrap();
        assert_eq!(m.title, "Rachmaninoff: Piano Concerto");
        assert_eq!(m.formats[0].url, "https://s/a.m3u8?token=t");
        assert_eq!(m.chapters.len(), 2);
        assert_eq!(m.chapters[0].end_time, 400.0);
        assert_eq!(m.uploader.as_deref(), Some("Yuja Wang"));
    }
}
