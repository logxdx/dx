//! TUM-Live lecture recordings (`live.rbg.tum.de` / `tum.live`): a lecture (`/w/<course>/<id>[/COMB|PRES|CAM]`),
//! and a course's lectures as a list (`/course/<year>/<term>/<course>`, the older `/old/course/...`, and
//! `/?year=..&term=..&slug=..`), through the site's v2 API. A lecture's views (combined, presentation, camera) are
//! separate HLS streams; the link's view is picked, the combined one first otherwise. Private courses need `--cookies`.

use crate::extract::util::{date_from_unix, host, jnum, jstr, path_parts, query_param, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

const HOSTS: [&str; 2] = ["live.rbg.tum.de", "tum.live"];

#[derive(Debug, PartialEq)]
enum Kind {
    /// Course slug, stream id, view (`COMB`, `PRES`, `CAM`).
    Lecture(String, String, Option<String>),
    /// Year, term, course slug.
    Course(String, String, String),
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn kind(url: &str) -> Option<Kind> {
    let h = host(url);
    if !HOSTS.contains(&h.as_str()) {
        return None;
    }
    let p = path_parts(url);
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    let ok = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    match p.as_slice() {
        ["w", slug, id, rest @ ..] if ok(slug) && id.chars().all(|c| c.is_ascii_digit()) && !id.is_empty() => {
            let view = rest.first().filter(|v| matches!(v.to_ascii_uppercase().as_str(), "COMB" | "PRES" | "CAM"));
            if rest.len() > 1 || (rest.len() == 1 && view.is_none()) {
                return None;
            }
            Some(Kind::Lecture(slug.to_string(), id.to_string(), view.map(|v| v.to_ascii_uppercase())))
        }
        ["old", "course", year, term, slug] | ["course", year, term, slug]
            if year.chars().all(|c| c.is_ascii_digit()) && ok(term) && ok(slug) =>
        {
            Some(Kind::Course(year.to_string(), term.to_string(), slug.to_string()))
        }
        [] => {
            let (y, t, s) = (query_param(url, "year")?, query_param(url, "term")?, query_param(url, "slug")?);
            (y.chars().all(|c| c.is_ascii_digit()) && ok(&t) && ok(&s)).then_some(Kind::Course(y, t, s))
        }
        _ => None,
    }
}

fn view_kind(v: &str) -> &'static str {
    match v {
        "PRES" => "WATCH_VIEW_KIND_PRESENTATION",
        "CAM" => "WATCH_VIEW_KIND_CAMERA",
        _ => "WATCH_VIEW_KIND_COMBINED",
    }
}

fn api_error(e: ExtractError, what: &str) -> ExtractError {
    match e.code {
        "NOT_FOUND" => ExtractError::unavailable(format!("TUM-Live: no such {what}")),
        "HTTP_FORBIDDEN" => ExtractError::login(format!("TUM-Live: this {what} is private (pass --cookies from a TUM account)")),
        _ => e,
    }
}

fn formats(watch: &Value, view: Option<&str>) -> Vec<Format> {
    let want = view.map(view_kind);
    let mut out = Vec::new();
    for v in watch["views"].as_array().into_iter().flatten() {
        let (Some(k), Some(u)) = (jstr(v, &["kind"]), jstr(v, &["playlistUrl"])) else { continue };
        if want.is_some_and(|w| w != k) {
            continue;
        }
        let short = k.trim_start_matches("WATCH_VIEW_KIND_").to_ascii_lowercase();
        let mut f = Format::hls(&short, &u);
        f.format_note = Some(short.clone());
        f.preference = Some(if short == "combined" { 0 } else { -10 });
        out.push(f);
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let k = kind(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let base = format!("https://{}", url::Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_else(|| HOSTS[0].into()));
    match k {
        Kind::Lecture(slug, id, view) => {
            let w = http.get_json(&format!("{base}/api/v2/streams/{slug}/{id}/watch"), &[]).await.map_err(|e| api_error(e, "lecture"))?;
            let formats = formats(&w, view.as_deref());
            if formats.is_empty() {
                return Err(ExtractError::unavailable("TUM-Live: this lecture has no recording (yet)"));
            }
            let s = &w["stream"];
            let live = s["liveNow"].as_bool() == Some(true);
            let ts = jstr(s, &["start"]).and_then(|t| unix_from_iso(&t));
            let display_id = match &view {
                Some(v) => format!("{slug}/{id}/{v}"),
                None => format!("{slug}/{id}"),
            };
            Ok(Extracted::Video(Media {
                id: display_id.clone(),
                title: jstr(s, &["name"]).filter(|n| !n.is_empty()).or_else(|| jstr(s, &["displayName"])).unwrap_or(display_id),
                extractor: "RbgTum".into(),
                webpage_url: format!("{base}/w/{slug}/{id}{}", view.as_ref().map(|v| format!("/{v}")).unwrap_or_default()),
                channel: jstr(&w, &["course", "name"]),
                channel_id: jstr(&w, &["course", "slug"]),
                playlist: jstr(&w, &["course", "name"]),
                duration: jnum(s, &["duration"]).filter(|d| *d > 0.0 && !live),
                timestamp: ts,
                upload_date: ts.map(date_from_unix),
                is_live: Some(live),
                formats,
                ..Default::default()
            }))
        }
        Kind::Course(year, term, slug) => {
            let c = http
                .get_json(&format!("{base}/api/v2/courses/{slug}?year={year}&term={term}"), &[])
                .await
                .map_err(|e| api_error(e, "course"))?;
            let c = &c["course"];
            let entries = c["streams"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|s| {
                    let id = s["id"].as_u64()?;
                    Some(Entry {
                        url: format!("{base}/w/{slug}/{id}"),
                        id: Some(format!("{slug}/{id}")),
                        title: jstr(s, &["name"]).filter(|n| !n.is_empty()),
                        duration: None,
                        uploader: None,
                    })
                })
                .collect();
            Ok(Extracted::Playlist(Playlist {
                id: format!("{year}/{term}/{slug}"),
                title: jstr(c, &["name"]).unwrap_or_else(|| slug.clone()),
                extractor: "RbgTumCourse".into(),
                webpage_url: format!("{base}/course/{year}/{term}/{slug}"),
                uploader: None,
                entries,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(kind("https://live.rbg.tum.de/w/cpp/22128"), Some(Kind::Lecture("cpp".into(), "22128".into(), None)));
        assert_eq!(kind("https://live.rbg.tum.de/w/I2DL/12349/PRES"), Some(Kind::Lecture("I2DL".into(), "12349".into(), Some("PRES".into()))));
        assert_eq!(kind("https://live.rbg.tum.de/w/fvv-info/16130/CAM"), Some(Kind::Lecture("fvv-info".into(), "16130".into(), Some("CAM".into()))));
        assert_eq!(kind("https://tum.live/w/linalginfo/27102"), Some(Kind::Lecture("linalginfo".into(), "27102".into(), None)));
        assert_eq!(kind("https://live.rbg.tum.de/w/cpp/22128/chat"), None);
        assert_eq!(kind("https://live.rbg.tum.de/old/course/2022/S/fpv"), Some(Kind::Course("2022".into(), "S".into(), "fpv".into())));
        assert_eq!(kind("https://tum.live/course/2023/S/linalginfo"), Some(Kind::Course("2023".into(), "S".into(), "linalginfo".into())));
        assert_eq!(
            kind("https://live.rbg.tum.de/?year=2022&term=S&slug=fpv&view=3"),
            Some(Kind::Course("2022".into(), "S".into(), "fpv".into()))
        );
        assert_eq!(kind("https://live.rbg.tum.de/"), None);
        assert_eq!(kind("https://www.tum.de/w/cpp/1"), None);
    }

    #[test]
    fn views() {
        let w = serde_json::json!({"views": [
            {"kind": "WATCH_VIEW_KIND_COMBINED", "playlistUrl": "https://e/COMB/playlist.m3u8"},
            {"kind": "WATCH_VIEW_KIND_PRESENTATION", "playlistUrl": "https://e/PRES/playlist.m3u8"}]});
        assert_eq!(formats(&w, None).len(), 2);
        let p = formats(&w, Some("PRES"));
        assert_eq!(p.len(), 1);
        assert!(p[0].url.contains("/PRES/"));
        assert!(formats(&w, Some("CAM")).is_empty());
    }
}
