//! Audioboom episodes (`audioboom.com/posts/<id>`) through `api.audioboom.com`, and channels
//! (`audioboom.com/channels/<id>`) as their RSS feed.

use crate::extract::util::{date_from_unix, host, jnum, jstr, ju64, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

pub fn matches(url: &str) -> bool {
    host(url) == "audioboom.com" && id_of(url).is_some()
}

/// ("posts" | "channels", numeric id).
fn id_of(url: &str) -> Option<(String, String)> {
    let p = path_parts(url);
    let kind = match p.first()?.as_str() {
        "posts" | "boos" => "posts",
        "channels" | "channel" => "channels",
        _ => return None,
    };
    let id: String = p.get(1)?.chars().take_while(char::is_ascii_digit).collect();
    (!id.is_empty()).then(|| (kind.to_string(), id))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (kind, id) = id_of(url).ok_or_else(|| ExtractError::unsupported(url))?;
    if kind == "channels" {
        let feed_url = format!("https://audioboom.com/channels/{id}.rss");
        let feed = super::feed::fetch(http, &feed_url).await?;
        let mut pl = super::feed::playlist(&feed_url, &feed, "audioboom:channel");
        pl.id = id;
        return Ok(Extracted::Playlist(pl));
    }
    let (status, d) = http.get_json_status(&format!("https://api.audioboom.com/audio_clips/{id}"), &[("Accept", "application/json; version=1")]).await?;
    let c = &d["body"]["audio_clip"];
    if status >= 400 || !c.is_object() {
        return Err(ExtractError::unavailable(format!("Audioboom: episode {id} not found")));
    }
    let mp3 = jstr(c, &["urls", "high_mp3"]).ok_or_else(|| ExtractError::unavailable("Audioboom gave no audio for this episode"))?;
    let ts = jnum(c, &["recorded_at_ts"]).or_else(|| jnum(c, &["uploaded_at_ts"])).map(|t| t as i64);
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(c, &["title"]).unwrap_or(id),
        extractor: "audioboom".into(),
        webpage_url: jstr(c, &["urls", "detail"]).unwrap_or_else(|| url.to_string()),
        description: jstr(c, &["description"]).or_else(|| jstr(c, &["formatted_description"]).map(|d| super::feed::clean_html(&d))),
        duration: jnum(c, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        uploader: jstr(c, &["channel", "title"]).or_else(|| jstr(c, &["user", "username"])),
        channel: jstr(c, &["channel", "title"]),
        channel_id: jstr(c, &["channel", "id"]),
        view_count: ju64(c, &["counts", "plays"]),
        tags: c["tags"].as_array().map(|a| a.iter().filter_map(|t| t.as_str().map(str::to_string)).collect()).unwrap_or_default(),
        thumbnail: jstr(c, &["urls", "image"]).or_else(|| jstr(c, &["channel", "urls", "logo_image", "original"])),
        formats: vec![Format::http("mp3", &mp3, "mp3").audio_only("mp3")],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn links() {
        assert_eq!(super::id_of("https://audioboom.com/posts/4279833-3-09-2016-czaban-hour-3?t=0"), Some(("posts".into(), "4279833".into())));
        assert_eq!(super::id_of("https://audioboom.com/channels/5093219-the-tim-dillon-show"), Some(("channels".into(), "5093219".into())));
        assert!(!super::matches("https://audioboom.com/about"));
    }
}
