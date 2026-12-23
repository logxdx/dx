//! Pluralsight courses (`pluralsight.com/courses/<id>`, `app.pluralsight.com/library/courses/<id>`) as playlists of
//! their clips, and clips (`app.pluralsight.com/player?course=..&author=..&name=..&clip=..`) through the player's
//! GraphQL API. Free courses play without an account; the rest answer LOGIN_REQUIRED unless `--cookies` carries a
//! signed-in session.

use crate::extract::util::{jnum, jstr, parse_duration, path_parts, query_param};
use crate::extract::{ExtractError, Extracted, Entry, Format, Http, Media, Playlist, Result};
use serde_json::{json, Value};

const API: &str = "https://app.pluralsight.com";
const GRAPHQL: &str = "https://app.pluralsight.com/player/api/graphql";

const COURSE_QUERY: &str = r#"
query BootstrapPlayer {
  rpc {
    bootstrapPlayer {
      profile { firstName lastName email username userHandle authed isAuthed plan }
      course(courseId: %ID%) {
        name title courseHasCaptions
        translationLanguages { code name }
        supportsWideScreenVideoFormats timestamp
        modules {
          name title duration formattedDuration author authorized
          clips { authorized clipId duration formattedDuration id index moduleIndex moduleTitle name title watched }
        }
      }
    }
  }
}"#;

fn is_host(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|u| {
        matches!(u.scheme(), "http" | "https") && matches!(u.host_str(), Some("pluralsight.com" | "www.pluralsight.com" | "app.pluralsight.com"))
    })
}

fn course_id(url: &str) -> Option<String> {
    if !is_host(url) {
        return None;
    }
    let p = path_parts(url);
    let i = match p.first().map(String::as_str) {
        Some("courses") => 1,
        Some("library") if p.get(1).map(String::as_str) == Some("courses") => 2,
        _ => return None,
    };
    p.get(i).filter(|s| !s.is_empty()).cloned()
}

/// A clip link's (author, module name, clip index, course name).
fn clip_params(url: &str) -> Option<(String, String, String, String)> {
    if !is_host(url) {
        return None;
    }
    let path = url::Url::parse(url).ok()?.path().trim_end_matches('/').to_string();
    if path != "/player" && path != "/training/player" {
        return None;
    }
    let q = |k: &str| query_param(url, k).filter(|v| !v.is_empty());
    Some((q("author")?, q("name")?, q("clip")?, q("course")?))
}

pub fn matches(url: &str) -> bool {
    course_id(url).is_some() || clip_params(url).is_some()
}

fn login_or(http: &Http, why: &str) -> ExtractError {
    if http.has_cookies_for(API) {
        ExtractError::unavailable(format!("Pluralsight: {why}"))
    } else {
        ExtractError::login(format!("Pluralsight: {why}; this course needs a signed-in account (use --cookies)"))
    }
}

async fn course(http: &Http, id: &str, referer: &str) -> Result<Value> {
    let q = COURSE_QUERY.replace("%ID%", &serde_json::to_string(id).unwrap_or_default());
    let body = json!({"query": q, "variables": {}});
    if let Ok(d) = http.post_json(GRAPHQL, &body, &[("Referer", referer)]).await {
        if let Some(c) = d.pointer("/data/rpc/bootstrapPlayer/course").filter(|c| c.is_object()) {
            return Ok(c.clone());
        }
        if let Some(m) = jstr(&d, &["error", "message"]) {
            return Err(login_or(http, &m));
        }
    }
    // The older player API.
    let text = http
        .post_form(&format!("{API}/player/user/api/v1/player/payload"), &[("courseId", id)], &[("Referer", referer)])
        .await
        .map_err(|e| match e.code {
            "NOT_FOUND" => ExtractError::unavailable("Pluralsight: course not found"),
            "RATE_LIMITED" | "BLOCKED" | "NETWORK" => e,
            _ => login_or(http, &e.message),
        })?;
    let d: Value = serde_json::from_str(&text).map_err(|_| login_or(http, "the player API gave no course"))?;
    d.get("modules").is_some().then_some(d).ok_or_else(|| login_or(http, "course not found"))
}

/// The clip links of a course, in order.
fn course_entries(c: &Value) -> Vec<Entry> {
    let name = jstr(c, &["name"]).unwrap_or_default();
    let mut out = Vec::new();
    for m in c["modules"].as_array().into_iter().flatten() {
        let (Some(author), Some(module)) = (jstr(m, &["author"]), jstr(m, &["name"])) else { continue };
        for clip in m["clips"].as_array().into_iter().flatten() {
            let Some(idx) = jnum(clip, &["index"]).map(|x| x as i64) else { continue };
            let url = url::Url::parse_with_params(
                &format!("{API}/player"),
                &[("mode", "live"), ("course", &name), ("author", &author), ("name", &module), ("clip", &idx.to_string())],
            )
            .map(|u| u.to_string())
            .unwrap_or_default();
            out.push(Entry {
                url,
                id: jstr(clip, &["clipId"]).or_else(|| jstr(clip, &["id"])),
                title: jstr(clip, &["title"]),
                duration: jnum(clip, &["duration"]).or_else(|| jstr(clip, &["formattedDuration"]).and_then(|d| parse_duration(&d))),
                ..Default::default()
            });
        }
    }
    out
}

fn find_clip<'a>(c: &'a Value, module: &str, idx: &str) -> Option<&'a Value> {
    c["modules"].as_array()?.iter().filter(|m| jstr(m, &["moduleName"]).as_deref() == Some(module) || jstr(m, &["name"]).as_deref() == Some(module)).find_map(|m| {
        m["clips"].as_array()?.iter().find(|cl| {
            let i = cl.get("clipIndex").filter(|v| !v.is_null()).or_else(|| cl.get("index"));
            i.and_then(Value::as_i64).is_some_and(|i| i.to_string() == idx)
        })
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(id) = course_id(url) {
        let c = course(http, &id, url).await?;
        let entries = course_entries(&c);
        if entries.is_empty() {
            return Err(login_or(http, "this course lists no clips"));
        }
        return Ok(Extracted::Playlist(Playlist {
            title: jstr(&c, &["title"]).unwrap_or_else(|| id.clone()),
            id,
            extractor: "pluralsight:course".into(),
            webpage_url: url.to_string(),
            uploader: c["modules"].get(0).and_then(|m| jstr(m, &["author"])),
            entries,
        }));
    }
    let (author, module, idx, course_name) = clip_params(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let c = course(http, &course_name, url).await?;
    let clip = find_clip(&c, &module, &idx).ok_or_else(|| ExtractError::unavailable("Pluralsight: clip not found in this course"))?;
    let title = jstr(clip, &["title"]).unwrap_or_default();
    let clip_id = jstr(clip, &["clipName"]).or_else(|| jstr(clip, &["name"])).or_else(|| jstr(clip, &["clipId"])).unwrap_or_else(|| format!("{module}-{idx}"));
    // One quality only, as yt-dlp does by default: Pluralsight throttles (and may ban) many ViewClip calls.
    let (quality, w, h) = if c.get("supportsWideScreenVideoFormats").and_then(Value::as_bool) == Some(true) {
        ("high-widescreen", 1280, 720)
    } else {
        ("high", 1024, 768)
    };
    let index: i64 = idx.parse().map_err(|_| ExtractError::unsupported(url))?;
    let s = |v: &str| serde_json::to_string(v).unwrap_or_default();
    let q = format!(
        "query viewClip {{ viewClip(input: {{ author: {}, clipIndex: {index}, courseName: {}, includeCaptions: false, locale: \"en\", \
         mediaType: \"mp4\", moduleName: {}, quality: \"{w}x{h}\" }}) {{ urls {{ url cdn rank source }}, status }} }}",
        s(&author),
        s(&course_name),
        s(&module)
    );
    let mut view = http.post_json(GRAPHQL, &json!({"query": q, "variables": {}}), &[]).await.ok().and_then(|d| d.pointer("/data/viewClip").cloned());
    if view.as_ref().is_none_or(Value::is_null) {
        let post = json!({"author": author, "includeCaptions": false, "clipIndex": index, "courseName": course_name, "locale": "en",
                          "moduleName": module, "mediaType": "mp4", "quality": format!("{w}x{h}")});
        view = http.post_json(&format!("{API}/video/clips/viewclip"), &post, &[]).await.ok();
    }
    let mut formats = Vec::new();
    for u in view.as_ref().and_then(|v| v["urls"].as_array()).into_iter().flatten() {
        let Some(link) = jstr(u, &["url"]) else { continue };
        let id = match jstr(u, &["cdn"]) {
            Some(cdn) => format!("mp4-{quality}-{cdn}"),
            None => format!("mp4-{quality}"),
        };
        let mut f = Format::http(&id, &link, "mp4");
        f.width = Some(w);
        f.height = Some(h);
        f.preference = jnum(u, &["rank"]).map(|r| -(r as i32));
        formats.push(f);
    }
    if formats.is_empty() {
        return Err(login_or(http, "the player gave no video for this clip"));
    }
    Ok(Extracted::Video(Media {
        id: clip_id,
        title,
        extractor: "pluralsight".into(),
        webpage_url: url.to_string(),
        uploader: Some(author),
        duration: jnum(clip, &["duration"]).or_else(|| jstr(clip, &["formattedDuration"]).and_then(|d| parse_duration(&d))),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_course() {
        assert_eq!(course_id("http://www.pluralsight.com/courses/hosting-sql-server-windows-azure-iaas").as_deref(), Some("hosting-sql-server-windows-azure-iaas"));
        assert_eq!(
            course_id("https://app.pluralsight.com/library/courses/understanding-microsoft-azure-amazon-aws/table-of-contents").as_deref(),
            Some("understanding-microsoft-azure-amazon-aws")
        );
        assert_eq!(
            clip_params("http://www.pluralsight.com/training/player?author=mike-mckeown&name=hosting-sql-server-windows-azure-iaas-m7-mgmt&mode=live&clip=3&course=hosting-sql-server-windows-azure-iaas"),
            Some(("mike-mckeown".into(), "hosting-sql-server-windows-azure-iaas-m7-mgmt".into(), "3".into(), "hosting-sql-server-windows-azure-iaas".into()))
        );
        assert!(clip_params("https://app.pluralsight.com/player?course=ccna-intro-networking&author=ross-bagurdes&name=ccna-intro-networking-m06&clip=0").is_some());
        assert!(clip_params("https://app.pluralsight.com/player?course=x").is_none());
        assert!(!matches("https://www.pluralsight.com/pricing"));
        let c = json!({"name":"c1","title":"Course","modules":[{"name":"c1-m1","author":"a","title":"M1",
            "clips":[{"index":0,"title":"Intro","clipId":"id0","duration":61},{"index":1,"title":"Next","clipId":"id1"}]},
            {"name":"c1-m2","clips":[{"index":0}]}]});
        let e = course_entries(&c);
        assert_eq!(e.len(), 2);
        assert_eq!(e[1].url, "https://app.pluralsight.com/player?mode=live&course=c1&author=a&name=c1-m1&clip=1");
        assert_eq!(find_clip(&c, "c1-m1", "1").and_then(|x| jstr(x, &["title"])).as_deref(), Some("Next"));
        assert!(find_clip(&c, "c1-m1", "5").is_none());
    }
}
