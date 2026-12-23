//! ON24 webinars (`event.on24.com/wcc/r/<event id>/<key>`, the event console and lobby links with `eventid` and
//! `key`): the recorded video and audio the player's cached event JSON lists.

use crate::extract::util::{date_from_unix, jnum, jstr, path_parts, query_param, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

fn is_id(s: &str) -> bool {
    s.len() == 7 && s.chars().all(|c| c.is_ascii_digit())
}

fn is_key(s: &str) -> bool {
    s.len() == 32 && s.chars().all(|c| c.is_ascii_digit() || ('A'..='F').contains(&c))
}

/// (event id, key).
fn ids(url: &str) -> Option<(String, String)> {
    let u = url::Url::parse(url).ok()?;
    if !matches!(u.scheme(), "http" | "https") || u.host_str() != Some("event.on24.com") {
        return None;
    }
    let p = path_parts(url);
    let ps: Vec<&str> = p.iter().map(String::as_str).collect();
    match ps.as_slice() {
        ["wcc", "r", id, key, ..] => {
            let key = &key[..key.len().min(32)];
            (is_id(id) && is_key(key)).then(|| (id.to_string(), key.to_string()))
        }
        ["eventRegistration", "console", "EventConsoleApollo.jsp"]
        | ["eventRegistration", "console", "apollox", "mainEvent"]
        | ["eventRegistration", "EventLobbyServlet"] => {
            let id = query_param(url, "eventid").filter(|i| is_id(i))?;
            let key = query_param(url, "key").filter(|k| is_key(k))?;
            Some((id, key))
        }
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    ids(url).is_some()
}

fn formats(d: &Value) -> Vec<Format> {
    let language = jstr(d, &["localelanguagecode"]).filter(|l| !l.is_empty());
    let mut out = Vec::new();
    for m in d["mediaUrlInfo"].as_array().into_iter().flatten() {
        let Some(u) = m.get("url").filter(|u| !u.is_null()).map(|u| u.as_str().map(str::to_string).unwrap_or_else(|| u.to_string())) else {
            continue;
        };
        let u = url_join("https://event.on24.com/media/news/corporatevideo/events/", &u);
        let mut f = match jstr(m, &["code"]).as_deref() {
            Some("fhvideo1") => {
                let mut f = Format::http("video", &u, "mp4");
                f.vcodec = Some("avc1.640020".into());
                f.acodec = Some("mp4a.40.2".into());
                f
            }
            Some("audio") => Format::http("audio", &u, "wav").audio_only("wav"),
            _ => continue,
        };
        f.language = language.clone();
        out.push(f);
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (id, key) = ids(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let api = format!(
        "https://event.on24.com/apic/utilApp/EventConsoleCachedServlet?eventId={id}&displayProfile=player&key={key}&contentType=A"
    );
    let d = http.get_json(&api, &[]).await?;
    let id = jnum(&d, &["presentationLogInfo", "eventid"]).map(|n| (n as u64).to_string()).unwrap_or(id);
    let formats = formats(&d);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("ON24: this event has no recording (it may not have taken place yet)"));
    }
    // ON24's media host answers clients its security system distrusts with a 418 "Access Restricted" page.
    if let Err(e) = http.peek(&formats[0].url, &[("Referer", "https://event.on24.com/")]).await {
        if e.message.contains("answered 418") {
            return Err(ExtractError::blocked("ON24"));
        }
    }
    let ts = jnum(&d, &["session", "startdate"]).map(|t| (t / 1000.0) as i64);
    Ok(Extracted::Video(Media {
        title: jstr(&d, &["description"]).map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).unwrap_or_else(|| id.clone()),
        webpage_url: format!("https://event.on24.com/wcc/r/{id}/{key}"),
        id,
        extractor: "on24".into(),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        view_count: jnum(&d, &["registrantcount"]).map(|x| x as u64),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls_and_media() {
        let want = Some(("2197467".to_string(), "5DF57BE53237F36A43B478DD36277A84".to_string()));
        assert_eq!(ids("https://event.on24.com/eventRegistration/console/EventConsoleApollo.jsp?uimode=nextgeneration&eventid=2197467&sessionid=1&key=5DF57BE53237F36A43B478DD36277A84&contenttype=A"), want);
        assert_eq!(ids("https://event.on24.com/wcc/r/2639291/82829018E813065A122363877975752E?mode=login&email=x").map(|x| x.0).as_deref(), Some("2639291"));
        assert!(ids("https://event.on24.com/eventRegistration/EventLobbyServlet?target=reg20.jsp&eventid=3543176&key=BC0F6B968B67C34B50D461D40FDB3E18&groupId=3143628").is_some());
        assert!(ids("https://event.on24.com/eventRegistration/console/apollox/mainEvent?&eventid=4843671&sessionid=1&key=4EAC9B5C564CC98FF29E619B06A2F743").is_some());
        assert!(ids("https://event.on24.com/wcc/r/2639291/nope").is_none());
        assert!(ids("https://www.on24.com/wcc/r/2639291/82829018E813065A122363877975752E").is_none());
        let d = json!({"localelanguagecode":"en","mediaUrlInfo":[
            {"code":"documents","url":"http://x/a.pdf"},{"code":"audio","url":"21/97/46/7/rt/1.wav"},{"code":"fhvideo1","url":"21/v.mp4"}]});
        let f = formats(&d);
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].url, "https://event.on24.com/media/news/corporatevideo/events/21/97/46/7/rt/1.wav");
        assert!(f[0].is_audio_only());
        assert_eq!(f[1].format_id, "video");
    }
}
