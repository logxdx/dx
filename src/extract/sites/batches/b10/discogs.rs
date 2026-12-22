//! Discogs releases and masters (`discogs.com/release/<id>-<slug>`, `/master/<id>-<slug>`): the API lists the
//! release's videos, which are YouTube links handed to dx's YouTube extractor (yt-dlp's DiscogsReleasePlaylistIE).

use super::common::youtube_watch;
use crate::extract::util::{host, jstr, path_parts};
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};

pub fn matches(url: &str) -> bool {
    target(url).is_some()
}

/// (`release` | `master`, numeric id).
fn target(url: &str) -> Option<(String, String)> {
    if host(url) != "discogs.com" {
        return None;
    }
    let p = path_parts(url);
    // A localized site puts the language first (`/de/release/...`).
    let p: &[String] = if p.first().is_some_and(|s| s.len() == 2) { &p[1..] } else { &p };
    match p {
        [kind, slug, ..] if kind == "release" || kind == "master" => {
            let id: String = slug.chars().take_while(char::is_ascii_digit).collect();
            let rest = &slug[id.len()..];
            (!id.is_empty() && (rest.is_empty() || rest.starts_with('-'))).then(|| (kind.clone(), id))
        }
        _ => None,
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (kind, id) = target(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let display = format!("{kind}{id}");
    let d = http.get_json(&format!("https://api.discogs.com/{kind}s/{id}"), &[]).await.map_err(|e| match e.code {
        "HTTP_FORBIDDEN" => ExtractError::login("Discogs: the API refused an anonymous request from this network (try --proxy)"),
        "NOT_FOUND" => ExtractError::unavailable(format!("Discogs: no {kind} {id}")),
        _ => e,
    })?;
    let entries: Vec<Entry> = d["videos"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| {
            Some(Entry { url: youtube_watch(&jstr(v, &["uri"])?)?, title: jstr(v, &["title"]), ..Default::default() })
        })
        .collect();
    Ok(Extracted::Playlist(Playlist {
        id: display.clone(),
        title: jstr(&d, &["title"]).unwrap_or(display),
        extractor: "DiscogsReleasePlaylist".into(),
        webpage_url: jstr(&d, &["uri"]).unwrap_or_else(|| url.to_string()),
        uploader: jstr(&d, &["artists_sort"]).or_else(|| jstr(&d, &["artists", "0", "name"])),
        entries,
    }))
}

#[cfg(test)]
mod tests {
    use super::target;

    #[test]
    fn links() {
        assert_eq!(target("https://www.discogs.com/release/1-The-Persuader-Stockholm"), Some(("release".into(), "1".into())));
        assert_eq!(target("https://www.discogs.com/master/113-Vince-Watson-Moments-In-Time"), Some(("master".into(), "113".into())));
        assert_eq!(target("https://www.discogs.com/de/release/249504"), Some(("release".into(), "249504".into())));
        assert_eq!(target("https://www.discogs.com/artist/1-The-Persuader"), None);
    }
}
