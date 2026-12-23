//! SBS (Korea) VODs and clips, as yt-dlp's sbs.co.kr extractors:
//! - SBSCoKr: `allvod.sbs.co.kr/allvod/vod(Package)EndPage.do?mdaId=<id>`, `programs.sbs.co.kr/<genre>/<show>/(vod|clip|movie)/<n>/<id>`:
//!   the play API lists the renditions (each a tokened MP4); one without a link is asked for by its `rscuse` code.
//! - SBSCoKrAllvodProgram: `allvod.sbs.co.kr/allvod/vod(Free)ProgramDetail.do?pgmId=<id>`, and
//! - SBSCoKrProgramsVod: `programs.sbs.co.kr/<genre>/<show>/vods`: every episode of the programme.
//!
//! The play API moved from `api.play.sbs.co.kr/1.0` (gone from DNS) to `apis.sbs.co.kr/play-api/1.0`, and the old
//! allvod programme listing is gone: the programme's `fullprogramid` (from the program API's menu, which takes the
//! show's slug or its programme id) keys the play API's contents list instead.

use super::common::{clean_html, parse_resolution, rx};
use crate::extract::util::{date_from_unix, jpath, jstr, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use serde_json::Value;

const API: &str = "https://apis.sbs.co.kr/play-api/1.0/sbs_vodall";

enum Kind {
    Video(String),
    /// A programme by id (`pgmId`) or slug.
    Program(String),
}

fn kind(url: &str) -> Option<Kind> {
    if let Some(c) = rx(r"^https?://allvod\.sbs\.co\.kr/allvod/vod(?:Package)?EndPage\.do\?(?:[^#]+&)?mdaId=(\d+)").captures(url) {
        return Some(Kind::Video(c[1].to_string()));
    }
    if let Some(c) = rx(r"^https?://programs\.sbs\.co\.kr/(?:enter|drama|culture|sports|plus|mtv|kth)/[a-z0-9]+/(?:vod|clip|movie)/\d+/((?:OC)?\d+)").captures(url) {
        return Some(Kind::Video(c[1].to_string()));
    }
    if let Some(c) = rx(r"^https?://allvod\.sbs\.co\.kr/allvod/vod(?:Free)?ProgramDetail\.do\?(?:[^#]+&)?pgmId=(P?\d+)").captures(url) {
        return Some(Kind::Program(c[1].to_string()));
    }
    rx(r"^https?://programs\.sbs\.co\.kr/(?:enter|drama|culture|sports|plus|mtv)/([a-z0-9]+)/vods")
        .captures(url)
        .map(|c| Kind::Program(c[1].to_string()))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

async fn call_api(http: &Http, id: &str, rscuse: &str) -> Result<Value> {
    let u = format!("{API}/{id}?platform=pcweb&protocol=download&absolute_show=Y&service=program&ssl=Y&rscuse={rscuse}");
    http.get_json(&u, &[("Referer", "https://programs.sbs.co.kr/")]).await
}

fn format_of(s: &Value) -> Option<Format> {
    let u = jstr(s, &["mediaurl"]).filter(|u| u.starts_with("http"))?;
    let code = jstr(s, &["mediarscuse"]).unwrap_or_else(|| "http".into());
    let mut f = Format::http(&code, &u, "mp4");
    f.format_note = jstr(s, &["medianame"]);
    let (w, h) = parse_resolution(&jstr(s, &["quality"]).unwrap_or_default());
    f.width = w;
    f.height = h;
    f.preference = code.parse().ok();
    Some(f)
}

async fn video(http: &Http, id: &str, url: &str) -> Result<Extracted> {
    let details = call_api(http, id, "").await?;
    let vod = details.get("vod").filter(|v| v.is_object()).ok_or_else(|| ExtractError::unavailable("SBS: no such video"))?;
    let source = jpath(vod, &["source", "mediasource"]).cloned().unwrap_or(Value::Null);
    let list: Vec<Value> = jpath(vod, &["source", "mediasourcelist"])
        .and_then(|a| a.as_array())
        .map(|a| a.iter().filter(|v| jstr(v, &["mediaurl"]).is_some_and(|u| !u.is_empty()) || jstr(v, &["mediarscuse"]).is_some()).cloned().collect())
        .filter(|a: &Vec<Value>| !a.is_empty())
        .unwrap_or_else(|| vec![source.clone()]);
    let mut formats = Vec::new();
    for stream in list {
        let f = match format_of(&stream) {
            Some(f) => Some(f),
            None => {
                let Some(code) = jstr(&stream, &["mediarscuse"]) else { continue };
                let alt = call_api(http, id, &code).await.ok();
                let ns = alt.as_ref().and_then(|a| jpath(a, &["vod", "source", "mediasource"])).cloned().unwrap_or(Value::Null);
                if jstr(&ns, &["mediarscuse"]) == jstr(&source, &["mediarscuse"]) {
                    continue;
                }
                format_of(&ns)
            }
        };
        if let Some(f) = f.filter(|f| !formats.iter().any(|g: &Format| g.url == f.url)) {
            formats.push(f);
        }
    }
    if formats.is_empty() {
        let info = vod.get("info").cloned().unwrap_or(Value::Null);
        if jstr(&info, &["required_login"]).as_deref() == Some("Y") {
            return Err(ExtractError::login("SBS: this video needs an SBS account; try --cookies"));
        }
        let why = jstr(&info, &["overseas_text"]).or_else(|| jstr(&info, &["service_text"])).filter(|s| !s.is_empty());
        if jstr(&info, &["overseas_yn"]).as_deref() == Some("N") {
            return Err(ExtractError::new("GEO_BLOCKED", format!("SBS: {}", why.unwrap_or_else(|| "not available in your country".into()))));
        }
        return Err(ExtractError::unavailable(format!("SBS: no stream for this video{}", why.map(|w| format!(" ({w})")).unwrap_or_default())));
    }
    let info = vod.get("info").cloned().unwrap_or(Value::Null);
    let ts = jstr(&info, &["broaddate"]).and_then(|s| unix_from_iso(&s));
    let num = |k: &str| info.get(k).and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()));
    let mut subtitles = std::collections::BTreeMap::new();
    if let Some(sub) = jstr(vod, &["source", "subtitle"]).filter(|u| u.starts_with("http")) {
        let ext = crate::extract::util::url_ext(&sub).unwrap_or_else(|| "vtt".into());
        subtitles.insert("ko".to_string(), vec![Subtitle { url: sub, ext, name: None }]);
    }
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: jstr(&info, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "sbs.co.kr".into(),
        webpage_url: url.to_string(),
        duration: num("duration").map(|d| d as f64),
        view_count: num("viewcount"),
        like_count: num("likecount"),
        description: jstr(&info, &["synopsis"]).map(|s| clean_html(&s)).filter(|s| !s.is_empty()),
        channel: jstr(&info, &["program", "programtitle"]),
        age_limit: num("targetage").map(|a| a as u32),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: jstr(vod, &["source", "thumbnail", "origin"]),
        subtitles,
        formats,
        ..Default::default()
    }))
}

async fn program(http: &Http, key: &str, url: &str) -> Result<Extracted> {
    let menu = http.get_json(&format!("https://static.apis.sbs.co.kr/program-api/1.0/menu/{key}"), &[]).await?;
    let prog = menu.get("program").filter(|p| p.is_object()).ok_or_else(|| ExtractError::unavailable("SBS: no such programme"))?;
    let full = jstr(prog, &["fullprogramid"]).ok_or_else(|| ExtractError::parse("SBS: the programme has no id"))?;
    let pid = jstr(prog, &["programid"]).unwrap_or_else(|| key.to_string());
    let first = http.get_json(&format!("{API}/contents/{full}/100/0?sort=new&absolute_show=Y&service=allvod"), &[]).await?;
    let anchor = jstr(&first, &["first_content", "mediaid"])
        .or_else(|| first.get("contents")?.as_array()?.first().and_then(|c| jstr(c, &["mediaid"])));
    let all = match &anchor {
        Some(m) => http.get_json(&format!("{API}/contents/{full}/{m}?sort=new&limit=5000&service=allvod"), &[]).await.unwrap_or(first),
        None => first,
    };
    let mut seen = std::collections::HashSet::new();
    let entries: Vec<Entry> = all
        .get("contents")
        .and_then(|a| a.as_array())
        .into_iter()
        .flatten()
        .filter_map(|c| {
            let m = jstr(c, &["mediaid"])?;
            seen.insert(m.clone()).then(|| Entry {
                url: format!("https://allvod.sbs.co.kr/allvod/vodEndPage.do?mdaId={m}"),
                title: jstr(c, &["title"]),
                duration: c.get("duration").and_then(|d| d.as_f64().or_else(|| d.as_str()?.parse().ok())),
                id: Some(m),
                ..Default::default()
            })
        })
        .collect();
    if entries.is_empty() {
        return Err(ExtractError::unavailable("SBS: this programme lists no VODs"));
    }
    Ok(Extracted::Playlist(Playlist {
        id: pid,
        title: jstr(prog, &["title"]).unwrap_or_else(|| key.to_string()),
        extractor: "sbs.co.kr:allvod_program".into(),
        webpage_url: url.to_string(),
        entries,
        ..Default::default()
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Video(id) => video(http, &id, url).await,
        Kind::Program(key) => program(http, &key, url).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn video_id(u: &str) -> Option<String> {
        match kind(u)? {
            Kind::Video(v) => Some(v),
            _ => None,
        }
    }

    fn program_key(u: &str) -> Option<String> {
        match kind(u)? {
            Kind::Program(p) => Some(p),
            _ => None,
        }
    }

    #[test]
    fn urls() {
        assert_eq!(video_id("https://programs.sbs.co.kr/enter/dongsang2/clip/52007/OC467706746?div=main_pop_clip").as_deref(), Some("OC467706746"));
        assert_eq!(
            video_id("https://allvod.sbs.co.kr/allvod/vodPackageEndPage.do?mdaId=22000489324&combiId=PA000000284&packageType=A&isFreeYN=").as_deref(),
            Some("22000489324")
        );
        assert_eq!(video_id("https://programs.sbs.co.kr/enter/fourman/vod/69625/22000508948").as_deref(), Some("22000508948"));
        assert_eq!(program_key("https://allvod.sbs.co.kr/allvod/vodFreeProgramDetail.do?type=legend&pgmId=22000010159&listOrder=vodCntAsc").as_deref(), Some("22000010159"));
        assert_eq!(program_key("https://allvod.sbs.co.kr/allvod/vodProgramDetail.do?pgmId=P460810577").as_deref(), Some("P460810577"));
        assert_eq!(program_key("https://programs.sbs.co.kr/culture/morningwide/vods/65007").as_deref(), Some("morningwide"));
        assert_eq!(program_key("https://programs.sbs.co.kr/enter/dongsang2/vods/52006").as_deref(), Some("dongsang2"));
        assert!(!matches("https://programs.sbs.co.kr/enter/dongsang2"));
    }

    #[test]
    fn rendition() {
        let s = serde_json::json!({"mediarscuse": "07", "medianame": "초고화질", "quality": "1080p", "mediaurl": "https://voddown.sbs.co.kr/a.mp4?token=x"});
        let f = format_of(&s).unwrap();
        assert_eq!((f.format_id.as_str(), f.height, f.preference), ("07", Some(1080), Some(7)));
        assert!(format_of(&serde_json::json!({"mediarscuse": "02", "mediaurl": ""})).is_none());
    }
}
