//! Reddit posts (`reddit.com/r/<sub>/comments/<id>/...`, `/comments/<id>`, share links `/r/<sub>/s/<code>`,
//! `redd.it/<id>`, `v.redd.it/<id>`): the post's `.json` gives Reddit's own video (HLS and DASH) or the link it
//! points to. Reddit refuses anonymous API requests from many networks; then pass `--cookies` with a reddit.com
//! session.

use crate::extract::util::{date_from_unix, html_unescape, host, jnum, jstr, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

pub fn matches(url: &str) -> bool {
    let h = host(url);
    let p = path_parts(url);
    match h.as_str() {
        "v.redd.it" | "redd.it" => !p.is_empty(),
        _ if h == "reddit.com" || h.ends_with(".reddit.com") => p.iter().any(|s| s == "comments") || (p.len() >= 4 && p[2] == "s"),
        _ => false,
    }
}

/// The post's base36 id from a canonical link.
fn post_id(url: &str) -> Option<String> {
    let p = path_parts(url);
    match host(url).as_str() {
        "redd.it" => p.first().cloned(),
        _ => p.iter().position(|s| s == "comments").and_then(|i| p.get(i + 1)).cloned(),
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    // Share links and v.redd.it links redirect to the post.
    let mut link = url.to_string();
    if post_id(&link).is_none() || host(&link) == "v.redd.it" {
        link = http.probe(&link, &[]).await?.0;
    }
    let id = post_id(&link).ok_or_else(|| ExtractError::unsupported(url))?;
    let api = format!("https://www.reddit.com/comments/{id}/.json?raw_json=1");
    let d = match http.get_json(&api, &[("Accept", "application/json")]).await {
        Ok(d) => d,
        Err(e) if (e.code == "HTTP_FORBIDDEN" || e.code == "EXTRACT_FAILED") && !http.has_cookies_for("https://www.reddit.com/") => {
            return Err(ExtractError::login(
                "Reddit refuses anonymous API requests from this network; pass --cookies with a reddit.com session (cookies.txt)",
            ))
        }
        Err(e) => return Err(e),
    };
    let post = d.pointer("/0/data/children/0/data").ok_or_else(|| ExtractError::parse("Reddit answer without the post"))?;
    // A crosspost carries the original's media.
    let src = post.pointer("/crosspost_parent_list/0").unwrap_or(post);
    let rv = ["/secure_media/reddit_video", "/media/reddit_video", "/preview/reddit_video_preview"].iter().find_map(|p| src.pointer(p));
    let mut formats = Vec::new();
    if let Some(rv) = rv {
        if let Some(u) = jstr(rv, &["hls_url"]) {
            formats.push(Format::hls("hls", &u));
        }
        if let Some(u) = jstr(rv, &["dash_url"]) {
            formats.push(Format::dash("dash", &u));
        }
        if let Some(u) = jstr(rv, &["fallback_url"]) {
            let mut f = Format::http("fallback", &u, "mp4");
            f.height = jnum(rv, &["height"]).map(|x| x as u32);
            f.width = jnum(rv, &["width"]).map(|x| x as u32);
            // The fallback file is the picture alone when the video has sound.
            f.acodec = Some("none".into());
            f.preference = Some(-1);
            formats.push(f);
        }
    } else if let Some(u) = jstr(src, &["url_overridden_by_dest"]).or_else(|| jstr(src, &["url"])) {
        let h = host(&u);
        if !(h.ends_with("reddit.com") || h == "i.redd.it" || h == "preview.redd.it") {
            // A link post: the linked page has the video (YouTube, Streamable, Imgur...).
            return Ok(Extracted::Url { url: html_unescape(&u) });
        }
        if u.ends_with(".gif") || u.ends_with(".mp4") {
            formats.push(Format::http("source", &u, if u.ends_with(".gif") { "gif" } else { "mp4" }));
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("this Reddit post has no video"));
    }
    let ts = jnum(post, &["created_utc"]).map(|t| t as i64);
    let thumb = jstr(post, &["preview", "images", "0", "source", "url"]).or_else(|| jstr(post, &["thumbnail"]).filter(|t| t.starts_with("http")));
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(post, &["title"]).unwrap_or_else(|| id.clone()),
        extractor: "reddit".into(),
        webpage_url: format!("https://www.reddit.com{}", jstr(post, &["permalink"]).unwrap_or_else(|| format!("/comments/{id}/"))),
        uploader: jstr(post, &["author"]),
        channel: jstr(post, &["subreddit_name_prefixed"]),
        channel_id: jstr(post, &["subreddit"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: rv.and_then(|r| jnum(r, &["duration"])),
        like_count: jnum(post, &["ups"]).map(|x| x as u64),
        description: jstr(post, &["selftext"]),
        age_limit: post["over_18"].as_bool().map(|n| if n { 18 } else { 0 }),
        thumbnail: thumb,
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn links() {
        let u = "https://www.reddit.com/r/videos/comments/6rrwyj/that_small_heart_attack/";
        assert!(super::matches(u));
        assert_eq!(super::post_id(u).as_deref(), Some("6rrwyj"));
        assert!(super::matches("https://old.reddit.com/r/x/comments/abc/"));
        assert!(super::matches("https://www.reddit.com/r/x/s/AbCdEf"));
        assert!(super::matches("https://v.redd.it/zv89llsvexdz"));
        assert!(!super::matches("https://www.reddit.com/r/videos/"));
    }
}
