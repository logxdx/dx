//! Mega public file links (`mega.nz/file/<handle>#<key>`, the older `mega.nz/#!<handle>!<key>`) and folder links
//! (`mega.nz/folder/<handle>#<key>`, with `/file/<node>` or `/folder/<node>` after the key). Mega stores files
//! encrypted end to end; the sharer puts the key in the link's fragment. The API (`a: "g"`) gives the encrypted
//! file's address, its size and its encrypted attributes (the name); a folder's listing (`a: "f"`) gives each node's
//! key wrapped in the folder key. The file is downloaded as Mega serves it and decrypted afterwards (AES-128-CTR, see
//! `Cipher`), the way Mega's own web client does it in the browser. A folder is a playlist of its files.

use super::filehost;
use crate::extract::util::{base64_decode, host};
use crate::extract::{Cipher, Entry, ExtractError, Extracted, Http, Playlist, Result};
use serde_json::{json, Value};

const API: &str = "https://g.api.mega.co.nz/cs";

pub fn matches(url: &str) -> bool {
    link(url).is_some() || folder_link(url).is_some()
}

/// (file handle, key) from a file link.
fn link(url: &str) -> Option<(String, String)> {
    let h = host(url);
    if !(h == "mega.nz" || h == "mega.co.nz") {
        return None;
    }
    let after = url.split_once("://")?.1;
    let path_and_frag = &after[after.find('/')?..];
    let ok = |s: &str, n: std::ops::RangeInclusive<usize>| n.contains(&s.len()) && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    let (handle, key) = if let Some(rest) = path_and_frag.strip_prefix("/file/") {
        let (h, k) = rest.split_once('#')?;
        (h.split(['/', '?']).next()?.to_string(), k.split(['/', '?', '#']).next()?.to_string())
    } else if let Some(rest) = path_and_frag.strip_prefix("/#!") {
        let (h, k) = rest.split_once('!')?;
        (h.to_string(), k.split(['/', '?', '#', '!']).next()?.to_string())
    } else {
        return None;
    };
    (ok(&handle, 8..=8) && ok(&key, 43..=44)).then_some((handle, key))
}

/// Mega's URL-safe base64, no padding (Mega sometimes puts a `,` in).
fn b64(s: &str) -> Option<Vec<u8>> {
    base64_decode(&s.replace(',', ""))
}

/// The file key in a link is 32 bytes: the AES key is its two halves XORed; bytes 16..24 start the CTR counter.
fn cipher_of(key: &[u8]) -> Option<Cipher> {
    if key.len() != 32 {
        return None;
    }
    let mut k = [0u8; 16];
    for i in 0..16 {
        k[i] = key[i] ^ key[i + 16];
    }
    let mut iv = [0u8; 16];
    iv[..8].copy_from_slice(&key[16..24]);
    Some(Cipher { key: k, iv })
}

/// The file's attributes (`{"n": name}`), AES-128-CBC with a zero IV, as `MEGA{...}` padded with zeros.
fn attributes(at: &str, aes_key: &[u8; 16]) -> Option<Value> {
    use aes::cipher::{block_padding::NoPadding, BlockDecryptMut, KeyIvInit};
    let mut data = b64(at)?;
    if data.is_empty() || data.len() % 16 != 0 {
        return None;
    }
    let dec = cbc::Decryptor::<aes::Aes128>::new(aes_key.into(), &[0u8; 16].into());
    let plain = dec.decrypt_padded_mut::<NoPadding>(&mut data).ok()?;
    let text = std::str::from_utf8(plain).ok()?.trim_end_matches('\0');
    serde_json::from_str(text.strip_prefix("MEGA")?).ok()
}

fn api_error(code: i64) -> ExtractError {
    match code {
        -9 => ExtractError::new("NOT_FOUND", "Mega: this file was deleted, or the link is wrong"),
        -11 => ExtractError::login("Mega: access to this file is denied"),
        -16 => ExtractError::unavailable("Mega: this file is no longer available (taken down)"),
        -17 | -4 => ExtractError::new("RATE_LIMITED", "Mega: transfer quota exceeded; try later"),
        -18 => ExtractError::unavailable("Mega: temporarily unavailable; try later"),
        c => ExtractError::parse(format!("Mega API error {c}")),
    }
}

/// A folder link: (folder handle, folder key, and the file or subfolder it points into).
#[derive(Debug, PartialEq)]
struct FolderLink {
    handle: String,
    key: String,
    file: Option<String>,
    folder: Option<String>,
}

/// `mega.nz/folder/<h>#<key>[/file/<node>|/folder/<node>]`, or the older `mega.nz/#F!<h>!<key>[!<node>]`.
fn folder_link(url: &str) -> Option<FolderLink> {
    let h = host(url);
    if !(h == "mega.nz" || h == "mega.co.nz") {
        return None;
    }
    let after = url.split_once("://")?.1;
    let rest = &after[after.find('/')?..];
    let ok = |s: &str| s.len() == 8 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    let (handle, frag) = if let Some(r) = rest.strip_prefix("/folder/") {
        let (hd, f) = r.split_once('#')?;
        (hd.split(['/', '?']).next()?.to_string(), f.to_string())
    } else if let Some(r) = rest.strip_prefix("/#F!") {
        let (hd, f) = r.split_once('!')?;
        // `<key>!<node>` in the old form.
        (hd.to_string(), f.replacen('!', "/folder/", 1))
    } else {
        return None;
    };
    let mut parts = frag.split('/');
    let key = parts.next()?.to_string();
    let (mut file, mut folder) = (None, None);
    while let (Some(kind), Some(node)) = (parts.next(), parts.next()) {
        match kind {
            "file" => file = Some(node.to_string()),
            "folder" => folder = Some(node.to_string()),
            _ => {}
        }
    }
    (ok(&handle) && key.len() == 22).then_some(FolderLink { handle, key, file, folder })
}

/// AES-128-ECB decryption, as Mega wraps node keys in the folder key.
fn ecb_decrypt(key: &[u8; 16], data: &mut [u8]) {
    use aes::cipher::{generic_array::GenericArray, BlockDecrypt, KeyInit};
    let a = aes::Aes128::new(GenericArray::from_slice(key));
    for block in data.chunks_exact_mut(16) {
        a.decrypt_block(GenericArray::from_mut_slice(block));
    }
}

/// One node of a shared folder, its key unwrapped.
struct Node {
    handle: String,
    parent: String,
    is_file: bool,
    name: Option<String>,
    size: Option<u64>,
    key: Vec<u8>,
}

fn nodes_of(listing: &Value, folder_key: &[u8; 16]) -> Vec<Node> {
    listing["f"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| {
            let t = n["t"].as_i64()?;
            if t != 0 && t != 1 {
                return None;
            }
            // `k` is `<handle>:<wrapped key>`, several joined by `/` (one per share the node is under): the one the
            // folder key unwraps is the one whose attributes then open.
            let at = n["a"].as_str().unwrap_or("");
            let (key, attrs) = n["k"].as_str()?.split('/').find_map(|entry| {
                let mut key = b64(entry.split_once(':')?.1)?;
                if key.is_empty() || key.len() % 16 != 0 {
                    return None;
                }
                ecb_decrypt(folder_key, &mut key);
                let attr_key: [u8; 16] = if t == 0 { cipher_of(&key)?.key } else { key.get(..16)?.try_into().ok()? };
                Some((key, attributes(at, &attr_key)?))
            })?;
            let name = attrs["n"].as_str().map(str::to_string);
            Some(Node {
                handle: n["h"].as_str()?.to_string(),
                parent: n["p"].as_str().unwrap_or("").to_string(),
                is_file: t == 0,
                name,
                size: n["s"].as_u64(),
                key,
            })
        })
        .collect()
}

async fn call(http: &Http, query: &str, body: Value) -> Result<Value> {
    let r = http.post_json(&format!("{API}?id=0{query}"), &json!([body]), &[]).await?;
    let d = match &r {
        Value::Array(a) => a.first().cloned().unwrap_or(Value::Null),
        v => v.clone(),
    };
    match d.as_i64() {
        Some(code) => Err(api_error(code)),
        None => Ok(d),
    }
}

async fn folder(http: &Http, url: &str, f: FolderLink) -> Result<Extracted> {
    let fkey: [u8; 16] = b64(&f.key).and_then(|k| k.try_into().ok()).ok_or_else(|| ExtractError::parse("Mega: bad folder key in the link"))?;
    let q = format!("&n={}", f.handle);
    let listing = call(http, &q, json!({"a": "f", "c": 1, "ca": 1, "r": 1})).await?;
    let nodes = nodes_of(&listing, &fkey);
    if let Some(fh) = &f.file {
        let n = nodes.iter().find(|n| &n.handle == fh && n.is_file).ok_or_else(|| ExtractError::new("NOT_FOUND", "Mega: no such file in this folder"))?;
        let cipher = cipher_of(&n.key).ok_or_else(|| ExtractError::parse("Mega: bad file key"))?;
        let d = call(http, &q, json!({"a": "g", "g": 1, "ssl": 2, "n": fh})).await?;
        let g = d["g"].as_str().ok_or_else(|| ExtractError::unavailable("Mega gave no download address for this file"))?;
        let page = format!("https://mega.nz/folder/{}#{}/file/{fh}", f.handle, f.key);
        let mut m = filehost::file_media("mega", fh, &page, g, n.name.clone(), d["s"].as_u64().or(n.size), None);
        m.cipher = Some(cipher);
        return Ok(Extracted::Video(m));
    }
    // The folder's own node is the one whose parent isn't in the listing (or the subfolder the link names).
    let handles: std::collections::HashSet<&str> = nodes.iter().map(|n| n.handle.as_str()).collect();
    let top = match &f.folder {
        Some(sub) => nodes.iter().find(|n| &n.handle == sub && !n.is_file),
        None => nodes.iter().find(|n| !n.is_file && !handles.contains(n.parent.as_str())),
    }
    .ok_or_else(|| ExtractError::new("NOT_FOUND", "Mega: this folder is empty or gone"))?;
    let by_handle: std::collections::HashMap<&str, &Node> = nodes.iter().map(|n| (n.handle.as_str(), n)).collect();
    // A file's path below the top folder, or None when it lies outside it.
    let path_of = |n: &Node| -> Option<String> {
        let mut parts = vec![n.name.clone().unwrap_or_else(|| n.handle.clone())];
        let mut p = n.parent.as_str();
        for _ in 0..64 {
            if p == top.handle {
                parts.reverse();
                return Some(parts.join("/"));
            }
            let up = by_handle.get(p)?;
            parts.push(up.name.clone().unwrap_or_else(|| up.handle.clone()));
            p = up.parent.as_str();
        }
        None
    };
    let mut files: Vec<(String, &Node)> = nodes.iter().filter(|n| n.is_file).filter_map(|n| Some((path_of(n)?, n))).collect();
    files.sort_by(|a, b| a.0.cmp(&b.0));
    if files.is_empty() {
        return Err(ExtractError::unavailable("this Mega folder has no files"));
    }
    Ok(Extracted::Playlist(Playlist {
        id: f.handle.clone(),
        title: top.name.clone().unwrap_or_else(|| f.handle.clone()),
        extractor: "mega".into(),
        webpage_url: url.to_string(),
        uploader: None,
        entries: files
            .into_iter()
            .map(|(path, n)| Entry {
                url: format!("https://mega.nz/folder/{}#{}/file/{}", f.handle, f.key, n.handle),
                id: Some(n.handle.clone()),
                title: Some(path),
                ..Default::default()
            })
            .collect(),
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(f) = folder_link(url) {
        return folder(http, url, f).await;
    }
    let (handle, key) = link(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let raw_key = b64(&key).ok_or_else(|| ExtractError::parse("Mega: bad key in the link"))?;
    let cipher = cipher_of(&raw_key).ok_or_else(|| ExtractError::parse("Mega: the link's key is not a file key"))?;
    let d = call(http, "", json!({"a": "g", "g": 1, "ssl": 2, "p": handle})).await?;
    let g = d["g"].as_str().ok_or_else(|| ExtractError::unavailable("Mega gave no download address for this file"))?;
    let attrs = d["at"].as_str().and_then(|at| attributes(at, &cipher.key));
    if d["at"].is_string() && attrs.is_none() {
        return Err(ExtractError::parse("Mega: the key in the link doesn't open this file (wrong key?)"));
    }
    let name = attrs.as_ref().and_then(|a| a["n"].as_str()).map(str::to_string);
    let mut m = filehost::file_media("mega", &handle, &format!("https://mega.nz/file/{handle}"), g, name, d["s"].as_u64(), None);
    m.cipher = Some(cipher);
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        let k = "zgy2TFTPN1fdWLyLZaJJBfIv2cZQOExdXvfYRVqIHNU";
        assert_eq!(link(&format!("https://mega.nz/file/4FhBjbaS#{k}")), Some(("4FhBjbaS".into(), k.into())));
        assert_eq!(link(&format!("https://mega.nz/#!4FhBjbaS!{k}")), Some(("4FhBjbaS".into(), k.into())));
        assert_eq!(link("https://mega.nz/file/4FhBjbaS"), None);
        assert_eq!(link(&format!("https://mega.nz/folder/4FhBjbaS#{k}")), None);
        let fk = "qz17x_KMFb0i3NLzqLqGRA";
        let f = |file: Option<&str>, folder: Option<&str>| {
            Some(FolderLink { handle: "CEVFjCpS".into(), key: fk.into(), file: file.map(Into::into), folder: folder.map(Into::into) })
        };
        assert_eq!(folder_link(&format!("https://mega.nz/folder/CEVFjCpS#{fk}")), f(None, None));
        assert_eq!(folder_link(&format!("https://mega.nz/folder/CEVFjCpS#{fk}/file/n7dnvl07")), f(Some("n7dnvl07"), None));
        assert_eq!(folder_link(&format!("https://mega.nz/folder/CEVFjCpS#{fk}/folder/zRVhkYhD")), f(None, Some("zRVhkYhD")));
        assert_eq!(folder_link(&format!("https://mega.nz/#F!CEVFjCpS!{fk}")), f(None, None));
        assert!(matches(&format!("https://mega.nz/folder/CEVFjCpS#{fk}")));
    }

    #[test]
    fn key_and_attributes() {
        let key: Vec<u8> = (0u8..32).collect();
        let c = cipher_of(&key).unwrap();
        assert_eq!(c.key[0], 0 ^ 16);
        assert_eq!(&c.iv[..8], &key[16..24]);
        assert_eq!(&c.iv[8..], &[0u8; 8]);
        // Attributes made the way Mega's client makes them: `MEGA{"n":"a.txt"}` zero-padded, AES-CBC, zero IV.
        use aes::cipher::{block_padding::NoPadding, BlockEncryptMut, KeyIvInit};
        let mut plain = br#"MEGA{"n":"a.txt"}"#.to_vec();
        plain.resize(32, 0);
        let enc = cbc::Encryptor::<aes::Aes128>::new((&c.key).into(), &[0u8; 16].into());
        let n = plain.len();
        let ct = enc.encrypt_padded_mut::<NoPadding>(&mut plain, n).unwrap().to_vec();
        assert_eq!(attributes(&b64enc(&ct), &c.key).unwrap()["n"], "a.txt");
    }

    /// Mega's URL-safe base64 without padding.
    fn b64enc(b: &[u8]) -> String {
        const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut s = String::new();
        for ch in b.chunks(3) {
            let n = (ch[0] as u32) << 16 | (*ch.get(1).unwrap_or(&0) as u32) << 8 | *ch.get(2).unwrap_or(&0) as u32;
            for i in 0..=ch.len() {
                s.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
            }
        }
        s
    }
}
