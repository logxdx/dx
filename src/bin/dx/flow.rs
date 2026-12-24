//! What happens around each download of a `dx get` call: yt-dlp's download archive, credentials from the command
//! line or `.netrc`, pauses between downloads, the file's time from the server (`--mtime`, `--remote-time`),
//! aria2's event hooks and session file, `--list-subs`, and waiting for a scheduled video.

use crate::args::{Input, Opts};
use dx_core::extract::{ExtractError, Http, Media};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

// ---- download archive ---------------------------------------------------------------------------------------------

/// yt-dlp's `--download-archive FILE`: one `extractor id` line per video downloaded.
pub struct Archive {
    path: PathBuf,
    ids: HashSet<String>,
}

/// The archive line of a video, as yt-dlp writes it: the extractor key in lower case (`youtube`, `vimeo`, `kickvod`)
/// and the video id.
pub fn archive_id(extractor: &str, id: &str) -> String {
    format!("{} {}", extractor.replace(':', "").to_ascii_lowercase(), id)
}

impl Archive {
    pub fn load(path: &Path) -> Result<Archive, String> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(format!("--download-archive {}: {e}", path.display())),
        };
        let ids = text.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect();
        Ok(Archive { path: path.to_path_buf(), ids })
    }

    pub fn has(&self, id: &str) -> bool {
        self.ids.contains(id)
    }

    /// Adds a line (once) and appends it to the file.
    pub fn record(&mut self, id: &str) -> Result<(), String> {
        if !self.ids.insert(id.to_string()) {
            return Ok(());
        }
        if let Some(d) = self.path.parent().filter(|d| !d.as_os_str().is_empty()) {
            let _ = std::fs::create_dir_all(d);
        }
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&self.path).map_err(|e| format!("{}: {e}", self.path.display()))?;
        writeln!(f, "{id}").map_err(|e| format!("{}: {e}", self.path.display()))
    }
}

// ---- credentials --------------------------------------------------------------------------------------------------

/// The login for `host` in a `.netrc` file: its `machine` entry, else `default`.
pub fn netrc_lookup(text: &str, host: &str) -> Option<(String, Option<String>)> {
    let mut tokens = text.split_whitespace();
    let (mut found, mut default) = (None, None);
    let mut cur: Option<(bool, Option<String>, Option<String>)> = None; // (is default?, login, password)
    let mut cur_host = String::new();
    let mut flush = |cur: &mut Option<(bool, Option<String>, Option<String>)>, cur_host: &str| {
        if let Some((is_default, Some(login), pass)) = cur.take() {
            if is_default {
                default.get_or_insert((login, pass));
            } else if cur_host.eq_ignore_ascii_case(host) {
                found.get_or_insert((login, pass));
            }
        }
    };
    while let Some(t) = tokens.next() {
        match t {
            "machine" => {
                flush(&mut cur, &cur_host);
                cur_host = tokens.next().unwrap_or("").to_string();
                cur = Some((false, None, None));
            }
            "default" => {
                flush(&mut cur, &cur_host);
                cur_host.clear();
                cur = Some((true, None, None));
            }
            "login" => {
                if let Some(c) = cur.as_mut() {
                    c.1 = tokens.next().map(str::to_string);
                }
            }
            "password" => {
                if let Some(c) = cur.as_mut() {
                    c.2 = tokens.next().map(str::to_string);
                }
            }
            "account" => {
                tokens.next();
            }
            // A macro runs to the next empty line; dx doesn't run them, and skips to the next entry.
            "macdef" => {
                flush(&mut cur, &cur_host);
                cur = None;
            }
            _ => {}
        }
    }
    flush(&mut cur, &cur_host);
    found.or(default)
}

/// `url` with `user`/`pass` in it, when it has none of its own (FTP, SFTP and HTTP basic auth all read them there).
pub fn with_credentials(url: &str, user: &str, pass: Option<&str>) -> String {
    let Ok(mut u) = url::Url::parse(url) else { return url.to_string() };
    if !u.username().is_empty() || u.password().is_some() || u.cannot_be_a_base() {
        return url.to_string();
    }
    if u.set_username(user).is_err() {
        return url.to_string();
    }
    if let Some(p) = pass {
        let _ = u.set_password(Some(p));
    }
    u.to_string()
}

/// The link with the command line's login (`-u`/`-p`, `--http-user`...) or `.netrc`'s (`--netrc`), for a plain file,
/// FTP or SFTP link.
pub fn login_url(o: &Opts, url: &str) -> String {
    if let Some(user) = &o.username {
        return with_credentials(url, user, o.password.as_deref());
    }
    if o.netrc {
        let path = o.netrc_location.clone().unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".netrc"));
        // yt-dlp's `--netrc-location` may name a folder holding `.netrc`.
        let path = if path.is_dir() { path.join(".netrc") } else { path };
        let host = url::Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_default();
        if let Some((user, pass)) = std::fs::read_to_string(&path).ok().and_then(|t| netrc_lookup(&t, &host)) {
            return with_credentials(url, &user, pass.as_deref());
        }
    }
    url.to_string()
}

// ---- pauses -------------------------------------------------------------------------------------------------------

/// A number in `[a, b]` from a small xorshift seeded by the clock (no `rand` crate for one number per download).
pub fn random_between(a: f64, b: f64) -> f64 {
    if b <= a {
        return a;
    }
    let seed = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1) | 1;
    let mut x = seed ^ (std::process::id() as u64).rotate_left(32);
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    a + (b - a) * ((x >> 11) as f64 / (1u64 << 53) as f64)
}

/// yt-dlp's `--sleep-interval` (and `--max-sleep-interval`): the pause before each download.
pub fn pause_before_download(o: &Opts) {
    let Some(min) = o.sleep_interval.filter(|s| *s > 0.0) else { return };
    let secs = random_between(min, o.max_sleep_interval.unwrap_or(min).max(min));
    if o.progress != Some(0) {
        crate::out::event(&json!({"event": "sleep", "secs": (secs * 100.0).round() / 100.0}));
    }
    std::thread::sleep(Duration::from_secs_f64(secs));
}

/// A deterministic order for `--playlist-random` from the clock (Fisher–Yates over xorshift).
pub fn shuffle<T>(v: &mut [T]) {
    let mut x = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(7) | 1;
    for i in (1..v.len()).rev() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        v.swap(i, (x % (i as u64 + 1)) as usize);
    }
}

// ---- the file's time from the server ------------------------------------------------------------------------------

/// The server's `Last-Modified` for `url` (a one-byte ranged GET, which every server that serves files answers).
pub async fn last_modified(http: &Http, url: &str, headers: &BTreeMap<String, String>) -> Option<SystemTime> {
    let mut req = http.client().get(url).header("Range", "bytes=0-0").header("Accept-Encoding", "identity");
    for (k, v) in headers {
        req = req.header(k.as_str(), v.as_str());
    }
    let r = req.send().await.ok()?;
    let lm = r.headers().get("last-modified")?.to_str().ok()?.to_string();
    crate::filter::parse_http_date(&lm)
}

/// Sets the time of `path` (modified and accessed) to `t`.
pub fn set_file_time(path: &Path, t: SystemTime) -> Result<(), String> {
    let f = std::fs::OpenOptions::new().write(true).open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    f.set_times(std::fs::FileTimes::new().set_modified(t).set_accessed(t)).map_err(|e| format!("{}: {e}", path.display()))
}

/// aria2's `--conditional-get`: false when the server says the file at `url` is not newer than `local`
/// (`304 Not Modified` to `If-Modified-Since`).
pub async fn newer_than(http: &Http, url: &str, headers: &BTreeMap<String, String>, local: &Path) -> bool {
    let Ok(mtime) = std::fs::metadata(local).and_then(|m| m.modified()) else { return true };
    let mut req = http
        .client()
        .get(url)
        .header("Range", "bytes=0-0")
        .header("Accept-Encoding", "identity")
        .header("If-Modified-Since", crate::filter::http_date(mtime));
    for (k, v) in headers {
        req = req.header(k.as_str(), v.as_str());
    }
    match req.send().await {
        Ok(r) if r.status().as_u16() == 304 => false,
        // A server that ignores the header: compare its Last-Modified with the file's time ourselves.
        Ok(r) => match r.headers().get("last-modified").and_then(|v| v.to_str().ok()).and_then(crate::filter::parse_http_date) {
            Some(remote) => remote > mtime,
            None => true,
        },
        Err(_) => true,
    }
}

// ---- aria2's event hooks and session file -------------------------------------------------------------------------

/// aria2's `--on-download-complete`/`--on-download-error`: COMMAND run with the download's id, its number of files
/// and the first file's path, as aria2 passes them (not through a shell).
pub fn run_hook(cmd: &str, r: &Value) -> Result<(), String> {
    let files = r["files"].as_array().cloned().unwrap_or_default();
    let first = files.first().and_then(|f| f.as_str()).map(str::to_string).or_else(|| {
        let (f, n) = (r["folder"].as_str()?, r["name"].as_str()?);
        Some(Path::new(f).join(n).to_string_lossy().into_owned())
    });
    let gid = r["id"].as_str().map(str::to_string).unwrap_or_else(|| format!("{:016x}", crate::fnv64(r["input"].as_str().unwrap_or(""))));
    let status = std::process::Command::new(cmd)
        .arg(gid)
        .arg(files.len().max(1).to_string())
        .arg(first.unwrap_or_default())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .status()
        .map_err(|e| format!("{cmd}: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{cmd} exited with {status}"))
    }
}

/// aria2's `--save-session FILE`: the downloads that failed or didn't finish, in aria2's input-file format (each
/// link with its mirrors on one line, `dir=`, `out=`, `checksum=` and `select-file=` below), so `-i FILE` takes them
/// up again.
pub fn session_text(results: &[Value], inputs: &[Input], o: &Opts) -> String {
    let mut s = String::new();
    let mut seen = HashSet::new();
    for r in results.iter().filter(|r| r["ok"].as_bool() != Some(true)) {
        let Some(link) = r["input"].as_str() else { continue };
        if !seen.insert(link.to_string()) {
            continue;
        }
        let input = inputs.iter().find(|i| i.link == link);
        let mut line = link.to_string();
        for m in input.map(|i| i.mirrors.clone()).unwrap_or_default() {
            line += &format!("\t{m}");
        }
        s += &line;
        s.push('\n');
        let dir = r["folder"].as_str().map(str::to_string).or_else(|| input.and_then(|i| i.dir.clone()).or(o.dir.clone()).map(|d| d.to_string_lossy().into_owned()));
        if let Some(d) = dir {
            s += &format!(" dir={d}\n");
        }
        if let Some(n) = input.and_then(|i| i.out.clone()).or_else(|| r["name"].as_str().filter(|n| !n.is_empty()).map(str::to_string)) {
            s += &format!(" out={n}\n");
        }
        if let Some(c) = input.and_then(|i| i.checksum.clone()).or(o.checksum.clone()) {
            s += &format!(" checksum={c}\n");
        }
        if let Some(f) = input.and_then(|i| i.files.clone()).or(o.files.clone()) {
            s += &format!(" select-file={}\n", f.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(","));
        }
    }
    s
}

// ---- sites --------------------------------------------------------------------------------------------------------

/// Whether an extraction failed because the video isn't out yet (a scheduled premiere or live stream).
pub fn not_yet(e: &ExtractError) -> bool {
    if e.code != "VIDEO_UNAVAILABLE" {
        return false;
    }
    let m = e.message.to_ascii_lowercase();
    ["will begin", "premieres in", "premiere will", "scheduled", "upcoming", "live event will", "is offline", "not started", "starts in"]
        .iter()
        .any(|p| m.contains(p))
}

/// `--yes-playlist` on a YouTube watch link that names a playlist too: the playlist's link.
pub fn playlist_link(link: &str) -> Option<String> {
    let u = url::Url::parse(link).ok()?;
    let host = u.host_str()?.trim_start_matches("www.").trim_start_matches("m.").trim_start_matches("music.");
    if !(host == "youtube.com" || host == "youtu.be") {
        return None;
    }
    let list = u.query_pairs().find(|(k, _)| k == "list").map(|(_, v)| v.into_owned())?;
    Some(format!("https://www.youtube.com/playlist?list={list}"))
}

/// yt-dlp's `--list-subs` tables (for stderr; stdout gets the JSON).
pub fn subs_table(m: &Media) -> String {
    let mut s = String::new();
    let mut table = |what: &str, pool: &BTreeMap<String, Vec<dx_core::extract::Subtitle>>| {
        if pool.is_empty() {
            s += &format!("[info] {} has no {what}\n", m.id);
            return;
        }
        s += &format!("[info] Available {what} for {}:\n", m.id);
        let name_w = pool.values().filter_map(|l| l.first().and_then(|x| x.name.as_ref()).map(|n| n.chars().count())).max().unwrap_or(4).max(4);
        let lang_w = pool.keys().map(|k| k.chars().count()).max().unwrap_or(8).max(8);
        s += &format!("{:<lang_w$} {:<name_w$} Formats\n", "Language", "Name");
        for (lang, list) in pool {
            let name = list.first().and_then(|x| x.name.clone()).unwrap_or_default();
            let fmts: Vec<&str> = list.iter().map(|x| x.ext.as_str()).collect();
            s += &format!("{lang:<lang_w$} {name:<name_w$} {}\n", fmts.join(", "));
        }
    };
    table("automatic captions", &m.automatic_captions);
    table("subtitles", &m.subtitles);
    s
}

/// The JSON `--list-subs` prints: each language's name and formats.
pub fn subs_json(m: &Media) -> Value {
    let pool = |p: &BTreeMap<String, Vec<dx_core::extract::Subtitle>>| -> Value {
        p.iter().map(|(k, l)| (k.clone(), json!({"name": l.first().and_then(|x| x.name.clone()), "formats": l.iter().map(|x| x.ext.clone()).collect::<Vec<_>>()}))).collect::<serde_json::Map<_, _>>().into()
    };
    json!({"id": m.id, "title": m.title, "subtitles": pool(&m.subtitles), "automatic_captions": pool(&m.automatic_captions)})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_lines() {
        let dir = std::env::temp_dir().join(format!("dx-archive-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p = dir.join("a.txt");
        let mut a = Archive::load(&p).unwrap();
        assert!(!a.has("youtube abc"));
        a.record(&archive_id("youtube", "abc")).unwrap();
        a.record(&archive_id("Kick:VOD", "9")).unwrap();
        a.record("youtube abc").unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "youtube abc\nkickvod 9\n");
        assert!(Archive::load(&p).unwrap().has("kickvod 9"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn netrc_and_credentials() {
        let t = "machine ftp.example.org login alice password s3cret\n\ndefault login anon password x@y\nmachine other login bob";
        assert_eq!(netrc_lookup(t, "ftp.example.org"), Some(("alice".into(), Some("s3cret".into()))));
        assert_eq!(netrc_lookup(t, "other"), Some(("bob".into(), None)));
        assert_eq!(netrc_lookup(t, "nowhere"), Some(("anon".into(), Some("x@y".into()))));
        assert_eq!(with_credentials("ftp://h/a.iso", "u", Some("p@ss")), "ftp://u:p%40ss@h/a.iso");
        assert_eq!(with_credentials("ftp://me@h/a.iso", "u", Some("p")), "ftp://me@h/a.iso");
        let o = Opts { username: Some("u".into()), password: Some("p".into()), ..Default::default() };
        assert_eq!(login_url(&o, "https://h/f.bin"), "https://u:p@h/f.bin");
    }

    #[test]
    fn session_file_lists_what_failed() {
        let inputs = vec![
            Input { link: "https://a/x.iso".into(), mirrors: vec!["https://b/x.iso".into()], checksum: Some("sha-256=ab".into()), ..Default::default() },
            Input { link: "https://a/ok.bin".into(), ..Default::default() },
        ];
        let results = vec![
            json!({"ok": false, "code": "TIMEOUT", "input": "https://a/x.iso", "folder": "/dl", "name": "x.iso"}),
            json!({"ok": true, "input": "https://a/ok.bin"}),
        ];
        let s = session_text(&results, &inputs, &Opts::default());
        assert_eq!(s, "https://a/x.iso\thttps://b/x.iso\n dir=/dl\n out=x.iso\n checksum=sha-256=ab\n");
        // aria2's input format reads it back.
        let back = crate::args::parse_input_text(&s).unwrap();
        assert_eq!(back[0].mirrors, vec!["https://b/x.iso".to_string()]);
        assert_eq!(back[0].out.as_deref(), Some("x.iso"));
    }

    #[test]
    fn upcoming_and_playlist_links() {
        assert!(not_yet(&ExtractError::unavailable("This live event will begin in 3 hours.")));
        assert!(not_yet(&ExtractError::unavailable("Premieres in 10 minutes")));
        assert!(!not_yet(&ExtractError::unavailable("Video unavailable")));
        assert_eq!(playlist_link("https://www.youtube.com/watch?v=abc&list=PL1").as_deref(), Some("https://www.youtube.com/playlist?list=PL1"));
        assert_eq!(playlist_link("https://www.youtube.com/watch?v=abc"), None);
        let r = random_between(2.0, 3.0);
        assert!((2.0..=3.0).contains(&r));
        let mut v: Vec<u32> = (0..20).collect();
        shuffle(&mut v);
        v.sort();
        assert_eq!(v, (0..20).collect::<Vec<_>>());
    }

    #[test]
    fn subs_listing() {
        let mut m = Media { id: "x1".into(), ..Default::default() };
        m.subtitles.insert("en".into(), vec![dx_core::extract::Subtitle { url: "u".into(), ext: "vtt".into(), name: Some("English".into()) }, dx_core::extract::Subtitle { url: "u".into(), ext: "srt".into(), name: None }]);
        let t = subs_table(&m);
        assert!(t.contains("[info] x1 has no automatic captions"));
        assert!(t.contains("[info] Available subtitles for x1:\nLanguage Name    Formats\nen       English vtt, srt\n"), "{t}");
        assert_eq!(subs_json(&m)["subtitles"]["en"]["formats"], json!(["vtt", "srt"]));
    }
}
