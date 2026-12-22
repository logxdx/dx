//! `--cookies-from-browser BROWSER[+KEYRING][:PROFILE][::CONTAINER]`: the user's own cookies read straight from a
//! browser profile, the way yt-dlp's `cookies.py` reads them.
//!
//! - Firefox (and LibreWolf and Zen, which keep Firefox's profile layout): `cookies.sqlite`, plain values, with
//!   Multi-Account Containers picked through `containers.json`.
//! - Chromium-based (Chrome, Chromium, Brave, Edge, Opera, Vivaldi, Whale): the `Cookies` database, values encrypted
//!   with a key that depends on the platform: Linux v10 (fixed key) and v11 (password from the Secret Service or
//!   KWallet), macOS v10 (password from the Keychain through the `security` command), Windows v10 (AES-GCM key
//!   protected by DPAPI).
//! - Safari: `Cookies.binarycookies`.
//!
//! The databases are read by [`sqlite`], a small read-only SQLite reader in Rust. Each database (and its `-wal`
//! file, where browsers keep recent writes until a checkpoint) is read into memory first, so the browser may keep
//! it open and locked meanwhile. Nothing here prints or logs a cookie value.

mod chromium;
mod crypto;
mod firefox;
mod keyring;
mod safari;
pub mod sqlite;

pub use keyring::Keyring;

use crate::extract::http::Cookie;
use std::path::{Path, PathBuf};

pub const CHROMIUM_BROWSERS: &[&str] = &["brave", "chrome", "chromium", "edge", "opera", "vivaldi", "whale"];
pub const FIREFOX_BROWSERS: &[&str] = &["firefox", "librewolf", "zen"];

/// Every browser name `--cookies-from-browser` takes.
pub fn supported_browsers() -> Vec<&'static str> {
    let mut v: Vec<&str> = CHROMIUM_BROWSERS.iter().chain(FIREFOX_BROWSERS).copied().collect();
    v.push("safari");
    v.sort();
    v
}

/// A parsed `BROWSER[+KEYRING][:PROFILE][::CONTAINER]`.
#[derive(Debug, Clone, PartialEq)]
pub struct BrowserSpec {
    pub browser: String,
    pub keyring: Option<Keyring>,
    pub profile: Option<String>,
    pub container: Option<String>,
}

impl BrowserSpec {
    /// Parses the argument as yt-dlp does (its regex `(?P<name>[^+:]+)(?:\s*\+\s*(?P<keyring>[^:]+))?
    /// (?:\s*:\s*(?!:)(?P<profile>.+?))?(?:\s*::\s*(?P<container>.+))?`).
    pub fn parse(s: &str) -> Result<BrowserSpec, String> {
        let bad = || format!("invalid --cookies-from-browser argument `{s}`");
        let name_end = s.find(['+', ':']).unwrap_or(s.len());
        let browser = s[..name_end].trim().to_ascii_lowercase();
        if browser.is_empty() {
            return Err(bad());
        }
        let mut rest = &s[name_end..];
        let mut keyring = None;
        if let Some(r) = rest.strip_prefix('+') {
            let end = r.find(':').unwrap_or(r.len());
            let k = r[..end].trim();
            if k.is_empty() {
                return Err(bad());
            }
            keyring = Some(Keyring::parse(k).ok_or_else(|| {
                format!("unsupported keyring `{k}`; supported keyrings are: {}", Keyring::NAMES.join(", "))
            })?);
            rest = &r[end..];
        }
        let (mut profile, mut container) = (None, None);
        if let Some(c) = rest.strip_prefix("::") {
            container = Some(c.trim().to_string());
        } else if let Some(r) = rest.strip_prefix(':') {
            // The profile ends at the first `::` after its first character.
            match r.char_indices().skip(1).find(|(i, _)| r[*i..].starts_with("::")) {
                Some((i, _)) => {
                    profile = Some(r[..i].trim().to_string());
                    container = Some(r[i + 2..].trim().to_string());
                }
                None => profile = Some(r.trim().to_string()),
            }
        } else if !rest.is_empty() {
            return Err(bad());
        }
        if profile.as_deref() == Some("") || container.as_deref() == Some("") {
            return Err(bad());
        }
        if !supported_browsers().contains(&browser.as_str()) {
            return Err(format!(
                "unsupported browser for cookies: `{browser}`; supported browsers are: {}",
                supported_browsers().join(", ")
            ));
        }
        Ok(BrowserSpec { browser, keyring, profile: profile.map(|p| expand_user(&p)), container })
    }

    /// `chrome`, `chrome profile "Default"`, `firefox container "Work"`: how errors name the source.
    pub fn describe(&self) -> String {
        let mut s = self.browser.clone();
        if let Some(p) = &self.profile {
            s.push_str(&format!(" profile \"{p}\""));
        }
        if let Some(c) = &self.container {
            s.push_str(&format!(" container \"{c}\""));
        }
        s
    }
}

/// What [`load`] read.
#[derive(Debug, Clone, Default)]
pub struct Loaded {
    pub cookies: Vec<Cookie>,
    /// The database read.
    pub source: PathBuf,
    /// Cookies that could not be decrypted (they are left out of `cookies`).
    pub failed: usize,
    /// Non-fatal problems (a keyring that could not be read, an unknown database version, ...). Never values.
    pub warnings: Vec<String>,
    /// How many values were stored each way (Chromium: `v10`, `v11`, `unencrypted`, ...).
    pub kinds: Vec<(String, usize)>,
}

impl Loaded {
    /// One line for the terminal: counts and where they came from.
    pub fn summary(&self, spec: &BrowserSpec) -> String {
        let mut s = format!("extracted {} cookies from {} ({})", self.cookies.len(), spec.describe(), self.source.display());
        if !self.kinds.is_empty() {
            let k: Vec<String> = self.kinds.iter().map(|(k, n)| format!("{k} {n}")).collect();
            s.push_str(&format!("; {}", k.join(", ")));
        }
        if self.failed > 0 {
            s.push_str(&format!("; {} could not be decrypted", self.failed));
        }
        for w in &self.warnings {
            s.push_str("; ");
            s.push_str(w);
        }
        s
    }
}

/// Reads the cookies `spec` names. Errors name the browser and profile and say what failed.
pub fn load(spec: &BrowserSpec) -> Result<Loaded, String> {
    let r = if FIREFOX_BROWSERS.contains(&spec.browser.as_str()) {
        firefox::extract(&spec.browser, spec.profile.as_deref(), spec.container.as_deref())
    } else if spec.browser == "safari" {
        safari::extract(spec.profile.as_deref())
    } else if CHROMIUM_BROWSERS.contains(&spec.browser.as_str()) {
        chromium::extract(&spec.browser, spec.profile.as_deref(), spec.keyring)
    } else {
        Err(format!("unsupported browser `{}`", spec.browser))
    };
    // Like a cookie jar, one cookie per domain, path and name (a profile may hold several: one per container or
    // per partition), the last read winning.
    r.map(|mut l| {
        l.cookies = merge(vec![std::mem::take(&mut l.cookies)]);
        l
    })
    .map_err(|e| format!("cookies from {}: {e}", spec.describe()))
}

/// Merges cookie lists the way a cookie jar does: a later cookie with the same domain, path and name replaces an
/// earlier one.
pub fn merge(lists: Vec<Vec<Cookie>>) -> Vec<Cookie> {
    let mut out: Vec<Cookie> = Vec::new();
    let mut at = std::collections::HashMap::new();
    for c in lists.into_iter().flatten() {
        let key = (c.domain.to_ascii_lowercase(), c.path.clone(), c.name.clone());
        match at.get(&key) {
            Some(&i) => out[i] = c,
            None => {
                at.insert(key, out.len());
                out.push(c);
            }
        }
    }
    out
}

/// The cookies as a Netscape `cookies.txt` (yt-dlp's layout: session cookies get expiry 0).
pub fn to_cookies_txt(cookies: &[Cookie]) -> String {
    let mut s = String::from("# Netscape HTTP Cookie File\n# This file is generated by dx.  Do not edit.\n\n");
    let tf = |b: bool| if b { "TRUE" } else { "FALSE" };
    for c in cookies {
        let fields = [&c.domain, &c.path, &c.name, &c.value];
        if fields.iter().any(|f| f.contains(['\t', '\n', '\r'])) {
            continue;
        }
        s.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            c.domain,
            tf(c.include_subdomains),
            c.path,
            tf(c.secure),
            c.expires.unwrap_or(0),
            c.name,
            c.value
        ));
    }
    s
}

/// A cookie as browsers store it: a leading dot on the domain means it also applies to subdomains.
pub(crate) fn cookie(domain: String, name: String, value: String, path: String, secure: bool, expires: Option<i64>) -> Cookie {
    Cookie {
        include_subdomains: domain.starts_with('.'),
        domain,
        path: if path.is_empty() { "/".into() } else { path },
        secure,
        name,
        value,
        expires: expires.filter(|&e| e > 0),
    }
}

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn expand_user(p: &str) -> String {
    match p.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') || rest.starts_with('\\') => {
            format!("{}{rest}", home().display())
        }
        _ => p.to_string(),
    }
}

#[allow(dead_code)]
fn config_home() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| home().join(".config"))
}

#[allow(dead_code)]
fn env_dir(var: &str) -> Option<PathBuf> {
    std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// Whether a profile argument is a path rather than a profile name (it contains a path separator).
fn is_path(p: &str) -> bool {
    p.contains('/') || (cfg!(windows) && p.contains('\\'))
}

/// The most recently modified of `files` (the most recently used profile).
fn newest(files: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    files
        .into_iter()
        .filter_map(|p| std::fs::symlink_metadata(&p).and_then(|m| m.modified()).ok().map(|t| (t, p)))
        .max_by_key(|(t, _)| *t)
        .map(|(_, p)| p)
}

/// Every file called `name` under `root` (symlinked directories not followed).
fn find_files(root: &Path, name: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let Ok(t) = e.file_type() else { continue };
            if t.is_dir() {
                stack.push(e.path());
            } else if e.file_name() == name {
                out.push(e.path());
            }
        }
    }
    out
}

/// Reads a cookie database (and its `-wal`) into memory, with an error that says which file failed and how.
fn open_db(path: &Path) -> Result<sqlite::Db, String> {
    sqlite::Db::open_path(path).map_err(|e| {
        if cfg!(windows) && e.kind() == std::io::ErrorKind::PermissionDenied {
            format!(
                "could not read the cookie database {} ({e}); the browser holds it locked, close the browser and try \
                 again (see https://github.com/yt-dlp/yt-dlp/issues/7271)",
                path.display()
            )
        } else {
            format!("could not read the cookie database {}: {e}", path.display())
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_specs_like_ytdlp() {
        let p = |s: &str| BrowserSpec::parse(s).unwrap();
        assert_eq!(p("Firefox"), BrowserSpec { browser: "firefox".into(), keyring: None, profile: None, container: None });
        let s = p("chrome+gnomekeyring:Profile 1");
        assert_eq!((s.keyring, s.profile.as_deref()), (Some(Keyring::GnomeKeyring), Some("Profile 1")));
        let s = p("firefox:default-release::Work");
        assert_eq!((s.profile.as_deref(), s.container.as_deref()), (Some("default-release"), Some("Work")));
        let s = p("firefox::none");
        assert_eq!((s.profile, s.container.as_deref()), (None, Some("none")));
        let s = p("chromium + KWALLET6 : /tmp/x");
        assert_eq!((s.keyring, s.profile.as_deref()), (Some(Keyring::Kwallet6), Some("/tmp/x")));
        assert!(BrowserSpec::parse("netscape").unwrap_err().contains("unsupported browser"));
        assert!(BrowserSpec::parse("chrome+wallet").unwrap_err().contains("unsupported keyring"));
        assert!(BrowserSpec::parse("chrome:").is_err());
    }

    #[test]
    fn merges_and_writes_cookies_txt() {
        let a = cookie(".example.com".into(), "SID".into(), "from-browser".into(), "/".into(), true, Some(2_000_000_000));
        let b = cookie("www.example.com".into(), "x".into(), "1".into(), "".into(), false, None);
        let mut c = a.clone();
        c.value = "from-file".into();
        let m = merge(vec![vec![a, b], vec![c]]);
        assert_eq!(m.len(), 2);
        assert_eq!(m[0].value, "from-file", "a later list wins");
        let txt = to_cookies_txt(&m);
        assert!(txt.starts_with("# Netscape HTTP Cookie File\n"));
        assert!(txt.contains(".example.com\tTRUE\t/\tTRUE\t2000000000\tSID\tfrom-file\n"));
        assert!(txt.contains("www.example.com\tFALSE\t/\tFALSE\t0\tx\t1\n"));
        let back = crate::extract::http::parse_cookies_txt(&txt);
        assert_eq!(back, m);
    }
}
