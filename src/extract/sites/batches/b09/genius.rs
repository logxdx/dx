//! Genius: video pages and articles (`genius.com/videos/<slug>`, `genius.com/a/<slug>`), whose Brightcove video is
//! handed to dx's Brightcove extractor, and song pages (`genius.com/<artist-song>-lyrics`), which list the YouTube
//! (and other) videos attached to the song.

use super::common::str_or_num;
use crate::extract::util::{host, json_at, jstr, meta, path_parts, smuggle_referer};
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};
use serde_json::Value;

const ACCOUNT: &str = "4863540648001";
const PLAYER: &str = "S1ZcmcOC1x";

enum Kind {
    Video { article: bool },
    Lyrics(String),
}

fn kind(url: &str) -> Option<Kind> {
    if host(url) != "genius.com" {
        return None;
    }
    let p = path_parts(url);
    match p.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["videos", _, ..] => Some(Kind::Video { article: false }),
        ["a", _, ..] => Some(Kind::Video { article: true }),
        [slug] if slug.len() > "-lyrics".len() && slug.ends_with("-lyrics") => Some(Kind::Lyrics(slug.trim_end_matches("-lyrics").to_string())),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The Brightcove video id in the page's `page_data`: an article's media, or the video's provider id / DFP key.
fn brightcove_id(pd: &Value) -> Option<String> {
    let from_video = |v: &Value| -> Option<String> {
        v.get("provider_id").and_then(str_or_num).or_else(|| {
            v["dfp_kv"]
                .as_array()?
                .iter()
                .find(|kv| jstr(kv, &["name"]).as_deref() == Some("brightcove_video_id"))
                .and_then(|kv| kv["values"].as_array()?.iter().find_map(str_or_num))
        })
    };
    pd["article"]["media"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(from_video)
        .or_else(|| from_video(&pd["video"]))
}

/// The page's `APP_CONFIG` (a `JSON.parse('...')` string, or a plain object on older pages).
fn app_config(html: &str) -> Value {
    let Some(i) = html.find("APP_CONFIG") else { return Value::Null };
    let rest = &html[i..];
    json_parse_arg(html, "APP_CONFIG")
        .or_else(|| rest.find('=').and_then(|eq| json_at(rest, eq + 1)))
        .unwrap_or(Value::Null)
}

/// The page's `window.__PRELOADED_STATE__ = JSON.parse('...')`.
fn preloaded_state(html: &str) -> Option<Value> {
    json_parse_arg(html, "window.__PRELOADED_STATE__")
}

/// The JSON in the `JSON.parse('...')` right after `marker`, its single-quoted string unescaped the way JavaScript would.
fn json_parse_arg(html: &str, marker: &str) -> Option<Value> {
    let i = html.find(marker)?;
    let rest = &html[i..];
    let open = rest.find("JSON.parse('")?;
    if rest[..open].contains(';') {
        return None;
    }
    let s = &rest[open + "JSON.parse('".len()..];
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => break,
            '\\' => match chars.next()? {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'x' => {
                    let h: String = chars.by_ref().take(2).collect();
                    out.push(char::from_u32(u32::from_str_radix(&h, 16).ok()?)?);
                }
                'u' => {
                    let h: String = chars.by_ref().take(4).collect();
                    out.push(char::from_u32(u32::from_str_radix(&h, 16).ok()?).unwrap_or('\u{fffd}'));
                }
                other => out.push(other),
            },
            c => out.push(c),
        }
    }
    serde_json::from_str(&out).ok()
}

fn tracking(song: &Value, key: &str) -> Option<String> {
    song["songPage"]["trackingData"].as_array()?.iter().find(|x| jstr(x, &["key"]).as_deref() == Some(key)).and_then(|x| x.get("value").and_then(str_or_num))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let k = kind(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page_url, html) = http.get_text(url, &[]).await?;
    match k {
        Kind::Video { article } => {
            let pd: Value = meta(&html, &["page_data"]).and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
            let Some(id) = brightcove_id(&pd) else {
                return Err(if article {
                    ExtractError::unavailable("Genius: this article has no video")
                } else {
                    ExtractError::parse("Genius: no Brightcove video id in the page")
                });
            };
            let cfg = app_config(&html);
            let account = jstr(&cfg, &["brightcove_account_id"]).unwrap_or(ACCOUNT.into());
            let player = ["brightcove_standard_web_player_id", "brightcove_standard_no_autoplay_web_player_id", "brightcove_modal_web_player_id", "brightcove_song_story_web_player_id"]
                .iter()
                .find_map(|k| jstr(&cfg, &[k]))
                .unwrap_or(PLAYER.into());
            let bc = format!("https://players.brightcove.net/{account}/{player}_default/index.html?videoId={id}");
            Ok(Extracted::Url { url: smuggle_referer(&bc, &page_url) })
        }
        Kind::Lyrics(slug) => {
            let state = preloaded_state(&html).ok_or_else(|| ExtractError::parse("Genius: no song data in the page"))?;
            let song_id = state["songPage"].get("song").and_then(str_or_num).ok_or_else(|| ExtractError::parse("Genius: song id not found"))?;
            let title = tracking(&state, "Title").unwrap_or("untitled".into());
            let entries: Vec<Entry> = state["entities"]["songs"][&song_id]["media"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|m| matches!(jstr(m, &["type"]).as_deref(), Some("video" | "audio")))
                .filter(|m| jstr(m, &["provider"]).as_deref() != Some("spotify"))
                .filter_map(|m| jstr(m, &["url"]))
                .map(|url| Entry { url, ..Default::default() })
                .collect();
            if entries.is_empty() {
                return Err(ExtractError::unavailable(format!("Genius: no videos for {slug}")));
            }
            Ok(Extracted::Playlist(Playlist {
                id: song_id,
                title,
                extractor: "GeniusLyrics".into(),
                webpage_url: page_url,
                uploader: tracking(&state, "Primary Artist"),
                entries,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_data() {
        assert!(matches("https://genius.com/videos/Vince-staples-breaks-down-the-meaning-of-when-sparks-fly"));
        assert!(matches("https://genius.com/a/cordae-anderson-paak-break-down-the-meaning-of-two-tens"));
        assert!(matches!(kind("https://genius.com/Lil-baby-heyy-lyrics"), Some(Kind::Lyrics(s)) if s == "Lil-baby-heyy"));
        assert!(!matches("https://genius.com/artists/Lil-baby"));
        assert!(!matches("https://genius.com/-lyrics"));
        let pd = serde_json::json!({"video": {"provider": "brightcove", "provider_id": "6313303597112"}});
        assert_eq!(brightcove_id(&pd).as_deref(), Some("6313303597112"));
        let pd = serde_json::json!({"article": {"media": [{"dfp_kv": [{"name": "brightcove_video_id", "values": ["6321509903112"]}]}]}});
        assert_eq!(brightcove_id(&pd).as_deref(), Some("6321509903112"));
        let cfg = app_config(r#"var APP_CONFIG = JSON.parse('{\"brightcove_account_id\":\"4863540648001\",\"brightcove_modal_web_player_id\":\"S1LI5bh0\",\"x\":\"it\'s\"}');"#);
        assert_eq!(jstr(&cfg, &["brightcove_modal_web_player_id"]).as_deref(), Some("S1LI5bh0"));
        let st = preloaded_state(r#"window.__PRELOADED_STATE__ = JSON.parse('{\"songPage\":{\"song\":36239,\"trackingData\":[{\"key\":\"Title\",\"value\":\"Two Dope Boyz\"}]},\"entities\":{\"songs\":{\"36239\":{\"media\":[{\"type\":\"video\",\"provider\":\"youtube\",\"url\":\"http://www.youtube.com/watch?v=x\"},{\"type\":\"audio\",\"provider\":\"spotify\",\"url\":\"s\"}]}}},\"q\":\"it\'s \\u0026\"}');"#).unwrap();
        assert_eq!(st["songPage"]["song"], 36239);
        assert_eq!(tracking(&st, "Title").as_deref(), Some("Two Dope Boyz"));
        assert_eq!(st["q"], "it's &");
    }
}
