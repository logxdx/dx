//! Udemy courses (`udemy.com/course/<slug>/`, `udemy.com/<slug>/`) and lectures (`.../learn/lecture/<id>`,
//! `.../learn/v4/t/lecture/<id>`, `<course>/#/lecture/<id>`, `lecture/view?lectureId=<id>`), through the API the web
//! app uses, as yt-dlp's UdemyIE and UdemyCourseIE do. Every lecture needs a signed-in account enrolled in the course:
//! `--cookies` from a browser session (its `access_token` and `client_id` cookies are sent as Udemy's API headers).
//! Without them the answer is LOGIN_REQUIRED. dx doesn't enroll in a course or buy one for you; a DRM-only lecture
//! answers DRM_PROTECTED.

use super::common::{cookie, youtube_watch};
use crate::extract::util::{host, html_unescape, jnum, jstr, ju64, path_parts, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

/// Site pages that sit where a course slug would.
const RESERVED: &[&str] = &[
    "courses", "topic", "user", "join", "home", "teaching", "organization", "cart", "mobile", "terms", "support", "about",
    "careers", "affiliate", "press", "blog", "instructor", "learning", "my-courses", "api-2.0", "lecture", "payment",
    "invite", "gift", "logout", "udemy-business", "personal-plan", "featured-topics", "sitemap", "subscription",
];

#[derive(Debug, PartialEq)]
enum Target {
    /// (lecture id, course slug if the link names it, course id if dx's playlist entry carries it)
    Lecture(String, Option<String>, Option<String>),
    Course(String),
}

pub fn matches(url: &str) -> bool {
    target(url).is_some()
}

fn target(url: &str) -> Option<Target> {
    let h = host(url);
    if h != "udemy.com" && !h.ends_with(".udemy.com") {
        return None;
    }
    static LECTURE: OnceLock<Regex> = OnceLock::new();
    let re = LECTURE.get_or_init(|| {
        Regex::new(r"^https?://[^/]+/(?:(?:course/)?([^/#?]+)/(?:#/lecture/|learn/v4/t/lecture/|learn/lecture/)|[^#]*#/lecture/|lecture/view/?\?lectureId=)(\d+)").unwrap()
    });
    let course_id = url.split_once("#dx-course=").map(|(_, c)| c.to_string()).filter(|c| c.bytes().all(|b| b.is_ascii_digit()));
    if let Some(c) = re.captures(url) {
        return Some(Target::Lecture(c[2].to_string(), c.get(1).map(|m| m.as_str().to_string()), course_id));
    }
    let p = path_parts(url);
    let slug = match p.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["course", slug, ..] => slug.to_string(),
        [slug] | [slug, "learn", ..] if !RESERVED.contains(slug) && !slug.contains('.') => slug.to_string(),
        _ => return None,
    };
    Some(Target::Course(slug))
}

/// The API headers yt-dlp sends, with the session's tokens from `--cookies`.
fn api_headers(http: &Http, origin: &str) -> Result<Vec<(&'static str, String)>> {
    let token = cookie(http, origin, "access_token").ok_or_else(|| {
        ExtractError::login("Udemy lectures need a signed-in account: pass --cookies from a browser session that is enrolled in the course")
    })?;
    let mut h = vec![
        ("X-Udemy-Snail-Case", "true".to_string()),
        ("X-Requested-With", "XMLHttpRequest".to_string()),
        ("X-Udemy-Bearer-Token", token.clone()),
        ("X-Udemy-Authorization", format!("Bearer {token}")),
    ];
    if let Some(c) = cookie(http, origin, "client_id") {
        h.push(("X-Udemy-Client-Id", c));
    }
    Ok(h)
}

async fn api(http: &Http, url: &str, headers: &[(&'static str, String)]) -> Result<Value> {
    let h: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let d = http.get_json(url, &h).await?;
    if let Some(e) = d.get("error").filter(|e| e.is_object()) {
        return Err(ExtractError::new(
            "EXTRACTOR_FAILED",
            format!("Udemy returned error #{}: {}", jstr(e, &["code"]).unwrap_or_default(), jstr(e, &["message"]).unwrap_or_default()),
        ));
    }
    Ok(d)
}

fn check_page(html: &str) -> Result<()> {
    if ["&gt;Please verify you are a human", ">Please verify you are a human", "you are using automation tools to browse the website", "\"_pxCaptcha\""]
        .iter()
        .any(|p| html.contains(p))
    {
        return Err(ExtractError::blocked("udemy.com"));
    }
    Ok(())
}

/// The course id (and title) a course or lecture page names.
fn course_info(html: &str) -> Option<(String, Option<String>)> {
    static NG: OnceLock<Regex> = OnceLock::new();
    static ID: OnceLock<Regex> = OnceLock::new();
    let ng = NG.get_or_init(|| Regex::new(r#"ng-init=["'].*\bcourse=(\{.+?\})[;"']"#).unwrap());
    if let Some(c) = ng.captures(html).and_then(|c| serde_json::from_str::<Value>(&html_unescape(&c[1])).ok()) {
        if let Some(id) = jstr(&c, &["id"]) {
            return Some((id, jstr(&c, &["title"])));
        }
    }
    let id = ID.get_or_init(|| Regex::new(r#"data-(?:clp-)?course-id=["'](\d+)|&quot;courseId&quot;\s*:\s*(\d+)|"courseId"\s*:\s*(\d+)"#).unwrap());
    let c = id.captures(html)?;
    Some((c.get(1).or(c.get(2)).or(c.get(3))?.as_str().to_string(), None))
}

/// Course id and title: from the API by slug, else from the page.
async fn course_of(http: &Http, origin: &str, slug: &str, h: &[(&'static str, String)]) -> Result<(String, Option<String>)> {
    if let Ok(d) = api(http, &format!("{origin}/api-2.0/courses/{slug}/?fields%5Bcourse%5D=id,title"), h).await {
        if let Some(id) = jstr(&d, &["id"]) {
            return Ok((id, jstr(&d, &["title"])));
        }
    }
    let (_, html) = http.get_text(&format!("{origin}/course/{slug}/"), &[]).await?;
    check_page(&html)?;
    course_info(&html).ok_or_else(|| ExtractError::parse("Udemy: no course id on the course page"))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let t = target(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let origin = crate::extract::util::origin(url).unwrap_or_else(|| "https://www.udemy.com".into());
    let h = api_headers(http, &origin)?;
    match t {
        Target::Course(slug) => {
            let (course_id, title) = course_of(http, &origin, &slug, &h).await?;
            let d = api(
                http,
                &format!(
                    "{origin}/api-2.0/courses/{course_id}/cached-subscriber-curriculum-items?fields%5Bchapter%5D=title,object_index\
                     &fields%5Blecture%5D=title,asset&page_size=1000"
                ),
                &h,
            )
            .await
            .map_err(not_enrolled)?;
            let mut entries = Vec::new();
            for e in d["results"].as_array().into_iter().flatten() {
                if e["_class"] != "lecture" {
                    continue;
                }
                let kind = jstr(e, &["asset", "asset_type"]).or_else(|| jstr(e, &["asset", "assetType"]));
                if e["asset"].is_object() && kind.as_deref() != Some("Video") {
                    continue;
                }
                let Some(id) = jstr(e, &["id"]) else { continue };
                entries.push(Entry {
                    url: format!("{origin}/course/{slug}/learn/lecture/{id}#dx-course={course_id}"),
                    id: Some(id),
                    title: jstr(e, &["title"]),
                    ..Default::default()
                });
            }
            Ok(Extracted::Playlist(Playlist {
                id: course_id.clone(),
                title: title.unwrap_or(slug),
                extractor: "udemy:course".into(),
                webpage_url: url.split('#').next().unwrap_or(url).to_string(),
                uploader: None,
                entries,
            }))
        }
        Target::Lecture(lecture_id, slug, course_id) => {
            let course_id = match (course_id, slug) {
                (Some(c), _) => c,
                (None, Some(s)) => course_of(http, &origin, &s, &h).await?.0,
                (None, None) => {
                    let (_, html) = http.get_text(url, &[]).await?;
                    check_page(&html)?;
                    course_info(&html).ok_or_else(|| ExtractError::parse("Udemy: no course id on the lecture page"))?.0
                }
            };
            let lecture = api(
                http,
                &format!(
                    "{origin}/api-2.0/users/me/subscribed-courses/{course_id}/lectures/{lecture_id}?fields%5Blecture%5D=title,description,view_html,asset\
                     &fields%5Basset%5D=asset_type,stream_url,thumbnail_url,download_urls,stream_urls,captions,data,course_is_drmed,media_sources,media_license_token"
                ),
                &h,
            )
            .await
            .map_err(not_enrolled)?;
            lecture_media(&lecture, &lecture_id, url)
        }
    }
}

fn not_enrolled(e: ExtractError) -> ExtractError {
    if e.code == "HTTP_FORBIDDEN" {
        ExtractError::login("Udemy: this account isn't enrolled in the course (enroll, or buy it, on udemy.com first)")
    } else {
        e
    }
}

fn int(v: &Value, k: &str) -> Option<u32> {
    jnum(v, &[k]).map(|x| x as u32)
}

fn lecture_media(lecture: &Value, lecture_id: &str, url: &str) -> Result<Extracted> {
    let a = &lecture["asset"];
    let kind = jstr(a, &["asset_type"]).or_else(|| jstr(a, &["assetType"]));
    if kind.as_deref() != Some("Video") {
        return Err(ExtractError::unavailable(format!("Udemy: lecture {lecture_id} is not a video")));
    }
    if let Some(y) = jstr(a, &["stream_url"]).or_else(|| jstr(a, &["streamUrl"])).and_then(|s| youtube_watch(&s)) {
        return Ok(Extracted::Url { url: y });
    }
    let outputs = a.pointer("/data/outputs").filter(|o| o.is_object()).cloned().unwrap_or_default();
    let mut formats: Vec<Format> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut add = |f: Format, formats: &mut Vec<Format>| {
        if seen.insert(f.url.clone()) {
            formats.push(f);
        }
    };
    let output_meta = |mut f: Format, key: &str| -> Format {
        if let Some(o) = outputs.get(key).filter(|o| o.is_object()) {
            f.width = f.width.or(int(o, "width"));
            f.height = f.height.or(int(o, "height"));
            f.fps = f.fps.or(jnum(o, &["frame_rate"]));
            f.tbr = f.tbr.or(jnum(o, &["total_bitrate_in_kbps"]));
            f.abr = f.abr.or(jnum(o, &["audio_bitrate_in_kbps"]));
            f.asr = f.asr.or(int(o, "audio_sample_rate"));
            f.filesize = f.filesize.or(ju64(o, &["file_size_in_bytes"]));
            f.vcodec = f.vcodec.or(jstr(o, &["video_codec"]));
            f.acodec = f.acodec.or(jstr(o, &["audio_codec"]));
        }
        f
    };
    let mut sources: Vec<Value> = Vec::new();
    for kind in ["download_urls", "stream_urls"] {
        sources.extend(a.pointer(&format!("/{kind}/Video")).and_then(Value::as_array).cloned().unwrap_or_default());
    }
    sources.extend(a["media_sources"].as_array().cloned().unwrap_or_default());
    let view_html = jstr(lecture, &["view_html"]).unwrap_or_default();
    static SOURCE: OnceLock<Regex> = OnceLock::new();
    static ATTR: OnceLock<Regex> = OnceLock::new();
    static SETUP: OnceLock<Regex> = OnceLock::new();
    let attr_re = ATTR.get_or_init(|| Regex::new(r#"([\w-]+)=(?:"([^"]*)"|'([^']*)')"#).unwrap());
    for tag in SOURCE.get_or_init(|| Regex::new(r"<source[^>]+>").unwrap()).find_iter(&view_html) {
        let mut s = serde_json::Map::new();
        for c in attr_re.captures_iter(tag.as_str()) {
            let v = html_unescape(c.get(2).or(c.get(3)).map(|m| m.as_str()).unwrap_or(""));
            let k = if &c[1] == "data-res" { "label" } else { &c[1] };
            s.insert(k.to_string(), Value::String(v));
        }
        sources.push(Value::Object(s));
    }
    let setup = SETUP
        .get_or_init(|| Regex::new(r#"videojs-setup-data=(?:"(\{.+?\})"|'(\{.+?\})')"#).unwrap())
        .captures(&view_html)
        .and_then(|c| serde_json::from_str::<Value>(&html_unescape(c.get(1).or(c.get(2))?.as_str())).ok())
        .unwrap_or_default();
    sources.extend(setup["sources"].as_array().cloned().unwrap_or_default());
    for s in &sources {
        let Some(u) = jstr(s, &["file"]).or_else(|| jstr(s, &["src"])).filter(|u| u.starts_with("http")) else { continue };
        let typ = jstr(s, &["type"]).unwrap_or_default();
        if typ == "application/x-mpegURL" || url_ext(&u).as_deref() == Some("m3u8") {
            add(Format::hls("hls", &u), &mut formats);
            continue;
        }
        if typ == "application/dash+xml" || url_ext(&u).as_deref() == Some("mpd") {
            add(Format::dash("dash", &u), &mut formats);
            continue;
        }
        let label = jstr(s, &["label"]).unwrap_or_default();
        let mut f = Format::http(&format!("{label}p"), &u, &url_ext(&u).unwrap_or_else(|| "mp4".into()));
        f.height = label.parse().ok();
        add(output_meta(f, &label), &mut formats);
    }
    if formats.is_empty() {
        for (k, o) in outputs.as_object().into_iter().flatten() {
            if let Some(u) = jstr(o, &["url"]) {
                let f = Format::http(&format!("{}p", int(o, "height").map(|h| h.to_string()).unwrap_or_else(|| k.clone())), &u, "mp4");
                add(output_meta(f, k), &mut formats);
            }
        }
    }
    if formats.is_empty() {
        if a["course_is_drmed"].as_bool() == Some(true) || a.get("media_license_token").is_some_and(|t| !t.is_null()) {
            return Err(ExtractError::drm("Udemy"));
        }
        return Err(ExtractError::unavailable(format!("Udemy: lecture {lecture_id} has no video formats")));
    }
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    let mut auto: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for cc in a["captions"].as_array().into_iter().flatten() {
        let Some(u) = jstr(cc, &["url"]) else { continue };
        let lang = jstr(cc, &["locale", "locale"]).or_else(|| jstr(cc, &["locale_id"])).unwrap_or_else(|| "en".into());
        let ext = url_ext(&u).unwrap_or_else(|| "vtt".into());
        let target = if jstr(cc, &["source"]).as_deref() == Some("auto") { &mut auto } else { &mut subtitles };
        target.entry(lang).or_default().push(Subtitle { url: u, ext, name: jstr(cc, &["title"]) });
    }
    for t in setup["tracks"].as_array().into_iter().flatten().filter(|t| t["kind"] == "captions") {
        let Some(u) = jstr(t, &["src"]) else { continue };
        let lang = jstr(t, &["language"]).or_else(|| jstr(t, &["srclang"])).or_else(|| jstr(t, &["label"])).unwrap_or_else(|| "en".into());
        let target = if t["autogenerated"].as_bool() == Some(true) { &mut auto } else { &mut subtitles };
        target.entry(lang).or_default().push(Subtitle { ext: url_ext(&u).unwrap_or_else(|| "vtt".into()), url: u, name: None });
    }
    let id = jstr(a, &["id"]).unwrap_or_else(|| lecture_id.to_string());
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(lecture, &["title"]).unwrap_or(id),
        extractor: "udemy".into(),
        webpage_url: url.split('#').next().unwrap_or(url).to_string(),
        description: jstr(lecture, &["description"]),
        thumbnail: jstr(a, &["thumbnail_url"]).or_else(|| jstr(a, &["thumbnailUrl"])),
        duration: jnum(a, &["data", "duration"]).or_else(|| jnum(&setup, &["duration"])),
        formats,
        subtitles,
        automatic_captions: auto,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links() {
        let l = |id: &str, slug: Option<&str>| Some(Target::Lecture(id.into(), slug.map(str::to_string), None));
        assert_eq!(target("https://www.udemy.com/java-tutorial/#/lecture/172757"), l("172757", Some("java-tutorial")));
        assert_eq!(target("https://www.udemy.com/electric-bass-right-from-the-start/learn/v4/t/lecture/4580906"), l("4580906", Some("electric-bass-right-from-the-start")));
        assert_eq!(target("https://www.udemy.com/how-you-can-help-your-local-community-5-amazing-examples/learn/v4/t/lecture/3225750?start=0"), l("3225750", Some("how-you-can-help-your-local-community-5-amazing-examples")));
        assert_eq!(target("https://wipro.udemy.com/java-tutorial/#/lecture/172757"), l("172757", Some("java-tutorial")));
        assert_eq!(target("https://www.udemy.com/course/python-intro/learn/lecture/123"), l("123", Some("python-intro")));
        assert_eq!(target("https://www.udemy.com/lecture/view/?lectureId=55"), l("55", None));
        assert_eq!(
            target("https://www.udemy.com/course/x/learn/lecture/123#dx-course=99"),
            Some(Target::Lecture("123".into(), Some("x".into()), Some("99".into())))
        );
        assert_eq!(target("https://www.udemy.com/java-tutorial/"), Some(Target::Course("java-tutorial".into())));
        assert_eq!(target("https://wipro.udemy.com/java-tutorial/"), Some(Target::Course("java-tutorial".into())));
        assert_eq!(target("https://www.udemy.com/course/the-web-developer-bootcamp/"), Some(Target::Course("the-web-developer-bootcamp".into())));
        assert_eq!(target("https://www.udemy.com/courses/development/"), None);
        assert_eq!(target("https://www.udemy.com/"), None);
    }

    #[test]
    fn pages_and_lectures() {
        assert_eq!(course_info(r#"<div data-clp-course-id="1234">"#).unwrap().0, "1234");
        assert_eq!(course_info("{&quot;courseId&quot;: 77}").unwrap().0, "77");
        let lec = json!({"title": "Intro", "asset": {"id": 5, "asset_type": "Video", "data": {"duration": 60, "outputs": {"720": {"width": 1280, "height": 720}}},
            "stream_urls": {"Video": [{"type": "video/mp4", "label": "720", "file": "https://mp4.udemycdn.com/a_720.mp4"},
                                      {"type": "application/x-mpegURL", "label": "auto", "file": "https://hls.udemycdn.com/a/index.m3u8"}]},
            "captions": [{"url": "https://vtt.udemycdn.com/a.vtt", "locale_id": "en_US", "source": "auto"}]}});
        let Ok(Extracted::Video(m)) = lecture_media(&lec, "1", "https://www.udemy.com/x/learn/v4/t/lecture/1") else { panic!() };
        assert_eq!(m.formats.len(), 2);
        assert_eq!(m.formats[0].width, Some(1280));
        assert_eq!(m.automatic_captions.len(), 1);
        let drm = json!({"title": "x", "asset": {"asset_type": "Video", "course_is_drmed": true}});
        assert_eq!(lecture_media(&drm, "1", "u").unwrap_err().code, "DRM_PROTECTED");
    }
}
