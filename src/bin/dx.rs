//! `dx` (download anything): a headless command line for scripts and AI agents.
//!
//! It drives `MaglevEngine`, the download engine of the Maglev Android app (https://github.com/Kaos599/Maglev):
//! torrents through librqbit, multi-part file links, HLS and DASH streams. No UI, no Android, no JNI.
//!
//!     cargo build --release
//!
//! Output contract: stdout carries exactly one JSON object, the result. Progress, when asked for, goes to stderr as
//! one JSON object per line. Exit codes: 0 done, 1 failed, 2 bad usage, 3 timed out.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dx_core::{EngineError, MaglevEngine};
use serde_json::{json, Value};

const USAGE: &str = "\
dx: download torrents, file links and HLS/DASH streams from the command line.

USAGE
  dx get  <link> [options]   Download and wait until it is done. Prints one JSON result.
  dx info <link> [options]   Show what a link holds (torrent files, stream qualities, file size).
  dx version

LINK
  magnet:?..., a 40-hex info hash, a .torrent path or URL  -> torrent
  an http(s) URL ending in .m3u8 or .mpd                    -> stream
  any other http(s) URL                                     -> file
  Override the guess with --as torrent|file|stream.

OPTIONS
  -o, --out DIR        Where files go (default: current folder)
      --as KIND        torrent | file | stream
      --name NAME      File name for a file or stream download
      --files 0,2,5    Torrent: download only these file indexes (see `dx info`)
      --quality Q      Stream: best (default) | worst | a height such as 720 (best at or below it)
      --segments N     File: parts downloaded at the same time
      --header 'K: V'  Request header for file and stream links (repeatable): Cookie, Referer, User-Agent, Origin
      --limit KBPS     Download speed limit in KiB/s
      --timeout SECS   Give up after this long (get: default none; info: default 60)
      --progress SECS  Progress line on stderr every SECS seconds (default 5, 0 = off)
      --state DIR      Engine state root (default: $DX_STATE or ~/.local/state/dx)
      --keep-state     Keep this link's engine state after success (default: removed)

EXIT CODES
  0 done   1 failed   2 bad usage   3 timed out
";

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Torrent,
    File,
    Stream,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Kind::Torrent => "torrent",
            Kind::File => "file",
            Kind::Stream => "stream",
        }
    }
}

#[derive(Default, Debug)]
struct Opts {
    cmd: String,
    link: String,
    out: Option<PathBuf>,
    kind: Option<Kind>,
    name: Option<String>,
    files: Option<Vec<u32>>,
    quality: Option<String>,
    segments: Option<u32>,
    headers: Vec<(String, String)>,
    limit_kbps: Option<u64>,
    timeout: Option<u64>,
    progress: Option<u64>,
    state: Option<PathBuf>,
    keep_state: bool,
}

/// The one result line, and the exit code that goes with it.
struct Outcome {
    code: u8,
    value: Value,
}

impl Outcome {
    fn ok(v: Value) -> Self {
        let mut v = v;
        v.as_object_mut().map(|m| m.insert("ok".into(), Value::Bool(true)));
        Outcome { code: 0, value: v }
    }
    fn fail(code: u8, err: &str, message: impl Into<String>) -> Self {
        Outcome { code, value: json!({ "ok": false, "code": err, "message": message.into() }) }
    }
    fn engine(e: EngineError) -> Self {
        let v = serde_json::from_str::<Value>(&e.to_json())
            .unwrap_or_else(|_| json!({ "ok": false, "code": e.code.as_str(), "message": e.message }));
        Outcome { code: 1, value: v }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let outcome = match parse_args(&args) {
        // Asked for help: the usage text, nothing else.
        Err(msg) if msg.is_empty() => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        // A mistake: one JSON line like every other result, and a short hint for a person.
        Err(msg) => {
            eprintln!("dx: {msg}. Run `dx --help` for usage.");
            Outcome::fail(2, "USAGE", msg)
        }
        Ok(o) => run(o),
    };
    println!("{}", outcome.value);
    ExitCode::from(outcome.code)
}

fn parse_args(args: &[String]) -> Result<Opts, String> {
    let mut o = Opts::default();
    let mut it = args.iter();
    let cmd = it.next().ok_or_else(String::new)?;
    match cmd.as_str() {
        "-h" | "--help" | "help" => return Err(String::new()),
        "version" | "--version" | "-V" => {
            o.cmd = "version".into();
            return Ok(o);
        }
        "get" | "info" => o.cmd = cmd.clone(),
        other => return Err(format!("unknown command `{other}`")),
    }
    let need = |it: &mut std::slice::Iter<String>, flag: &str| -> Result<String, String> {
        it.next().cloned().ok_or_else(|| format!("{flag} needs a value"))
    };
    let num = |s: String, flag: &str| -> Result<u64, String> {
        s.trim().parse::<u64>().map_err(|_| format!("{flag} needs a number, got `{s}`"))
    };
    while let Some(a) = it.next() {
        match a.as_str() {
            "-h" | "--help" => return Err(String::new()),
            "-o" | "--out" => o.out = Some(PathBuf::from(need(&mut it, a)?)),
            "--as" => {
                o.kind = Some(match need(&mut it, a)?.as_str() {
                    "torrent" | "magnet" => Kind::Torrent,
                    "file" | "link" | "http" => Kind::File,
                    "stream" | "hls" | "dash" => Kind::Stream,
                    k => return Err(format!("--as takes torrent, file or stream, got `{k}`")),
                })
            }
            "--name" => o.name = Some(need(&mut it, a)?),
            "--files" => {
                let v = need(&mut it, a)?;
                let mut list = Vec::new();
                for p in v.split(',').map(str::trim).filter(|p| !p.is_empty()) {
                    list.push(p.parse::<u32>().map_err(|_| format!("--files takes indexes like 0,2,5, got `{v}`"))?);
                }
                o.files = Some(list);
            }
            "--quality" => o.quality = Some(need(&mut it, a)?),
            "--segments" => o.segments = Some(num(need(&mut it, a)?, a)? as u32),
            "--header" => {
                let h = need(&mut it, a)?;
                let (k, v) = h.split_once(':').ok_or_else(|| format!("--header takes 'Name: value', got `{h}`"))?;
                // The engine sends only these four; any other name would be dropped without a word.
                if !matches!(k.trim().to_ascii_lowercase().as_str(), "cookie" | "referer" | "user-agent" | "origin") {
                    return Err(format!("--header supports Cookie, Referer, User-Agent and Origin, got `{}`", k.trim()));
                }
                o.headers.push((k.trim().to_string(), v.trim().to_string()));
            }
            "--limit" => o.limit_kbps = Some(num(need(&mut it, a)?, a)?),
            "--timeout" => o.timeout = Some(num(need(&mut it, a)?, a)?),
            "--progress" => o.progress = Some(num(need(&mut it, a)?, a)?),
            "--state" => o.state = Some(PathBuf::from(need(&mut it, a)?)),
            "--keep-state" => o.keep_state = true,
            s if s.starts_with('-') && s.len() > 1 => return Err(format!("unknown option `{s}`")),
            s => {
                if !o.link.is_empty() {
                    return Err(format!("one link per call, got a second one: `{s}`"));
                }
                o.link = s.to_string();
            }
        }
    }
    if o.link.is_empty() {
        return Err(format!("`dx {}` needs a link", o.cmd));
    }
    Ok(o)
}

/// Guesses what a link is. A torrent behind a plain web address can't be told from a file without fetching it, so
/// only a `.torrent` ending counts; `--as torrent` covers the rest.
fn guess_kind(link: &str) -> Kind {
    let l = link.trim().to_ascii_lowercase();
    let path = l.split(['?', '#']).next().unwrap_or("");
    if l.starts_with("magnet:") || (l.len() == 40 && l.chars().all(|c| c.is_ascii_hexdigit())) {
        return Kind::Torrent;
    }
    if path.ends_with(".torrent") {
        return Kind::Torrent;
    }
    if l.starts_with("http://") || l.starts_with("https://") {
        if path.ends_with(".m3u8") || path.ends_with(".mpd") {
            return Kind::Stream;
        }
        return Kind::File;
    }
    Kind::Torrent
}

/// The engine wants an absolute path for a local .torrent file.
fn torrent_source(link: &str) -> String {
    let p = Path::new(link);
    if !link.contains("://") && !link.starts_with("magnet:") && p.exists() {
        if let Ok(abs) = std::fs::canonicalize(p) {
            return abs.to_string_lossy().into_owned();
        }
    }
    link.to_string()
}

/// FNV-1a, so a link maps to the same state folder on every build (std's hasher may change between Rust versions).
fn fnv64(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn state_root(o: &Opts) -> PathBuf {
    if let Some(s) = &o.state {
        return s.clone();
    }
    if let Some(s) = std::env::var_os("DX_STATE").filter(|s| !s.is_empty()) {
        return PathBuf::from(s);
    }
    let base = std::env::var_os("XDG_STATE_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("dx")
}

fn headers_json(o: &Opts) -> Option<Value> {
    if o.headers.is_empty() {
        return None;
    }
    // The engine's own header names (`HeaderOptions`); parse_args lets only these four through.
    let mut m = serde_json::Map::new();
    for (k, v) in &o.headers {
        let key = match k.to_ascii_lowercase().as_str() {
            "user-agent" => "User-Agent",
            "referer" => "Referer",
            "origin" => "Origin",
            _ => "Cookie",
        };
        m.insert(key.into(), v.clone().into());
    }
    Some(Value::Object(m))
}

fn run(o: Opts) -> Outcome {
    if o.cmd == "version" {
        // `MaglevEngine::version` is already JSON (`{"engine":"librqbit","version":"9.1.0"}`).
        let v = MaglevEngine::version();
        let engine = serde_json::from_str::<Value>(&v).unwrap_or(Value::String(v));
        return Outcome::ok(json!({ "version": env!("CARGO_PKG_VERSION"), "engine": engine }));
    }
    let kind = o.kind.unwrap_or_else(|| guess_kind(&o.link));
    let out = match &o.out {
        Some(p) => p.clone(),
        None => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
    };
    if let Err(e) = std::fs::create_dir_all(&out) {
        return Outcome::fail(1, "PERMISSION", format!("can't make the folder {}: {e}", out.display()));
    }
    let out = std::fs::canonicalize(&out).unwrap_or(out);

    // One engine state per (command, link, folder): an interrupted `get` resumes when run again, and two calls for
    // different links never share a session.
    let key = format!("{}\n{}\n{}", o.cmd, o.link.trim(), out.display());
    let session = state_root(&o).join(format!("{:016x}", fnv64(&key)));
    // Port 0: the system picks a free one, so parallel calls don't collide. A finished torrent stops instead of seeding.
    let mut cfg = json!({ "listen_port": 0, "stop_when_done": true, "enable_upnp": false });
    if let Some(k) = o.limit_kbps {
        cfg["download_limit_bps"] = json!(k * 1024);
    }
    let engine = match MaglevEngine::new(&cfg.to_string(), &session.to_string_lossy(), &out.to_string_lossy()) {
        Ok(e) => e,
        Err(e) => return Outcome::engine(e),
    };
    // The two hand-shakes the Android host makes once it is up. A new engine holds every transfer under `startup`
    // until the host lifts it, and counts a folder under the download folder as full until the host says whether it
    // copies finished files elsewhere (-1: it doesn't, so the folder's own free space counts).
    engine.set_target_free(-1);
    if let Err(e) = engine.set_transfers_allowed(true, dx_core::engine::STARTUP_HOLD) {
        let _ = engine.shutdown();
        return Outcome::engine(e);
    }

    let result = if o.cmd == "info" { info(&engine, &o, kind) } else { get(&engine, &o, kind, &out) };

    let _ = engine.shutdown();
    drop(engine);
    // Clean up after a success. A failed or timed-out `get` keeps its state, so running it again picks up where it
    // stopped. The folder is always `<state root>/<16 hex digits>`, built above.
    let finished = result.code == 0 || o.cmd == "info";
    if finished && !o.keep_state && session.file_name().is_some_and(|n| n.len() == 16) {
        let _ = std::fs::remove_dir_all(&session);
    }
    result
}

fn timeout_ms(o: &Opts, default_secs: u64) -> i64 {
    (o.timeout.unwrap_or(default_secs).max(1) * 1000) as i64
}

fn info(engine: &Arc<MaglevEngine>, o: &Opts, kind: Kind) -> Outcome {
    let opts = json!({ "headers": headers_json(o) }).to_string();
    let v = match kind {
        Kind::Torrent => engine
            .resolve_metadata(&torrent_source(&o.link), timeout_ms(o, 60))
            .map(|m| serde_json::to_value(m).unwrap_or(Value::Null)),
        Kind::Stream => engine
            .probe_stream(&o.link, &opts, timeout_ms(o, 60))
            .map(|m| serde_json::to_value(m).unwrap_or(Value::Null)),
        Kind::File => engine
            .probe_url(&o.link, &opts, timeout_ms(o, 60))
            .map(|m| serde_json::to_value(m).unwrap_or(Value::Null)),
    };
    match v {
        Ok(v) => Outcome::ok(json!({ "kind": kind.as_str(), "info": v })),
        Err(e) => Outcome::engine(e),
    }
}

/// Picks the stream variant for `--quality`: best, worst, or the best at or below a height.
fn pick_variant(probe: &Value, quality: &str) -> Option<Value> {
    let mut vs: Vec<Value> = probe["variants"].as_array().cloned().unwrap_or_default();
    if vs.is_empty() {
        return None;
    }
    vs.sort_by_key(|v| v["bandwidth"].as_u64().unwrap_or(0));
    let q = quality.trim().trim_end_matches('p').to_ascii_lowercase();
    match q.as_str() {
        "" | "best" | "max" => vs.last().cloned(),
        "worst" | "min" => vs.first().cloned(),
        h => {
            let h: u64 = h.parse().ok()?;
            let at_or_below: Vec<&Value> =
                vs.iter().filter(|v| v["height"].as_u64().is_some_and(|vh| vh <= h)).collect();
            at_or_below.last().map(|v| (*v).clone()).or_else(|| vs.first().cloned())
        }
    }
}

fn get(engine: &Arc<MaglevEngine>, o: &Opts, kind: Kind, out: &Path) -> Outcome {
    let started = Instant::now();
    let deadline = o.timeout.filter(|t| *t > 0).map(|t| started + Duration::from_secs(t));
    let every = Duration::from_secs(o.progress.unwrap_or(5));

    let (id, picked_up) = match add(engine, o, kind, out) {
        Ok(r) => r,
        Err(r) => return r,
    };

    let mut last_progress = Instant::now();
    let mut muxed: HashSet<String> = HashSet::new();
    let mut resumed = false;
    // A download an earlier run left failed gets one fresh try before its error counts: running the same command
    // again is how a caller says "try again".
    let mut retried = !picked_up;
    loop {
        let list = match engine.list() {
            Ok(l) => l,
            Err(e) => return Outcome::engine(e),
        };
        let item = match kind {
            Kind::Torrent => find(&list["torrents"], &id),
            _ => find(&list["downloads"], &id),
        };
        let Some(item) = item else {
            // A magnet still fetching its metadata can be missing for a moment; anything longer is gone.
            if started.elapsed() > Duration::from_secs(30) {
                return Outcome::fail(1, "NOT_FOUND", "the download disappeared from the engine");
            }
            std::thread::sleep(Duration::from_millis(500));
            continue;
        };

        if !every.is_zero() && last_progress.elapsed() >= every {
            last_progress = Instant::now();
            eprintln!("{}", progress_line(kind, &item, started));
        }

        match kind {
            Kind::Torrent => {
                let state = item["state"].as_str().unwrap_or("");
                if item["finished"].as_bool() == Some(true) || state == "COMPLETED" || state == "SEEDING" {
                    return torrent_done(engine, &id, &item, started);
                }
                if state == "ERROR" {
                    if !retried {
                        retried = true;
                        let _ = engine.resume(&id);
                        std::thread::sleep(Duration::from_millis(500));
                        continue;
                    }
                    return error_from(&item, "the torrent stopped with an error");
                }
                if let Some(h) = item["hold_reason"].as_str().or(item["health"].as_str()) {
                    if state == "PAUSED" {
                        return Outcome::fail(1, "NEEDS_CHOICE", format!("the torrent is held ({h}); pick another --out folder"));
                    }
                }
                if state == "PAUSED" && !resumed {
                    resumed = true;
                    let _ = engine.resume(&id);
                }
            }
            _ => match item["state"].as_str().unwrap_or("") {
                "finished" => return link_done(engine, kind, &id, &item, started),
                "error" if !retried => {
                    retried = true;
                    if let Err(e) = engine.retry_download(&id, false) {
                        return Outcome::engine(e);
                    }
                }
                "error" => return error_from(&item, "the download failed"),
                "needs_link" => {
                    return Outcome::fail(1, "NEEDS_LINK", "the link expired; run again with a fresh link")
                }
                "paused" if !resumed => {
                    resumed = true;
                    let _ = engine.resume_download(&id);
                }
                "verifying" if item["mux_needed"].as_bool() == Some(true) && muxed.insert(id.clone()) => {
                    join_with_ffmpeg(engine, &id, &item);
                }
                _ => {}
            },
        }

        if deadline.is_some_and(|d| Instant::now() >= d) {
            return Outcome {
                code: 3,
                value: json!({
                    "ok": false, "code": "TIMEOUT", "id": id,
                    "message": "timed out; run the same command again to resume",
                    "progress": progress_line(kind, &item, started),
                }),
            };
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

fn find(list: &Value, id: &str) -> Option<Value> {
    list.as_array()?.iter().find(|t| t["id"].as_str() == Some(id)).cloned()
}

/// Adds the link and returns its engine id, and whether it was already there. A link already in this state folder
/// (an earlier, interrupted or failed run) is picked up again rather than refused.
fn add(engine: &Arc<MaglevEngine>, o: &Opts, kind: Kind, out: &Path) -> Result<(String, bool), Outcome> {
    let folder = out.to_string_lossy().into_owned();
    match kind {
        Kind::Torrent => {
            let mut opts = json!({ "output_folder": folder, "sort": false });
            if let Some(f) = &o.files {
                opts["only_files"] = json!(f);
            }
            if let Some(k) = o.limit_kbps {
                opts["down_limit_bps"] = json!(k * 1024);
            }
            match engine.add_torrent(&torrent_source(&o.link), &opts.to_string()) {
                Ok(r) => {
                    if let Some(c) = r.needs_choice.as_deref() {
                        return Err(Outcome::fail(
                            1,
                            "NEEDS_CHOICE",
                            format!("{} already holds files for this torrent ({c}); pick another --out folder", folder),
                        ));
                    }
                    Ok((r.id, false))
                }
                Err(e) if e.id.is_some() && e.code.as_str() == "DUPLICATE" => Ok((e.id.unwrap_or_default(), true)),
                Err(e) => Err(Outcome::engine(e)),
            }
        }
        Kind::File | Kind::Stream => {
            let mut opts = json!({ "folder": folder, "sort": false });
            if let Some(n) = &o.name {
                opts["name"] = json!(n);
            }
            if let Some(s) = o.segments {
                opts["segments"] = json!(s);
            }
            if let Some(k) = o.limit_kbps {
                opts["down_limit_bps"] = json!(k * 1024);
            }
            if let Some(h) = headers_json(o) {
                opts["headers"] = h;
            }
            if kind == Kind::Stream {
                let probe_opts = json!({ "headers": headers_json(o) }).to_string();
                let probe = engine
                    .probe_stream(&o.link, &probe_opts, timeout_ms(o, 60).min(60_000))
                    .map_err(Outcome::engine)?;
                let probe = serde_json::to_value(probe).unwrap_or(Value::Null);
                let variant = pick_variant(&probe, o.quality.as_deref().unwrap_or("best"))
                    .ok_or_else(|| Outcome::fail(1, "NO_VARIANT", "the stream lists no video or audio to save"))?;
                // The best separate audio track, when the stream has any.
                let audio_id = probe["audio_tracks"]
                    .as_array()
                    .and_then(|a| a.iter().max_by_key(|t| t["bandwidth"].as_u64().unwrap_or(0)))
                    .and_then(|t| t["id"].as_str().map(str::to_string));
                opts["stream"] = json!({ "kind": probe["kind"], "variant_id": variant["id"], "audio_id": audio_id });
            }
            match engine.add_download(&o.link, &opts.to_string()) {
                Ok(r) => Ok((r.id, false)),
                Err(e) if e.id.as_deref().is_some_and(|i| !i.is_empty()) && e.code.as_str() == "DUPLICATE" => {
                    Ok((e.id.unwrap_or_default(), true))
                }
                Err(e) => Err(Outcome::engine(e)),
            }
        }
    }
}

/// Does what Android's muxer does on the phone: `<name>.part` rewrapped into `<name>` (one MPEG-TS stream into an
/// MP4), or `<name>.video.part` + `<name>.audio.part` joined into `<name>`. With no ffmpeg on PATH, a rewrap is told
/// it failed, and the engine keeps the stream as a `.ts` file instead.
fn join_with_ffmpeg(engine: &Arc<MaglevEngine>, id: &str, item: &Value) {
    let (Some(folder), Some(name)) = (item["folder"].as_str(), item["name"].as_str()) else {
        let _ = engine.finish_mux(id, false, "the download has no folder or name");
        return;
    };
    let dir = Path::new(folder);
    let target = dir.join(name);
    let video = dir.join(format!("{name}.video.part"));
    let audio = dir.join(format!("{name}.audio.part"));
    let single = dir.join(format!("{name}.part"));
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"]);
    if item["extract_audio"].as_bool() == Some(true) {
        let _ = engine.finish_mux(id, false, "audio extraction isn't supported by the CLI");
        return;
    } else if video.is_file() && audio.is_file() {
        cmd.arg("-i").arg(&video).arg("-i").arg(&audio).args(["-map", "0:v:0", "-map", "1:a:0", "-c", "copy"]);
    } else if single.is_file() {
        cmd.arg("-i").arg(&single).args(["-map", "0", "-c", "copy"]);
    } else {
        let _ = engine.finish_mux(id, false, "A downloaded part is missing");
        return;
    }
    cmd.arg(&target).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    match cmd.output() {
        Ok(r) if r.status.success() && target.is_file() => {
            let _ = engine.finish_mux(id, true, "");
        }
        Ok(r) => {
            let _ = std::fs::remove_file(&target);
            let msg = String::from_utf8_lossy(&r.stderr).lines().last().unwrap_or("ffmpeg failed").to_string();
            let _ = engine.finish_mux(id, false, &msg);
        }
        Err(_) => {
            let _ = engine.finish_mux(id, false, "ffmpeg isn't installed, so the parts can't be joined");
        }
    }
}

fn progress_line(kind: Kind, item: &Value, started: Instant) -> Value {
    let (done, total, bps, eta) = match kind {
        Kind::Torrent => (
            item["progress_bytes"].as_u64(),
            item["included_bytes"].as_u64().filter(|b| *b > 0).or(item["total_bytes"].as_u64()),
            item["down_bps"].as_u64(),
            item["eta_secs"].as_i64(),
        ),
        _ => (item["downloaded"].as_u64(), item["size"].as_u64(), item["down_bps"].as_u64(), item["eta"].as_i64()),
    };
    let mut v = json!({
        "event": "progress",
        "kind": kind.as_str(),
        "state": item["state"],
        "name": item["name"],
        "done_bytes": done,
        "total_bytes": total,
        "bps": bps,
        "eta_secs": eta.filter(|e| *e >= 0),
        "elapsed_secs": started.elapsed().as_secs(),
    });
    if kind == Kind::Torrent {
        v["peers"] = item["peers_live"].clone();
    }
    if let Some(s) = item.get("stream").filter(|s| !s.is_null()) {
        v["segments"] = json!([s["segments_done"], s["segments_total"]]);
    }
    v
}

fn error_from(item: &Value, fallback: &str) -> Outcome {
    let e = &item["error"];
    let code = e["code"].as_str().unwrap_or("FAILED").to_string();
    let message = e["message"].as_str().or(e.as_str()).unwrap_or(fallback).to_string();
    Outcome { code: 1, value: json!({ "ok": false, "code": code, "message": message, "id": item["id"] }) }
}

fn torrent_done(engine: &Arc<MaglevEngine>, id: &str, item: &Value, started: Instant) -> Outcome {
    let folder = item["output_folder"].as_str().unwrap_or("").to_string();
    let files: Vec<String> = match engine.detail(id) {
        Ok(d) => d
            .files
            .iter()
            .filter(|f| f.included)
            .map(|f| Path::new(&folder).join(&f.path).to_string_lossy().into_owned())
            .collect(),
        Err(_) => Vec::new(),
    };
    let bytes = item["included_bytes"].as_u64().filter(|b| *b > 0).or(item["total_bytes"].as_u64());
    // Out of the session, files kept: the next call starts clean and nothing seeds in the background.
    let _ = engine.delete(id, false);
    Outcome::ok(json!({
        "kind": "torrent",
        "id": id,
        "name": item["name"],
        "folder": folder,
        "files": files,
        "bytes": bytes,
        "secs": started.elapsed().as_secs(),
    }))
}

fn link_done(engine: &Arc<MaglevEngine>, kind: Kind, id: &str, item: &Value, started: Instant) -> Outcome {
    let folder = item["folder"].as_str().unwrap_or("");
    let name = item["name"].as_str().unwrap_or("");
    let path = Path::new(folder).join(name);
    let bytes = std::fs::metadata(&path).map(|m| m.len()).ok().or(item["size"].as_u64());
    let _ = engine.remove_download(id, false);
    Outcome::ok(json!({
        "kind": kind.as_str(),
        "id": id,
        "name": name,
        "folder": folder,
        "files": [path.to_string_lossy()],
        "bytes": bytes,
        "secs": started.elapsed().as_secs(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guesses_the_kind_of_a_link() {
        assert_eq!(guess_kind("magnet:?xt=urn:btih:abc"), Kind::Torrent);
        assert_eq!(guess_kind("0123456789abcdef0123456789abcdef01234567"), Kind::Torrent);
        assert_eq!(guess_kind("https://x.org/a.torrent?dl=1"), Kind::Torrent);
        assert_eq!(guess_kind("./ubuntu.torrent"), Kind::Torrent);
        assert_eq!(guess_kind("https://cdn.x/v/master.m3u8?t=1"), Kind::Stream);
        assert_eq!(guess_kind("https://cdn.x/v/manifest.mpd"), Kind::Stream);
        assert_eq!(guess_kind("https://x.org/file.zip"), Kind::File);
    }

    #[test]
    fn picks_a_stream_quality() {
        let p = json!({ "variants": [
            { "id": "a", "height": 360, "bandwidth": 800 },
            { "id": "b", "height": 1080, "bandwidth": 5000 },
            { "id": "c", "height": 720, "bandwidth": 2500 },
        ]});
        assert_eq!(pick_variant(&p, "best").unwrap()["id"], "b");
        assert_eq!(pick_variant(&p, "worst").unwrap()["id"], "a");
        assert_eq!(pick_variant(&p, "720p").unwrap()["id"], "c");
        assert_eq!(pick_variant(&p, "1000").unwrap()["id"], "c");
        assert_eq!(pick_variant(&p, "100").unwrap()["id"], "a");
        assert!(pick_variant(&json!({ "variants": [] }), "best").is_none());
    }

    #[test]
    fn parses_arguments() {
        let a: Vec<String> = ["get", "magnet:?x", "-o", "/tmp/x", "--files", "0, 2", "--header", "Referer: https://a/"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let o = parse_args(&a).unwrap();
        assert_eq!(o.files, Some(vec![0, 2]));
        assert_eq!(o.headers, vec![("Referer".to_string(), "https://a/".to_string())]);
        assert!(parse_args(&["get".to_string()]).is_err());
        assert!(parse_args(&["get".into(), "a".into(), "b".into()]).is_err());
    }

    #[test]
    fn state_folder_is_stable() {
        assert_eq!(fnv64("abc"), 0xe71fa2190541574b);
    }
}
