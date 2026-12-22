//! Metalink files (`.meta4`, RFC 5854 Metalink 4, and the older `.metalink` 3.0): each `<file>` becomes one input
//! with its mirrors in priority order, its strongest hash as the checksum, and its name (a path inside the download
//! folder, as aria2c saves it). A file offered only as a torrent (`<metaurl mediatype="torrent">`) uses the torrent.

use crate::args::Input;
use std::path::{Component, Path, PathBuf};

/// Hash names from strongest to weakest, as `--checksum` spells them.
const HASHES: &[(&str, &str)] = &[("sha-512", "sha-512"), ("sha512", "sha-512"), ("sha-384", "sha-384"), ("sha384", "sha-384"), ("sha-256", "sha-256"), ("sha256", "sha-256"), ("sha-1", "sha-1"), ("sha1", "sha-1"), ("md5", "md5")];

fn rank(alg: &str) -> Option<(usize, &'static str)> {
    let a = alg.trim().to_ascii_lowercase();
    HASHES.iter().position(|(n, _)| *n == a).map(|i| (i, HASHES[i].1))
}

/// A file name from the metalink as a safe relative path: no root, no `..`.
fn safe_rel(name: &str) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for c in Path::new(name.trim()).components() {
        match c {
            Component::Normal(s) => out.push(s),
            Component::CurDir => {}
            _ => return None,
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

pub fn parse(xml: &str) -> Result<Vec<Input>, String> {
    let doc = roxmltree::Document::parse(xml).map_err(|e| format!("not a metalink file: {e}"))?;
    let root = doc.root_element();
    if root.tag_name().name() != "metalink" {
        return Err("not a metalink file (no <metalink> root)".into());
    }
    let text = |n: roxmltree::Node| n.text().unwrap_or("").trim().to_string();
    let mut inputs = Vec::new();
    for file in root.descendants().filter(|n| n.is_element() && n.tag_name().name() == "file") {
        let Some(rel) = file.attribute("name").and_then(safe_rel) else { continue };
        // (sort key, link): v4 `priority` 1 is first; v3 `preference` 100 is first.
        let mut urls: Vec<(i64, String)> = Vec::new();
        let mut torrents: Vec<(i64, String)> = Vec::new();
        let mut best_hash: Option<(usize, String)> = None;
        for n in file.descendants().filter(|n| n.is_element()) {
            match n.tag_name().name() {
                "url" => {
                    let link = text(n);
                    let kind = n.attribute("type").unwrap_or("").to_ascii_lowercase();
                    let key = match (n.attribute("priority"), n.attribute("preference")) {
                        (Some(p), _) => p.parse().unwrap_or(999_999),
                        (None, Some(p)) => 1000 - p.parse::<i64>().unwrap_or(0),
                        _ => 999_999,
                    };
                    if kind == "bittorrent" || link.to_ascii_lowercase().ends_with(".torrent") {
                        torrents.push((key, link));
                    } else if ["http://", "https://", "ftp://", "ftps://"].iter().any(|p| link.to_ascii_lowercase().starts_with(p)) {
                        urls.push((key, link));
                    }
                }
                "metaurl" if n.attribute("mediatype").is_some_and(|m| m.eq_ignore_ascii_case("torrent")) => {
                    torrents.push((n.attribute("priority").and_then(|p| p.parse().ok()).unwrap_or(999_999), text(n)));
                }
                // Whole-file hashes only (`<pieces>` holds per-piece ones).
                "hash" if n.parent_element().is_some_and(|p| p.tag_name().name() != "pieces") => {
                    if let (Some(alg), h) = (n.attribute("type"), text(n)) {
                        if let Some((r, name)) = rank(alg) {
                            if !h.is_empty() && best_hash.as_ref().is_none_or(|(br, _)| r < *br) {
                                best_hash = Some((r, format!("{name}={}", h.to_ascii_lowercase())));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        urls.sort_by_key(|(k, _)| *k);
        torrents.sort_by_key(|(k, _)| *k);
        let links: Vec<String> = if urls.is_empty() { torrents.into_iter().map(|(_, u)| u).collect() } else { urls.into_iter().map(|(_, u)| u).collect() };
        let Some(first) = links.first().cloned() else { continue };
        let dir = rel.parent().filter(|p| !p.as_os_str().is_empty()).map(Path::to_path_buf);
        inputs.push(Input {
            link: first,
            mirrors: links[1..].to_vec(),
            dir,
            out: rel.file_name().map(|n| n.to_string_lossy().into_owned()),
            checksum: best_hash.map(|(_, h)| h),
            files: None,
            ..Default::default()
        });
    }
    if inputs.is_empty() {
        return Err("the metalink lists no file with a usable link".into());
    }
    Ok(inputs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metalink4_mirrors_hash_and_path() {
        let x = r#"<?xml version="1.0" encoding="UTF-8"?>
<metalink xmlns="urn:ietf:params:xml:ns:metalink">
  <file name="iso/example.iso">
    <size>1048576</size>
    <hash type="md5">AAAA</hash>
    <hash type="sha-256">ABCDEF</hash>
    <pieces length="262144" type="sha-1"><hash>ffff</hash></pieces>
    <url location="de" priority="2">https://b.example/example.iso</url>
    <url location="us" priority="1">https://a.example/example.iso</url>
    <metaurl mediatype="torrent" priority="1">https://a.example/example.iso.torrent</metaurl>
  </file>
  <file name="../evil"><url>https://x/evil</url></file>
</metalink>"#;
        let v = parse(x).unwrap();
        assert_eq!(v.len(), 1, "a name leaving the folder is dropped");
        assert_eq!(v[0].link, "https://a.example/example.iso");
        assert_eq!(v[0].mirrors, vec!["https://b.example/example.iso"]);
        assert_eq!(v[0].checksum.as_deref(), Some("sha-256=abcdef"));
        assert_eq!(v[0].dir.as_deref(), Some(Path::new("iso")));
        assert_eq!(v[0].out.as_deref(), Some("example.iso"));
    }

    #[test]
    fn metalink3_preference_and_torrent_only() {
        let x = r#"<metalink version="3.0" xmlns="http://www.metalinker.org/">
  <files>
    <file name="a.bin">
      <verification><hash type="sha1">0123</hash></verification>
      <resources>
        <url type="http" preference="50">http://low/a.bin</url>
        <url type="http" preference="100">http://high/a.bin</url>
      </resources>
    </file>
    <file name="b.bin"><resources><url type="bittorrent">http://t/b.torrent</url></resources></file>
  </files>
</metalink>"#;
        let v = parse(x).unwrap();
        assert_eq!(v[0].link, "http://high/a.bin");
        assert_eq!(v[0].checksum.as_deref(), Some("sha-1=0123"));
        assert_eq!(v[1].link, "http://t/b.torrent");
        assert!(parse("<html/>").is_err());
    }
}
