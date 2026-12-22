//! Chromium-based browsers: find the profile's `Cookies` database and decrypt its values (yt-dlp's
//! `_extract_chrome_cookies` and the `*ChromeCookieDecryptor` classes).

use super::crypto::{aes128_cbc_decrypt, aes256_gcm_decrypt, chromium_key};
use super::keyring::{self, Keyring};
use super::{cookie, find_files, is_path, newest, open_db, Loaded};
use crate::extract::http::Cookie;
use std::path::{Path, PathBuf};

/// Microseconds from 1601-01-01 (Chromium's epoch) to 1970-01-01.
const EPOCH_DELTA_SECS: i64 = 11_644_473_600;

struct Settings {
    browser_dir: PathBuf,
    /// The name the browser's password is stored under (`<name> Safe Storage`).
    keyring_name: &'static str,
    supports_profiles: bool,
}

fn settings(browser: &str) -> Settings {
    #[cfg(windows)]
    let browser_dir = {
        let local = super::env_dir("LOCALAPPDATA").unwrap_or_default();
        let roaming = super::env_dir("APPDATA").unwrap_or_default();
        match browser {
            "brave" => local.join(r"BraveSoftware\Brave-Browser\User Data"),
            "chrome" => local.join(r"Google\Chrome\User Data"),
            "chromium" => local.join(r"Chromium\User Data"),
            "edge" => local.join(r"Microsoft\Edge\User Data"),
            "opera" => roaming.join(r"Opera Software\Opera Stable"),
            "vivaldi" => local.join(r"Vivaldi\User Data"),
            _ => local.join(r"Naver\Naver Whale\User Data"),
        }
    };
    #[cfg(target_os = "macos")]
    let browser_dir = {
        let a = super::home().join("Library/Application Support");
        match browser {
            "brave" => a.join("BraveSoftware/Brave-Browser"),
            "chrome" => a.join("Google/Chrome"),
            "chromium" => a.join("Chromium"),
            "edge" => a.join("Microsoft Edge"),
            "opera" => a.join("com.operasoftware.Opera"),
            "vivaldi" => a.join("Vivaldi"),
            _ => a.join("Naver/Whale"),
        }
    };
    #[cfg(not(any(windows, target_os = "macos")))]
    let browser_dir = {
        let c = super::config_home();
        match browser {
            "brave" => c.join("BraveSoftware/Brave-Browser"),
            "chrome" => c.join("google-chrome"),
            "chromium" => c.join("chromium"),
            "edge" => c.join("microsoft-edge"),
            "opera" => c.join("opera"),
            "vivaldi" => c.join("vivaldi"),
            _ => c.join("naver-whale"),
        }
    };
    let mac = cfg!(target_os = "macos");
    let keyring_name = match browser {
        "brave" => "Brave",
        "chrome" => "Chrome",
        "chromium" => "Chromium",
        "edge" if mac => "Microsoft Edge",
        "opera" if mac => "Opera",
        "vivaldi" if mac => "Vivaldi",
        "vivaldi" => "Chrome",
        "edge" | "opera" => "Chromium",
        _ => "Whale",
    };
    Settings { browser_dir, keyring_name, supports_profiles: browser != "opera" }
}

pub fn extract(browser: &str, profile: Option<&str>, keyring: Option<Keyring>) -> Result<Loaded, String> {
    let mut config = settings(browser);
    let mut warnings = Vec::new();
    let search_root = match profile {
        None => config.browser_dir.clone(),
        Some(p) if is_path(p) => {
            if config.supports_profiles {
                config.browser_dir = Path::new(p).parent().map(Path::to_path_buf).unwrap_or_default();
            } else {
                config.browser_dir = PathBuf::from(p);
            }
            PathBuf::from(p)
        }
        Some(p) if config.supports_profiles => config.browser_dir.join(p),
        Some(_) => {
            warnings.push(format!("{browser} does not support profiles"));
            config.browser_dir.clone()
        }
    };
    let db_path = newest(find_files(&search_root, "Cookies"))
        .ok_or_else(|| format!("could not find the {browser} cookie database in {}", search_root.display()))?;
    let db = open_db(&db_path)?;
    let meta_version = meta_version(&db);
    let mut dec = Decryptor::for_this_os(&config, keyring, meta_version);
    let table = db.table("cookies").map_err(|e| format!("{}: {e}", db_path.display()))?;
    let mut loaded = read_cookies(&table, &mut dec).map_err(|e| format!("{}: {e}", db_path.display()))?;
    loaded.source = db_path;
    warnings.append(&mut dec.warnings);
    warnings.append(&mut loaded.warnings);
    loaded.warnings = warnings;
    Ok(loaded)
}

/// The `meta` table's `version`: from 24 on, a decrypted value starts with the SHA-256 of its host.
fn meta_version(db: &super::sqlite::Db) -> i64 {
    let Ok(t) = db.table("meta") else { return 0 };
    let (Some(k), Some(v)) = (t.col("key"), t.col("value")) else { return 0 };
    t.rows.iter().find(|r| r[k].text() == "version").and_then(|r| r[v].int()).unwrap_or(0)
}

fn read_cookies(t: &super::sqlite::Table, dec: &mut Decryptor) -> Result<Loaded, String> {
    let col = |n: &str| t.col(n).ok_or_else(|| format!("the cookies table has no `{n}` column"));
    let (host, name, value, enc, path, expires) =
        (col("host_key")?, col("name")?, col("value")?, col("encrypted_value")?, col("path")?, col("expires_utc")?);
    let secure = t.col("is_secure").or_else(|| t.col("secure")).ok_or("the cookies table has no `is_secure` column")?;
    let mut cookies: Vec<Cookie> = Vec::with_capacity(t.rows.len());
    let mut failed = 0;
    let mut kinds: Vec<(String, usize)> = Vec::new();
    for r in &t.rows {
        let host_key = r[host].text();
        let plain = r[value].bytes();
        let encrypted = r[enc].bytes();
        let encrypted_value = plain.is_empty() && !encrypted.is_empty();
        let kind = match encrypted.get(..3) {
            _ if !encrypted_value => "unencrypted",
            Some(b"v10") => "v10",
            Some(b"v11") => "v11",
            Some(b"v20") => "v20",
            _ => "other",
        };
        match kinds.iter_mut().find(|(k, _)| k == kind) {
            Some((_, n)) => *n += 1,
            None => kinds.push((kind.to_string(), 1)),
        }
        let v = if encrypted_value {
            match dec.decrypt(encrypted) {
                Some(v) => v,
                None => {
                    failed += 1;
                    continue;
                }
            }
        } else {
            String::from_utf8_lossy(plain).into_owned()
        };
        // Session cookies have expires_utc 0.
        let exp = r[expires].int().filter(|&e| e > 0).map(|e| e / 1_000_000 - EPOCH_DELTA_SECS);
        cookies.push(cookie(host_key, r[name].text(), v, r[path].text(), r[secure].int().unwrap_or(0) != 0, exp));
    }
    Ok(Loaded { cookies, failed, kinds, ..Default::default() })
}

enum Scheme {
    /// v10 with the fixed key, v11 with the keyring password; both fall back to the empty password.
    Linux { v10: [u8; 16], empty: [u8; 16], v11: Option<Option<[u8; 16]>>, keyring_name: &'static str, keyring: Option<Keyring> },
    /// v10 with the Keychain password; anything else is old plaintext.
    #[allow(dead_code)]
    Mac { v10: Option<[u8; 16]> },
    /// v10 is AES-256-GCM with the DPAPI-protected key from `Local State`; anything else is DPAPI itself.
    #[allow(dead_code)]
    Windows { key: Option<Vec<u8>> },
}

struct Decryptor {
    scheme: Scheme,
    hash_prefix: bool,
    warnings: Vec<String>,
}

impl Decryptor {
    fn linux(keyring_name: &'static str, keyring: Option<Keyring>, meta_version: i64) -> Decryptor {
        Decryptor {
            scheme: Scheme::Linux { v10: chromium_key(b"peanuts", 1), empty: chromium_key(b"", 1), v11: None, keyring_name, keyring },
            hash_prefix: meta_version >= 24,
            warnings: Vec::new(),
        }
    }

    #[allow(unused_variables)]
    fn for_this_os(config: &Settings, keyring: Option<Keyring>, meta_version: i64) -> Decryptor {
        #[cfg(target_os = "macos")]
        {
            let mut warnings = Vec::new();
            let v10 = match keyring::mac_password(config.keyring_name) {
                Ok(pw) => Some(chromium_key(&pw, 1003)),
                Err(e) => {
                    warnings.push(e);
                    None
                }
            };
            return Decryptor { scheme: Scheme::Mac { v10 }, hash_prefix: meta_version >= 24, warnings };
        }
        #[cfg(windows)]
        {
            let mut warnings = Vec::new();
            let key = windows_key(&config.browser_dir).map_err(|e| warnings.push(e)).ok();
            return Decryptor { scheme: Scheme::Windows { key }, hash_prefix: meta_version >= 24, warnings };
        }
        #[allow(unreachable_code)]
        Decryptor::linux(config.keyring_name, keyring, meta_version)
    }

    /// The v11 key, read from the keyring the first time a v11 cookie needs it.
    fn v11_key(&mut self) -> Option<[u8; 16]> {
        let (name, keyring) = match &self.scheme {
            Scheme::Linux { v11: Some(k), .. } => return *k,
            Scheme::Linux { keyring_name, keyring, .. } => (*keyring_name, *keyring),
            _ => return None,
        };
        let chosen = keyring.unwrap_or_else(|| {
            keyring::choose_linux_keyring(keyring::desktop_environment(&|k| std::env::var(k).ok()))
        });
        let mut password = match keyring::linux_password(name, chosen) {
            Ok(p) => p,
            Err(e) => {
                self.warnings.push(format!("{} keyring: {e}", chosen.name()));
                Some(Vec::new())
            }
        };
        // Chromium's own pick for this desktop is BASICTEXT, yet the profile has v11 cookies: the browser was told
        // to use a password store (--password-store, or a newer Chromium that prefers the Secret Service). Try the
        // Secret Service before giving up.
        if password.is_none() && keyring.is_none() {
            match keyring::linux_password(name, Keyring::GnomeKeyring) {
                Ok(p) => password = p,
                Err(e) => self.warnings.push(format!(
                    "v11 cookies need a keyring password; the desktop suggests BASICTEXT and the Secret Service failed \
                     ({e}); name the keyring as BROWSER+GNOMEKEYRING or BROWSER+KWALLET6"
                )),
            }
        }
        let key = password.map(|p| chromium_key(&p, 1));
        if let Scheme::Linux { v11, .. } = &mut self.scheme {
            *v11 = Some(key);
        }
        key
    }

    fn decrypt(&mut self, data: &[u8]) -> Option<String> {
        let (version, ct) = data.split_at(3.min(data.len()));
        let plain = match &self.scheme {
            Scheme::Linux { v10, empty, .. } => {
                let (v10, empty) = (*v10, *empty);
                let keys = match version {
                    b"v10" => vec![v10, empty],
                    b"v11" => match self.v11_key() {
                        Some(k) => vec![k, empty],
                        None => {
                            self.warn_once("cannot decrypt v11 cookies: no key found");
                            return None;
                        }
                    },
                    _ => {
                        self.warn_once("unknown cookie version");
                        return None;
                    }
                };
                keys.iter().find_map(|k| self.finish(aes128_cbc_decrypt(k, ct)?))
            }
            Scheme::Mac { v10 } => match (version, v10) {
                (b"v10", Some(k)) => aes128_cbc_decrypt(k, ct).and_then(|p| self.finish(p)),
                (b"v10", None) => {
                    self.warn_once("cannot decrypt v10 cookies: no key found");
                    None
                }
                // Old data, stored as plaintext.
                _ => Some(String::from_utf8_lossy(data).into_owned()),
            },
            Scheme::Windows { key } => match (version, key) {
                (b"v10", Some(k)) => aes256_gcm_decrypt(k, ct).and_then(|p| self.finish(p)),
                (b"v10", None) => {
                    self.warn_once("cannot decrypt v10 cookies: no key found");
                    None
                }
                (b"v20", _) => {
                    self.warn_once("v20 cookies (app-bound encryption) can't be decrypted");
                    None
                }
                _ => keyring::dpapi_decrypt(data).map(|p| String::from_utf8_lossy(&p).into_owned()),
            },
        };
        if plain.is_none() && matches!(version, b"v10" | b"v11") {
            self.warn_once("some cookies failed to decrypt (wrong key?)");
        }
        plain
    }

    /// Strips the 32-byte host hash (database version 24 and later) and checks the rest is text.
    fn finish(&self, p: Vec<u8>) -> Option<String> {
        let p = if self.hash_prefix { p.get(32..)?.to_vec() } else { p };
        String::from_utf8(p).ok()
    }

    fn warn_once(&mut self, w: &str) {
        if !self.warnings.iter().any(|x| x == w) {
            self.warnings.push(w.to_string());
        }
    }
}

/// The AES-GCM key: `os_crypt.encrypted_key` in the newest `Local State`, base64, `DPAPI` prefix, then DPAPI.
#[cfg(windows)]
fn windows_key(browser_root: &Path) -> Result<Vec<u8>, String> {
    let path = newest(find_files(browser_root, "Local State")).ok_or("could not find the Local State file")?;
    let text = std::fs::read_to_string(&path).map_err(|e| format!("could not read {}: {e}", path.display()))?;
    let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let b64 = v["os_crypt"]["encrypted_key"].as_str().ok_or("no encrypted key in Local State")?;
    let key = crate::extract::util::base64_decode(b64).ok_or("bad encrypted key in Local State")?;
    let key = key.strip_prefix(b"DPAPI").ok_or("invalid key in Local State")?;
    keyring::dpapi_decrypt(key).ok_or_else(|| "could not decrypt the key with DPAPI (see https://github.com/yt-dlp/yt-dlp/issues/10927)".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::Digest;

    fn fixture() -> super::super::sqlite::Db {
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/cookies/chromium.sqlite");
        super::super::sqlite::Db::open_path(&p).unwrap()
    }

    #[test]
    fn strips_the_host_hash_prefix() {
        let key = chromium_key(b"peanuts", 1);
        let host = ".example.com";
        let mut plain = sha2::Sha256::digest(host.as_bytes()).to_vec();
        plain.extend_from_slice(b"abc");
        let mut dec = Decryptor::linux("Chrome", Some(Keyring::BasicText), 24);
        let mut v = b"v10".to_vec();
        v.extend(encrypt(&key, &plain));
        assert_eq!(dec.decrypt(&v).as_deref(), Some("abc"));
        let mut old = Decryptor::linux("Chrome", Some(Keyring::BasicText), 23);
        let mut v = b"v10".to_vec();
        v.extend(encrypt(&key, b"abc"));
        assert_eq!(old.decrypt(&v).as_deref(), Some("abc"), "no prefix before version 24");
    }

    fn encrypt(key: &[u8; 16], plain: &[u8]) -> Vec<u8> {
        use aes::cipher::{block_padding::Pkcs7, BlockEncryptMut, KeyIvInit};
        cbc::Encryptor::<aes::Aes128>::new(key.into(), &[b' '; 16].into()).encrypt_padded_vec_mut::<Pkcs7>(plain)
    }

    /// `chromium.sqlite`: meta version 24, one v10 cookie, one v11 cookie (keyring password "test keyring
    /// password"), one unencrypted cookie; values made with the openssl CLI (fixtures/cookies/gen.py).
    #[test]
    fn reads_a_chromium_database() {
        let db = fixture();
        assert_eq!(meta_version(&db), 24);
        let t = db.table("cookies").unwrap();
        let mut dec = Decryptor::linux("Chrome", Some(Keyring::BasicText), 24);
        dec.scheme = match dec.scheme {
            Scheme::Linux { v10, empty, keyring_name, keyring, .. } => Scheme::Linux {
                v10,
                empty,
                v11: Some(Some(chromium_key(b"test keyring password", 1))),
                keyring_name,
                keyring,
            },
            s => s,
        };
        let l = read_cookies(&t, &mut dec).unwrap();
        assert_eq!(l.failed, 0);
        let got: Vec<(&str, &str, &str, bool, Option<i64>)> =
            l.cookies.iter().map(|c| (c.domain.as_str(), c.name.as_str(), c.value.as_str(), c.secure, c.expires)).collect();
        assert_eq!(
            got,
            [
                (".example.com", "V10", "value-ten", true, Some(1_755_526_400)),
                ("www.example.com", "V11", "value-eleven", false, None),
                (".example.org", "PLAIN", "plain-value", false, None),
            ]
        );
        assert!(l.cookies[0].include_subdomains && !l.cookies[1].include_subdomains);
    }

    #[test]
    fn v11_without_a_key_counts_as_failed() {
        let t = fixture().table("cookies").unwrap();
        let mut dec = Decryptor::linux("Chrome", Some(Keyring::BasicText), 24);
        let l = read_cookies(&t, &mut dec).unwrap();
        assert_eq!((l.cookies.len(), l.failed), (2, 1));
        assert!(dec.warnings.iter().any(|w| w.contains("v11")));
    }
}
