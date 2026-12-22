//! ReverbNation songs (`reverbnation.com/<artist>/song/<id>-<name>`): the MP3 and metadata from
//! `api.reverbnation.com/song/<id>`.

use crate::extract::util::{host, jnum, jstr, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};

pub fn matches(url: &str) -> bool {
    song_id(url).is_some()
}

fn song_id(url: &str) -> Option<String> {
    if host(url) != "reverbnation.com" {
        return None;
    }
    let p = path_parts(url);
    let i = p.iter().position(|s| s == "song")?;
    let id: String = p.get(i + 1)?.chars().take_while(|c| c.is_ascii_digit()).collect();
    (i > 0 && !id.is_empty()).then_some(id)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = song_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let d = http.get_json(&format!("https://api.reverbnation.com/song/{id}"), &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("ReverbNation: no such song"),
        _ => e,
    })?;
    let src = jstr(&d, &["url"]).filter(|u| u.starts_with("http")).ok_or_else(|| {
        ExtractError::unavailable("ReverbNation gave no audio for this song (streaming may be restricted)")
    })?;
    let mut f = Format::http("mp3", &src, "mp3").audio_only("mp3");
    f.abr = jnum(&d, &["bitrate"]).filter(|b| *b > 0.0);
    f.tbr = f.abr;
    let thumbnails = ["thumbnail", "image"]
        .iter()
        .filter_map(|k| jstr(&d, &[k]))
        .map(|url| Thumbnail { url, ..Default::default() })
        .collect();
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(&d, &["name"]).unwrap_or(id),
        extractor: "ReverbNation".into(),
        webpage_url: url.to_string(),
        uploader: jstr(&d, &["artist", "name"]),
        uploader_id: d["artist"]["id"].as_u64().map(|i| i.to_string()),
        duration: jnum(&d, &["duration"]),
        thumbnail: jstr(&d, &["image"]),
        thumbnails,
        formats: vec![f],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::song_id;

    #[test]
    fn links() {
        assert_eq!(song_id("http://www.reverbnation.com/alkilados/song/16965047-mona-lisa").as_deref(), Some("16965047"));
        assert_eq!(song_id("https://www.reverbnation.com/artist/song/123"), Some("123".into()));
        assert_eq!(song_id("https://www.reverbnation.com/alkilados"), None);
        assert_eq!(song_id("https://www.reverbnation.com/song/123"), None);
    }
}
