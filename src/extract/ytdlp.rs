//! yt-dlp's own extractors (about 1,750, unchanged Python from `vendor/yt-dlp`) for links no Rust extractor here
//! takes. They run in an embedded RustPython interpreter, so dx stays one Rust binary with no Python on the machine.
//!
//! - The code is packed into the binary by `build.rs` and unpacked once into `<cache>/dx/yt-dlp-<pack id>/`.
//! - One thread owns the interpreter (it is not `Send`) and serves extractions one at a time.
//! - `vendor/yt-dlp/dx_bridge.py` picks the extractor, keeps dx's rules (no geo-bypass, no crawler User-Agent, no DRM)
//!   and answers in dx's own JSON shape (`Media`, `Playlist` or a link), so nothing here knows about any site.
//! - `DX_NO_YTDLP=1` turns it off.

use super::{ExtractError, Extracted, Http, Media, Playlist, Result};
use serde_json::{json, Value};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::{mpsc, Mutex, OnceLock};

/// The most playlist entries yt-dlp reads (`--playlist-end`, `-I`); 0 is all.
static PLAYLIST_LIMIT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub fn set_playlist_limit(n: usize) {
    PLAYLIST_LIMIT.store(n, std::sync::atomic::Ordering::Relaxed);
}

static PACK: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/ytdlp.pack.gz"));
const PACK_ID: &str = env!("DX_YTDLP_PACK_ID");

fn cache_root() -> PathBuf {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(PathBuf::from))
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("dx")
}

/// The unpacked code's directory, unpacked now if this build's pack isn't there yet.
fn unpack() -> std::result::Result<PathBuf, String> {
    let root = cache_root();
    let dir = root.join(format!("yt-dlp-{PACK_ID}"));
    if dir.join(".complete").exists() {
        return Ok(dir);
    }
    let tmp = root.join(format!("yt-dlp-{PACK_ID}.tmp{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let mut raw = Vec::new();
    flate2::read::GzDecoder::new(PACK).read_to_end(&mut raw).map_err(|e| format!("yt-dlp pack: {e}"))?;
    let mut i = 0usize;
    let take = |i: &mut usize, n: usize| -> std::result::Result<&[u8], String> {
        let s = raw.get(*i..*i + n).ok_or("yt-dlp pack is cut short")?;
        *i += n;
        Ok(s)
    };
    while i < raw.len() {
        let n = u32::from_le_bytes(take(&mut i, 4)?.try_into().unwrap()) as usize;
        let rel = std::str::from_utf8(take(&mut i, n)?).map_err(|_| "yt-dlp pack: bad path")?.to_string();
        let n = u32::from_le_bytes(take(&mut i, 4)?.try_into().unwrap()) as usize;
        let data = take(&mut i, n)?;
        // Paths come from this build only, but stay inside the directory all the same.
        let rp = Path::new(&rel);
        if rp.components().any(|c| !matches!(c, Component::Normal(_))) {
            return Err(format!("yt-dlp pack: path {rel} leaves its directory"));
        }
        let p = tmp.join(rp);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("can't write {}: {e}", parent.display()))?;
        }
        std::fs::write(&p, data).map_err(|e| format!("can't write {}: {e}", p.display()))?;
    }
    std::fs::write(tmp.join(".complete"), PACK_ID).map_err(|e| e.to_string())?;
    match std::fs::rename(&tmp, &dir) {
        Ok(()) => {
            // Earlier builds' unpacked code is not needed any more.
            for e in std::fs::read_dir(&root).into_iter().flatten().flatten() {
                let n = e.file_name().to_string_lossy().into_owned();
                if n.starts_with("yt-dlp-") && e.path() != dir && !n.contains(".tmp") {
                    let _ = std::fs::remove_dir_all(e.path());
                }
            }
            Ok(dir)
        }
        // Another dx unpacked it at the same time.
        Err(_) if dir.join(".complete").exists() => {
            let _ = std::fs::remove_dir_all(&tmp);
            Ok(dir)
        }
        Err(e) => Err(format!("can't move {} into place: {e}", tmp.display())),
    }
}

struct Job {
    url: String,
    opts: String,
    reply: mpsc::Sender<std::result::Result<String, String>>,
}

fn worker() -> Option<&'static Mutex<mpsc::Sender<Job>>> {
    static W: OnceLock<Option<Mutex<mpsc::Sender<Job>>>> = OnceLock::new();
    W.get_or_init(|| {
        if std::env::var_os("DX_NO_YTDLP").is_some() {
            return None;
        }
        let dir = match unpack() {
            Ok(d) => d,
            Err(e) => {
                eprintln!("dx: the yt-dlp extractors are off: {e}");
                return None;
            }
        };
        let (tx, rx) = mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("dx-ytdlp".into())
            .stack_size(256 << 20)
            .spawn(move || serve(dir, rx))
            .ok()?;
        Some(Mutex::new(tx))
    })
    .as_ref()
}

fn serve(dir: PathBuf, rx: mpsc::Receiver<Job>) {
    use rustpython::InterpreterBuilderExt;
    use rustpython_vm::{AsObject, TryFromObject};
    let mut settings = rustpython_vm::Settings::default();
    settings.path_list = vec![dir.to_string_lossy().into_owned()];
    // yt-dlp reads sys.argv[0] (its program name).
    settings.argv = vec!["dx".into()];
    settings.import_site = false;
    settings.user_site_directory = false;
    settings.ignore_environment = true;
    settings.install_signal_handlers = false;
    settings.safe_path = true;
    let interp = rustpython_vm::InterpreterBuilder::new().settings(settings).init_stdlib().interpreter();
    for job in rx {
        let r = interp.enter(|vm| {
            let call = || -> rustpython_vm::PyResult<String> {
                let m = vm.import("dx_bridge", 0)?;
                let f = m.get_attr("extract", vm)?;
                let out = f.call((job.url.clone(), job.opts.clone()), vm)?;
                String::try_from_object(vm, out)
            };
            call().map_err(|e| {
                let mut s = String::new();
                let _ = vm.write_exception(&mut s, &e);
                let _ = e.as_object();
                s
            })
        });
        let _ = job.reply.send(r);
    }
}

/// dx's request settings for yt-dlp: User-Agent and headers, proxy, cookies (in a private file read by this call).
fn opts_for(http: &Http) -> (Value, Option<PathBuf>) {
    let mut headers = serde_json::Map::new();
    headers.insert("User-Agent".into(), json!(http.user_agent));
    for (k, v) in &http.extra_headers {
        headers.insert(k.clone(), json!(v));
    }
    let mut o = json!({ "headers": headers, "socket_timeout": 30 });
    let limit = PLAYLIST_LIMIT.load(std::sync::atomic::Ordering::Relaxed);
    if limit > 0 {
        o["limit"] = json!(limit);
    }
    if let Some(p) = &http.proxy {
        o["proxy"] = json!(p);
    }
    let mut file = None;
    if let Some(txt) = http.cookies_txt() {
        let p = cache_root().join(format!("ytdlp-cookies-{}.txt", std::process::id()));
        if write_private(&p, &txt).is_ok() {
            o["cookiefile"] = json!(p.to_string_lossy());
            file = Some(p);
        }
    }
    (o, file)
}

fn write_private(p: &Path, text: &str) -> std::io::Result<()> {
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    std::io::Write::write_all(&mut o.open(p)?, text.as_bytes())
}

/// dx's error code for the bridge's code (the codes are `&'static str`).
fn code(c: &str) -> &'static str {
    match c {
        "DRM_PROTECTED" => "DRM_PROTECTED",
        "LOGIN_REQUIRED" => "LOGIN_REQUIRED",
        "GEO_RESTRICTED" => "GEO_RESTRICTED",
        "UNSUPPORTED_URL" => "UNSUPPORTED_URL",
        "NOT_FOUND" => "NOT_FOUND",
        "HTTP_FORBIDDEN" => "HTTP_FORBIDDEN",
        "HTTP_STATUS" => "HTTP_STATUS",
        "NETWORK" => "NETWORK",
        "VIDEO_UNAVAILABLE" => "VIDEO_UNAVAILABLE",
        "FORMAT_UNAVAILABLE" => "FORMAT_UNAVAILABLE",
        _ => "EXTRACTOR_FAILED",
    }
}

/// Reads the bridge's answer. `None` when no yt-dlp extractor takes the link.
fn read(answer: &str) -> Option<Result<Extracted>> {
    let v: Value = match serde_json::from_str(answer) {
        Ok(v) => v,
        Err(e) => return Some(Err(ExtractError::new("EXTRACTOR_FAILED", format!("yt-dlp bridge answered badly: {e}")))),
    };
    if let Some(e) = v.get("error") {
        let c = e["code"].as_str().unwrap_or("");
        if c == "NO_EXTRACTOR" {
            return None;
        }
        return Some(Err(ExtractError::new(code(c), e["message"].as_str().unwrap_or("yt-dlp failed").to_string())));
    }
    let bad = |e: serde_json::Error| ExtractError::new("EXTRACTOR_FAILED", format!("yt-dlp bridge answered badly: {e}"));
    Some(match v["_type"].as_str() {
        Some("url") => Ok(Extracted::Url { url: v["url"].as_str().unwrap_or_default().to_string() }),
        Some("playlist") => serde_json::from_value::<Playlist>(v).map(Extracted::Playlist).map_err(bad),
        _ => serde_json::from_value::<Media>(v).map(Extracted::Video).map_err(bad),
    })
}

/// Extracts `url` with yt-dlp's extractor for it. `None` when none takes it (or the embedded interpreter is off).
pub async fn extract(http: &Http, url: &str) -> Option<Result<Extracted>> {
    let tx = worker()?;
    let (o, cookie_file) = opts_for(http);
    let (rtx, rrx) = mpsc::channel();
    tx.lock().ok()?.send(Job { url: url.to_string(), opts: o.to_string(), reply: rtx }).ok()?;
    let answer = tokio::task::spawn_blocking(move || rrx.recv()).await.ok()?.ok();
    if let Some(f) = cookie_file {
        let _ = std::fs::remove_file(f);
    }
    match answer? {
        Ok(json) => read(&json),
        Err(trace) => {
            if std::env::var_os("DX_TIMING").is_some() {
                eprintln!("yt-dlp: {trace}");
            }
            Some(Err(ExtractError::new("EXTRACTOR_FAILED", format!("yt-dlp crashed: {}", trace.lines().last().unwrap_or("")))))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers() {
        assert!(read(r#"{"error":{"code":"NO_EXTRACTOR","message":"x"}}"#).is_none());
        let e = read(r#"{"error":{"code":"LOGIN_REQUIRED","message":"sign in"}}"#).unwrap().unwrap_err();
        assert_eq!((e.code, e.message.as_str()), ("LOGIN_REQUIRED", "sign in"));
        assert_eq!(read(r#"{"error":{"code":"WHATEVER","message":"x"}}"#).unwrap().unwrap_err().code, "EXTRACTOR_FAILED");
        match read(r#"{"_type":"url","url":"https://a.test/v"}"#).unwrap().unwrap() {
            Extracted::Url { url } => assert_eq!(url, "https://a.test/v"),
            _ => panic!(),
        }
        let v = r#"{"_type":"video","id":"1","title":"T","extractor":"x","webpage_url":"https://a.test/1",
            "formats":[{"format_id":"hls","url":"https://a.test/m.m3u8","ext":"mp4","protocol":"m3u8"},
                       {"format_id":"720","url":"https://a.test/v.mp4","ext":"mp4","protocol":"https","height":720}]}"#;
        match read(v).unwrap().unwrap() {
            Extracted::Video(m) => {
                assert_eq!(m.formats.len(), 2);
                assert_eq!(m.formats[0].protocol, super::super::Protocol::M3u8);
                assert_eq!(m.formats[1].height, Some(720));
            }
            _ => panic!(),
        }
        let p = r#"{"_type":"playlist","id":"p","title":"P","extractor":"x","webpage_url":"","entries":[{"url":"https://a.test/1"}]}"#;
        assert!(matches!(read(p).unwrap().unwrap(), Extracted::Playlist(pl) if pl.entries.len() == 1));
    }
}
