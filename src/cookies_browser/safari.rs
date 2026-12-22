//! Safari's `Cookies.binarycookies` (yt-dlp's `parse_safari_cookies`; layout from
//! https://github.com/libyal/dtformats/blob/main/documentation/Safari%20Cookies.asciidoc).

use super::{cookie, home, Loaded};
use crate::extract::http::Cookie;
use std::path::PathBuf;

/// Seconds from 1970-01-01 to 2001-01-01 (Core Foundation's epoch).
const MAC_EPOCH: f64 = 978_307_200.0;

pub fn extract(profile: Option<&str>) -> Result<Loaded, String> {
    let path = match profile {
        Some(p) => {
            let p = PathBuf::from(p);
            if !p.is_file() {
                return Err(format!("{} is not a Safari cookies file", p.display()));
            }
            p
        }
        None if cfg!(target_os = "macos") => {
            let h = home();
            [h.join("Library/Cookies/Cookies.binarycookies"), h.join("Library/Containers/com.apple.Safari/Data/Library/Cookies/Cookies.binarycookies")]
                .into_iter()
                .find(|p| p.is_file())
                .ok_or("could not find the Safari cookies database")?
        }
        None => return Err("Safari cookies are only found on macOS (name a Cookies.binarycookies file as the profile)".into()),
    };
    let data = std::fs::read(&path).map_err(|e| format!("could not read {}: {e}", path.display()))?;
    let (cookies, skipped) = parse(&data).map_err(|e| format!("{}: {e}", path.display()))?;
    let warnings = if skipped > 0 { vec![format!("{skipped} records were not UTF-8")] } else { Vec::new() };
    Ok(Loaded { cookies, source: path, failed: skipped, warnings, ..Default::default() })
}

struct P<'a> {
    d: &'a [u8],
}

impl<'a> P<'a> {
    fn bytes(&self, at: usize, n: usize) -> Result<&'a [u8], String> {
        self.d.get(at..at + n).ok_or_else(|| "reached the end of the data".to_string())
    }
    fn u32le(&self, at: usize) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.bytes(at, 4)?.try_into().unwrap()))
    }
    fn f64le(&self, at: usize) -> Result<f64, String> {
        Ok(f64::from_le_bytes(self.bytes(at, 8)?.try_into().unwrap()))
    }
    fn cstr(&self, at: usize) -> Result<Option<String>, String> {
        let rest = self.d.get(at..).ok_or("string offset out of range")?;
        let end = rest.iter().position(|&b| b == 0).ok_or("unterminated string")?;
        Ok(String::from_utf8(rest[..end].to_vec()).ok())
    }
}

/// The cookies in a binarycookies file, and how many records were skipped for not being UTF-8.
pub fn parse(data: &[u8]) -> Result<(Vec<Cookie>, usize), String> {
    if data.get(..4) != Some(b"cook") {
        return Err("not a binarycookies file".into());
    }
    let p = P { d: data };
    let pages = u32::from_be_bytes(p.bytes(4, 4)?.try_into().unwrap()) as usize;
    let mut sizes = Vec::with_capacity(pages.min(4096));
    for i in 0..pages {
        sizes.push(u32::from_be_bytes(p.bytes(8 + 4 * i, 4)?.try_into().unwrap()) as usize);
    }
    let mut at = 8 + 4 * pages;
    let (mut out, mut skipped) = (Vec::new(), 0);
    for size in sizes {
        let page = P { d: p.bytes(at, size)? };
        at += size;
        if page.bytes(0, 4)? != [0, 0, 1, 0] {
            return Err("bad page signature".into());
        }
        let n = page.u32le(4)? as usize;
        for i in 0..n {
            let off = page.u32le(8 + 4 * i)? as usize;
            let rec = P { d: page.d.get(off..).ok_or("record offset out of range")? };
            let size = rec.u32le(0)? as usize;
            let rec = P { d: rec.bytes(0, size)? };
            let flags = rec.u32le(8)?;
            let (dom, name, path, value) = (rec.u32le(16)?, rec.u32le(20)?, rec.u32le(24)?, rec.u32le(28)?);
            let expires = (rec.f64le(40)? + MAC_EPOCH) as i64;
            let fields = (rec.cstr(dom as usize)?, rec.cstr(name as usize)?, rec.cstr(path as usize)?, rec.cstr(value as usize)?);
            match fields {
                (Some(d), Some(n), Some(pa), Some(v)) => out.push(cookie(d, n, v, pa, flags & 1 != 0, Some(expires))),
                _ => skipped += 1,
            }
        }
    }
    Ok((out, skipped))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A binarycookies file with one page holding two cookies, built by hand.
    fn sample() -> Vec<u8> {
        let record = |domain: &str, name: &str, path: &str, value: &str, flags: u32, expiry: f64| {
            let mut strings = Vec::new();
            let base = 56u32;
            let mut offs = Vec::new();
            for s in [domain, name, path, value] {
                offs.push(base + strings.len() as u32);
                strings.extend_from_slice(s.as_bytes());
                strings.push(0);
            }
            let size = base + strings.len() as u32;
            let mut r = Vec::new();
            r.extend(size.to_le_bytes());
            r.extend(0u32.to_le_bytes());
            r.extend(flags.to_le_bytes());
            r.extend(0u32.to_le_bytes());
            for o in offs {
                r.extend(o.to_le_bytes());
            }
            r.extend([0u8; 8]);
            r.extend(expiry.to_le_bytes());
            r.extend(0f64.to_le_bytes());
            r.extend(strings);
            r
        };
        let recs = [
            record(".example.com", "SID", "/", "secret-a", 1, 777_219_200.0),
            record("www.example.com", "pref", "/x", "b", 0, 777_219_200.0),
        ];
        let header_len = 4 + 4 + 4 * recs.len() + 4;
        let mut page = vec![0, 0, 1, 0];
        page.extend((recs.len() as u32).to_le_bytes());
        let mut off = header_len as u32;
        for r in &recs {
            page.extend(off.to_le_bytes());
            off += r.len() as u32;
        }
        page.extend([0u8; 4]);
        for r in &recs {
            page.extend(r);
        }
        let mut f = b"cook".to_vec();
        f.extend(1u32.to_be_bytes());
        f.extend((page.len() as u32).to_be_bytes());
        f.extend(page);
        f.extend([0u8; 8]);
        f
    }

    #[test]
    fn parses_binarycookies() {
        let (c, skipped) = parse(&sample()).unwrap();
        assert_eq!(skipped, 0);
        assert_eq!(c.len(), 2);
        assert_eq!((c[0].domain.as_str(), c[0].name.as_str(), c[0].value.as_str(), c[0].secure), (".example.com", "SID", "secret-a", true));
        assert_eq!(c[0].expires, Some(1_755_526_400));
        assert_eq!((c[1].path.as_str(), c[1].secure, c[1].include_subdomains), ("/x", false, false));
        assert!(parse(b"nope").is_err());
    }
}
