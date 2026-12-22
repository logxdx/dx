//! `dx` (download anything): torrents, magnets, file links, HLS/DASH streams and video sites from one command, built
//! for scripts and AI agents. It drives `MaglevEngine`, the download engine of the Maglev Android app
//! (https://github.com/Kaos599/Maglev), and dx's own Rust site extractors.
//!
//! Output contract: stdout carries exactly one JSON object, the result (except the yt-dlp style printing modes
//! `-j`, `-g`, `-F`, `--print`, which print what they name). Progress goes to stderr as NDJSON. Exit codes: 0 done,
//! 1 failed, 2 bad usage, 3 timed out.

mod args;
mod filter;
mod flow;
mod metalink;
mod mux;
mod post;
mod run;
mod serve;
mod site;

use args::{guess_kind, Input, Kind, Opts, USAGE};
use dx_core::extract::{self, select::Pick, Extracted, Http, HttpOptions, Media};
use dx_core::MaglevEngine;
use run::{JobSpec, Produced};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

/// The one result line, and the exit code that goes with it.
pub struct Outcome {
    pub code: u8,
    pub value: Value,
}

impl Outcome {
    pub fn ok(v: Value) -> Self {
        let mut v = v;
        if let Some(m) = v.as_object_mut() {
            m.insert("ok".into(), Value::Bool(true));
        }
        Outcome { code: 0, value: v }
    }
    pub fn fail(code: u8, err: &str, message: impl Into<String>) -> Self {
        Outcome { code, value: json!({ "ok": false, "code": err, "message": message.into() }) }
    }
}

fn main() -> ExitCode {
    // `DX_LOG=info` (or `dx_core=debug`, any tracing filter): the engine's log on stderr, with times.
    if let Ok(filter) = std::env::var("DX_LOG") {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::new(filter))
            .with_writer(std::io::stderr)
            .with_timer(tracing_subscriber::fmt::time::uptime())
            .try_init();
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let outcome = match args::parse_args(&args) {
        Err(msg) if msg.is_empty() => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(msg) => {
            eprintln!("dx: {msg}. Run `dx --help` for usage.");
            Outcome::fail(2, "USAGE", msg)
        }
        Ok(o) => run(o),
    };
    if !outcome.value.is_null() {
        println!("{}", outcome.value);
    }
    ExitCode::from(outcome.code)
}

/// FNV-1a, so a call maps to the same state folder on every build.
pub fn fnv64(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

pub fn state_root(o: &Opts) -> PathBuf {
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

/// The download folder: `--dir`, or `-o` when it names an existing folder, else the current folder.
fn base_dir(o: &Opts) -> PathBuf {
    let d = o
        .dir
        .clone()
        .or_else(|| o.output.as_ref().filter(|p| p.ends_with('/') || Path::new(p).is_dir()).map(PathBuf::from))
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let _ = std::fs::create_dir_all(&d);
    std::fs::canonicalize(&d).unwrap_or(d)
}

/// `-o` as a template or file name (not when it named the folder).
fn output_name(o: &Opts) -> Option<String> {
    o.output.clone().filter(|p| !(p.ends_with('/') || Path::new(p).is_dir()))
}

pub struct Engine {
    pub engine: Arc<MaglevEngine>,
    session: PathBuf,
    root: PathBuf,
}

/// Starts an engine with its own state folder for this call (so an interrupted call resumes and parallel calls
/// don't collide) and the DHT routing table shared across calls (so magnets don't start cold).
pub fn start_engine(o: &Opts, key: &str, default_dir: &Path) -> Result<Engine, Outcome> {
    let root = state_root(o);
    let session = root.join(format!("{:016x}", fnv64(key)));
    if o.no_continue && session.file_name().is_some_and(|n| n.len() == 16) {
        // `--no-continue`: this call's saved downloads start over (the DHT table is shared and stays).
        let _ = std::fs::remove_dir_all(&session);
    }
    let _ = std::fs::create_dir_all(&session);
    apply_globals(o);
    let shared_dht = root.join("dht.json");
    if shared_dht.is_file() && !session.join("dht.json").exists() {
        let _ = std::fs::copy(&shared_dht, session.join("dht.json"));
    }
    let seeding = o.seed_ratio.is_some() || o.seed_time_mins.is_some();
    let mut cfg = json!({
        "listen_port": o.listen_port.unwrap_or(0),
        "stop_when_done": !seeding,
        "enable_upnp": o.upnp,
        // aria2's `--bt-max-peers` (0 = no limit).
        "max_connections_per_torrent": o.bt_max_peers.unwrap_or(200),
        "max_active_downloads": o.jobs.unwrap_or(5).max(1),
        "dht_listen_port": o.dht_listen_port.unwrap_or(0),
    });
    if let Some(b) = o.limit_bps {
        cfg["download_limit_bps"] = json!(b);
    }
    if let Some(r) = o.seed_ratio {
        cfg["seed_ratio_limit"] = json!(r);
    }
    if let Some(t) = o.seed_time_mins {
        cfg["seed_time_limit_mins"] = json!(t);
    }
    if let Some(p) = &o.proxy {
        cfg["proxy_url"] = json!(p);
    }
    if let Some(n) = o.max_tries {
        dx_core::http_dl::machine::set_max_attempts(n);
    }
    if let Some(w) = o.retry_wait {
        dx_core::http_dl::rules::set_retry_wait(std::time::Duration::from_secs(w as u64));
    }
    if let Some(c) = o.connect_timeout.filter(|c| *c > 0) {
        dx_core::http_dl::driver::set_connect_timeout(std::time::Duration::from_secs(c as u64));
    }
    let engine = MaglevEngine::new(&cfg.to_string(), &session.to_string_lossy(), &default_dir.to_string_lossy())
        .map_err(|e| Outcome { code: 1, value: serde_json::from_str(&e.to_json()).unwrap_or(json!({"ok":false})) })?;
    // The two hand-shakes the Android host makes once it is up: lift the startup hold, and say finished files are
    // not copied elsewhere (-1), so a folder's own free space counts.
    engine.set_target_free(-1);
    if let Err(e) = engine.set_transfers_allowed(true, dx_core::engine::STARTUP_HOLD) {
        let _ = engine.shutdown();
        return Err(Outcome::fail(1, e.code.as_str(), e.message));
    }
    Ok(Engine { engine, session, root })
}

/// The process-wide settings the command line gives the engine and the extractors.
fn apply_globals(o: &Opts) {
    use dx_core::http_dl::driver;
    if let Some(k) = o.min_split_size {
        driver::set_min_split_size(k);
    }
    if let Some(f) = o.file_allocation.as_deref() {
        driver::set_file_allocation(match f {
            "none" => driver::FileAllocation::None,
            "trunc" => driver::FileAllocation::Trunc,
            _ => driver::FileAllocation::Falloc,
        });
    }
    driver::set_hold_every_existing(o.existing_policy() != args::Existing::Default);
    if let Some(s) = o.sleep_requests.filter(|s| *s > 0.0) {
        dx_core::extract::http::set_request_pause(std::time::Duration::from_secs_f64(s));
    }
    // yt-dlp's playlist extractors page only as far as the entries asked for.
    if let Some(n) = playlist_reach(o) {
        dx_core::extract::ytdlp::set_playlist_limit(n);
    }
}

/// The last playlist entry `--playlist-end` / `-I` can ask for, or `None` when it is open-ended (or counts from the
/// end).
fn playlist_reach(o: &args::Opts) -> Option<usize> {
    let from_items = o.playlist_items.as_deref().and_then(|spec| {
        let mut max = 0usize;
        for part in spec.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            if part.starts_with('-') || part.ends_with([':', '-']) || part.contains("::") {
                return None;
            }
            for n in part.split([':', '-']) {
                max = max.max(n.trim().parse::<usize>().ok()?);
            }
        }
        (max > 0).then_some(max)
    });
    match (from_items, o.playlist_end) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

pub fn stop_engine(e: Engine, clean: bool, keep: bool) {
    let _ = e.engine.shutdown();
    drop(e.engine);
    let dht = e.session.join("dht.json");
    if dht.is_file() {
        let _ = std::fs::copy(&dht, e.root.join("dht.json"));
    }
    // The folder is always `<state root>/<16 hex digits>`, made above.
    if clean && !keep && e.session.file_name().is_some_and(|n| n.len() == 16) {
        let _ = std::fs::remove_dir_all(&e.session);
    }
}

fn http_for(o: &Opts) -> Result<Http, Outcome> {
    let mut headers = o.headers.clone();
    if let Some(r) = &o.referer {
        headers.push(("Referer".into(), r.clone()));
    }
    Http::new(&HttpOptions {
        proxy: o.proxy.clone(),
        user_agent: o.user_agent.clone(),
        cookies_file: o.cookies.clone(),
        cookies_from_browser: o.cookies_from_browser.clone(),
        headers,
        timeout_secs: Some(60),
        geo_country: None,
    })
    .map_err(|e| Outcome::fail(2, e.code, e.message))
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("tokio runtime")
}

fn run(o: Opts) -> Outcome {
    match o.cmd.as_str() {
        "version" => {
            let v = MaglevEngine::version();
            let engine = serde_json::from_str::<Value>(&v).unwrap_or(Value::String(v));
            Outcome::ok(json!({ "version": env!("CARGO_PKG_VERSION"), "engine": engine }))
        }
        // `dx extractors URL...`: whether a dedicated extractor (not the generic page scan) claims each link.
        "extractors" if !o.inputs.is_empty() => Outcome::ok(json!({
            "claims": o.inputs.iter().map(|i| (i.link.clone(), json!(extract::sites::claims(&i.link)))).collect::<serde_json::Map<String, Value>>()
        })),
        "extractors" => Outcome::ok(json!({ "extractors": extract::sites::NAMES })),
        "audio" => {
            let file = PathBuf::from(&o.inputs[0].link);
            let started = std::time::Instant::now();
            let q = o.audio_quality.as_deref().map(dx_core::mux::audio::parse_quality).transpose();
            let tags = o.embed_metadata.then(|| dx_core::mux::audio::Tags {
                title: file.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(),
                ..Default::default()
            });
            match q.and_then(|q| dx_core::mux::audio::extract(&file, o.audio_format.as_deref().unwrap_or("best"), q, tags.as_ref())) {
                // The input stays: this command converts, it doesn't clean up.
                Ok(x) => {
                    Outcome::ok(json!({
                        "files": [x.path.to_string_lossy()],
                        "bytes": std::fs::metadata(&x.path).map(|m| m.len()).ok(),
                        "audio": {"codec": x.codec, "converted": x.encoded},
                        "secs": started.elapsed().as_secs_f64(),
                    }))
                }
                Err(e) => Outcome::fail(1, "AUDIO_FAILED", e),
            }
        }
        "mux" => {
            let p = |i: usize| PathBuf::from(&o.inputs[i].link);
            let started = std::time::Instant::now();
            let last = o.inputs.len() - 1;
            let done = if last == 1 { dx_core::mux::remux_single(&p(0), &p(1)) } else { dx_core::mux::join_av(&p(0), &p(1), &p(2)) };
            match done {
                Ok(()) => Outcome::ok(json!({
                    "files": [p(last).to_string_lossy()],
                    "bytes": std::fs::metadata(p(last)).map(|m| m.len()).ok(),
                    "secs": started.elapsed().as_secs_f64(),
                })),
                Err(e) => Outcome::fail(1, "MUX_FAILED", e),
            }
        }
        "info" => info(&o),
        "serve" => serve::run(&o),
        _ => get(&o),
    }
}

fn kind_of(o: &Opts, input: &Input) -> Kind {
    let k = input.kind.or(o.kind).unwrap_or_else(|| guess_kind(&input.link));
    // aria2's `--follow-torrent=false` and `--follow-metalink=false`: the .torrent or .meta4 file itself is the
    // download.
    let remote = input.link.contains("://");
    match k {
        Kind::Torrent if remote && o.follow_torrent.as_deref() == Some("false") && !input.link.starts_with("magnet:") => Kind::File,
        Kind::Metalink if remote && o.follow_metalink.as_deref() == Some("false") => Kind::File,
        k => k,
    }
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

fn err_value(e: &extract::ExtractError, input: &str) -> Value {
    json!({"ok": false, "code": e.code, "message": e.message, "input": input})
}

/// A link that is really a stream manifest becomes a one-format media item, so it goes through selection like a
/// site's streams do.
fn stream_media(link: &str) -> Media {
    let proto = if link.to_ascii_lowercase().split('?').next().unwrap_or("").ends_with(".mpd") {
        extract::Protocol::Dash
    } else {
        extract::Protocol::M3u8
    };
    let stem = link.split(['?', '#']).next().unwrap_or(link).trim_end_matches('/').rsplit('/').next().unwrap_or("stream");
    let stem = stem.rsplit_once('.').map(|(s, _)| s).unwrap_or(stem).to_string();
    Media {
        id: stem.clone(),
        title: stem,
        extractor: "stream".into(),
        webpage_url: link.to_string(),
        formats: vec![extract::Format { format_id: "stream".into(), url: link.to_string(), ext: "mp4".into(), protocol: proto, ..Default::default() }],
        ..Default::default()
    }
}

/// `--print`, `-j`, `-g`, `-F` and friends: the call prints instead of downloading.
fn printing(o: &Opts) -> bool {
    o.dump_json || o.dump_single_json || o.get_url || o.list_formats || o.list_subs || !o.print.is_empty() || o.simulate
}

/// Something to turn into a download. `origin` is the index of the command-line link it came from
/// (`--break-per-input`).
enum Pending {
    Input(Input, usize),
    Entry { url: String, playlist: String, playlist_id: String, index: usize, count: usize, dir: Option<PathBuf>, origin: usize },
    /// A video read from a saved info JSON (`--load-info-json` of a playlist).
    Media { media: Box<Media>, dir: Option<PathBuf>, origin: usize },
}

/// What a `dx get` call keeps across its downloads.
#[derive(Default)]
pub struct Shared {
    archive: Option<flow::Archive>,
    /// Videos that passed the filters (yt-dlp's count for `--max-downloads`).
    processed: usize,
    /// Why no further download starts: `max-downloads`, `break-on-existing`, `break-match-filters`,
    /// `abort-on-error`.
    stop: Option<&'static str>,
    /// Command-line links whose remaining entries are skipped (`--break-on-existing --break-per-input`).
    broken: std::collections::HashSet<usize>,
}

struct Ctx<'a> {
    o: &'a Opts,
    http: Http,
    rt: tokio::runtime::Runtime,
    base: PathBuf,
    queue: VecDeque<Pending>,
    printed: Vec<Value>,
    single_json: Option<Value>,
    title_filter: Option<regex::Regex>,
    shared: std::rc::Rc<std::cell::RefCell<Shared>>,
}

/// What happens to each result as it comes: the file's time from the server, the archive line, `--exec`, aria2's
/// hooks, `-i` and `--abort-on-error`.
fn finish_result(o: &Opts, http: &Http, rt: &tokio::runtime::Runtime, shared: &std::cell::RefCell<Shared>, r: &mut Value) {
    let (mtime, archive) = match r.as_object_mut() {
        Some(m) => (m.remove("_mtime"), m.remove("_archive")),
        None => (None, None),
    };
    // yt-dlp's `-i`: a post-processing failure doesn't fail the download (its file is there).
    if o.ignore_errors && r["code"].as_str() == Some("POSTPROCESS_FAILED") {
        let msg = r["message"].clone();
        if let Some(m) = r.as_object_mut() {
            m.remove("code");
            m.remove("message");
            m.insert("ok".into(), json!(true));
            m.entry("warnings").or_insert(json!([])).as_array_mut().map(|w| w.push(msg));
        }
    }
    let ok = r["ok"].as_bool() == Some(true);
    if ok {
        if let (Some(m), Some(path)) = (mtime.filter(|_| o.mtime), r["files"][0].as_str().map(PathBuf::from)) {
            let headers: std::collections::BTreeMap<String, String> = serde_json::from_value(m["headers"].clone()).unwrap_or_default();
            match m["url"].as_str().and_then(|u| rt.block_on(flow::last_modified(http, u, &headers))) {
                Some(t) => {
                    if let Err(e) = flow::set_file_time(&path, t) {
                        r["warnings"] = json!([e]);
                    } else {
                        r["mtime"] = json!(t.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0));
                    }
                }
                None => {}
            }
        }
        if let Some(id) = archive.as_ref().and_then(|a| a.as_str()) {
            if let Some(a) = shared.borrow_mut().archive.as_mut() {
                if let Err(e) = a.record(id) {
                    r["warnings"] = json!([e]);
                }
            }
        }
        if !o.exec.is_empty() {
            run_exec(&o.exec, r);
        }
    }
    let downloaded = r["files"].as_array().is_some_and(|f| !f.is_empty()) && r.get("skipped").is_none();
    if r["ok"].as_bool() == Some(true) {
        if let Some(cmd) = o.on_download_complete.as_deref().filter(|_| downloaded) {
            if let Err(e) = flow::run_hook(cmd, r) {
                r["warnings"] = json!([format!("--on-download-complete: {e}")]);
            }
        }
    } else {
        if let Some(cmd) = o.on_download_error.as_deref() {
            let _ = flow::run_hook(cmd, r);
        }
        if o.abort_on_error {
            shared.borrow_mut().stop.get_or_insert("abort-on-error");
        }
    }
}

fn get(o: &Opts) -> Outcome {
    let base = base_dir(o);
    let http = match http_for(o) {
        Ok(h) => h,
        Err(e) => return e,
    };
    let archive = match o.download_archive.as_deref().map(flow::Archive::load).transpose() {
        Ok(a) => a,
        Err(e) => return Outcome::fail(2, "USAGE", e),
    };
    let shared = std::rc::Rc::new(std::cell::RefCell::new(Shared { archive, ..Default::default() }));
    let hook_http = match http_for(o) {
        Ok(h) => h,
        Err(e) => return e,
    };
    let hook_rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("tokio runtime");
    let key = format!(
        "get\n{}\n{}\n{}",
        o.inputs.iter().map(|i| i.link.trim()).collect::<Vec<_>>().join("\n"),
        base.display(),
        o.format.clone().unwrap_or_default()
    );
    let t0 = std::time::Instant::now();
    let timing = std::env::var_os("DX_TIMING").is_some();
    let eng = match start_engine(o, &key, &base) {
        Ok(e) => e,
        Err(e) => return e,
    };
    if timing {
        eprintln!("timing: engine up {:?}", t0.elapsed());
    }
    let title_filter = match o.match_title.as_deref().map(regex::Regex::new) {
        Some(Ok(r)) => Some(r),
        Some(Err(e)) => return Outcome::fail(2, "USAGE", format!("--match-title: {e}")),
        None => None,
    };
    let single = o.inputs.len() == 1;
    let mut ctx = Ctx {
        o,
        http,
        rt: runtime(),
        base,
        queue: o.inputs.iter().cloned().enumerate().map(|(i, x)| Pending::Input(x, i)).collect(),
        printed: Vec::new(),
        single_json: None,
        title_filter,
        shared: shared.clone(),
    };
    let engine = eng.engine.clone();
    let mut produced_jobs = 0usize;
    let (results, timed_out) = run::run_all(
        &engine,
        o,
        || loop {
            if ctx.shared.borrow().stop.is_some() {
                return None;
            }
            let p = ctx.queue.pop_front()?;
            if let Some(x) = produce(&mut ctx, &engine, p) {
                if matches!(x, Produced::Job { .. }) {
                    produced_jobs += 1;
                    // yt-dlp's `--sleep-interval`: a pause before each download (the first included).
                    if o.sleep_interval.is_some() {
                        flow::pause_before_download(o);
                    }
                }
                return Some(x);
            }
        },
        |r| finish_result(o, &hook_http, &hook_rt, &shared, r),
    );
    if let Some(p) = &o.save_session {
        // aria2 writes the file on every exit, empty when nothing is left to do.
        if let Err(e) = std::fs::write(p, flow::session_text(&results, &o.inputs, o)) {
            eprintln!("dx: --save-session {}: {e}", p.display());
        }
    }
    let stopped = shared.borrow().stop;
    let mut out = finish(o, &mut ctx, results, timed_out, single && produced_jobs <= 1, eng);
    if let Some(s) = stopped {
        // A printing run that went well prints only its lines; the exit status says it stopped.
        if !out.value.is_null() {
            out.value["stopped"] = json!(s);
        }
        // yt-dlp's exit status when --max-downloads, --break-on-existing or --break-match-filters ended the run.
        if out.code == 0 && s != "abort-on-error" {
            out.code = 101;
        }
    }
    out
}

/// The call's outcome once every job ended.
fn finish(o: &Opts, ctx: &mut Ctx, results: Vec<Value>, timed_out: bool, single: bool, eng: Engine) -> Outcome {
    let timing = std::env::var_os("DX_TIMING").is_some();
    let t0 = std::time::Instant::now();
    let ok = results.iter().all(|r| r["ok"].as_bool() == Some(true)) && !timed_out;
    if timing {
        eprintln!("timing: jobs done {:?}", t0.elapsed());
    }
    stop_engine(eng, ok, o.keep_state);
    if timing {
        eprintln!("timing: engine stopped {:?}", t0.elapsed());
    }

    if printing(o) {
        // The printing modes write their own lines; the JSON summary is only for failures.
        for line in &ctx.printed {
            match line {
                Value::String(s) => println!("{s}"),
                v => println!("{v}"),
            }
        }
        if let Some(j) = ctx.single_json.take() {
            println!("{j}");
        }
        let failed: Vec<Value> = results.into_iter().filter(|r| r["ok"].as_bool() != Some(true)).collect();
        if failed.is_empty() {
            return Outcome { code: 0, value: Value::Null };
        }
        return run::summarize(failed, timed_out, true);
    }
    run::summarize(results, timed_out, single)
}

/// A path quoted for `sh`.
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// yt-dlp's `--exec`: each command run through `sh -c` for a finished download, `{}` (or `%(filepath)q`) replaced by
/// its quoted path, or the path added at the end when the command names neither. A command that fails marks the
/// result failed (`EXEC_FAILED`); the file stays.
fn run_exec(cmds: &[String], r: &mut Value) {
    if r["ok"].as_bool() != Some(true) {
        return;
    }
    let Some(path) = r["files"][0].as_str().map(String::from) else { return };
    let q = sh_quote(&path);
    for cmd in cmds {
        let line = if cmd.contains("{}") || cmd.contains("%(filepath)q") {
            cmd.replace("%(filepath)q", &q).replace("{}", &q)
        } else {
            format!("{cmd} {q}")
        };
        let out = std::process::Command::new("sh").arg("-c").arg(&line).stdin(std::process::Stdio::null()).output();
        match out {
            Ok(o) if o.status.success() => {}
            Ok(o) => {
                r["ok"] = json!(false);
                r["code"] = json!("EXEC_FAILED");
                r["message"] = json!(format!("--exec `{cmd}` exited with {}: {}", o.status, String::from_utf8_lossy(&o.stderr).trim()));
                return;
            }
            Err(e) => {
                r["ok"] = json!(false);
                r["code"] = json!("EXEC_FAILED");
                r["message"] = json!(format!("--exec `{cmd}`: {e}"));
                return;
            }
        }
    }
    r["exec"] = json!(cmds.len());
}

/// Turns one pending item into a job, a known result, or nothing (a playlist that queued its entries).
fn produce(ctx: &mut Ctx, engine: &Arc<MaglevEngine>, p: Pending) -> Option<Produced> {
    let o = ctx.o;
    let origin = match &p {
        Pending::Input(_, i) | Pending::Entry { origin: i, .. } | Pending::Media { origin: i, .. } => *i,
    };
    if ctx.shared.borrow().broken.contains(&origin) {
        // `--break-on-existing --break-per-input`: the rest of this link's entries are skipped.
        return None;
    }
    match p {
        Pending::Media { media, dir, origin } => {
            let input = media.webpage_url.clone();
            Some(media_job(ctx, engine, *media, &input, dir, origin))
        }
        Pending::Input(input, _) if input.info_json => load_info_json(ctx, engine, input, origin),
        Pending::Input(mut input, _) => {
            let kind = kind_of(o, &input);
            let folder = input.dir.clone().map(|d| ctx.base.join(d)).unwrap_or_else(|| ctx.base.clone());
            match kind {
                Kind::Torrent => {
                    if printing(o) {
                        return Some(Produced::Done(json!({"ok":true,"input":input.link,"kind":"torrent","skipped":"printing mode"})));
                    }
                    let mut source = torrent_source(&input.link);
                    // aria2's `--follow-torrent=true` (its default) keeps the .torrent file it downloaded; `mem`, dx's
                    // default, reads it without saving it.
                    if o.follow_torrent.as_deref() == Some("true") && (input.link.starts_with("http://") || input.link.starts_with("https://")) {
                        match save_torrent_file(ctx, &input.link, &folder) {
                            Ok(p) => source = p.to_string_lossy().into_owned(),
                            Err(e) => return Some(Produced::Done(json!({"ok":false,"code":"NETWORK","message":e,"input":input.link}))),
                        }
                    }
                    Some(Produced::Job {
                        spec: JobSpec::Torrent { source, folder, files: input.files.clone().or(o.files.clone()) },
                        extra: Default::default(),
                        input: input.link,
                    })
                }
                Kind::File => Some(file_job(ctx, input, folder)),
                Kind::Ftp | Kind::Sftp => {
                    if printing(o) {
                        return Some(Produced::Done(json!({"ok":true,"input":input.link,"kind":kind.as_str(),"skipped":"printing mode"})));
                    }
                    let name = input.out.clone().or_else(|| if o.inputs.len() == 1 { output_name(o) } else { None });
                    let url = flow::login_url(o, &input.link);
                    if o.no_continue {
                        // `--no-continue`: without its resume record the FTP/SFTP client starts the file over.
                        let default = if kind == Kind::Sftp { dx_core::sftp::default_name(&input.link) } else { dx_core::ftp::default_name(&input.link) };
                        if let Some(n) = name.clone().or(default) {
                            let _ = std::fs::remove_file(folder.join(format!("{n}.dx-ftp.json")));
                        }
                    }
                    Some(Produced::Job {
                        spec: JobSpec::Ftp { url, folder, name, checksum: input.checksum.clone().or(o.checksum.clone()) },
                        extra: Default::default(),
                        input: input.link,
                    })
                }
                Kind::Metalink => {
                    let text = if input.link.contains("://") {
                        ctx.rt.block_on(ctx.http.get_text(&input.link, &[])).map(|(_, t)| t).map_err(|e| e.to_string())
                    } else {
                        std::fs::read_to_string(&input.link).map_err(|e| format!("{}: {e}", input.link))
                    };
                    match text.and_then(|t| metalink::parse(&t)) {
                        Ok(files) => {
                            // Its files, in order, before the next link; each inside the metalink's own --dir, if any.
                            for mut f in files.into_iter().rev() {
                                if let Some(d) = &input.dir {
                                    f.dir = Some(f.dir.map(|x| d.join(x)).unwrap_or_else(|| d.clone()));
                                }
                                ctx.queue.push_front(Pending::Input(f, origin));
                            }
                            None
                        }
                        Err(e) => Some(Produced::Done(json!({"ok":false,"code":"BAD_METALINK","message":e,"input":input.link}))),
                    }
                }
                Kind::Stream => {
                    let mut media = stream_media(&input.link);
                    if let Some(n) = &input.out {
                        media.title = n.clone();
                    }
                    Some(media_job(ctx, engine, media, &input.link, input.dir.clone(), origin))
                }
                Kind::Site => {
                    // `--yes-playlist` on a watch link inside a playlist: the playlist.
                    if o.yes_playlist {
                        if let Some(pl) = flow::playlist_link(&input.link) {
                            input.link = pl;
                        }
                    }
                    let extracted = extract_waiting(ctx, &input.link);
                    match extracted {
                        Ok(Extracted::Video(m)) => Some(media_job(ctx, engine, m, &input.link, input.dir.clone(), origin)),
                        Ok(Extracted::Playlist(pl)) => {
                            queue_playlist(ctx, pl, input.dir.clone(), origin);
                            None
                        }
                        Ok(Extracted::Url { url }) => Some(Produced::Done(json!({"ok":false,"code":"UNSUPPORTED_URL","message":format!("only an embed of {url}"),"input":input.link}))),
                        // A link that isn't a page or a media file (a zip behind a script URL): download it as is.
                        Err(e) if e.code == "UNSUPPORTED_URL" && o.kind.is_none() && is_not_html(ctx, &input.link) => Some(file_job(ctx, input, folder)),
                        Err(e) => Some(Produced::Done(err_value(&e, &input.link))),
                    }
                }
            }
        }
        Pending::Entry { url, playlist, playlist_id, index, count, dir, origin } => match extract_waiting(ctx, &url) {
            Ok(Extracted::Video(mut m)) => {
                m.playlist = Some(playlist);
                m.playlist_id = Some(playlist_id);
                m.playlist_index = Some(index);
                m.playlist_count = Some(count);
                Some(media_job(ctx, engine, m, &url, dir, origin))
            }
            Ok(Extracted::Playlist(pl)) => {
                queue_playlist(ctx, pl, dir, origin);
                None
            }
            Ok(Extracted::Url { url: u }) => Some(Produced::Done(json!({"ok":false,"code":"UNSUPPORTED_URL","message":format!("only an embed of {u}"),"input":url}))),
            Err(e) => Some(Produced::Done(err_value(&e, &url))),
        },
    }
}

/// Extracts `url`; with `--wait-for-video MIN[-MAX]`, a scheduled premiere or live stream that isn't on yet is read
/// again after a wait (a random time in the range, as yt-dlp waits when the start time isn't known), until it is.
fn extract_waiting(ctx: &Ctx, url: &str) -> extract::Result<Extracted> {
    loop {
        let r = ctx.rt.block_on(extract::extract(&ctx.http, url));
        let Some((min, max)) = ctx.o.wait_for_video else { return r };
        match &r {
            Err(e) if flow::not_yet(e) => {
                let secs = flow::random_between(min as f64, max.unwrap_or(min).max(min) as f64).max(1.0);
                if ctx.o.progress != Some(0) {
                    eprintln!("{}", json!({"event": "wait_for_video", "input": url, "secs": secs.round(), "reason": e.message}));
                }
                std::thread::sleep(std::time::Duration::from_secs_f64(secs));
            }
            _ => return r,
        }
    }
}

/// aria2's `--follow-torrent=true`: the .torrent file saved in the folder, then its contents downloaded.
fn save_torrent_file(ctx: &Ctx, link: &str, folder: &Path) -> Result<PathBuf, String> {
    let bytes = ctx.rt.block_on(async {
        let r = ctx.http.client().get(link).send().await.map_err(|e| e.to_string())?.error_for_status().map_err(|e| e.to_string())?;
        r.bytes().await.map_err(|e| e.to_string())
    })?;
    let name = dx_core::http_dl::content_disposition::filename_from_url(link).unwrap_or_else(|| "download.torrent".into());
    let name = dx_core::http_dl::content_disposition::sanitize_filename(&name);
    let _ = std::fs::create_dir_all(folder);
    let path = folder.join(name);
    std::fs::write(&path, &bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}

/// yt-dlp's `--load-info-json FILE`: the download from a saved info JSON (`--write-info-json`, `-j`, `-J`) without
/// reading the page again. A playlist's entries that carry their formats go straight to download; the others are
/// read from their links.
fn load_info_json(ctx: &mut Ctx, engine: &Arc<MaglevEngine>, input: Input, origin: usize) -> Option<Produced> {
    let fail = |m: String| Some(Produced::Done(json!({"ok": false, "code": "BAD_INFO_JSON", "message": m, "input": input.link})));
    let text = match std::fs::read_to_string(&input.link) {
        Ok(t) => t,
        Err(e) => return fail(format!("{}: {e}", input.link)),
    };
    let v: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => return fail(format!("{}: not JSON ({e})", input.link)),
    };
    if v["_type"].as_str() == Some("playlist") {
        let entries = v["entries"].as_array().cloned().unwrap_or_default();
        let (title, id) = (v["title"].as_str().unwrap_or("").to_string(), v["id"].as_str().unwrap_or("").to_string());
        let n = entries.len();
        // `-I`, `--playlist-start/end`, `--playlist-reverse` and `--playlist-random` as for a playlist read from its page.
        let mut picked = site::playlist_indexes(ctx.o, n);
        if ctx.o.playlist_reverse {
            picked.reverse();
        }
        if ctx.o.playlist_random {
            flow::shuffle(&mut picked);
        }
        for i in picked.into_iter().rev().map(|k| k - 1) {
            let e = entries[i].clone();
            let item = if e.get("formats").is_some_and(|f| f.is_array()) {
                match serde_json::from_value::<Media>(e) {
                    Ok(m) => Pending::Media { media: Box::new(m), dir: input.dir.clone(), origin },
                    Err(_) => continue,
                }
            } else {
                let Some(url) = e["url"].as_str().or(e["webpage_url"].as_str()) else { continue };
                Pending::Entry { url: url.to_string(), playlist: title.clone(), playlist_id: id.clone(), index: i + 1, count: n, dir: input.dir.clone(), origin }
            };
            ctx.queue.push_front(item);
        }
        return None;
    }
    match serde_json::from_value::<Media>(v) {
        Ok(m) => {
            let link = if m.webpage_url.is_empty() { input.link.clone() } else { m.webpage_url.clone() };
            Some(media_job(ctx, engine, m, &link, input.dir.clone(), origin))
        }
        Err(e) => fail(format!("{}: not a video's info JSON ({e})", input.link)),
    }
}

fn is_not_html(ctx: &Ctx, link: &str) -> bool {
    ctx.rt
        .block_on(ctx.http.probe(link, &[]))
        .map(|(_, ct, _)| !ct.unwrap_or_default().contains("html"))
        .unwrap_or(false)
}

fn queue_playlist(ctx: &mut Ctx, pl: extract::Playlist, dir: Option<PathBuf>, origin: usize) {
    let n = pl.entries.len();
    let mut picked = site::playlist_indexes(ctx.o, n);
    if ctx.o.playlist_reverse {
        picked.reverse();
    }
    if ctx.o.playlist_random {
        flow::shuffle(&mut picked);
    }
    if ctx.o.flat_playlist || ctx.o.dump_single_json {
        let entries: Vec<Value> = picked.iter().map(|i| json!(pl.entries[i - 1])).collect();
        let mut v = json!(pl);
        v["entries"] = json!(entries);
        v["_type"] = json!("playlist");
        if ctx.o.flat_playlist {
            if ctx.o.dump_single_json {
                ctx.single_json = Some(v);
            } else if ctx.o.dump_json {
                for e in entries {
                    ctx.printed.push(e);
                }
            } else if !ctx.o.print.is_empty() {
                for e in &entries {
                    for p in &ctx.o.print {
                        let tpl = if p.contains("%(") { p.clone() } else { format!("%({p})s") };
                        ctx.printed.push(Value::String(extract::template::render(&tpl, e)));
                    }
                }
            } else {
                for e in entries {
                    ctx.printed.push(Value::String(e["url"].as_str().unwrap_or("").to_string()));
                }
            }
            return;
        }
        // -J without --flat-playlist: entries are filled in as each one is extracted.
        v["entries"] = json!([]);
        ctx.single_json = Some(v);
    }
    // An entry already in the archive is skipped before its page is read, as yt-dlp does with the entry's id (the
    // playlist's site, `youtube` for `youtube:playlist`, names its videos' extractor).
    let family = pl.extractor.split(':').next().unwrap_or("").to_string();
    let mut items: Vec<Pending> = Vec::new();
    for i in picked {
        let e = &pl.entries[i - 1];
        let t = e.title.as_deref().unwrap_or("");
        if !ctx.title_filter.as_ref().map_or(true, |r| r.is_match(t)) {
            continue;
        }
        if let Some(id) = e.id.as_deref() {
            let mut sh = ctx.shared.borrow_mut();
            if sh.archive.as_ref().is_some_and(|a| a.has(&flow::archive_id(&family, id))) {
                if ctx.o.break_on_existing {
                    if ctx.o.break_per_input {
                        sh.broken.insert(origin);
                    } else {
                        sh.stop.get_or_insert("break-on-existing");
                    }
                    break;
                }
                continue;
            }
        }
        items.push(Pending::Entry { url: e.url.clone(), playlist: pl.title.clone(), playlist_id: pl.id.clone(), index: i, count: n, dir: dir.clone(), origin });
    }
    // Queued at the front, in order, so a playlist finishes before the next link starts.
    for it in items.into_iter().rev() {
        ctx.queue.push_front(it);
    }
}

/// A one-byte ranged request's answer for `--check-formats`: the format can be downloaded.
async fn format_works(http: &Http, url: &str, headers: &std::collections::BTreeMap<String, String>) -> bool {
    let mut req = http.client().get(url).header("Range", "bytes=0-0").header("Accept-Encoding", "identity");
    for (k, v) in headers {
        req = req.header(k.as_str(), v.as_str());
    }
    matches!(req.send().await.map(|r| r.status().as_u16()), Ok(200 | 206))
}

/// The pick for `media`; with `--check-formats` each picked file is tried with a ranged request first, and a dead one
/// is dropped and the choice made again (yt-dlp tests its formats the same way, by downloading a little of each).
fn choose_checked(ctx: &Ctx, media: &mut Media) -> Result<Pick, String> {
    let o = ctx.o;
    for _ in 0..16 {
        let pick = site::choose(o, media)?;
        if !o.check_formats {
            return Ok(pick);
        }
        let idx = match pick {
            Pick::One(i) => vec![i],
            Pick::Merge { video, audio } => vec![video, audio],
        };
        let mut dead = None;
        for i in idx {
            let f = &media.formats[i];
            // Manifest variants were read by the engine already (`expand_streams`); plain files are tried here.
            if f.protocol != extract::Protocol::Https {
                continue;
            }
            let headers = site::headers_for(&ctx.http, o, media, f);
            if !ctx.rt.block_on(format_works(&ctx.http, &f.url, &headers)) {
                dead = Some(i);
                break;
            }
        }
        match dead {
            None => return Ok(pick),
            Some(i) => {
                if o.progress != Some(0) {
                    eprintln!("{}", json!({"event": "format_unavailable", "format_id": media.formats[i].format_id}));
                }
                // Hidden from every selector, as yt-dlp drops a format that fails its test.
                media.formats[i].preference = Some(-1000);
            }
        }
    }
    Err("no working format left (--check-formats)".into())
}

fn file_job(ctx: &Ctx, input: Input, folder: PathBuf) -> Produced {
    let o = ctx.o;
    if printing(o) {
        return Produced::Done(json!({"ok":true,"input":input.link,"kind":"file","skipped":"printing mode"}));
    }
    let mut headers = std::collections::BTreeMap::new();
    if let Some(c) = ctx.http.cookie_header(&input.link) {
        headers.insert("Cookie".to_string(), c);
    }
    if let Some(ua) = &o.user_agent {
        headers.insert("User-Agent".to_string(), ua.clone());
    }
    if let Some(r) = &o.referer {
        headers.insert("Referer".to_string(), r.clone());
    }
    for (k, v) in &o.headers {
        headers.insert(k.clone(), v.clone());
    }
    // A request with no user agent is refused by many servers; a tool's own name (as aria2c and curl send theirs)
    // also gets file hosts' direct download instead of their browser page.
    headers.entry("User-Agent".into()).or_insert_with(|| format!("dx/{}", env!("CARGO_PKG_VERSION")));
    let name = input.out.clone().or_else(|| if o.inputs.len() == 1 { output_name(o) } else { None });
    // The name the file would get: the one asked for, else the link's (aria2 uses the same for --conditional-get).
    let guess = name.clone().or_else(|| dx_core::http_dl::content_disposition::filename_from_url(&input.link)).map(|n| dx_core::http_dl::content_disposition::sanitize_filename(&n));
    if let Some(g) = &guess {
        if o.no_continue {
            // `--no-continue`: the part and its resume record go, so the file starts over.
            let _ = std::fs::remove_file(dx_core::http_dl::sidecar::part_path(&folder, g));
            let _ = std::fs::remove_file(dx_core::http_dl::sidecar::sidecar_path(&folder, g));
        }
        let local = folder.join(g);
        if o.conditional_get && local.is_file() && !dx_core::http_dl::sidecar::sidecar_path(&folder, g).exists() {
            let h: std::collections::BTreeMap<String, String> = headers.clone();
            if !ctx.rt.block_on(flow::newer_than(&ctx.http, &flow::login_url(o, &input.link), &h, &local)) {
                return Produced::Done(json!({
                    "ok": true, "kind": "file", "input": input.link, "name": g, "folder": folder.to_string_lossy(),
                    "files": [local.to_string_lossy()], "bytes": std::fs::metadata(&local).map(|m| m.len()).ok(),
                    "skipped": "not modified (--conditional-get)",
                }));
            }
        }
    }
    let mut extra = run::Extra::new();
    if o.mtime {
        extra.insert("_mtime".into(), json!({"url": flow::login_url(o, &input.link), "headers": headers}));
    }
    Produced::Job {
        spec: JobSpec::Link {
            url: flow::login_url(o, &input.link),
            folder,
            name,
            headers,
            stream: None,
            parts: None,
            mirrors: input.mirrors.iter().map(|m| flow::login_url(o, m)).collect(),
            checksum: input.checksum.clone().or(o.checksum.clone()),
            kind: Kind::File,
        },
        extra,
        input: input.link,
    }
}

/// Why yt-dlp's `_match_entry` would pass over this video before its formats are looked at (dates, age, archive),
/// or None. Sets the call's stop for `--break-on-existing`.
fn skip_reason(ctx: &Ctx, media: &Media, origin: usize) -> Option<String> {
    let o = ctx.o;
    if let Some(d) = media.upload_date.as_deref() {
        if o.date_after.as_deref().is_some_and(|a| d < a) || o.date_before.as_deref().is_some_and(|b| d > b) {
            return Some(format!("upload date {d} is not in range {} - {}", o.date_after.as_deref().unwrap_or("-inf"), o.date_before.as_deref().unwrap_or("inf")));
        }
    }
    if let (Some(limit), Some(age)) = (o.age_limit, media.age_limit) {
        if age > limit {
            return Some(format!("{} is not suitable for your age ({age}+)", media.title));
        }
    }
    let mut sh = ctx.shared.borrow_mut();
    if sh.archive.as_ref().is_some_and(|a| a.has(&flow::archive_id(&media.extractor, &media.id))) {
        if o.break_on_existing {
            if o.break_per_input {
                sh.broken.insert(origin);
            } else {
                sh.stop.get_or_insert("break-on-existing");
            }
        }
        return Some(format!("{}: {} has already been recorded in the archive", media.id, media.title));
    }
    None
}

/// `--print-to-file TEMPLATE FILE`: the template's line appended to the file (whose name is a template too).
fn print_to_file(o: &Opts, info: &Value) -> Vec<String> {
    let mut errors = Vec::new();
    for (tpl, file) in &o.print_to_file {
        let tpl = if tpl.contains("%(") { tpl.clone() } else { format!("%({tpl})s") };
        let line = extract::template::render(&tpl, info);
        let path = PathBuf::from(site::name_for(o, file, info));
        if let Some(d) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            let _ = std::fs::create_dir_all(d);
        }
        let r = std::fs::OpenOptions::new().create(true).append(true).open(&path).and_then(|mut f| std::io::Write::write_all(&mut f, format!("{line}\n").as_bytes()));
        if let Err(e) = r {
            errors.push(format!("--print-to-file {}: {e}", path.display()));
        }
    }
    errors
}

fn media_job(ctx: &mut Ctx, engine: &Arc<MaglevEngine>, mut media: Media, input: &str, dir: Option<PathBuf>, origin: usize) -> Produced {
    let o = ctx.o;
    let skipped = |media: &Media, reason: String| Produced::Done(json!({"ok": true, "input": input, "title": media.title, "media_id": media.id, "skipped": reason}));
    if let Some(r) = skip_reason(ctx, &media, origin) {
        return skipped(&media, r);
    }
    if site::expand_streams(engine, &ctx.http, o, &mut media) {
        let e = dx_core::extract::ExtractError::drm(&media.extractor);
        return Produced::Done(json!({"ok": false, "code": e.code, "message": e.message, "input": input, "title": media.title}));
    }
    if o.list_formats {
        ctx.printed.push(json!({"id": media.id, "title": media.title, "formats": media.formats}));
        eprintln!("{}", format_table(&media));
        return Produced::Done(json!({"ok": true, "input": input}));
    }
    if o.list_subs {
        ctx.printed.push(flow::subs_json(&media));
        eprint!("{}", flow::subs_table(&media));
        return Produced::Done(json!({"ok": true, "input": input}));
    }
    let pick = match choose_checked(ctx, &mut media) {
        Ok(p) => p,
        Err(e) => return Produced::Done(json!({"ok": false, "code": "FORMAT_UNAVAILABLE", "message": e, "input": input, "title": media.title})),
    };
    let ext = site::pick_ext(o, &media, &pick);
    let info = site::info_for(&media, Some(&pick), &ext);
    // yt-dlp's match filters see the chosen format's fields too (`filesize`, `height`, `ext`).
    if let Some(r) = filter::rejects(&o.match_filters, &info) {
        return skipped(&media, r);
    }
    if let Some(r) = filter::rejects(&o.break_match_filters, &info) {
        ctx.shared.borrow_mut().stop.get_or_insert("break-match-filters");
        return skipped(&media, r);
    }
    // `--min-filesize`/`--max-filesize` on the size the site states or the bit rate gives; unknown passes.
    let size = info["filesize"].as_u64().or(info["filesize_approx"].as_u64());
    if let Some(s) = size {
        if o.min_filesize.is_some_and(|m| s < m) {
            return skipped(&media, format!("File is smaller than min-filesize ({s} bytes < {} bytes)", o.min_filesize.unwrap_or(0)));
        }
        if o.max_filesize.is_some_and(|m| s > m) {
            return skipped(&media, format!("File is larger than max-filesize ({s} bytes > {} bytes)", o.max_filesize.unwrap_or(0)));
        }
    }
    {
        // yt-dlp's count for `--max-downloads`: every video that got this far; the run stops once it is reached.
        let mut sh = ctx.shared.borrow_mut();
        sh.processed += 1;
        if o.max_downloads.is_some_and(|m| sh.processed >= m) {
            sh.stop.get_or_insert("max-downloads");
        }
    }
    let rendered = match (output_name(o), host_file_name(&media, &pick)) {
        // A file host's file keeps its own name, as a browser or aria2 would save it.
        (None, Some(n)) if o.restrict_filenames => dx_core::extract::util::sanitize_filename_restricted(&n),
        (None, Some(n)) => n,
        (tpl, _) => {
            let tpl = tpl.unwrap_or_else(|| extract::template::DEFAULT.to_string());
            let rendered = site::name_for(o, &tpl, &info);
            // A template that names another extension (`-o x.mkv`) still gets the real one.
            if rendered.ends_with(&format!(".{ext}")) { rendered } else { format!("{rendered}.{ext}") }
        }
    };
    let base = dir.map(|d| ctx.base.join(d)).unwrap_or_else(|| ctx.base.clone());
    let (folder, name) = site::place(&base, &rendered);
    let archive_key = flow::archive_id(&media.extractor, &media.id);
    let print_errors = {
        let mut v = info.clone();
        v["_filename"] = json!(folder.join(&name).to_string_lossy());
        v["filepath"] = v["_filename"].clone();
        print_to_file(o, &v)
    };

    if printing(o) {
        if o.force_download_archive {
            if let Some(a) = ctx.shared.borrow_mut().archive.as_mut() {
                let _ = a.record(&archive_key);
            }
        }
        let mut v = info.clone();
        v["_filename"] = json!(folder.join(&name).to_string_lossy());
        if o.dump_json {
            // yt-dlp's -j carries every format, as -J and the info json do.
            let mut full = v.clone();
            full["formats"] = json!(media.formats);
            ctx.printed.push(full);
        }
        if o.get_url {
            match &pick {
                Pick::One(i) => ctx.printed.push(Value::String(media.formats[*i].url.clone())),
                Pick::Merge { video, audio } => {
                    ctx.printed.push(Value::String(media.formats[*video].url.clone()));
                    ctx.printed.push(Value::String(media.formats[*audio].url.clone()));
                }
            }
        }
        for p in &o.print {
            let field = if p.contains("%(") { extract::template::render(p, &v) } else { extract::template::render(&format!("%({p})s"), &v) };
            ctx.printed.push(Value::String(field));
        }
        if o.dump_single_json {
            let mut full = v.clone();
            full["formats"] = json!(media.formats);
            match ctx.single_json.as_mut() {
                Some(pl) if pl["_type"] == "playlist" => pl["entries"].as_array_mut().unwrap().push(full),
                _ => ctx.single_json = Some(full),
            }
        }
        return Produced::Done(json!({"ok": true, "input": input}));
    }

    let stem = name.rsplit_once('.').map(|(s, _)| s.to_string()).unwrap_or_else(|| name.clone());
    let (extras, mut extra_errors) = site::write_extras(&ctx.rt, &ctx.http, o, &media, &info, &folder, &stem);
    extra_errors.extend(print_errors);
    let target = folder.join(&name);
    let mut extra = site::extra_for(&media, &info);
    if !extras.is_empty() {
        extra.insert("extra_files".into(), json!(extras));
    }
    if !extra_errors.is_empty() {
        extra.insert("warnings".into(), json!(extra_errors));
    }
    if ctx.shared.borrow().archive.is_some() {
        // Written to the archive once the download (and its post-processing) succeeds (`finish_result`).
        extra.insert("_archive".into(), json!(archive_key));
    }
    if o.mtime {
        // yt-dlp's `--mtime`: the time of the file the server sends (a plain file; a stream has no one time).
        let main = match pick {
            Pick::One(i) | Pick::Merge { video: i, .. } => &media.formats[i],
        };
        if main.protocol == extract::Protocol::Https {
            extra.insert("_mtime".into(), json!({"url": main.url, "headers": site::headers_for(&ctx.http, o, &media, main)}));
        }
    }
    if !o.skip_download {
        if let Some(plan) = site::post_plan(&ctx.rt, &ctx.http, o, &media, &info, &folder, &stem) {
            extra.insert(post::KEY.into(), plan);
        }
    }
    if o.skip_download {
        let mut v = json!({"ok": true, "kind": "site", "input": input, "skipped": "skip-download", "files": extras});
        for (k, x) in extra {
            v[k] = x;
        }
        if !o.force_download_archive {
            v.as_object_mut().map(|m| m.remove("_archive"));
        }
        return Produced::Done(v);
    }
    if o.force_overwrites {
        // yt-dlp's `--force-overwrites`: the file from an earlier run is replaced.
        let _ = std::fs::remove_file(&target);
    }
    if o.no_continue {
        // `--no-continue`: the parts of an earlier, unfinished run go, so the download starts over.
        for n in [name.clone(), format!("{name}.dx-encrypted")] {
            for p in [
                dx_core::http_dl::sidecar::part_path(&folder, &n),
                dx_core::http_dl::sidecar::sidecar_path(&folder, &n),
                folder.join(format!("{n}.video.part")),
                folder.join(format!("{n}.audio.part")),
            ] {
                let _ = std::fs::remove_file(p);
            }
        }
    }
    if target.is_file() && std::fs::metadata(&target).map(|m| m.len() > 0).unwrap_or(false) {
        // Already downloaded (yt-dlp skips it the same way: "has already been downloaded").
        let mut v = json!({"ok": true, "kind": "site", "input": input, "already_downloaded": true,
            "name": name, "folder": folder.to_string_lossy(), "files": [target.to_string_lossy()],
            "bytes": std::fs::metadata(&target).map(|m| m.len()).ok()});
        for (k, x) in extra {
            v[k] = x;
        }
        // `-x` or tags on a file from an earlier run still happen.
        if v.get(post::KEY).is_some() {
            v = post::run(v);
        }
        return Produced::Done(v);
    }
    site::fill_part_sizes(&ctx.rt, &ctx.http, o, &mut media, &pick);
    let mut name = name;
    if let Some(c) = &media.cipher {
        // The host serves the file encrypted (Mega): it lands beside the target and is decrypted into it at the end.
        let mut plan = extra.remove(post::KEY).unwrap_or_else(|| json!({}));
        plan["decrypt"] = json!({"key": hex(&c.key), "iv": hex(&c.iv), "to": target.to_string_lossy()});
        extra.insert(post::KEY.into(), plan);
        name = format!("{name}.dx-encrypted");
    }
    let spec = site::job_for(&ctx.http, o, &media, &pick, folder, name);
    Produced::Job { spec, extra, input: input.to_string() }
}

/// The name a file host gave the picked file, made safe, when the pick is that file itself.
fn host_file_name(media: &Media, pick: &Pick) -> Option<String> {
    let n = media.filename.as_deref()?;
    let Pick::One(i) = pick else { return None };
    let f = &media.formats[*i];
    let ext = n.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    (f.protocol == extract::Protocol::Https && f.ext.eq_ignore_ascii_case(&ext))
        .then(|| dx_core::http_dl::content_disposition::sanitize_filename(n))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn human_size(n: Option<u64>) -> String {
    match n {
        None => String::new(),
        Some(b) if b >= 1 << 30 => format!("{:.2}GiB", b as f64 / (1u64 << 30) as f64),
        Some(b) if b >= 1 << 20 => format!("{:.2}MiB", b as f64 / (1u64 << 20) as f64),
        Some(b) => format!("{:.0}KiB", b as f64 / 1024.0),
    }
}

/// yt-dlp's `-F` table, for a person reading stderr.
fn format_table(m: &Media) -> String {
    let mut s = format!("[info] Available formats for {}:\nID          EXT   RESOLUTION FPS  FILESIZE   TBR    PROTO  VCODEC          ACODEC      MORE INFO\n", m.id);
    for f in &m.formats {
        let res = match (f.width, f.height) {
            (Some(w), Some(h)) => format!("{w}x{h}"),
            (None, Some(h)) => format!("{h}p"),
            _ if f.is_audio_only() => "audio only".into(),
            _ => "unknown".into(),
        };
        s += &format!(
            "{:<11} {:<5} {:<10} {:<4} {:<10} {:<6} {:<6} {:<15} {:<11} {}\n",
            f.format_id,
            f.ext,
            res,
            f.fps.map(|x| format!("{x:.0}")).unwrap_or_default(),
            human_size(f.filesize.or(f.filesize_approx)),
            f.tbr.map(|t| format!("{t:.0}k")).unwrap_or_default(),
            match f.protocol {
                extract::Protocol::Https => "https",
                extract::Protocol::M3u8 => "m3u8",
                extract::Protocol::Dash => "dash",
            },
            f.vcodec.as_deref().unwrap_or("unknown").chars().take(15).collect::<String>(),
            f.acodec.as_deref().unwrap_or("unknown").chars().take(11).collect::<String>(),
            f.format_note.as_deref().unwrap_or(""),
        );
    }
    s
}

fn info(o: &Opts) -> Outcome {
    let input = &o.inputs[0];
    let kind = kind_of(o, input);
    let base = base_dir(o);
    let http = match http_for(o) {
        Ok(h) => h,
        Err(e) => return e,
    };
    let eng = match start_engine(o, &format!("info\n{}\n{}", input.link.trim(), base.display()), &base) {
        Ok(e) => e,
        Err(e) => return e,
    };
    let timeout = (o.timeout.unwrap_or(60).max(1) * 1000) as i64;
    let engine = eng.engine.clone();
    let as_value = |r: Result<Value, dx_core::EngineError>| match r {
        Ok(v) => Outcome::ok(json!({ "kind": kind.as_str(), "info": v })),
        Err(e) => Outcome { code: 1, value: serde_json::from_str(&e.to_json()).unwrap_or(json!({"ok":false})) },
    };
    let out = match kind {
        Kind::Torrent => as_value(engine.resolve_metadata(&torrent_source(&input.link), timeout).map(|m| serde_json::to_value(m).unwrap_or(Value::Null))),
        Kind::File => as_value(engine.probe_url(&input.link, "{}", timeout.min(60_000)).map(|m| serde_json::to_value(m).unwrap_or(Value::Null))),
        Kind::Stream => {
            let mut m = stream_media(&input.link);
            site::expand_streams(&engine, &http, o, &mut m);
            Outcome::ok(json!({"kind": "stream", "info": m}))
        }
        Kind::Ftp | Kind::Sftp | Kind::Metalink => Outcome::fail(1, "UNSUPPORTED", format!("{} is not supported yet", kind.as_str())),
        Kind::Site => {
            let rt = runtime();
            match rt.block_on(extract::extract(&http, &input.link)) {
                Ok(Extracted::Video(mut m)) => {
                    site::expand_streams(&engine, &http, o, &mut m);
                    let pick = site::choose(o, &m).ok();
                    let mut v = json!(m);
                    if let Some(p) = &pick {
                        let ext = site::pick_ext(o, &m, p);
                        v["selected"] = site::info_for(&m, Some(p), &ext)["format_id"].clone();
                        v["ext"] = json!(ext);
                    }
                    Outcome::ok(json!({"kind": "site", "info": v}))
                }
                Ok(Extracted::Playlist(pl)) => Outcome::ok(json!({"kind": "playlist", "info": pl})),
                Ok(Extracted::Url { url }) => Outcome::ok(json!({"kind": "url", "info": {"url": url}})),
                Err(e) => Outcome { code: 1, value: err_value(&e, &input.link) },
            }
        }
    };
    stop_engine(eng, true, o.keep_state);
    out
}
