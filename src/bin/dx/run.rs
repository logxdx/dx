//! Runs downloads through the engine: adds jobs as a producer yields them, polls the engine, joins split video and
//! audio, falls back to mirrors, verifies checksums, and collects one result per job.

use crate::args::{Existing, Kind, Opts};
use crate::{mux, Outcome};
use dx_core::{EngineError, MaglevEngine};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_millis(20);

/// One download for the engine.
#[derive(Debug, Clone)]
pub enum JobSpec {
    Torrent {
        source: String,
        folder: PathBuf,
        files: Option<Vec<u32>>,
    },
    Link {
        url: String,
        folder: PathBuf,
        name: Option<String>,
        /// `Cookie`, `Referer`, `User-Agent`, `Origin`.
        headers: BTreeMap<String, String>,
        /// An HLS/DASH variant: `{"kind","variant_id","audio_id"}`.
        stream: Option<Value>,
        /// A video and an audio file to join: `{"video":{url,size},"audio":{url,size}}`.
        parts: Option<Value>,
        mirrors: Vec<String>,
        checksum: Option<String>,
        kind: Kind,
    },
    /// An `ftp://`, `ftps://`/`ftpes://` or `sftp://` file, fetched by dx's own FTP or SFTP client (the engine has
    /// neither).
    Ftp {
        url: String,
        folder: PathBuf,
        name: Option<String>,
        checksum: Option<String>,
    },
}

/// What an FTP or SFTP thread ends with: the file and extra result fields, or an error code and message.
type FtpResult = Result<(PathBuf, Extra), (&'static str, String)>;

/// A running FTP or SFTP job: its live counters, its thread, and the last speed reading.
struct FtpRun {
    prog: Arc<dx_core::ftp::FtpProgress>,
    handle: std::thread::JoinHandle<FtpResult>,
    name: String,
    folder: PathBuf,
    last: (u64, Instant),
    bps: f64,
}

/// What a finished job reports besides its files (a site's title, extractor, chosen formats...).
pub type Extra = serde_json::Map<String, Value>;

pub struct Tracked {
    id: String,
    spec: JobSpec,
    extra: Extra,
    input: String,
    resumed: bool,
    retried: bool,
    mirror: usize,
    /// Fresh links taken for a site download whose link expired (`site::relink`).
    relinks: u8,
    muxing: bool,
    added: Instant,
    last: Option<Value>,
    /// The answer about a file already at the name was given (`--allow-overwrite`, `--no-overwrites`, ...).
    answered: bool,
    /// `--lowest-speed-limit`: when the download started moving, and since when it has been too slow.
    moving_since: Option<Instant>,
    slow_since: Option<Instant>,
}

/// aria2's `--startup-idle-time` default: a download's speed is judged only after it has run this long.
const STARTUP_IDLE: Duration = Duration::from_secs(10);
/// How long the speed must stay at or under `--lowest-speed-limit` before the connection is given up.
const SLOW_FOR: Duration = Duration::from_secs(5);

impl Tracked {
    fn new(id: String, spec: JobSpec, extra: Extra, input: String) -> Tracked {
        Tracked {
            id,
            spec,
            extra,
            input,
            resumed: false,
            retried: false,
            mirror: 0,
            relinks: 0,
            muxing: false,
            added: Instant::now(),
            last: None,
            answered: false,
            moving_since: None,
            slow_since: None,
        }
    }
    fn is_torrent(&self) -> bool {
        matches!(self.spec, JobSpec::Torrent { .. })
    }
    fn is_ftp(&self) -> bool {
        matches!(self.spec, JobSpec::Ftp { .. })
    }
    fn kind(&self) -> Kind {
        match &self.spec {
            JobSpec::Torrent { .. } => Kind::Torrent,
            JobSpec::Link { kind, .. } => *kind,
            JobSpec::Ftp { url, .. } if is_sftp(url) => Kind::Sftp,
            JobSpec::Ftp { .. } => Kind::Ftp,
        }
    }
}

/// The host of an http(s) link, lowercased.
fn host_of(url: &str) -> Option<String> {
    url::Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_ascii_lowercase))
}

fn is_sftp(url: &str) -> bool {
    url.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("sftp://"))
}

/// The result code for an FTP client error.
fn ftp_code(e: &str) -> &'static str {
    if e.contains("no such file") {
        "NOT_FOUND"
    } else if e.contains("login refused") {
        "LOGIN_REQUIRED"
    } else if e.contains("certificate") {
        "TLS_CERTIFICATE"
    } else {
        "FTP_FAILED"
    }
}

/// Runs one FTP or SFTP download on the calling thread.
fn run_ftp(job: &dx_core::ftp::FtpJob, prog: &Arc<dx_core::ftp::FtpProgress>) -> FtpResult {
    if is_sftp(&job.url) {
        let done = dx_core::sftp::download(job, prog).map_err(|e| (e.code, e.message))?;
        let mut extra = Extra::new();
        extra.insert("host_key".into(), json!(done.host_key.as_str()));
        extra.insert("host_key_fingerprint".into(), json!(done.fingerprint));
        Ok((done.path, extra))
    } else {
        dx_core::ftp::download(job, prog).map(|p| (p, Extra::new())).map_err(|e| (ftp_code(&e), e))
    }
}

/// Something to download, or a result already known (an extraction failure, a skipped item).
pub enum Produced {
    Job { spec: JobSpec, extra: Extra, input: String },
    Done(Value),
}

pub fn engine_headers(h: &BTreeMap<String, String>) -> Option<Value> {
    // Four headers have their own engine fields (cookies go per host, Origin is held back on direct files); every
    // other one goes in `Extra` and is sent on each request of the download, as yt-dlp sends a format's headers.
    let mut m = serde_json::Map::new();
    let mut extra = serde_json::Map::new();
    for (k, v) in h {
        let key = match k.to_ascii_lowercase().as_str() {
            "cookie" => "Cookie",
            "referer" => "Referer",
            "user-agent" => "User-Agent",
            "origin" => "Origin",
            _ => {
                extra.insert(k.clone(), Value::String(v.clone()));
                continue;
            }
        };
        m.insert(key.into(), Value::String(v.clone()));
    }
    if !extra.is_empty() {
        m.insert("Extra".into(), Value::Object(extra));
    }
    (!m.is_empty()).then_some(Value::Object(m))
}

fn link_options(o: &Opts, url: &str, folder: &Path, name: &Option<String>, headers: &BTreeMap<String, String>, stream: &Option<Value>, parts: &Option<Value>) -> Value {
    let mut opts = json!({ "folder": folder.to_string_lossy(), "sort": false });
    if let Some(n) = name {
        opts["name"] = json!(n);
    }
    // 8 connections unless told otherwise (the engine alone would use 1): with work stealing a file finishes at the
    // speed of the fast connections. Files under 8 MiB, servers without ranges and servers that refuse extra
    // connections still get fewer.
    opts["segments"] = json!(o.segments.unwrap_or(8).clamp(1, 32));
    // YouTube's file servers answer parallel ranges of one link with 403 and then refuse the link altogether (every
    // fresh link too, while it keeps happening), so its files go over one connection, as yt-dlp fetches them.
    if host_of(url).is_some_and(|h| h.ends_with(".googlevideo.com")) {
        opts["segments"] = json!(1);
    }
    if let Some(b) = o.limit_bps {
        opts["down_limit_bps"] = json!(b);
    }
    if let Some(h) = engine_headers(headers) {
        opts["headers"] = h;
    }
    // A command-line downloader fetches from the local network and this machine too (a NAS, a dev server), as
    // curl and aria2c do; the app asks first, the user of a command line already has.
    opts["allow_lan"] = json!(true);
    if let Some(s) = stream {
        opts["stream"] = s.clone();
    }
    if let Some(p) = parts {
        opts["parts"] = p.clone();
    }
    if stream.is_some() || parts.is_some() {
        opts["stream_chunks"] = json!(o.stream_chunks.unwrap_or(12).clamp(1, 12));
        // The output template's name, exactly (the engine would otherwise write `<title> <h>p.mp4`).
        if name.is_some() {
            opts["keep_name"] = json!(true);
        }
    }
    opts
}

/// Adds a job. Returns its engine id; a job already in this state folder (an earlier run) is picked up, and reported
/// as such so a failed one gets a fresh try.
fn add(engine: &Arc<MaglevEngine>, o: &Opts, spec: &JobSpec) -> Result<(String, bool), Value> {
    let err = |e: EngineError| serde_json::from_str::<Value>(&e.to_json()).unwrap_or_else(|_| json!({"ok":false,"code":e.code.as_str(),"message":e.message}));
    match spec {
        JobSpec::Torrent { source, folder, files } => {
            let _ = std::fs::create_dir_all(folder);
            let mut opts = json!({ "output_folder": folder.to_string_lossy(), "sort": false });
            if let Some(f) = files {
                opts["only_files"] = json!(f);
            }
            if let Some(b) = o.limit_bps {
                opts["down_limit_bps"] = json!(b);
            }
            match engine.add_torrent(source, &opts.to_string()) {
                Ok(r) => {
                    if let Some(c) = r.needs_choice.as_deref() {
                        return Err(json!({"ok":false,"code":"NEEDS_CHOICE","message":format!("{} already holds files for this torrent ({c}); pick another --dir", folder.display())}));
                    }
                    if !o.trackers.is_empty() {
                        let _ = engine.add_trackers(&r.id, &json!(o.trackers).to_string());
                    }
                    Ok((r.id, false))
                }
                Err(e) if e.code.as_str() == "DUPLICATE" && e.id.is_some() => Ok((e.id.unwrap_or_default(), true)),
                Err(e) => Err(err(e)),
            }
        }
        JobSpec::Link { url, folder, name, headers, stream, parts, .. } => {
            let _ = std::fs::create_dir_all(folder);
            let opts = link_options(o, url, folder, name, headers, stream, parts);
            match engine.add_download(url, &opts.to_string()) {
                Ok(r) => Ok((r.id, false)),
                Err(e) if e.code.as_str() == "DUPLICATE" && e.id.as_deref().is_some_and(|i| !i.is_empty()) => {
                    let id = e.id.unwrap_or_default();
                    // A download an earlier run left failed or waiting for a new link gets this run's link and
                    // options (new headers, cookies) and a fresh try, as aria2c and yt-dlp start over; one still
                    // running or paused is left as it is.
                    let state = engine.list().ok().and_then(|l| find(&l, "downloads", &id)).and_then(|d| d["state"].as_str().map(String::from));
                    if matches!(state.as_deref(), Some("error" | "needs_link")) {
                        let _ = engine.refresh_download_url(&id, url, &opts.to_string());
                        let _ = engine.retry_download(&id, false);
                    }
                    Ok((id, true))
                }
                Err(e) => Err(err(e)),
            }
        }
        JobSpec::Ftp { .. } => Err(json!({"ok":false,"code":"INTERNAL","message":"an FTP or SFTP job doesn't go to the engine"})),
    }
}

fn find(list: &Value, key: &str, id: &str) -> Option<Value> {
    list[key].as_array()?.iter().find(|t| t["id"].as_str() == Some(id)).cloned()
}

pub fn progress_line(t: &Tracked, item: &Value, started: Instant) -> Value {
    let torrent = t.is_torrent();
    let (done, total, bps, eta) = if torrent {
        (
            item["progress_bytes"].as_u64(),
            item["included_bytes"].as_u64().filter(|b| *b > 0).or(item["total_bytes"].as_u64()),
            item["down_bps"].as_u64(),
            item["eta_secs"].as_i64(),
        )
    } else {
        (item["downloaded"].as_u64(), item["size"].as_u64(), item["down_bps"].as_u64(), item["eta"].as_i64())
    };
    let mut v = json!({
        "event": "progress",
        "kind": t.kind().as_str(),
        "id": t.id,
        "state": item["state"],
        "name": item["name"],
        "done_bytes": done,
        "total_bytes": total,
        "bps": bps,
        "eta_secs": eta.filter(|e| *e >= 0),
        "elapsed_secs": started.elapsed().as_secs(),
    });
    if torrent {
        v["peers"] = item["peers_live"].clone();
    }
    if let Some(s) = item.get("stream").filter(|s| !s.is_null()) {
        v["segments"] = json!([s["segments_done"], s["segments_total"]]);
    }
    v
}

fn failure(t: &Tracked, code: &str, message: String) -> Value {
    let mut v = json!({"ok": false, "code": code, "message": message, "id": t.id, "input": t.input, "kind": t.kind().as_str()});
    for (k, x) in &t.extra {
        if k == crate::post::KEY {
            // The plan's files (cover, subtitles) were for a download that didn't finish.
            crate::post::discard(x);
            continue;
        }
        v.as_object_mut().unwrap().entry(k.clone()).or_insert(x.clone());
    }
    v
}

fn error_from(t: &Tracked, item: &Value, fallback: &str) -> Value {
    let e = &item["error"];
    let code = e["code"].as_str().unwrap_or("FAILED").to_string();
    let message = e["message"].as_str().or(e.as_str()).unwrap_or(fallback).to_string();
    failure(t, &code, message)
}

/// Checks `--checksum alg=hex` on a finished file.
pub fn verify_checksum(path: &Path, spec: &str) -> Result<(), String> {
    use sha2::Digest;
    let (alg, want) = spec.split_once('=').ok_or_else(|| format!("checksum `{spec}` is not ALG=HEX"))?;
    let want = want.trim().to_ascii_lowercase();
    let mut f = std::fs::File::open(path).map_err(|e| format!("can't read {}: {e}", path.display()))?;
    fn run<D: sha2::Digest>(mut d: D, f: &mut std::fs::File) -> std::io::Result<String> {
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let n = std::io::Read::read(f, &mut buf)?;
            if n == 0 {
                break;
            }
            d.update(&buf[..n]);
        }
        Ok(d.finalize().iter().map(|b| format!("{b:02x}")).collect())
    }
    let got = match alg.trim().to_ascii_lowercase().replace('_', "-").as_str() {
        "md5" => run(md5::Md5::new(), &mut f),
        "sha-1" | "sha1" => run(sha1::Sha1::new(), &mut f),
        "sha-224" | "sha224" => run(sha2::Sha224::new(), &mut f),
        "sha-256" | "sha256" => run(sha2::Sha256::new(), &mut f),
        "sha-384" | "sha384" => run(sha2::Sha384::new(), &mut f),
        "sha-512" | "sha512" => run(sha2::Sha512::new(), &mut f),
        other => return Err(format!("unknown checksum algorithm `{other}` (md5, sha-1, sha-256, sha-384, sha-512)")),
    }
    .map_err(|e| format!("can't read {}: {e}", path.display()))?;
    if got == want {
        Ok(())
    } else {
        Err(format!("{alg} is {got}, expected {want}"))
    }
}

fn torrent_done(engine: &Arc<MaglevEngine>, t: &Tracked, item: &Value, started: Instant, seeding: bool) -> Value {
    let folder = item["output_folder"].as_str().unwrap_or("").to_string();
    let files: Vec<String> = match engine.detail(&t.id) {
        Ok(d) => d
            .files
            .iter()
            .filter(|f| f.included)
            .map(|f| Path::new(&folder).join(&f.path).to_string_lossy().into_owned())
            .collect(),
        Err(_) => Vec::new(),
    };
    let bytes = item["included_bytes"].as_u64().filter(|b| *b > 0).or(item["total_bytes"].as_u64());
    let _ = engine.delete(&t.id, false);
    let mut v = json!({
        "ok": true, "kind": "torrent", "id": t.id, "input": t.input, "name": item["name"], "folder": folder,
        "files": files, "bytes": bytes, "secs": started.elapsed().as_secs(),
    });
    if seeding {
        v["uploaded_bytes"] = item["uploaded_bytes"].clone();
        v["ratio"] = item["ratio"].clone();
    }
    v
}

fn link_done(engine: &Arc<MaglevEngine>, t: &Tracked, item: &Value, started: Instant) -> Value {
    let folder = item["folder"].as_str().unwrap_or("");
    let name = item["name"].as_str().unwrap_or("");
    let path = Path::new(folder).join(name);
    let bytes = std::fs::metadata(&path).map(|m| m.len()).ok().or(item["size"].as_u64());
    let _ = engine.remove_download(&t.id, false);
    if let JobSpec::Link { checksum: Some(c), .. } = &t.spec {
        if let Err(e) = verify_checksum(&path, c) {
            let mut f = failure(t, "CHECKSUM_MISMATCH", e);
            f["files"] = json!([path.to_string_lossy()]);
            return f;
        }
    }
    let mut v = json!({
        "ok": true, "kind": t.kind().as_str(), "id": t.id, "input": t.input, "name": name, "folder": folder,
        "files": [path.to_string_lossy()], "bytes": bytes, "secs": started.elapsed().as_secs(),
    });
    for (k, x) in &t.extra {
        v.as_object_mut().unwrap().entry(k.clone()).or_insert(x.clone());
    }
    v
}

/// What to do with a file already at a download's name (`item["existing"]`), as the flags say (`Opts::
/// existing_policy`). Returns the job's result when it ends here (the file kept, or `FILE_EXISTS`).
fn answer_existing(engine: &Arc<MaglevEngine>, o: &Opts, t: &Tracked, item: &Value, started: Instant) -> Option<Value> {
    let ex = &item["existing"];
    let folder = item["folder"].as_str().unwrap_or("");
    let name = item["name"].as_str().unwrap_or("");
    let path = Path::new(folder).join(name);
    if ex["kind"].as_str() == Some("part") {
        // A part this download can continue: `-c` (the default) goes on, `--no-continue` starts over. Another
        // program's part can't be taken over from the command line: the download starts beside it.
        let answer = if o.no_continue { "start_over" } else { "continue" };
        if engine.resolve_existing_download(&t.id, answer).is_err() {
            let _ = engine.resolve_existing_download(&t.id, "start_over");
        }
        return None;
    }
    let keep = |engine: &Arc<MaglevEngine>| -> Value {
        let _ = engine.remove_download(&t.id, false);
        let mut v = json!({
            "ok": true, "kind": t.kind().as_str(), "id": t.id, "input": t.input, "name": name, "folder": folder,
            "files": [path.to_string_lossy()], "bytes": std::fs::metadata(&path).map(|m| m.len()).ok(),
            "secs": started.elapsed().as_secs(), "already_downloaded": true,
        });
        for (k, x) in &t.extra {
            v.as_object_mut().unwrap().entry(k.clone()).or_insert(x.clone());
        }
        v
    };
    match o.existing_policy() {
        Existing::Overwrite => {
            let _ = std::fs::remove_file(&path);
            match engine.resolve_existing_download(&t.id, "again") {
                Ok(()) => None,
                Err(e) => Some(failure(t, e.code.as_str(), e.message)),
            }
        }
        Existing::Keep => Some(keep(engine)),
        Existing::Fail => {
            let _ = engine.remove_download(&t.id, false);
            let mut f = failure(t, "FILE_EXISTS", format!("{} is already there (--auto-file-renaming=false; --allow-overwrite replaces it)", path.display()));
            f["files"] = json!([path.to_string_lossy()]);
            Some(f)
        }
        // The engine compared the file with the link: the same file is kept, anything else gets a free name.
        Existing::Default if ex["checked"].as_bool() == Some(true) => Some(keep(engine)),
        Existing::Default => match engine.resolve_existing_download(&t.id, "again") {
            Ok(()) => None,
            Err(e) => Some(failure(t, e.code.as_str(), e.message)),
        },
    }
}

/// The jobs in the engine and what happens to them after the download: joins of split video and audio, mirror
/// fallback, one retry, checksum checks. A batch call (`run_all`) and `dx serve` both drive one.
pub struct Runner {
    engine: Arc<MaglevEngine>,
    o: Opts,
    started: Instant,
    seeding: bool,
    every: Duration,
    last_progress: Instant,
    pub active: Vec<Tracked>,
    mux_started: HashSet<String>,
    mux_jobs: Vec<(String, std::thread::JoinHandle<Result<(), String>>)>,
    /// Finished downloads whose audio extraction or tagging runs on a worker thread (`post::run`).
    post_jobs: Vec<(String, std::thread::JoinHandle<Value>)>,
    ftp: std::collections::HashMap<String, FtpRun>,
    ftp_n: u64,
}

impl Runner {
    pub fn new(engine: &Arc<MaglevEngine>, o: &Opts) -> Self {
        Runner {
            engine: engine.clone(),
            o: o.clone(),
            started: Instant::now(),
            seeding: o.seed_ratio.is_some() || o.seed_time_mins.is_some(),
            every: Duration::from_secs(o.progress.unwrap_or(5)),
            last_progress: Instant::now(),
            active: Vec::new(),
            mux_started: HashSet::new(),
            mux_jobs: Vec::new(),
            post_jobs: Vec::new(),
            ftp: Default::default(),
            ftp_n: 0,
        }
    }

    /// Starts an FTP or SFTP job on its own thread.
    fn submit_ftp(&mut self, spec: JobSpec, extra: Extra, input: String) -> String {
        let JobSpec::Ftp { url, folder, name, .. } = &spec else { unreachable!() };
        self.ftp_n += 1;
        let id = format!("ftp_{}_{}", std::process::id(), self.ftp_n);
        let prog = Arc::new(dx_core::ftp::FtpProgress::default());
        let job = dx_core::ftp::FtpJob {
            url: url.clone(),
            folder: folder.clone(),
            name: name.clone(),
            connections: self.o.segments.unwrap_or(4).clamp(1, 16),
            tls: dx_core::ftp::TlsOptions { ca_file: self.o.ca_certificate.clone(), insecure: self.o.insecure },
        };
        let default_name = if is_sftp(url) { dx_core::sftp::default_name(url) } else { dx_core::ftp::default_name(url) };
        let shown = name.clone().or(default_name).unwrap_or_default();
        let p2 = prog.clone();
        let handle = std::thread::spawn(move || run_ftp(&job, &p2));
        self.ftp.insert(id.clone(), FtpRun { prog, handle, name: shown, folder: folder.clone(), last: (0, Instant::now()), bps: 0.0 });
        let mut t = Tracked::new(id.clone(), spec, extra, input);
        t.resumed = true;
        t.retried = true;
        self.active.push(t);
        id
    }

    /// Stops an FTP job (it keeps its sidecar and resumes when added again).
    pub fn cancel_ftp(&mut self, id: &str) -> bool {
        match self.ftp.get(id) {
            Some(r) => {
                r.prog.cancel.store(true, Ordering::Relaxed);
                true
            }
            None => false,
        }
    }

    /// FTP jobs: a snapshot shaped like the engine's link items (for progress and `dx serve`), and the result of
    /// each that ended.
    fn step_ftp(&mut self, show: bool) -> Vec<(usize, Value)> {
        let mut out = Vec::new();
        let started = self.started;
        for (i, t) in self.active.iter_mut().enumerate().filter(|(_, t)| t.is_ftp()) {
            let Some(run) = self.ftp.get_mut(&t.id) else { continue };
            let done = run.prog.done.load(Ordering::Relaxed);
            let total = run.prog.total.load(Ordering::Relaxed);
            let dt = run.last.1.elapsed().as_secs_f64();
            if dt >= 0.5 {
                let inst = done.saturating_sub(run.last.0) as f64 / dt;
                run.bps = if run.bps == 0.0 { inst } else { run.bps * 0.6 + inst * 0.4 };
                run.last = (done, Instant::now());
            }
            let item = json!({
                "id": t.id, "state": if run.handle.is_finished() { "verifying" } else { "downloading" },
                "name": run.name, "folder": run.folder.to_string_lossy(), "downloaded": done,
                "size": (total > 0).then_some(total), "down_bps": run.bps as u64,
                "connections": run.prog.connections.load(Ordering::Relaxed),
                "eta": (total > 0 && run.bps > 0.0).then(|| ((total - done.min(total)) as f64 / run.bps) as i64),
            });
            if show {
                crate::out::event(&progress_line(t, &item, started));
            }
            t.last = Some(item);
            if !run.handle.is_finished() {
                continue;
            }
            let run = self.ftp.remove(&t.id).unwrap();
            let res = run.handle.join().unwrap_or_else(|_| Err(("INTERNAL", "the download thread crashed".into())));
            let v = match res {
                Err((code, e)) => failure(t, code, e),
                Ok((path, found)) => {
                    let checksum = match &t.spec {
                        JobSpec::Ftp { checksum, .. } => checksum.clone(),
                        _ => None,
                    };
                    match checksum.map(|c| verify_checksum(&path, &c)) {
                        Some(Err(e)) => {
                            let mut f = failure(t, "CHECKSUM_MISMATCH", e);
                            f["files"] = json!([path.to_string_lossy()]);
                            f
                        }
                        _ => {
                            let mut v = json!({
                                "ok": true, "kind": t.kind().as_str(), "id": t.id, "input": t.input,
                                "name": path.file_name().map(|n| n.to_string_lossy().into_owned()),
                                "folder": run.folder.to_string_lossy(), "files": [path.to_string_lossy()],
                                "bytes": std::fs::metadata(&path).map(|m| m.len()).ok(), "secs": started.elapsed().as_secs(),
                            });
                            for (k, x) in found.iter().chain(&t.extra) {
                                v.as_object_mut().unwrap().entry(k.clone()).or_insert(x.clone());
                            }
                            v
                        }
                    }
                }
            };
            out.push((i, v));
        }
        out
    }

    /// Adds a job to the engine: its engine id, or the failure result.
    pub fn submit(&mut self, spec: JobSpec, extra: Extra, input: String) -> Result<String, Value> {
        if matches!(spec, JobSpec::Ftp { .. }) {
            return Ok(self.submit_ftp(spec, extra, input));
        }
        let mut spec = spec;
        // A link the engine refuses at once (404, a page) goes on with its next mirror, as a failure later does.
        let first = add(&self.engine, &self.o, &spec);
        let mut added = first;
        while added.is_err() {
            let JobSpec::Link { url, mirrors, .. } = &mut spec else { break };
            if mirrors.is_empty() {
                break;
            }
            *url = mirrors.remove(0);
            added = add(&self.engine, &self.o, &spec);
        }
        match added {
            Ok((id, picked_up)) => {
                let mut t = Tracked::new(id.clone(), spec, extra, input);
                t.retried = !picked_up;
                self.active.push(t);
                Ok(id)
            }
            Err(mut v) => {
                v["input"] = json!(input);
                for (k, x) in extra {
                    v.as_object_mut().unwrap().entry(k).or_insert(x);
                }
                Err(v)
            }
        }
    }

    /// The last engine snapshot of a running job.
    pub fn last(&self, id: &str) -> Option<&Value> {
        self.active.iter().find(|t| t.id == id).and_then(|t| t.last.as_ref())
    }

    /// Stops following a job (it was removed from the engine by the caller).
    pub fn forget(&mut self, id: &str) {
        self.active.retain(|t| t.id != id);
    }

    /// One pass over the engine: the (engine id, result) of every job that ended. `Err` when the engine can't be read.
    pub fn step(&mut self) -> Result<Vec<(String, Value)>, Value> {
        let engine = self.engine.clone();
        // Joins that finished on their worker thread report back to the engine.
        let mut k = 0;
        while k < self.mux_jobs.len() {
            if !self.mux_jobs[k].1.is_finished() {
                k += 1;
                continue;
            }
            let (id, h) = self.mux_jobs.swap_remove(k);
            match h.join().unwrap_or_else(|_| Err("the join crashed".into())) {
                Ok(()) => {
                    let _ = engine.finish_mux(&id, true, "");
                }
                Err(m) => {
                    let _ = engine.finish_mux(&id, false, &m);
                }
            }
        }

        let list = engine.list().map_err(|e| json!({"ok":false,"code":e.code.as_str(),"message":e.message}))?;
        let show = !self.every.is_zero() && self.last_progress.elapsed() >= self.every;
        if show {
            self.last_progress = Instant::now();
        }
        let (started, seeding) = (self.started, self.seeding);
        // Post-processing that finished reports now.
        let mut ready: Vec<(String, Value)> = Vec::new();
        let mut k = 0;
        while k < self.post_jobs.len() {
            if self.post_jobs[k].1.is_finished() {
                let (id, h) = self.post_jobs.swap_remove(k);
                let v = h.join().unwrap_or_else(|_| json!({"ok": false, "code": "POSTPROCESS_FAILED", "message": "post-processing crashed", "id": id}));
                ready.push((id, v));
            } else {
                k += 1;
            }
        }
        let mut spawned: Vec<(String, std::thread::JoinHandle<Value>)> = Vec::new();
        let mut finished: Vec<(usize, Value)> = self.step_ftp(show);
        for (i, t) in self.active.iter_mut().enumerate() {
            if t.is_ftp() {
                continue;
            }
            let key = if t.is_torrent() { "torrents" } else { "downloads" };
            let Some(item) = find(&list, key, &t.id) else {
                if t.added.elapsed() > Duration::from_secs(30) {
                    finished.push((i, failure(t, "NOT_FOUND", "the download disappeared from the engine".into())));
                }
                continue;
            };
            if show {
                crate::out::event(&progress_line(t, &item, started));
            }
            if std::env::var_os("DX_TIMING").is_some() && t.last.as_ref().map(|l| &l["state"]) != Some(&item["state"]) {
                eprintln!("timing: {} {} at {:?}", t.id, item["state"], t.added.elapsed());
            }
            t.last = Some(item.clone());
            if t.is_torrent() {
                let state = item["state"].as_str().unwrap_or("");
                let done = item["finished"].as_bool() == Some(true) || state == "COMPLETED" || state == "SEEDING";
                if done && !(seeding && state == "SEEDING") {
                    finished.push((i, torrent_done(&engine, t, &item, started, seeding)));
                } else if state == "ERROR" {
                    if !t.retried {
                        t.retried = true;
                        let _ = engine.resume(&t.id);
                    } else {
                        finished.push((i, error_from(t, &item, "the torrent stopped with an error")));
                    }
                } else if state == "PAUSED" {
                    if let Some(h) = item["hold_reason"].as_str().or(item["health"].as_str()) {
                        finished.push((i, failure(t, "NEEDS_CHOICE", format!("the torrent is held ({h}); pick another --dir"))));
                    } else if !t.resumed {
                        t.resumed = true;
                        let _ = engine.resume(&t.id);
                    }
                }
                continue;
            }
            let state = item["state"].as_str().unwrap_or("");
            match state {
                "finished" => {
                    let v = link_done(&engine, t, &item, started);
                    if v["ok"].as_bool() == Some(true) && v.get(crate::post::KEY).is_some() {
                        spawned.push((t.id.clone(), std::thread::spawn(move || crate::post::run(v))));
                        finished.push((i, Value::Null));
                    } else {
                        finished.push((i, v));
                    }
                }
                "error" if item["error"]["code"].as_str() == Some("STREAM_LIVE") && matches!(t.spec, JobSpec::Link { .. }) => {
                    // A live stream: recorded on a thread of its own until it ends, --timeout or Ctrl-C.
                    let JobSpec::Link { url, folder, name, headers, stream, parts, .. } = &t.spec else { continue };
                    let opts = link_options(&self.o, url, folder, name, headers, stream, parts).to_string();
                    let fname = name.clone().or_else(|| item["name"].as_str().map(String::from)).unwrap_or_else(|| "live.mp4".into());
                    let out = folder.join(&fname);
                    let _ = engine.remove_download(&t.id, false);
                    // Stop a little before the call's deadline (5% of it, 1 to 10 s) to join the tracks in time.
                    let deadline = self.o.timeout.filter(|s| *s > 0).map(|s| {
                        let t = Duration::from_secs(s);
                        self.started + t.saturating_sub((t / 20).clamp(Duration::from_secs(1), Duration::from_secs(10)))
                    });
                    let mut v = json!({"ok": true, "kind": t.kind().as_str(), "id": t.id, "input": t.input, "name": fname, "folder": folder.to_string_lossy()});
                    for (k, x) in &t.extra {
                        v.as_object_mut().unwrap().entry(k.clone()).or_insert(x.clone());
                    }
                    let (e2, u2, show) = (engine.clone(), url.clone(), !self.every.is_zero());
                    spawned.push((t.id.clone(), std::thread::spawn(move || live_job(e2, u2, opts, out, deadline, show, v))));
                    finished.push((i, Value::Null));
                }
                "error" | "needs_link" => {
                    // Another mirror of the same file first, then one fresh try, then the error.
                    let JobSpec::Link { mirrors, folder, name, headers, stream, parts, .. } = &t.spec else { continue };
                    if t.mirror < mirrors.len() {
                        let next_url = mirrors[t.mirror].clone();
                        t.mirror += 1;
                        let opts = link_options(&self.o, &next_url, folder, name, headers, stream, parts);
                        // The same download on the next mirror keeps its bytes; one that never reached the file (a
                        // 404 at the first request) has none, and the engine won't re-point it: start it afresh.
                        let moved = engine.refresh_download_url(&t.id, &next_url, &opts.to_string()).is_ok()
                            && engine.retry_download(&t.id, false).is_ok();
                        if !moved {
                            let _ = engine.remove_download(&t.id, false);
                            let mut spec = t.spec.clone();
                            if let JobSpec::Link { url, .. } = &mut spec {
                                *url = next_url;
                            }
                            match add(&engine, &self.o, &spec) {
                                Ok((id, _)) => {
                                    t.id = id;
                                    t.added = Instant::now();
                                }
                                Err(v) => {
                                    if t.mirror >= mirrors.len() {
                                        let mut f = failure(t, v["code"].as_str().unwrap_or("FAILED"), v["message"].as_str().unwrap_or("").to_string());
                                        f["mirrors_tried"] = json!(t.mirror + 1);
                                        finished.push((i, f));
                                    }
                                }
                            }
                        }
                    } else if !t.retried && state == "error" {
                        t.retried = true;
                        if let Err(e) = engine.retry_download(&t.id, false) {
                            finished.push((i, failure(t, e.code.as_str(), e.message)));
                        }
                    } else if state == "needs_link" {
                        // A site's signed links expire (YouTube's after hours, or sooner when the server decides):
                        // the page is read again and the same formats picked, twice at most.
                        let (folder, name) = (folder.clone(), name.clone().unwrap_or_default());
                        let fresh = if t.relinks < 2 && matches!(t.kind(), Kind::Site | Kind::Stream) {
                            t.relinks += 1;
                            let page = t.extra.get("webpage_url").and_then(|v| v.as_str()).unwrap_or(&t.input).to_string();
                            let fid = t.extra.get("format_id").and_then(|v| v.as_str()).map(String::from);
                            fid.and_then(|f| crate::site::relink(&self.o, &page, &f, folder, name))
                        } else {
                            None
                        };
                        let moved = match &fresh {
                            Some(JobSpec::Link { url, folder, name, headers, stream, parts, .. }) => {
                                let opts = link_options(&self.o, url, folder, name, headers, stream, parts);
                                let r = engine.refresh_download_url(&t.id, url, &opts.to_string());
                                if std::env::var_os("DX_TIMING").is_some() {
                                    eprintln!("relink {}: {:?}", t.id, r.as_ref().map_err(|e| e.message.clone()));
                                }
                                r.is_ok()
                            }
                            _ => {
                                if std::env::var_os("DX_TIMING").is_some() {
                                    eprintln!("relink {}: no fresh link (try {})", t.id, t.relinks);
                                }
                                false
                            }
                        };
                        if moved {
                            let _ = engine.retry_download(&t.id, false);
                            if let Some(spec) = fresh {
                                t.spec = spec;
                            }
                        } else {
                            finished.push((i, failure(t, "NEEDS_LINK", "the link expired; run again with a fresh link".into())));
                        }
                    } else {
                        finished.push((i, error_from(t, &item, "the download failed")));
                    }
                }
                // A file is already at the name: the engine waits for an answer, which the flags give.
                "paused" if item["existing"].is_object() && !t.answered => {
                    t.answered = true;
                    if let Some(v) = answer_existing(&engine, &self.o, t, &item, started) {
                        if v["ok"].as_bool() == Some(true) && v.get(crate::post::KEY).is_some() {
                            spawned.push((t.id.clone(), std::thread::spawn(move || crate::post::run(v))));
                            finished.push((i, Value::Null));
                        } else {
                            finished.push((i, v));
                        }
                    }
                }
                "downloading" if self.o.lowest_speed_limit.is_some() => {
                    let limit = self.o.lowest_speed_limit.unwrap_or(0);
                    let since = *t.moving_since.get_or_insert_with(Instant::now);
                    let bps = item["down_bps"].as_u64().unwrap_or(0);
                    if since.elapsed() < STARTUP_IDLE || bps > limit {
                        t.slow_since = None;
                        continue;
                    }
                    if t.slow_since.get_or_insert_with(Instant::now).elapsed() < SLOW_FOR {
                        continue;
                    }
                    // aria2 closes a connection at or under the limit and goes on with the next mirror; with none
                    // left the download fails (`TOO_SLOW`, aria2's exit status 5) and keeps its bytes for a rerun.
                    t.slow_since = None;
                    t.moving_since = None;
                    let JobSpec::Link { mirrors, folder, name, headers, stream, parts, .. } = &t.spec else { continue };
                    if t.mirror < mirrors.len() {
                        let next_url = mirrors[t.mirror].clone();
                        t.mirror += 1;
                        let opts = link_options(&self.o, &next_url, folder, name, headers, stream, parts);
                        let _ = engine.pause_download(&t.id);
                        if engine.refresh_download_url(&t.id, &next_url, &opts.to_string()).is_ok() {
                            let _ = engine.resume_download(&t.id);
                            continue;
                        }
                    }
                    let _ = engine.pause_download(&t.id);
                    let mut f = failure(t, "TOO_SLOW", format!("the download ran at or under --lowest-speed-limit ({limit} B/s); run again to resume"));
                    f["progress"] = progress_line(t, &item, started);
                    finished.push((i, f));
                }
                // A batch call resumes a job the engine paused on its own (restored from an earlier run); `dx serve`
                // pauses on request, and marks those as resumed so they stay paused.
                "paused" if !t.resumed => {
                    t.resumed = true;
                    let _ = engine.resume_download(&t.id);
                }
                "verifying" if item["mux_needed"].as_bool() == Some(true) && self.mux_started.insert(t.id.clone()) => {
                    t.muxing = true;
                    let item = item.clone();
                    let id = t.id.clone();
                    if item["extract_audio"].as_bool() == Some(true) {
                        let _ = engine.finish_mux(&id, false, "audio extraction runs after the download in dx");
                    } else {
                        self.mux_jobs.push((id, std::thread::spawn(move || mux::join_download(&item))));
                    }
                }
                _ => {}
            }
        }
        // Remove finished ones, highest index first so the others keep their place.
        finished.sort_by(|a, b| b.0.cmp(&a.0));
        let mut out = Vec::with_capacity(finished.len());
        for (i, v) in finished {
            let t = self.active.remove(i);
            // Null: the download went on to post-processing, and reports when that ends.
            if !v.is_null() {
                out.push((t.id, v));
            }
        }
        out.reverse();
        self.post_jobs.extend(spawned);
        out.extend(ready);
        Ok(out)
    }

    /// Whether post-processing (audio extraction, tagging) is still running for a finished download.
    pub fn post_busy(&self) -> bool {
        !self.post_jobs.is_empty()
    }

    /// Follows a download the engine already has (restored from an earlier `dx serve`).
    pub fn adopt(&mut self, id: &str, torrent: bool, input: &str, folder: PathBuf) {
        let spec = if torrent {
            JobSpec::Torrent { source: input.to_string(), folder, files: None }
        } else {
            JobSpec::Link {
                url: input.to_string(),
                folder,
                name: None,
                headers: BTreeMap::new(),
                stream: None,
                parts: None,
                mirrors: Vec::new(),
                checksum: None,
                kind: Kind::File,
            }
        };
        let mut t = Tracked::new(id.to_string(), spec, Extra::new(), input.to_string());
        t.resumed = true;
        self.active.push(t);
    }

    /// Marks a job as one the runner must not resume on its own (paused on request).
    pub fn hold(&mut self, id: &str) {
        if let Some(t) = self.active.iter_mut().find(|t| t.id == id) {
            t.resumed = true;
        }
    }

    /// Every job still running, as a timeout result (with its last progress).
    pub fn time_out(&mut self) -> Vec<Value> {
        let started = self.started;
        self.active
            .drain(..)
            .map(|t| {
                let mut v = failure(&t, "TIMEOUT", "timed out; run the same command again to resume".into());
                if let Some(item) = &t.last {
                    v["progress"] = progress_line(&t, item, started);
                }
                v
            })
            .collect()
    }
}

/// Ctrl-C during a live recording: stop recording and keep what was recorded. A second Ctrl-C quits at once.
static LIVE_STOP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(unix)]
fn stop_live_on_ctrl_c() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    extern "C" fn on_int(_: libc::c_int) {
        if LIVE_STOP.swap(true, Ordering::SeqCst) {
            unsafe { libc::_exit(130) };
        }
    }
    ONCE.call_once(|| unsafe {
        libc::signal(libc::SIGINT, on_int as extern "C" fn(libc::c_int) as libc::sighandler_t);
    });
}

#[cfg(not(unix))]
fn stop_live_on_ctrl_c() {}

/// Records a live stream, joins its tracks into `out` and post-processes it like any download.
fn live_job(engine: Arc<MaglevEngine>, url: String, opts: String, out: PathBuf, deadline: Option<Instant>, show: bool, mut v: Value) -> Value {
    stop_live_on_ctrl_c();
    let bytes = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let rec = {
        let (b2, done) = (bytes.clone(), Arc::new(std::sync::atomic::AtomicBool::new(false)));
        let d2 = done.clone();
        let ticker = show.then(|| {
            std::thread::spawn(move || {
                let t0 = Instant::now();
                while !d2.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(500));
                    if t0.elapsed().as_millis() % 5000 < 500 {
                        crate::out::event(&json!({"live": true, "recorded_bytes": b2.load(Ordering::Relaxed), "secs": t0.elapsed().as_secs()}));
                    }
                }
            })
        });
        let r = engine.record_live(&url, &opts, &out, &LIVE_STOP, deadline, &bytes);
        done.store(true, Ordering::Relaxed);
        if let Some(t) = ticker {
            let _ = t.join();
        }
        r
    };
    let rec = match rec {
        Ok(r) => r,
        Err(e) => {
            v["ok"] = json!(false);
            v["code"] = json!("STREAM_LIVE");
            v["message"] = json!(e.message);
            crate::post::discard(&v);
            if let Some(o) = v.as_object_mut() {
                o.remove(crate::post::KEY);
            }
            return v;
        }
    };
    let paths: Vec<&Path> = rec.tracks.iter().map(|t| t.path.as_path()).collect();
    let joined = if paths.len() == 1 { dx_core::mux::remux_single(paths[0], &out) } else { dx_core::mux::remux_files(&paths, &out) };
    let live = json!({
        "ended": rec.ended,
        "stopped": if rec.ended { None } else if LIVE_STOP.load(Ordering::Relaxed) { Some("ctrl-c") } else { Some("timeout") },
        "seconds": (rec.seconds * 10.0).round() / 10.0,
        "segments": rec.tracks.iter().map(|t| t.segments).max().unwrap_or(0),
        "skipped_segments": rec.tracks.iter().map(|t| t.skipped).sum::<u64>(),
    });
    v["live"] = live;
    if let Err(e) = joined {
        v["ok"] = json!(false);
        v["code"] = json!("MUX_FAILED");
        v["message"] = json!(format!("the recording is kept as its tracks: {e}"));
        v["files"] = json!(paths.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>());
        if let Some(o) = v.as_object_mut() {
            o.remove(crate::post::KEY);
        }
        return v;
    }
    for p in &paths {
        let _ = std::fs::remove_file(p);
    }
    v["files"] = json!([out.to_string_lossy()]);
    v["bytes"] = json!(std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0));
    if v.get(crate::post::KEY).is_some() {
        return crate::post::run(v);
    }
    v
}

/// Runs everything `next` produces, at most `jobs` at once, until all are done or the deadline passes. Returns the
/// results in the order the jobs finished, and whether the deadline passed.
/// `on_done` sees each result as it comes (to record it in the archive, run hooks, ...), before it is kept.
pub fn run_all(engine: &Arc<MaglevEngine>, o: &Opts, mut next: impl FnMut() -> Option<Produced>, mut on_done: impl FnMut(&mut Value)) -> (Vec<Value>, bool) {
    let deadline = o.timeout.filter(|t| *t > 0).map(|t| Instant::now() + Duration::from_secs(t));
    let jobs = o.jobs.unwrap_or(5).max(1) as usize;
    let mut runner = Runner::new(engine, o);
    let mut results = Vec::new();
    let mut exhausted = false;
    let mut keep = |mut v: Value, results: &mut Vec<Value>| {
        on_done(&mut v);
        results.push(v);
    };
    loop {
        // Fill free slots. The engine queues past its own limit too, so this mainly keeps extraction lazy.
        while !exhausted && runner.active.len() < jobs {
            match next() {
                None => exhausted = true,
                Some(Produced::Done(v)) => keep(v, &mut results),
                Some(Produced::Job { spec, extra, input }) => {
                    if let Err(v) = runner.submit(spec, extra, input) {
                        keep(v, &mut results);
                    }
                }
            }
        }
        if exhausted && runner.active.is_empty() && !runner.post_busy() {
            return (results, false);
        }
        match runner.step() {
            Ok(done) => {
                for (_, v) in done {
                    keep(v, &mut results);
                }
            }
            Err(v) => {
                keep(v, &mut results);
                return (results, false);
            }
        }
        if deadline.is_some_and(|d| Instant::now() >= d) {
            let timed_out = runner.time_out();
            let any = !timed_out.is_empty();
            for v in timed_out {
                keep(v, &mut results);
            }
            // Post-processing and live recordings (which stop at the deadline themselves) finish what they hold.
            while runner.post_busy() {
                std::thread::sleep(POLL);
                if let Ok(done) = runner.step() {
                    for (_, v) in done {
                        keep(v, &mut results);
                    }
                }
            }
            return (results, any || !exhausted);
        }
        // Done now: no last sleep before saying so.
        if exhausted && runner.active.is_empty() && !runner.post_busy() {
            return (results, false);
        }
        // A small file is done in milliseconds: poll quickly at first, then at the usual pace.
        std::thread::sleep(if runner.started.elapsed() < Duration::from_millis(150) { Duration::from_millis(2) } else { POLL });
    }
}

/// The result of a whole call: the single result when there was one job, else a summary with every result.
pub fn summarize(results: Vec<Value>, timed_out: bool, single: bool) -> Outcome {
    let failed = results.iter().filter(|r| r["ok"].as_bool() != Some(true)).count();
    let code = if timed_out { 3 } else if failed > 0 { 1 } else { 0 };
    if single && results.len() == 1 {
        return Outcome { code, value: results.into_iter().next().unwrap() };
    }
    if results.is_empty() {
        return Outcome { code: 1, value: json!({"ok": false, "code": "NOTHING", "message": "nothing to download"}) };
    }
    let files: Vec<Value> = results.iter().flat_map(|r| r["files"].as_array().cloned().unwrap_or_default()).collect();
    let bytes: u64 = results.iter().filter_map(|r| r["bytes"].as_u64()).sum();
    Outcome {
        code,
        value: json!({
            "ok": failed == 0 && !timed_out,
            "count": results.len(),
            "failed": failed,
            "files": files,
            "bytes": bytes,
            "results": results,
        }),
    }
}
