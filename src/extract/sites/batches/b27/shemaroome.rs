//! ShemarooMe (`shemaroome.com/{movies,shows}/<slug>[/<episode>]`): the page's hidden fields name the catalog item;
//! the site's play-list call answers the stream link AES-CBC encrypted with a key it sends along (the web player
//! decrypts it the same way) and a `stream_key` header the CDN wants. Premium (SVOD) titles need an account.

use super::common::cap;
use crate::extract::util::{base64_decode, jstr, meta};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle};

fn video_id(url: &str) -> Option<String> {
    cap(r"^https?://(?:www\.)?shemaroome\.com/(?:movies|shows)/([^?#]+)", url, "").map(|s| s.trim_end_matches('/').replace('/', "_"))
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// The play link, AES-CBC (zero IV, PKCS#7) under `key`, both base64.
fn decrypt_url(data: &str, key: &str) -> Option<String> {
    use aes::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyIvInit};
    let data = base64_decode(data)?;
    let key = base64_decode(key)?;
    let iv = [0u8; 16];
    let plain = match key.len() {
        16 => cbc::Decryptor::<aes::Aes128>::new_from_slices(&key, &iv).ok()?.decrypt_padded_vec_mut::<Pkcs7>(&data).ok()?,
        24 => cbc::Decryptor::<aes::Aes192>::new_from_slices(&key, &iv).ok()?.decrypt_padded_vec_mut::<Pkcs7>(&data).ok()?,
        32 => cbc::Decryptor::<aes::Aes256>::new_from_slices(&key, &iv).ok()?.decrypt_padded_vec_mut::<Pkcs7>(&data).ok()?,
        _ => return None,
    };
    String::from_utf8(plain).ok()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, html) = http.get_text(url, &[]).await?;
    if final_url.ends_with("/404") {
        return Err(ExtractError::unavailable("ShemarooMe: this title does not exist"));
    }
    let hidden = |name: &str| cap(&format!(r#"id="{name}" value="([^"]+)"#), &html, "");
    let (Some(title), Some(def), Some(catalog), Some(category), Some(content)) =
        (hidden("ma_title"), hidden("content_definition"), hidden("catalog_id"), hidden("item_category"), hidden("content_id"))
    else {
        return Err(ExtractError::unavailable("ShemarooMe: this page has no video"));
    };
    let body = http
        .post_form(
            "https://www.shemaroome.com/users/user_all_lists",
            &[("catalog_id", &catalog), ("content_id", &content), ("category", &category), ("content_def", &def)],
            &[("X-Requested-With", "XMLHttpRequest")],
        )
        .await?;
    let v: serde_json::Value = serde_json::from_str(&body).map_err(|_| ExtractError::parse("ShemarooMe: the play answer is not JSON"))?;
    if v["status"].as_bool() != Some(true) {
        return Err(ExtractError::login("ShemarooMe: premium videos need a subscribed account (--cookies)"));
    }
    let (Some(enc), Some(key)) = (jstr(&v, &["new_play_url"]), jstr(&v, &["key"])) else {
        return Err(ExtractError::parse("ShemarooMe: the play answer has no link"));
    };
    let m3u8 = decrypt_url(&enc, &key).ok_or_else(|| ExtractError::parse("ShemarooMe: could not decrypt the play link"))?;
    let mut f = Format::hls("hls", m3u8.trim());
    if let Some(sk) = jstr(&v, &["stream_key"]) {
        f = f.header("stream_key", &sk);
    }
    let mut subtitles = std::collections::BTreeMap::new();
    if let Some(s) = jstr(&v, &["subtitle"]).filter(|s| !s.is_empty()) {
        let u = crate::extract::util::abs_url(&s);
        let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| "vtt".into());
        subtitles.insert("EN".to_string(), vec![Subtitle { url: u, ext, name: None }]);
    }
    let date = cap(r#"itemprop="uploadDate">\s*([\d-]+)"#, &html, "").or_else(|| cap(r#"id="release_date" value="([\d-]+)"#, &html, ""));
    Ok(Extracted::Video(Media {
        id,
        title: crate::extract::util::html_unescape(&title),
        extractor: "ShemarooMe".into(),
        webpage_url: url.to_string(),
        thumbnail: meta(&html, &["og:image"]),
        description: cap(r"(?s)>Synopsis(</.+?)</", &html, "").map(|d| crate::extract::util::html_unescape(crate::extract::util::regex_cached(r"<[^>]+>").map(|r| r.replace_all(&d, "").trim().to_string()).unwrap_or(d).as_str())).filter(|d| !d.is_empty()),
        upload_date: date.map(|d| d.replace('-', "")).filter(|d| d.len() == 8),
        formats: vec![f],
        subtitles,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_decrypt() {
        assert_eq!(video_id("https://www.shemaroome.com/movies/dil-hai-tumhaara").as_deref(), Some("dil-hai-tumhaara"));
        assert_eq!(video_id("https://www.shemaroome.com/shows/jurm-aur-jazbaat/laalach").as_deref(), Some("jurm-aur-jazbaat_laalach"));
        assert!(!matches("https://www.shemaroome.com/"));
        use aes::cipher::{block_padding::Pkcs7, BlockEncryptMut, KeyIvInit};
        let key = [7u8; 32];
        let ct = cbc::Encryptor::<aes::Aes256>::new_from_slices(&key, &[0u8; 16]).unwrap().encrypt_padded_vec_mut::<Pkcs7>(b"https://x/y.m3u8");
        let b64 = |d: &[u8]| crate::extract::ws::b64(d);
        assert_eq!(decrypt_url(&b64(&ct), &b64(&key)).as_deref(), Some("https://x/y.m3u8"));
    }
}
