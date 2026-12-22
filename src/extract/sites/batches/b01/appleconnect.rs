//! Apple Music Connect posts (`music.apple.com/<country>/post/<id>`): artist-uploaded videos, read from Apple's
//! catalog API (`uploaded-videos`) with the anonymous web-player token the page's own script carries, as yt-dlp's
//! AppleConnect extractor.

use crate::extract::util::{date_from_iso, host, jnum, jstr, meta, path_parts, unix_from_iso, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;
use std::sync::OnceLock;

/// base64url of `{"typ":"JWT","alg":"ES256","kid":"WebPlayKid"}`, the header of the web player's token.
const JWT_HEADER: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJFUzI1NiIsImtpZCI6IldlYlBsYXlLaWQifQ";

fn post_id(url: &str) -> Option<String> {
    if host(url) != "music.apple.com" {
        return None;
    }
    let p = path_parts(url);
    match p.as_slice() {
        [_country, post, id, ..] if post == "post" && !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) => Some(id.clone()),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    post_id(url).is_some()
}

/// (format id, height) in quality order, low to high.
const QUALITIES: [(&str, Option<u32>); 6] = [
    ("provisionalUploadVideo", None),
    ("sdVideo", Some(480)),
    ("sdVideoWithPlusAudio", Some(480)),
    ("sd480pVideo", Some(480)),
    ("720pHdVideo", Some(720)),
    ("1080pHdVideo", Some(1080)),
];

fn find_token(js: &str) -> Option<String> {
    let re = Regex::new(&format!(r#"["']({JWT_HEADER}(?:\.[\w-]+){{2}})["']"#)).ok()?;
    re.captures(js).map(|c| c[1].to_string())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = post_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await?;
    static ASSET: OnceLock<Regex> = OnceLock::new();
    let asset = ASSET.get_or_init(|| Regex::new(r#"<script [^>]*\bsrc="(/assets/index~[\w-]+\.js)""#).unwrap());
    let js_path = asset.captures(&html).map(|c| c[1].to_string()).ok_or_else(|| ExtractError::parse("Apple Music page without its player script"))?;
    let (_, js) = http.get_text(&url_join("https://music.apple.com/", &js_path), &[]).await?;
    let token = find_token(&js).ok_or_else(|| ExtractError::parse("Apple Music player script without its token"))?;
    let auth = format!("Bearer {token}");
    let d = http
        .get_json(
            &format!("https://amp-api.music.apple.com/v1/catalog/us/uploaded-videos?ids={id}&l=en-US"),
            &[("Authorization", &auth), ("Origin", "https://music.apple.com")],
        )
        .await?;
    let a = d["data"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|x| x.get("attributes").filter(|a| a.is_object()))
        .ok_or_else(|| ExtractError::unavailable("Apple Music: post not found"))?;
    let mut formats = Vec::new();
    for (k, v) in a["assetTokens"].as_object().into_iter().flatten() {
        let Some(u) = v.as_str().filter(|u| u.starts_with("http")) else { continue };
        let rank = QUALITIES.iter().position(|(q, _)| q == k);
        let mut f = Format::http(k, u, "mp4");
        f.height = rank.and_then(|i| QUALITIES[i].1);
        f.preference = Some(rank.map(|i| i as i32).unwrap_or(-1));
        formats.push(f);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Apple Music: this post has no video"));
    }
    let date = jstr(a, &["uploadDate"]);
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(a, &["name"]).unwrap_or_else(|| format!("Apple Music post {id}")),
        extractor: "apple:music:connect".into(),
        webpage_url: jstr(a, &["postUrl"]).filter(|u| u.starts_with("http")).unwrap_or_else(|| url.to_string()),
        uploader: jstr(a, &["artistName"]).or_else(|| jstr(a, &["uploadingArtistName"])),
        duration: jnum(a, &["durationInMilliseconds"]).map(|ms| ms / 1000.0),
        upload_date: date.as_deref().and_then(date_from_iso),
        timestamp: date.as_deref().and_then(unix_from_iso),
        thumbnail: meta(&html, &["og:image", "og:image:secure_url", "twitter:image"]),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_token() {
        assert_eq!(post_id("https://music.apple.com/us/post/1018290019").as_deref(), Some("1018290019"));
        assert_eq!(post_id("https://music.apple.com/us/album/x/1018290019"), None);
        let js = format!(r#"x="{JWT_HEADER}.eyJpc3MiOiJBTVBXZWJQbGF5In0.sig-_1",y"#);
        assert_eq!(find_token(&js), Some(format!("{JWT_HEADER}.eyJpc3MiOiJBTVBXZWJQbGF5In0.sig-_1")));
        assert_eq!(find_token(r#""eyJhbGciOiJIUzI1NiJ9.a.b""#), None);
    }
}
