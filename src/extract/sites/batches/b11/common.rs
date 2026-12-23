//! Helpers shared by this batch's sites: the ARD player configs that the ARD stations' sites (NDR, MDR, N-JOY)
//! embed in their pages, Next.js page data, regex lookups, picking one item of a page that holds several
//! (`#dx-item=<id>`), and HS256 JWTs (VRT's web player signs its player info with one).

use crate::extract::sites::ard;
use crate::extract::util::{enc, html_unescape};
use crate::extract::{Entry, Extracted, Media, Playlist};
use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};

/// The first capture group of the first pattern in `pats` that matches `text`.
pub fn search(text: &str, pats: &[&str]) -> Option<String> {
    pats.iter().find_map(|p| Regex::new(p).ok()?.captures(text).and_then(|c| c.get(1)).map(|m| m.as_str().to_string()))
}

/// The `__NEXT_DATA__` JSON of a Next.js page.
pub fn next_data(html: &str) -> Option<Value> {
    let body = search(html, &[r#"(?s)<script[^>]+id=["']__NEXT_DATA__["'][^>]*>(.*?)</script>"#])?;
    serde_json::from_str(body.trim()).ok()
}

const ITEM: &str = "#dx-item=";

/// `page` with the id of one of its items, for a playlist entry that a second call extracts alone.
pub fn item_link(page: &str, id: &str) -> String {
    format!("{}{ITEM}{}", page.split('#').next().unwrap_or(page), enc(id))
}

/// The page without an item id, and the item id when there is one.
pub fn split_item(url: &str) -> (String, Option<String>) {
    match url.split_once(ITEM) {
        Some((base, id)) => {
            let id = url::form_urlencoded::parse(format!("i={id}").as_bytes()).next().map(|(_, v)| v.into_owned());
            (base.to_string(), id.filter(|i| !i.is_empty()))
        }
        None => (url.split('#').next().unwrap_or(url).to_string(), None),
    }
}

/// Every ARD player of a page: its media collection and whether it is the page's main (hero) player.
fn ard_players(html: &str) -> Vec<(Value, bool)> {
    let re = Regex::new(r#"(?s)<div[^>]+data-component="ardpl"[^>]*>"#).unwrap();
    let attr = Regex::new(r#"data-config="([^"]+)""#).unwrap();
    re.find_iter(html)
        .filter_map(|m| {
            let c = attr.captures(m.as_str())?;
            let cfg = serde_json::from_str::<Value>(&html_unescape(&c[1])).ok()?;
            let mc = cfg["mc"].clone();
            let before = &html[m.start().saturating_sub(400)..m.start()];
            let hero = before.rfind("herocontainer").is_some_and(|i| !before[i..].contains("</div>"));
            mc["streams"].is_array().then_some((mc, hero))
        })
        .collect()
}

/// The ARD players of a page as one video (the item picked with `#dx-item=<n>`, or the only/first player when the
/// page's main player comes first), else a playlist of them.
pub fn ard_players_result(html: &str, url: &str, page_id: &str, extractor: &str, page_title: Option<String>) -> Option<Extracted> {
    let (page, item) = split_item(url);
    let players = ard_players(html);
    // A page built around one player (a video or audio page) gives that one; the others are related clips.
    if item.is_none() {
        if let Some((mc, _)) = players.iter().find(|(_, hero)| *hero) {
            if let Some(m) = ard::media_from_collection(mc, page_id, extractor, &page) {
                return Some(Extracted::Video(m));
            }
        }
    }
    let mcs: Vec<Value> = players.into_iter().map(|(mc, _)| mc).collect();
    let media = |i: usize| -> Option<Media> {
        let id = if i == 0 { page_id.to_string() } else { format!("{page_id}-{}", i + 1) };
        ard::media_from_collection(&mcs[i], &id, extractor, &page)
    };
    if let Some(n) = item.and_then(|i| i.parse::<usize>().ok()) {
        return media(n.checked_sub(1)?).map(Extracted::Video);
    }
    if mcs.len() == 1 {
        return media(0).map(Extracted::Video);
    }
    let entries: Vec<Entry> = (0..mcs.len())
        .filter(|&i| !ard::formats_from(&mcs[i]).is_empty())
        .map(|i| Entry {
            url: item_link(&page, &(i + 1).to_string()),
            id: Some(format!("{page_id}-{}", i + 1)),
            title: crate::extract::util::jstr(&mcs[i], &["meta", "title"]),
            duration: crate::extract::util::jnum(&mcs[i], &["meta", "durationSeconds"]),
            ..Default::default()
        })
        .collect();
    if entries.is_empty() {
        return None;
    }
    Some(Extracted::Playlist(Playlist {
        id: page_id.to_string(),
        title: page_title.unwrap_or_else(|| page_id.to_string()),
        extractor: extractor.into(),
        webpage_url: page,
        entries,
        ..Default::default()
    }))
}

pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    inner.update(k.iter().map(|b| b ^ 0x36).collect::<Vec<u8>>());
    inner.update(msg);
    let mut outer = Sha256::new();
    outer.update(k.iter().map(|b| b ^ 0x5c).collect::<Vec<u8>>());
    outer.update(inner.finalize());
    outer.finalize().into()
}

/// Unpadded URL-safe base64.
pub fn b64url(data: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(data.len() * 4 / 3 + 3);
    for chunk in data.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |acc, (i, b)| acc | (*b as u32) << (16 - 8 * i));
        let chars = chunk.len() + 1;
        for i in 0..chars {
            out.push(A[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    out
}

/// A JWT signed with HS256; `header_extra` adds fields such as `kid` to the header.
pub fn jwt_hs256(payload: &Value, key: &[u8], header_extra: &[(&str, &str)]) -> String {
    let mut header = serde_json::Map::new();
    header.insert("alg".into(), "HS256".into());
    header.insert("typ".into(), "JWT".into());
    for (k, v) in header_extra {
        header.insert((*k).into(), (*v).into());
    }
    let signing = format!("{}.{}", b64url(Value::Object(header).to_string().as_bytes()), b64url(payload.to_string().as_bytes()));
    let sig = hmac_sha256(key, signing.as_bytes());
    format!("{signing}.{}", b64url(&sig))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_jwt_and_items() {
        // RFC 4231 test case 2.
        let h = hmac_sha256(b"Jefe", b"what do ya want for nothing?");
        let hex: String = h.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
        assert_eq!(b64url(b"f"), "Zg");
        assert_eq!(b64url(b"foob"), "Zm9vYg");
        assert_eq!(b64url(&[0xfb, 0xff]), "-_8");
        let jwt = jwt_hs256(&serde_json::json!({"a": 1}), b"k", &[("kid", "x")]);
        assert_eq!(jwt.split('.').count(), 3);
        assert!(jwt.starts_with("eyJhbGciOiJIUzI1NiIsImtpZCI6IngiLCJ0eXAiOiJKV1QifQ."));
        let l = item_link("https://a/b#c", "2");
        assert_eq!(split_item(&l), ("https://a/b".into(), Some("2".into())));
        let html = r#"<div class="ardplayer-stage" data-component="ardpl" data-type="video" data-config="{&quot;mc&quot;:{&quot;streams&quot;:[{&quot;kind&quot;:&quot;main&quot;,&quot;media&quot;:[{&quot;url&quot;:&quot;https://x/a.hd.mp4&quot;,&quot;mimeType&quot;:&quot;video/mp4&quot;,&quot;maxHResolutionPx&quot;:1280}]}],&quot;meta&quot;:{&quot;title&quot;:&quot;T&quot;}}}"></div>"#;
        assert_eq!(ard_players(html).len(), 1);
        match ard_players_result(html, "https://x/p.html", "p", "ndr", None) {
            Some(Extracted::Video(m)) => assert_eq!((m.title.as_str(), m.formats.len()), ("T", 1)),
            _ => panic!("expected a video"),
        }
    }
}
