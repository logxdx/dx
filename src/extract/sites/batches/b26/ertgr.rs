//! ERT (Greek public broadcaster): ERTFLIX titles (`ertflix.gr/[<lang>/]vod/vod.<n>-<slug>`) through ERTFLIX's API (the
//! tile's codename, then the player's media files: HLS or DASH; protected files answer DRM_PROTECTED), series
//! (`ertflix.gr/[<lang>/]series/ser.<n>-<slug>[?season=<n or title>]`) as playlists of their episodes; and the ERT web TV
//! embed player (`ert.gr/webtv/live-uni/vod/dt-uni-vod.php?f=<file>`) with its HLS. Much of ERTFLIX plays only in Greece.

use super::common::{captures, media};
use crate::extract::util::{date_from_unix, enc, jnum, jstr, query_param, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Playlist, Result};
use serde_json::{json, Value};

const FLIX: &str = r"^https?://www\.ertflix\.gr/(?:[^/]+/)?(?:series|vod)/([a-z]{3}\.\d+)";
const EMBED: &str = r"^https?://www\.ert\.gr/webtv/live-uni/vod/dt-uni-vod\.php\?(?:[^#]+&)?f=([^#&]+)";
const API: &str = "https://api.app.ertflix.gr";

pub fn matches(url: &str) -> bool {
    captures(FLIX, url).is_some() || captures(EMBED, url).is_some()
}

fn api_headers(post: bool) -> String {
    let mut h = json!({"X-Api-Date-Format": "iso", "X-Api-Camel-Case": false});
    if post {
        h["Content-Type"] = json!("application/json;charset=utf-8");
    }
    // Python's `json.dumps` spacing, as the site's own requests have it.
    h.to_string().replace("\":", "\": ").replace(",\"", ", \"")
}

/// An ERTFLIX API call: GET with `params`, or POST `body`; None unless the API reports success.
async fn call(http: &Http, method: &str, version: u8, params: &[(&str, &str)], body: Option<Value>) -> Result<Option<Value>> {
    let mut q = format!("$headers={}", enc(&api_headers(body.is_some())));
    if body.is_none() {
        q = format!("platformCodename=www&{q}");
    }
    for (k, v) in params {
        q += &format!("&{k}={}", enc(v));
    }
    let url = format!("{API}/v{version}/{method}?{q}");
    let d = match body {
        Some(mut b) => {
            b["platformCodename"] = json!("www");
            http.post_json(&url, &b, &[]).await?
        }
        None => http.get_json(&url, &[]).await?,
    };
    Ok((d["Result"]["Success"].as_bool() == Some(true)).then_some(d))
}

fn age_limit(v: &Value) -> Option<u32> {
    if let Some(r) = jstr(v, &["AgeRating"]) {
        return r.trim_end_matches('+').trim_start_matches(|c: char| !c.is_ascii_digit()).parse().ok();
    }
    if v["IsAdultContent"].as_bool() == Some(true) {
        return Some(18);
    }
    (v["IsKidsContent"].as_bool() == Some(true)).then_some(0)
}

async fn codename_formats(http: &Http, codename: &str) -> Result<Vec<Format>> {
    let d = call(http, "Player/AcquireContent", 1, &[("codename", codename)], None).await?;
    let Some(d) = d else {
        return Err(ExtractError::new("GEO_BLOCKED", "ERTFLIX: this title is not available here (most titles play only in Greece; try --proxy)"));
    };
    let mut formats = Vec::new();
    let mut protected = false;
    for mf in d["MediaFiles"].as_array().into_iter().flatten().filter(|m| jstr(m, &["RoleCodename"]).as_deref() == Some("main")) {
        for f in mf["Formats"].as_array().into_iter().flatten() {
            // Some titles also list an internal file path (`https://www.ertflix.gr/_MP4\2022\...`) that serves the
            // site's web page, not the file.
            let Some(u) = jstr(f, &["Url"]).filter(|u| u.starts_with("http") && !u.contains('\\')) else { continue };
            if jnum(f, &["Protection"]).is_some_and(|p| p != 0.0) {
                protected = true;
                continue;
            }
            let fid = jstr(f, &["Id"]).unwrap_or_else(|| formats.len().to_string());
            formats.push(if u.contains(".m3u8") {
                Format::hls("hls", &u)
            } else if u.contains(".mpd") {
                Format::dash("dash", &u)
            } else {
                Format::http(&fid, &u, "mp4")
            });
        }
    }
    if formats.is_empty() {
        return Err(if protected { ExtractError::drm("ERTFLIX") } else { ExtractError::unavailable("ERTFLIX: this title has no stream") });
    }
    Ok(formats)
}

/// The episodes of a series, keeping the seasons asked for (by number or title).
fn series_entries(d: &Value, titles: &[String], numbers: &[i64]) -> Vec<Entry> {
    let mut wanted: Vec<String> = titles.to_vec();
    for s in d["Series"]["Seasons"].as_array().into_iter().flatten() {
        if s["SeasonNumber"].as_i64().is_some_and(|n| numbers.contains(&n)) {
            if let Some(t) = jstr(s, &["Title"]) {
                wanted.push(t);
            }
        }
    }
    let filter = !titles.is_empty() || !numbers.is_empty();
    let mut out = Vec::new();
    for g in d["EpisodeGroups"].as_array().into_iter().flatten() {
        if filter && !jstr(g, &["Title"]).is_some_and(|t| wanted.contains(&t)) {
            continue;
        }
        let mut eps: Vec<&Value> = g["Episodes"].as_array().into_iter().flatten().collect();
        if eps.iter().all(|e| jnum(e, &["EpisodeNumber"]).is_some()) {
            eps.sort_by_key(|e| jnum(e, &["EpisodeNumber"]).unwrap_or(0.0) as i64);
        }
        for e in eps {
            let (Some(id), Some(title)) = (jstr(e, &["Id"]), jstr(e, &["Title"])) else { continue };
            if jstr(e, &["Codename"]).is_none() || e["HasPlayableStream"].as_bool() == Some(false) {
                continue;
            }
            let title = match jstr(e, &["Subtitle"]) {
                Some(s) => format!("{title} - {s}"),
                None => title,
            };
            out.push(Entry {
                url: format!("https://www.ertflix.gr/vod/{id}"),
                id: Some(id),
                title: Some(title),
                duration: jnum(e, &["DurationSeconds"]),
                uploader: None,
            });
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(f) = captures(EMBED, url).and_then(|c| c[1].clone()) {
        let id = url::form_urlencoded::parse(format!("f={f}").as_bytes()).next().map(|(_, v)| v.into_owned()).unwrap_or(f);
        let hls = format!("https://mediastream.ert.gr/vodedge/_definst_/mp4:dvrorigin/{id}/playlist.m3u8");
        let mut m = media(&id, &format!("VOD - {id}"), "ertwebtv:embed", url, vec![Format::hls("hls", &hls)]);
        m.thumbnail = query_param(url, "bgimg").map(|t| if t.starts_with("http") { t } else { format!("https://program.ert.gr{t}") });
        return Ok(Extracted::Video(m));
    }
    let id = captures(FLIX, url).and_then(|c| c[1].clone()).ok_or_else(|| ExtractError::unsupported(url))?;
    if id.starts_with("ser.") {
        let d = call(http, "Tile/GetSeriesDetails", 1, &[("id", &id)], None)
            .await?
            .ok_or_else(|| ExtractError::unavailable("ERTFLIX: no such series"))?;
        let seasons: Vec<String> = url::Url::parse(url)
            .map(|u| u.query_pairs().filter(|(k, _)| k == "season").map(|(_, v)| v.into_owned()).collect())
            .unwrap_or_default();
        let numbers: Vec<i64> = seasons.iter().filter_map(|s| s.parse().ok()).collect();
        let titles: Vec<String> = seasons.iter().filter(|s| s.parse::<i64>().is_err()).cloned().collect();
        return Ok(Extracted::Playlist(Playlist {
            id: id.clone(),
            title: jstr(&d, &["Series", "Title"]).unwrap_or(id),
            extractor: "ertflix".into(),
            webpage_url: url.into(),
            uploader: None,
            entries: series_entries(&d, &titles, &numbers),
        }));
    }
    let tiles = call(http, "Tile/GetTiles", 2, &[], Some(json!({"RequestedTiles": [{"Id": id}]}))).await?;
    let tile = tiles
        .as_ref()
        .and_then(|t| t["Tiles"].as_array())
        .and_then(|a| a.iter().find(|t| jstr(t, &["Id"]).as_deref() == Some(&id)))
        .ok_or_else(|| ExtractError::unavailable("ERTFLIX: no such title"))?;
    let codename = jstr(tile, &["Codename"]).ok_or_else(|| ExtractError::unavailable("ERTFLIX: this title has no stream"))?;
    if tile["HasPlayableStream"].as_bool() == Some(false) {
        return Err(ExtractError::unavailable("ERTFLIX: this title has no playable stream"));
    }
    let formats = codename_formats(http, &codename).await?;
    let title = jstr(tile, &["Title"]).unwrap_or_else(|| codename.clone());
    let title = match jstr(tile, &["Subtitle"]) {
        Some(s) => format!("{title} - {s}"),
        None => title,
    };
    let mut m = media(&codename, &title, "ertflix", url, formats);
    m.description = jstr(tile, &["ShortDescription"]).or_else(|| jstr(tile, &["TinyDescription"]));
    m.timestamp = jstr(tile, &["PublishDate"]).and_then(|s| unix_from_iso(&s));
    m.upload_date = m.timestamp.map(date_from_unix);
    m.duration = jnum(tile, &["DurationSeconds"]);
    m.age_limit = age_limit(tile);
    let images = if tile["Images"].is_array() { &tile["Images"] } else { &tile["Image"] };
    m.thumbnail = match images {
        Value::Array(a) => a.iter().find(|i| i["IsMain"].as_bool() == Some(true)).and_then(|i| jstr(i, &["Url"])),
        v => jstr(v, &["Url"]),
    };
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_series() {
        assert_eq!(captures(FLIX, "https://www.ertflix.gr/vod/vod.173258-aoratoi-ergates").unwrap()[1].as_deref(), Some("vod.173258"));
        assert_eq!(captures(FLIX, "https://www.ertflix.gr/en/vod/vod.127652-ta-kalytera").unwrap()[1].as_deref(), Some("vod.127652"));
        assert_eq!(captures(FLIX, "https://www.ertflix.gr/series/ser.3448-monogramma?season=1").unwrap()[1].as_deref(), Some("ser.3448"));
        let e = "https://www.ert.gr/webtv/live-uni/vod/dt-uni-vod.php?f=trailers/E2251_TO_DIKTYO_E09_16-01_1900.mp4&bgimg=/photos/x.jpg";
        assert_eq!(captures(EMBED, e).unwrap()[1].as_deref(), Some("trailers/E2251_TO_DIKTYO_E09_16-01_1900.mp4"));
        assert!(!matches("https://www.ertflix.gr/"));
        assert_eq!(api_headers(false), r#"{"X-Api-Camel-Case": false, "X-Api-Date-Format": "iso"}"#);
        let d: Value = serde_json::from_str(
            r#"{"Series":{"Seasons":[{"SeasonNumber":4,"Title":"2022-2023"}]},"EpisodeGroups":[
            {"Title":"2022-2023","Episodes":[{"Id":"vod.2","Codename":"b","Title":"T","EpisodeNumber":2},{"Id":"vod.1","Codename":"a","Title":"T","Subtitle":"S","EpisodeNumber":1}]},
            {"Title":"2021","Episodes":[{"Id":"vod.3","Codename":"c","Title":"U","HasPlayableStream":false}]}]}"#,
        )
        .unwrap();
        let all = series_entries(&d, &[], &[]);
        assert_eq!(all.iter().map(|e| e.id.clone().unwrap()).collect::<Vec<_>>(), vec!["vod.1", "vod.2"]);
        assert_eq!(all[0].title.as_deref(), Some("T - S"));
        assert_eq!(series_entries(&d, &[], &[3]).len(), 0);
        assert_eq!(series_entries(&d, &[], &[4]).len(), 2);
        assert_eq!(age_limit(&json!({"AgeRating": "8"})), Some(8));
    }
}
