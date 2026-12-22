//! Firefox and browsers built on it with the same profile layout (LibreWolf, Zen): `cookies.sqlite` in the most
//! recently used profile, values in plain text, Multi-Account Containers through `containers.json` (yt-dlp's
//! `_extract_firefox_cookies`).

use super::sqlite::Table;
use super::{cookie, home, is_path, newest, open_db, Loaded};
use crate::extract::http::Cookie;
use std::path::{Path, PathBuf};

/// The newest schema yt-dlp knows; a newer one still loads, with a warning.
const MAX_SUPPORTED_SCHEMA: u32 = 17;

/// Where the browser keeps its profiles on this platform.
fn browser_dirs(browser: &str) -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        let roaming = super::env_dir("APPDATA").unwrap_or_default();
        let local = super::env_dir("LOCALAPPDATA").unwrap_or_default();
        return match browser {
            "librewolf" => vec![roaming.join(r"librewolf\Profiles")],
            "zen" => vec![roaming.join(r"zen\Profiles")],
            _ => vec![
                roaming.join(r"Mozilla\Firefox\Profiles"),
                local.join(r"Packages\Mozilla.Firefox_n80bbvh6b1yt2\LocalCache\Roaming\Mozilla\Firefox\Profiles"),
            ],
        };
    }
    #[cfg(target_os = "macos")]
    {
        let a = home().join("Library/Application Support");
        return match browser {
            "librewolf" => vec![a.join("librewolf/Profiles"), a.join("LibreWolf/Profiles")],
            "zen" => vec![a.join("zen/Profiles")],
            _ => vec![a.join("Firefox/Profiles")],
        };
    }
    #[allow(unreachable_code)]
    {
        let (h, c) = (home(), super::config_home());
        match browser {
            "librewolf" => vec![
                c.join("librewolf/librewolf"),
                h.join(".librewolf"),
                h.join(".var/app/io.gitlab.librewolf-community/.librewolf"),
            ],
            "zen" => vec![c.join("zen"), h.join(".zen"), h.join(".var/app/app.zen_browser.zen/.zen")],
            _ => vec![
                // Firefox 147+ follows the XDG base directory spec on new installs.
                c.join("mozilla/firefox"),
                h.join(".mozilla/firefox"),
                h.join(".var/app/org.mozilla.firefox/config/mozilla/firefox"),
                h.join(".var/app/org.mozilla.firefox/.mozilla/firefox"),
                h.join("snap/firefox/common/.mozilla/firefox"),
            ],
        }
    }
}

/// `cookies.sqlite` files under the roots: in the root itself, in a profile folder, or under `Profiles/`.
fn cookie_dbs(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for root in roots {
        let mut dirs = vec![root.clone()];
        let subdirs = |d: &Path| -> Vec<PathBuf> {
            std::fs::read_dir(d).map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect()).unwrap_or_default()
        };
        dirs.extend(subdirs(root));
        dirs.extend(subdirs(&root.join("Profiles")));
        out.extend(dirs.into_iter().map(|d| d.join("cookies.sqlite")).filter(|p| p.is_file()));
    }
    out
}

/// A profile's folder from its display name in `profiles.ini` (`Name=default-release`, `Path=abcd.default-release`).
fn profile_from_ini(root: &Path, name: &str) -> Option<PathBuf> {
    let ini = std::fs::read_to_string(root.join("profiles.ini")).ok()?;
    let mut section: Vec<(String, String)> = Vec::new();
    let mut found = None;
    let mut check = |sec: &[(String, String)]| {
        let get = |k: &str| sec.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str());
        if get("Name") == Some(name) {
            if let Some(p) = get("Path") {
                let relative = get("IsRelative").unwrap_or("1") == "1";
                found.get_or_insert(if relative { root.join(p) } else { PathBuf::from(p) });
            }
        }
    };
    for line in ini.lines().map(str::trim) {
        if line.starts_with('[') {
            check(&section);
            section.clear();
        } else if let Some((k, v)) = line.split_once('=') {
            section.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    check(&section);
    found
}

pub fn extract(browser: &str, profile: Option<&str>, container: Option<&str>) -> Result<Loaded, String> {
    let roots: Vec<PathBuf> = match profile {
        None => browser_dirs(browser),
        Some(p) if is_path(p) => vec![PathBuf::from(p)],
        Some(p) => browser_dirs(browser)
            .into_iter()
            .map(|d| {
                let direct = d.join(p);
                if direct.exists() { direct } else { profile_from_ini(&d, p).unwrap_or(direct) }
            })
            .collect(),
    };
    let list = || roots.iter().map(|r| r.display().to_string()).collect::<Vec<_>>().join(", ");
    let db_path =
        newest(cookie_dbs(&roots)).ok_or_else(|| format!("could not find the {browser} cookie database in {}", list()))?;
    let container_id = match container {
        None | Some("none") => None,
        Some(c) => Some(container_id(&db_path.with_file_name("containers.json"), c)?),
    };
    let db = open_db(&db_path)?;
    let version = db.user_version();
    let table = db.table("moz_cookies").map_err(|e| format!("{}: {e}", db_path.display()))?;
    let mut warnings = Vec::new();
    if version > MAX_SUPPORTED_SCHEMA {
        warnings.push(format!("possibly unsupported {browser} cookie database version {version}"));
    }
    let cookies = read_cookies(&table, version, container_id, container == Some("none"))
        .map_err(|e| format!("{}: {e}", db_path.display()))?;
    Ok(Loaded { cookies, source: db_path, warnings, ..Default::default() })
}

/// The `userContextId` of the container called `name`, by its name or its built-in label id (`Personal` or
/// `userContextPersonal.label` for the default containers).
fn container_id(path: &Path, name: &str) -> Result<i64, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("could not read {}: {e}", path.display()))?;
    let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let ids = v["identities"].as_array().cloned().unwrap_or_default();
    // Newer Firefox leaves the four built-in containers without a name or l10nID; their label follows their id.
    const BUILT_IN: [&str; 4] = ["Personal", "Work", "Banking", "Shopping"];
    ids.iter()
        .find(|c| {
            let l10n = c["l10nID"].as_str().unwrap_or("");
            let short = l10n.strip_prefix("userContext").and_then(|s| s.strip_suffix(".label")).filter(|s| !s.contains('.'));
            let built_in = match (c["name"].is_null() && l10n.is_empty(), c["userContextId"].as_u64()) {
                (true, Some(id @ 1..=4)) => Some(BUILT_IN[id as usize - 1]),
                _ => None,
            };
            c["name"].as_str() == Some(name)
                || (short.is_some() && (l10n == name || short == Some(name)))
                || built_in.is_some_and(|b| b.eq_ignore_ascii_case(name))
        })
        .and_then(|c| c["userContextId"].as_i64())
        .ok_or_else(|| format!("could not find the container \"{name}\" in {}", path.display()))
}

/// The cookies of `moz_cookies`: all of them, those of one container (`container_id`), or those in no container.
fn read_cookies(t: &Table, version: u32, container_id: Option<i64>, no_container: bool) -> Result<Vec<Cookie>, String> {
    let col = |n: &str| t.col(n).ok_or_else(|| format!("moz_cookies has no `{n}` column"));
    let (host, name, value, path, expiry, secure) =
        (col("host")?, col("name")?, col("value")?, col("path")?, col("expiry")?, col("isSecure")?);
    let attrs = t.col("originAttributes");
    let mut out = Vec::with_capacity(t.rows.len());
    for r in &t.rows {
        let oa = attrs.map(|i| r[i].text()).unwrap_or_default();
        if let Some(id) = container_id {
            // SQL: originAttributes LIKE '%userContextId={id}' OR originAttributes LIKE '%userContextId={id}&%'
            let tag = format!("userContextId={id}");
            if !(oa.ends_with(&tag) || oa.contains(&format!("{tag}&"))) {
                continue;
            }
        } else if no_container && oa.contains("userContextId=") {
            continue;
        }
        // Firefox 142 (schema 16) moved expiry to milliseconds.
        let exp = r[expiry].int().map(|e| if version >= 16 { e / 1000 } else { e });
        out.push(cookie(r[host].text(), r[name].text(), r[value].text(), r[path].text(), r[secure].int().unwrap_or(0) != 0, exp));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/cookies/firefox")
    }

    fn names(c: &[Cookie]) -> Vec<&str> {
        c.iter().map(|c| c.name.as_str()).collect()
    }

    #[test]
    fn filters_by_container() {
        let db = super::super::sqlite::Db::open_path(&dir().join("cookies.sqlite")).unwrap();
        let v = db.user_version();
        assert_eq!(v, 16);
        let t = db.table("moz_cookies").unwrap();
        let all = read_cookies(&t, v, None, false).unwrap();
        assert_eq!(names(&all), ["none", "personal", "work", "eleven"]);
        assert_eq!(all[0].expires, Some(1_755_526_400), "milliseconds from schema 16");
        assert!(all[0].secure && all[0].include_subdomains && !all[2].include_subdomains);
        assert_eq!(names(&read_cookies(&t, v, None, true).unwrap()), ["none"]);
        assert_eq!(names(&read_cookies(&t, v, Some(1), false).unwrap()), ["personal"], "not userContextId=11");
        assert_eq!(names(&read_cookies(&t, v, Some(2), false).unwrap()), ["work"]);
    }

    #[test]
    fn finds_containers_by_name_or_label() {
        let p = dir().join("containers.json");
        assert_eq!(container_id(&p, "Personal").unwrap(), 1);
        assert_eq!(container_id(&p, "userContextPersonal.label").unwrap(), 1);
        assert_eq!(container_id(&p, "Work stuff").unwrap(), 2);
        assert!(container_id(&p, "Nope").unwrap_err().contains("\"Nope\""));
        // Firefox's newer containers.json: the built-in containers carry only their id.
        let p2 = std::env::temp_dir().join(format!("dx-containers-{}.json", std::process::id()));
        std::fs::write(&p2, r#"{"version":8,"identities":[{"userContextId":1,"public":true},{"userContextId":3,"public":true}]}"#).unwrap();
        assert_eq!(container_id(&p2, "banking").unwrap(), 3);
        assert!(container_id(&p2, "Work").is_err());
        std::fs::remove_file(&p2).unwrap();
    }

    #[test]
    fn extracts_from_a_profile_path_with_container() {
        let d = dir();
        let l = extract("firefox", Some(d.to_str().unwrap()), Some("Work stuff")).unwrap();
        assert_eq!(names(&l.cookies), ["work"]);
        assert_eq!(l.source, d.join("cookies.sqlite"));
        let l = extract("firefox", Some(d.to_str().unwrap()), Some("none")).unwrap();
        assert_eq!(names(&l.cookies), ["none"]);
    }

    #[test]
    fn reads_profile_names_from_profiles_ini() {
        let root = std::env::temp_dir().join(format!("dx-ff-ini-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("profiles.ini"),
            "[General]\nStartWithLastProfile=1\n\n[Profile0]\nName=default-release\nIsRelative=1\nPath=ab12.default-release\n",
        )
        .unwrap();
        assert_eq!(profile_from_ini(&root, "default-release"), Some(root.join("ab12.default-release")));
        assert_eq!(profile_from_ini(&root, "other"), None);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
