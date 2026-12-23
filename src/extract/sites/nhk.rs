//! NHK World-Japan on demand (`www3.nhk.or.jp/nhkworld/<lang>/shows/<id>/`, the older `/ondemand/video/<id>/`, and
//! radio episodes `/shows/audio/<id>/`), through the shows API the site uses: the episode's HLS playlist and its
//! metadata. Episodes are online for a limited time. NHK World programmes (`/shows/<program>/`, `?type=clip`,
//! `/shows/audio/programs/<program>/`) list their episodes or clips.
//!
//! The domestic services are in [`domestic`]: らじる★らじる on demand, news and live radio, and NHK for School.

use crate::extract::util::{date_from_unix, host, jnum, jstr, path_parts, unix_from_iso, url_join};
use crate::extract::{hls, Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Thumbnail};
use serde_json::Value;

/// (language, is video, episode id).
fn ids(url: &str) -> Option<(String, bool, String)> {
    if host(url) != "www3.nhk.or.jp" {
        return None;
    }
    let p = path_parts(url);
    if p.first().map(String::as_str) != Some("nhkworld") {
        return None;
    }
    let lang = p.get(1).filter(|l| l.len() == 2)?.clone();
    let rest: Vec<&str> = p[2..].iter().map(String::as_str).collect();
    let video_id = crate::extract::util::regex_cached(r"^\d{4}[\da-z]\d+$").ok()?;
    let audio_id = crate::extract::util::regex_cached(r"^.+-\d{8}-[\da-z]+$").ok()?;
    match rest.as_slice() {
        ["shows", id] | ["shows", "video", id] | ["ondemand", "video", id] if video_id.is_match(id) => Some((lang, true, id.to_string())),
        ["shows" | "ondemand", "audio", id] if audio_id.is_match(id) => Some((lang, false, id.to_string())),
        _ => None,
    }
}

/// An NHK World programme page: (language, is video, programme id, clips instead of episodes).
fn program(url: &str) -> Option<(String, bool, String, bool)> {
    if ids(url).is_some() {
        return None;
    }
    let re = crate::extract::util::regex_cached(
        r"^https?://www3\.nhk\.or\.jp/nhkworld/([a-z]{2})/(?:shows|tv)/(?:(audio)/programs/)?(\w+)/?(?:\?(?:[^#]+&)?type=(clip|(?:radio|tv)Episode))?",
    )
    .ok()?;
    let c = re.captures(url)?;
    let id = c[3].to_string();
    // `/shows/audio/<episode>/` is an episode (matched above) or nothing.
    if id == "audio" || id == "video" {
        return None;
    }
    Some((c[1].to_string(), c.get(2).is_none(), id, c.get(4).map(|m| m.as_str()) == Some("clip")))
}

pub fn matches(url: &str) -> bool {
    ids(url).is_some() || program(url).is_some() || domestic::matches(url)
}

/// The episodes (or clips) of an NHK World programme, from the shows API.
async fn program_list(http: &Http, url: &str, lang: &str, video: bool, id: &str, clips: bool) -> Result<Extracted> {
    let format = if video { "video" } else { "audio" };
    let kind = if clips { "clips" } else { "episodes" };
    let api = format!("https://api.nhkworld.jp/showsapi/v1/{lang}/{format}_programs/{id}/{format}_{kind}");
    let v = http.get_json(&api, &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable(format!("NHK World: programme {id} not found")),
        _ => e,
    })?;
    let items = v["items"].as_array().cloned().unwrap_or_default();
    let title = items.iter().find_map(|i| jstr(i, &["video_program", "title"]).or_else(|| jstr(i, &["audio_program", "title"])));
    let entries = items
        .iter()
        .filter_map(|i| {
            let u = url_join("https://www3.nhk.or.jp/", &jstr(i, &["url"])?);
            Some(Entry { url: u, id: jstr(i, &["id"]), title: jstr(i, &["title"]), ..Default::default() })
        })
        .collect();
    Ok(Extracted::Playlist(Playlist {
        id: id.to_string(),
        title: title.unwrap_or_else(|| id.to_string()),
        extractor: "nhkworld:program".into(),
        webpage_url: url.to_string(),
        entries,
        ..Default::default()
    }))
}

fn api_url(lang: &str, video: bool, id: &str) -> String {
    let format = if video { "video" } else { "audio" };
    let kind = if id.starts_with("9999") { "clips" } else { "episodes" };
    format!("https://api.nhkworld.jp/showsapi/v1/{lang}/{format}_{kind}/{id}")
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some((lang, video, id, clips)) = program(url) {
        return program_list(http, url, &lang, video, &id, clips).await;
    }
    if domestic::matches(url) {
        return domestic::extract(http, url).await;
    }
    let (lang, video, id) = ids(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let ep: Value = http.get_json(&api_url(&lang, video, &id), &[]).await?;
    let stream = if ep["video"].is_object() { &ep["video"] } else { &ep["audio"] };
    let src = jstr(stream, &["url"]).ok_or_else(|| ExtractError::unavailable("NHK World: stream not found; the episode has most likely expired"))?;
    let mut subtitles = Default::default();
    let format = if video {
        subtitles = hls::subtitles(http, &src, &[]).await;
        Format::hls("hls", &src)
    } else {
        // As the site's radio player: `<path>.m4a` is served as `vod-stream.nhk.jp/<path>/index.m3u8`.
        let path = src.strip_suffix(".m4a").unwrap_or(&src);
        let mut f = Format::hls("hls", &format!("{}/index.m3u8", url_join("https://vod-stream.nhk.jp", path))).audio_only("mp4a");
        f.ext = "m4a".into();
        f.language = Some(lang.clone());
        f
    };
    let series = jstr(&ep, &["video_program", "title"]).or_else(|| jstr(&ep, &["audio_program", "title"]));
    let title = match (&series, jstr(&ep, &["title"])) {
        (Some(s), Some(t)) => format!("{s} - {t}"),
        (s, t) => t.or(s.clone()).unwrap_or(id.clone()),
    };
    let ts = jstr(stream, &["published_at"]).or_else(|| jstr(&ep, &["first_broadcasted_at"])).and_then(|s| unix_from_iso(&s));
    let thumbnails: Vec<Thumbnail> = ep["images"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| {
            Some(Thumbnail {
                url: url_join("https://www3.nhk.or.jp/", &jstr(i, &["url"])?),
                width: jnum(i, &["width"]).map(|w| w as u32),
                height: jnum(i, &["height"]).map(|h| h as u32),
            })
        })
        .collect();
    let lang_id = jstr(&ep, &["lang"]).unwrap_or(lang);
    Ok(Extracted::Video(Media {
        id: format!("{}-{lang_id}", jstr(&ep, &["id"]).unwrap_or(id.clone())),
        title,
        extractor: "nhkworld".into(),
        webpage_url: jstr(&ep, &["url"]).map(|u| url_join("https://www3.nhk.or.jp/", &u)).unwrap_or_else(|| url.to_string()),
        description: jstr(&ep, &["description"]),
        channel: series,
        duration: jnum(stream, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        tags: ep["tags"].as_array().into_iter().flatten().filter_map(|t| jstr(t, &["name"])).collect(),
        thumbnail: thumbnails.last().map(|t| t.url.clone()),
        thumbnails,
        formats: vec![format],
        subtitles,
        ..Default::default()
    }))
}

/// NHK's domestic services: らじる★らじる on demand (`www.nhk.or.jp/radio/player/ondemand.html?p=<site>_<corner>[_<id>]`,
/// `/radio/ondemand/detail.html?p=...`), the radio news page (`www.nhk.or.jp/radionews/`), live radio
/// (`www.nhk.or.jp/radio/player/?ch=r1|r2|fm`, the Tokyo streams), and NHK for School (`www2.nhk.or.jp/school/movie/
/// bangumi.cgi?das_id=...`, subject pages `www.nhk.or.jp/school/<subject>/`, programme pages
/// `www.nhk.or.jp/school/<subject>/<programme>/`; the site now lives at `edu.web.nhk`, which is accepted too).
mod domestic {
    use crate::extract::util::{date_from_unix, html_unescape, jstr, parse_duration, unix_from_iso, url_join};
    use crate::extract::{Chapter, Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
    use serde_json::Value;

    const RADIRU_RE: &str =
        r"^https?://www\.nhk\.or\.jp/radio/(?:player/ondemand|ondemand/detail)\.html\?p=([\da-zA-Z]+)_([\da-zA-Z]+)(?:_([\da-zA-Z]+))?";
    const NEWS_PAGE_RE: &str = r"^https?://www\.nhk\.or\.jp/radionews/?(?:$|[?#])";
    const LIVE_RE: &str = r"^https?://www\.nhk\.or\.jp/radio/player/\?ch=(r[12]|fm)";
    const BANGUMI_RE: &str = r"^https?://(?:www2\.nhk\.or\.jp|edu\.web\.nhk)/school/movie/(bangumi|clip)\.cgi\?das_id=([a-zA-Z0-9_-]+)";
    const SUBJECTS: &str = "rika|syakai|kokugo|sansuu|seikatsu|doutoku|ongaku|taiiku|zukou|gijutsu|katei|sougou|eigo|tokkatsu|tokushi|sonota";
    const NEWS_SITE: &str = "18439M2W42";

    fn subject_re() -> String {
        format!(r"^https?://(?:www\.nhk\.or\.jp|edu\.web\.nhk)/school/({SUBJECTS})/?(?:[?#].*)?$")
    }

    fn program_list_re() -> String {
        format!(r"^https?://(?:www\.nhk\.or\.jp|edu\.web\.nhk)/school/((?:{SUBJECTS})/[a-zA-Z0-9_-]+)")
    }

    fn caps(re: &str, url: &str) -> Option<Vec<Option<String>>> {
        let c = crate::extract::util::regex_cached(re).ok()?.captures(url)?;
        Some((1..c.len()).map(|i| c.get(i).map(|m| m.as_str().to_string())).collect())
    }

    pub fn matches(url: &str) -> bool {
        [RADIRU_RE, NEWS_PAGE_RE, LIVE_RE, BANGUMI_RE, &subject_re(), &program_list_re()].iter().any(|re| caps(re, url).is_some())
    }

    pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
        if caps(NEWS_PAGE_RE, url).is_some() {
            return Ok(Extracted::Url { url: format!("https://www.nhk.or.jp/radio/ondemand/detail.html?p={NEWS_SITE}_01") });
        }
        if let Some(c) = caps(RADIRU_RE, url) {
            let (site, corner) = (c[0].clone().unwrap_or_default(), c[1].clone().unwrap_or_default());
            return radiru(http, url, &site, &corner, c[2].as_deref()).await;
        }
        if let Some(c) = caps(LIVE_RE, url) {
            return live(http, url, c[0].as_deref().unwrap_or("r1")).await;
        }
        if let Some(c) = caps(BANGUMI_RE, url) {
            return bangumi(http, c[0].as_deref().unwrap_or("bangumi"), c[1].as_deref().unwrap_or_default()).await;
        }
        if let Some(c) = caps(&subject_re(), url) {
            return subject(http, url, c[0].as_deref().unwrap_or_default()).await;
        }
        if let Some(c) = caps(&program_list_re(), url) {
            return school_programme(http, url, c[0].as_deref().unwrap_or_default()).await;
        }
        Err(ExtractError::unsupported(url))
    }

    fn player_link(programme: &str, id: &str) -> String {
        format!("https://www.nhk.or.jp/radio/player/ondemand.html?p={programme}_{id}")
    }

    /// The CDN refuses らじる★らじる streams outside Japan (an Akamai 403): say so instead of a failed download.
    async fn geo_check(http: &Http, src: &str) -> Result<()> {
        match http.get_text(src, &[]).await {
            Err(e) if e.code == "HTTP_FORBIDDEN" => Err(ExtractError::new("GEO_BLOCKED", "NHK らじる★らじる: the stream is only available in Japan")),
            _ => Ok(()),
        }
    }

    /// An AAC-only HLS stream as an audio format.
    fn audio(src: &str) -> Format {
        let mut f = Format::hls("hls", src).audio_only("mp4a.40.2");
        f.ext = "m4a".into();
        f
    }

    async fn radiru(http: &Http, url: &str, site: &str, corner: &str, headline: Option<&str>) -> Result<Extracted> {
        let programme = format!("{site}_{corner}");
        let expired = || ExtractError::unavailable("NHK らじる: content not found; it has most likely expired");
        if site == NEWS_SITE {
            let v = http.get_json("https://www.nhk.or.jp/s-media/news/news-site/list/v1/all.json", &[]).await?;
            let meta = &v["main"];
            let station = jstr(meta, &["media_name"]);
            let news = |h: &Value| -> Option<Media> {
                let hid = jstr(h, &["headline_id"])?;
                let f = &h["file_list"][0];
                let src = jstr(f, &["file_name"])?;
                let ts = jstr(f, &["aa_vinfo4"]).and_then(|t| unix_from_iso(t.split('_').next()?)).or_else(|| jstr(f, &["open_time"]).and_then(|t| unix_from_iso(&t)));
                Some(Media {
                    id: format!("{programme}_{hid}"),
                    title: jstr(f, &["file_title"]).or_else(|| jstr(meta, &["program_name"])).unwrap_or_else(|| hid.clone()),
                    extractor: "NhkRadiru".into(),
                    webpage_url: player_link(&programme, &hid),
                    channel: station.clone(),
                    uploader: station.clone(),
                    thumbnail: jstr(meta, &["thumbnail_c"]).or_else(|| jstr(meta, &["thumbnail_p"])),
                    timestamp: ts,
                    upload_date: ts.map(date_from_unix),
                    formats: vec![audio(&src)],
                    ..Default::default()
                })
            };
            let list = meta["detail_list"].as_array().cloned().unwrap_or_default();
            if let Some(h) = headline {
                let item = list.iter().find(|x| jstr(x, &["headline_id"]).as_deref() == Some(h)).ok_or_else(expired)?;
                let m = news(item).ok_or_else(expired)?;
                geo_check(http, &m.formats[0].url).await?;
                return Ok(Extracted::Video(m));
            }
            let entries = list
                .iter()
                .filter_map(|h| {
                    let hid = jstr(h, &["headline_id"])?;
                    Some(Entry { url: player_link(&programme, &hid), id: Some(format!("{programme}_{hid}")), title: jstr(h, &["file_list", "0", "file_title"]), ..Default::default() })
                })
                .collect();
            return Ok(Extracted::Playlist(Playlist {
                id: programme.clone(),
                title: jstr(meta, &["program_name"]).unwrap_or(programme),
                extractor: "NhkRadiru".into(),
                webpage_url: url.to_string(),
                uploader: station,
                entries,
            }));
        }
        let api = format!("https://www.nhk.or.jp/radio-api/app/v1/web/ondemand/series?site_id={site}&corner_site_id={corner}");
        let meta = http.get_json(&api, &[]).await.map_err(|e| if e.code == "NOT_FOUND" { expired() } else { e })?;
        let station = jstr(&meta, &["radio_broadcast"]).map(|b| format!("NHK {b}")).unwrap_or_else(|| "NHK".into());
        let series = [jstr(&meta, &["title"]), jstr(&meta, &["corner_name"])].into_iter().flatten().collect::<Vec<_>>().join(" ");
        let episodes = meta["episodes"].as_array().cloned().unwrap_or_default();
        if let Some(h) = headline {
            let ep = episodes.iter().find(|e| jstr(e, &["id"]).as_deref() == Some(h)).ok_or_else(expired)?;
            let src = jstr(ep, &["stream_url"]).ok_or_else(expired)?;
            geo_check(http, &src).await?;
            // `aa_contents_id`: "[radio]vod;<title>;<service>,<area>;<date id>;<start>_<end>".
            let times = jstr(ep, &["aa_contents_id"]).and_then(|a| a.split(';').nth(4).map(str::to_string)).unwrap_or_default();
            let (start, end) = times.split_once('_').unwrap_or(("", ""));
            let (start, end) = (unix_from_iso(start), unix_from_iso(end));
            return Ok(Extracted::Video(Media {
                id: format!("{programme}_{h}"),
                title: jstr(ep, &["program_title"]).unwrap_or_else(|| series.clone()),
                extractor: "NhkRadiru".into(),
                webpage_url: player_link(&programme, h),
                description: jstr(ep, &["program_sub_title"]),
                channel: Some(station.clone()),
                uploader: Some(station),
                thumbnail: jstr(&meta, &["thumbnail_url"]),
                timestamp: end.or(start),
                upload_date: start.map(date_from_unix),
                duration: start.zip(end).map(|(s, e)| (e - s) as f64).filter(|d| *d > 0.0),
                formats: vec![audio(&src)],
                ..Default::default()
            }));
        }
        let entries = episodes
            .iter()
            .filter_map(|e| {
                let id = jstr(e, &["id"])?;
                Some(Entry { url: player_link(&programme, &id), id: Some(format!("{programme}_{id}")), title: jstr(e, &["program_title"]), ..Default::default() })
            })
            .collect();
        Ok(Extracted::Playlist(Playlist {
            id: programme.clone(),
            title: if series.is_empty() { programme } else { series },
            extractor: "NhkRadiru".into(),
            webpage_url: url.to_string(),
            uploader: Some(station),
            entries,
        }))
    }

    async fn live(http: &Http, url: &str, station: &str) -> Result<Extracted> {
        let (_, xml) = http.get_text("https://www.nhk.or.jp/radio/config/config_web.xml", &[]).await?;
        let area = "tokyo";
        let block = crate::extract::util::regex_cached(r"(?s)<data>(.*?)</data>")
            .expect("re")
            .captures_iter(&xml)
            .map(|c| c[1].to_string())
            .find(|b| b.contains(&format!("<area>{area}</area>")))
            .ok_or_else(|| ExtractError::parse("NHK らじる: no Tokyo area in the player configuration"))?;
        let src = crate::extract::util::regex_cached(&format!(r"<{station}hls>\s*(?:<!\[CDATA\[)?\s*([^<\]]+)"))
            .expect("re")
            .captures(&block)
            .map(|c| c[1].trim().to_string())
            .ok_or_else(|| ExtractError::unavailable(format!("NHK らじる: no {station} stream")))?;
        geo_check(http, &src).await?;
        let name = match station {
            "r1" => "NHKラジオ第1",
            "r2" => "NHKラジオ第2",
            _ => "NHK-FM",
        };
        Ok(Extracted::Video(Media {
            id: format!("{station}-{area}"),
            title: format!("{name} ({area})"),
            extractor: "NhkRadiruLive".into(),
            webpage_url: url.to_string(),
            channel: Some(name.into()),
            is_live: Some(true),
            formats: vec![audio(&src)],
            ..Default::default()
        }))
    }

    /// NHK for School answers signed-out or foreign clients with 401/403.
    fn school_err(e: ExtractError) -> ExtractError {
        match e.code {
            "HTTP_FORBIDDEN" => ExtractError::new("GEO_BLOCKED", format!("NHK for School refused the request (Japan only, or the new site needs its sign-in token): {}", e.message)),
            _ => e,
        }
    }

    async fn bangumi(http: &Http, kind: &str, das_id: &str) -> Result<Extracted> {
        let page_url = format!("https://www2.nhk.or.jp/school/movie/{kind}.cgi?das_id={das_id}");
        let (_, page) = http.get_text(&page_url, &[]).await.map_err(school_err)?;
        let vars: std::collections::HashMap<String, String> = crate::extract::util::regex_cached(r#"var\s+([a-zA-Z_]+)\s*=\s*"([^"]+?)";"#)
            .expect("re")
            .captures_iter(&page)
            .map(|c| (c[1].to_string(), c[2].to_string()))
            .collect();
        let obj: std::collections::HashMap<String, String> = crate::extract::util::regex_cached(r#"(?:program|clip)Obj\.([a-zA-Z_]+)\s*=\s*["']([^"']+?)["'];"#)
            .expect("re")
            .captures_iter(&page)
            .map(|c| (c[1].to_string(), c[2].to_string()))
            .collect();
        let mut vid = das_id.to_string();
        // As the site's player_core.js does.
        if let Some(v) = vars.get("r_version").or_else(|| obj.get("version")) {
            vid = format!("{}_{v}", das_id.split('_').next().unwrap_or(das_id));
        }
        let m3u8 = format!("https://nhks-vh.akamaihd.net/i/das/{}/{vid}_V_000.f4v/master.m3u8", &vid[..vid.len().min(8)]);
        let duration = vars.get("r_duration").and_then(|d| parse_duration(d));
        let starts: Vec<f64> = crate::extract::util::regex_cached(r"chapterTime\.push\('([0-9:]+?)'\);")
            .expect("re")
            .captures_iter(&page)
            .filter_map(|c| parse_duration(&c[1]))
            .collect();
        let titles: Vec<String> = crate::extract::util::regex_cached(r#"<div class="cpTitle"><span>(scene\s*\d+)?</span>([^<]+?)</div>"#)
            .expect("re")
            .captures_iter(&page)
            .map(|c| format!("{} {}", c.get(1).map(|m| m.as_str()).unwrap_or(""), html_unescape(&c[2])).trim().to_string())
            .collect();
        let chapters = if !starts.is_empty() && starts.len() == titles.len() {
            (0..starts.len())
                .map(|i| Chapter { start_time: starts[i], end_time: starts.get(i + 1).copied().or(duration).unwrap_or(starts[i]), title: titles[i].clone() })
                .collect()
        } else {
            Vec::new()
        };
        let title = vars.get("r_title").or_else(|| obj.get("title")).map(|t| html_unescape(t)).unwrap_or_else(|| vid.clone());
        Ok(Extracted::Video(Media {
            id: vid,
            title,
            extractor: "NhkForSchoolBangumi".into(),
            webpage_url: page_url,
            duration,
            chapters,
            formats: vec![Format::hls("hls", &m3u8)],
            ..Default::default()
        }))
    }

    async fn subject(http: &Http, url: &str, subject: &str) -> Result<Extracted> {
        let (final_url, page) = http.get_text(url, &[]).await.map_err(school_err)?;
        let re = crate::extract::util::regex_cached(&format!(r#"href="((?:https?://(?:www\.nhk\.or\.jp|edu\.web\.nhk))?/school/{}/[^/"]+/)""#, regex::escape(subject))).expect("re");
        let mut seen = std::collections::HashSet::new();
        let entries: Vec<Entry> =
            re.captures_iter(&page).map(|c| url_join(&final_url, &c[1])).filter(|u| seen.insert(u.clone())).map(|u| Entry { url: u, ..Default::default() }).collect();
        if entries.is_empty() {
            return Err(ExtractError::unavailable("NHK for School: this page lists no programme (the site, now at edu.web.nhk, builds its lists in the browser)"));
        }
        let title = crate::extract::util::regex_cached(r#"(?s)<span\s+class="subjectName">\s*<img\s*[^<]+>\s*([^<]+?)</span>"#)
            .ok()
            .and_then(|r| r.captures(&page).map(|c| html_unescape(c[1].trim())))
            .unwrap_or_else(|| subject.to_string());
        Ok(Extracted::Playlist(Playlist { id: subject.to_string(), title, extractor: "NhkForSchoolSubject".into(), webpage_url: url.to_string(), entries, ..Default::default() }))
    }

    async fn school_programme(http: &Http, url: &str, programme: &str) -> Result<Extracted> {
        let page = http.get_text(&format!("https://www.nhk.or.jp/school/{programme}/"), &[]).await.map(|(_, p)| p).unwrap_or_default();
        let list = http.get_json(&format!("https://www.nhk.or.jp/school/{programme}/meta/program.json"), &[]).await.map_err(school_err)?;
        let entries = list["part"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| jstr(p, &["part-video-dasid"]))
            .map(|d| Entry { url: format!("https://www2.nhk.or.jp/school/movie/bangumi.cgi?das_id={d}"), id: Some(d), ..Default::default() })
            .collect();
        let title = crate::extract::util::html_title(&page)
            .map(|t| crate::extract::util::regex_cached(r"\s*\|\s*NHK\s+for\s+School\s*$").expect("re").replace(&t, "").to_string())
            .unwrap_or_else(|| programme.to_string());
        Ok(Extracted::Playlist(Playlist { id: programme.to_string(), title, extractor: "NhkForSchoolProgramList".into(), webpage_url: url.to_string(), entries, ..Default::default() }))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn urls() {
            for u in [
                "https://www.nhk.or.jp/radio/player/ondemand.html?p=LG96ZW5KZ4_01_4251382",
                "https://www.nhk.or.jp/radio/ondemand/detail.html?p=Z9L1V2M24L_01",
                "https://www.nhk.or.jp/radionews/",
                "https://www.nhk.or.jp/radio/player/?ch=fm",
                "https://www2.nhk.or.jp/school/movie/bangumi.cgi?das_id=D0005150191_00000",
                "https://www.nhk.or.jp/school/sougou/",
                "https://www.nhk.or.jp/school/sougou/q/",
            ] {
                assert!(matches(u), "{u}");
            }
            assert_eq!(caps(RADIRU_RE, "https://www.nhk.or.jp/radio/player/ondemand.html?p=18439M2W42_02_4251212").unwrap()[2].as_deref(), Some("4251212"));
            assert_eq!(caps(&subject_re(), "https://www.nhk.or.jp/school/sougou/q/"), None);
            assert!(!matches("https://www.nhk.or.jp/school/"));
            assert!(!matches("https://www.nhk.or.jp/radio/"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_api() {
        assert_eq!(ids("https://www3.nhk.or.jp/nhkworld/en/shows/5101017/"), Some(("en".into(), true, "5101017".into())));
        assert_eq!(ids("https://www3.nhk.or.jp/nhkworld/en/ondemand/video/2049126/"), Some(("en".into(), true, "2049126".into())));
        assert_eq!(ids("https://www3.nhk.or.jp/nhkworld/en/shows/audio/livinginjapan-20240901-1/"), Some(("en".into(), false, "livinginjapan-20240901-1".into())));
        assert_eq!(ids("https://www3.nhk.or.jp/nhkworld/en/shows/journeys/"), None);
        assert_eq!(api_url("en", true, "9999011"), "https://api.nhkworld.jp/showsapi/v1/en/video_clips/9999011");
    }

    #[test]
    fn programs() {
        assert_eq!(program("https://www3.nhk.or.jp/nhkworld/en/shows/sumo/"), Some(("en".into(), true, "sumo".into(), false)));
        assert_eq!(
            program("https://www3.nhk.or.jp/nhkworld/en/shows/japanrailway/?type=clip"),
            Some(("en".into(), true, "japanrailway".into(), true))
        );
        assert_eq!(
            program("https://www3.nhk.or.jp/nhkworld/en/shows/audio/programs/livinginjapan/"),
            Some(("en".into(), false, "livinginjapan".into(), false))
        );
        assert_eq!(program("https://www3.nhk.or.jp/nhkworld/en/shows/5101017/"), None);
        assert_eq!(program("https://www3.nhk.or.jp/nhkworld/en/shows/audio/livinginjapan-20240901-1/"), None);
    }
}
