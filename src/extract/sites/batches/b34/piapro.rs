//! piapro (`piapro.jp/t/<id>`, `piapro.jp/content/<id>`): a creator's audio post (the page's audition MP3) with its
//! title, creator, description, date, length and size. Posts that aren't audio (illustrations, lyrics) are refused,
//! as yt-dlp does.

use super::common::{clean_html, element_by_class, media, rx, search, unified_timestamp};
use crate::extract::util::{date_from_unix, meta, parse_duration};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};

fn post_id(url: &str) -> Option<String> {
    search(url, &[r"^https?://piapro\.jp/(?:t|content)/([\w-]+)/?(?:[?#]|$)"])
}

pub fn matches(url: &str) -> bool {
    post_id(url).is_some()
}

/// `5.8MB`, `512KB`, `1,234 B` as bytes.
fn parse_filesize(s: &str) -> Option<u64> {
    let s = s.replace(',', "");
    let re = rx(r"(?i)([\d.]+)\s*([KMGT]?)i?B");
    let c = re.captures(&s)?;
    let n: f64 = c[1].parse().ok()?;
    let mul = match c[2].to_ascii_uppercase().as_str() {
        "K" => 1e3,
        "M" => 1e6,
        "G" => 1e9,
        "T" => 1e12,
        _ => 1.0,
    };
    Some((n * mul) as u64)
}

fn info(page: &str, name: &str) -> Option<String> {
    search(page, &[&format!(r"{name}[：:]\s*([\d\s,:/.A-Za-z]+?)\s*</p>")])
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = post_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await?;
    let category = search(&page, &[r#"categoryId=(.+?)">"#]).ok_or_else(|| ExtractError::parse("piapro: no category id on the page"))?;
    if !matches!(category.as_str(), "1" | "2" | "21" | "22" | "23" | "24" | "25") {
        return Err(ExtractError::unavailable("piapro: this post does not contain audio"));
    }
    let file = search(&page, &[r#""url":\s*"(.*?)""#]).ok_or_else(|| ExtractError::unavailable("piapro: no audio link on the page"))?;
    let title = element_by_class(&page, "contents_title").map(|t| clean_html(&t)).filter(|t| !t.is_empty()).unwrap_or_else(|| id.clone());
    let mut m = media("Piapro", &id, &title, url);
    let mut f = Format::http("mp3", &file, &crate::extract::util::url_ext(&file).unwrap_or_else(|| "mp3".into())).audio_only("mp3");
    f.filesize_approx = info(&page, "サイズ").and_then(|s| parse_filesize(&s));
    m.formats = vec![f];
    m.description = element_by_class(&page, "contents_description").map(|t| clean_html(&t)).filter(|t| !t.is_empty());
    m.uploader = element_by_class(&page, "contents_creator_txt").map(|t| clean_html(&t));
    m.uploader_id = element_by_class(&page, "contents_creator").and_then(|c| search(&c, &[r#"<a\s+href="/([^"]+)""#]));
    m.timestamp = info(&page, "投稿日").and_then(|s| unified_timestamp(&s));
    m.upload_date = m.timestamp.map(date_from_unix);
    m.duration = info(&page, "長さ").and_then(|s| parse_duration(&s));
    m.thumbnail = meta(&page, &["og:image"]);
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_fields() {
        assert_eq!(post_id("https://piapro.jp/t/NXYR").as_deref(), Some("NXYR"));
        assert_eq!(post_id("https://piapro.jp/t/-SO-").as_deref(), Some("-SO-"));
        assert_eq!(post_id("https://piapro.jp/content/hcw0z3a169wtemz6").as_deref(), Some("hcw0z3a169wtemz6"));
        assert!(post_id("https://piapro.jp/wowaka").is_none());
        let p = "<p>投稿日：2009/09/01 06:11:15</p><p>長さ：03:09</p><p>サイズ：5.8MB</p>";
        assert_eq!(info(p, "投稿日").as_deref(), Some("2009/09/01 06:11:15"));
        assert_eq!(info(p, "長さ").and_then(|s| parse_duration(&s)), Some(189.0));
        assert_eq!(info(p, "サイズ").and_then(|s| parse_filesize(&s)), Some(5_800_000));
    }
}
