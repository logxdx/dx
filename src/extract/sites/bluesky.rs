//! Bluesky posts (`bsky.app/profile/<handle>/post/<rkey>`) through the public AppView API: a video embed is an HLS
//! playlist; a post that only links elsewhere (a YouTube link card) hands that link on.

use crate::extract::util::{date_from_unix, host, jstr, path_parts, title_from_text, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

pub fn matches(url: &str) -> bool {
    post_ref(url).is_some()
}

fn post_ref(url: &str) -> Option<(String, String)> {
    let h = host(url);
    if !(h == "bsky.app" || h.ends_with(".bsky.app") || h.ends_with("bsky.dev")) {
        return None;
    }
    let p = path_parts(url);
    (p.len() >= 4 && p[0] == "profile" && p[2] == "post").then(|| (p[1].clone(), p[3].clone()))
}

fn video_of(embed: &Value) -> Option<&Value> {
    match embed.get("$type")?.as_str()? {
        "app.bsky.embed.video#view" => Some(embed),
        "app.bsky.embed.recordWithMedia#view" => video_of(embed.get("media")?),
        _ => None,
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (handle, rkey) = post_ref(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let api = format!(
        "https://public.api.bsky.app/xrpc/app.bsky.feed.getPostThread?uri=at://{handle}/app.bsky.feed.post/{rkey}&depth=0&parentHeight=0"
    );
    let d: Value = http.get_json(&api, &[]).await?;
    let post = d.pointer("/thread/post").ok_or_else(|| ExtractError::unavailable("Bluesky: post not found or deleted"))?;
    let embed = post.get("embed").cloned().unwrap_or(Value::Null);
    let Some(video) = video_of(&embed) else {
        if let Some(link) = jstr(&embed, &["external", "uri"]) {
            return Ok(Extracted::Url { url: link });
        }
        return Err(ExtractError::unavailable("this Bluesky post has no video"));
    };
    let playlist = jstr(video, &["playlist"]).ok_or_else(|| ExtractError::parse("Bluesky video without a playlist"))?;
    let text = jstr(post, &["record", "text"]).unwrap_or_default();
    let author = jstr(post, &["author", "displayName"]).or_else(|| jstr(post, &["author", "handle"]));
    let ts = jstr(post, &["record", "createdAt"]).and_then(|t| unix_from_iso(&t));
    let title = title_from_text(&text, 80)
        .or_else(|| jstr(video, &["alt"]))
        .unwrap_or_else(|| format!("Bluesky post by {}", author.clone().unwrap_or(handle.clone())));
    Ok(Extracted::Video(Media {
        id: rkey.clone(),
        title,
        extractor: "bluesky".into(),
        webpage_url: format!("https://bsky.app/profile/{handle}/post/{rkey}"),
        uploader: author,
        uploader_id: jstr(post, &["author", "handle"]),
        channel_id: jstr(post, &["author", "did"]),
        description: (!text.is_empty()).then_some(text),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        like_count: post["likeCount"].as_u64(),
        thumbnail: jstr(video, &["thumbnail"]),
        formats: vec![Format::hls("hls", &playlist)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn refs() {
        assert_eq!(
            super::post_ref("https://bsky.app/profile/bsky.app/post/3l3vgf77uco2g"),
            Some(("bsky.app".into(), "3l3vgf77uco2g".into()))
        );
        assert_eq!(super::post_ref("https://bsky.app/profile/bsky.app"), None);
    }
}
