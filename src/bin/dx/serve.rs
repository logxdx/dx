//! `dx serve`: an aria2c-compatible JSON-RPC server, so the tools that drive aria2c (AriaNg, browser extensions,
//! download managers, scripts) drive dx: `aria2.addUri`, `addTorrent`, `addMetalink`, `tellStatus`, `tellActive`,
//! `tellWaiting`, `tellStopped`, `pause`, `unpause`, `remove`, `getGlobalStat`, `system.multicall` and the rest of
//! the common set. Everything dx downloads goes in: files, torrents, streams, FTP/FTPS, SFTP, and video site pages (an
//! `addUri` of a YouTube link downloads the video, and a playlist adds one download per entry).
//!
//! HTTP POST (or aria2's GET form) on `/jsonrpc`, port 6800 by default, localhost unless `--rpc-listen-all`,
//! `--rpc-secret` checked as aria2 does (`"token:<secret>"` as the first parameter). The same path also speaks
//! WebSocket (RFC 6455, written here by hand): each text message is a request or a batch, answered as over HTTP,
//! and every open socket gets aria2's notifications (`aria2.onDownloadStart`, `onDownloadComplete`, ...) as
//! downloads change state.

use crate::args::{guess_kind, parse_index_list, parse_rate, Input, Kind, Opts};
use crate::run::{Produced, Runner};
use crate::{base_dir, http_for, produce, runtime, start_engine, stop_engine, Ctx, Outcome, Pending};
use dx_core::MaglevEngine;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const ARIA2_VERSION: &str = "1.37.0";

/// One download as the RPC client sees it.
struct Job {
    gid: String,
    /// The runner's id (engine id, or `ftp_...`); none while a site link is still being read.
    id: Option<String>,
    uris: Vec<String>,
    dir: PathBuf,
    torrent: bool,
    paused: bool,
    /// The final result once it ended (complete, error or removed).
    result: Option<Value>,
    removed: bool,
}

struct State {
    runner: Runner,
    jobs: Vec<Job>,
    base: Opts,
    engine: Arc<MaglevEngine>,
    /// What each gid last looked like to the notifier, so it reports changes rather than states.
    seen: HashMap<String, Seen>,
}

/// The notifier's memory of one download.
#[derive(Default)]
struct Seen {
    /// The aria2 status at the last pass; empty before the first.
    status: &'static str,
    started: bool,
    /// `onBtDownloadComplete` went out (a torrent that keeps seeding gets it before its `onDownloadComplete`).
    bt_done: bool,
}

/// A WebSocket's writing side, shared by its reader (answers) and the notifier.
type WsWriter = Arc<Mutex<TcpStream>>;

struct Server {
    state: Mutex<State>,
    secret: Option<String>,
    session: String,
    gids: AtomicU64,
    quit: AtomicBool,
    /// Open WebSockets, by a connection number.
    sockets: Mutex<Vec<(u64, WsWriter)>>,
    socket_n: AtomicU64,
}

#[derive(Debug)]
struct RpcError(i64, String);

fn err<T>(msg: impl Into<String>) -> Result<T, RpcError> {
    Err(RpcError(1, msg.into()))
}

impl Server {
    fn new_gid(&self) -> String {
        let n = self.gids.fetch_add(1, Ordering::Relaxed);
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
        format!("{:016x}", crate::fnv64(&format!("{t}:{n}:{}", std::process::id())))
    }
}

/// Standard base64 (with or without padding), for `addTorrent` / `addMetalink` / the GET form's params.
fn b64(s: &str) -> Result<Vec<u8>, RpcError> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' | b'\r' | b'\n' | b' ' => continue,
            _ => return err("bad base64"),
        } as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Ok(out)
}

fn s(v: &Value) -> String {
    match v {
        Value::String(x) => x.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// aria2 option names on top of the server's own options.
fn opts_for(base: &Opts, options: &Value) -> Result<Opts, RpcError> {
    let mut o = base.clone();
    o.cmd = "get".into();
    let Some(m) = options.as_object() else { return Ok(o) };
    for (k, v) in m {
        let val = s(v);
        match k.as_str() {
            // An empty or null `dir` keeps the server's folder (it would otherwise mean the current directory).
            "dir" if !val.is_empty() => o.dir = Some(PathBuf::from(val)),
            "out" => o.output = Some(val),
            "split" | "max-connection-per-server" => o.segments = val.parse().ok().or(o.segments),
            "max-download-limit" => o.limit_bps = parse_rate(&val).ok().filter(|b| *b > 0),
            "user-agent" => o.user_agent = Some(val),
            "referer" => o.referer = Some(val),
            "checksum" => o.checksum = Some(val),
            "select-file" => o.files = parse_index_list(&val, "select-file").ok(),
            "seed-ratio" => o.seed_ratio = val.parse().ok(),
            "seed-time" => o.seed_time_mins = val.parse().ok(),
            "header" => {
                let list: Vec<String> = match v {
                    Value::Array(a) => a.iter().map(s).collect(),
                    _ => vec![val],
                };
                for h in list {
                    if let Some((name, value)) = h.split_once(':') {
                        o.headers.push((name.trim().to_string(), value.trim().to_string()));
                    }
                }
            }
            // dx options by their own names (`format`, `quality`, `extract-audio`) for site links.
            "format" => o.format = Some(val),
            "quality" => o.quality = Some(val),
            "extract-audio" => o.extract_audio = val == "true",
            _ => {}
        }
    }
    Ok(o)
}

/// What an input becomes: the jobs to start (a site page may give several), or a result known at once.
fn resolve(o: &Opts, engine: &Arc<MaglevEngine>, input: Input) -> Vec<Produced> {
    let mut o = o.clone();
    o.inputs = vec![input.clone()];
    let http = match http_for(&o) {
        Ok(h) => h,
        Err(Outcome { value, .. }) => return vec![Produced::Done(value)],
    };
    let mut ctx = Ctx {
        o: &o,
        http,
        rt: runtime(),
        base: base_dir(&o),
        queue: VecDeque::from([Pending::Input(input, 0)]),
        printed: Vec::new(),
        single_json: None,
        title_filter: None,
        shared: Default::default(),
    };
    let mut out = Vec::new();
    while let Some(p) = ctx.queue.pop_front() {
        if let Some(x) = produce(&mut ctx, engine, p) {
            out.push(x);
        }
    }
    out
}

impl Server {
    /// Adds the inputs; one gid per job started (or per failure, so the client sees it as an error).
    fn add_inputs(&self, inputs: Vec<Input>, options: &Value) -> Result<Vec<String>, RpcError> {
        let (base, engine) = {
            let st = self.state.lock().unwrap();
            (st.base.clone(), st.engine.clone())
        };
        let o = opts_for(&base, options)?;
        let pause = options.get("pause").map(s).as_deref() == Some("true");
        let mut gids = Vec::new();
        for input in inputs {
            let uris: Vec<String> = std::iter::once(input.link.clone()).chain(input.mirrors.iter().cloned()).collect();
            let torrent = guess_kind(&input.link) == Kind::Torrent;
            // Extraction runs without the lock: a site page can take seconds.
            let produced = resolve(&o, &engine, input.clone());
            let mut st = self.state.lock().unwrap();
            for p in produced {
                let gid = self.new_gid();
                let mut job = Job {
                    gid: gid.clone(),
                    id: None,
                    uris: uris.clone(),
                    dir: base_dir(&o),
                    torrent,
                    paused: false,
                    result: None,
                    removed: false,
                };
                match p {
                    Produced::Done(v) => job.result = Some(v),
                    Produced::Job { spec, extra, input: inp } => match st.runner.submit(spec, extra, inp) {
                        Ok(id) => {
                            if pause {
                                pause_engine(&st.engine, &id, torrent);
                                st.runner.hold(&id);
                                job.paused = true;
                            }
                            job.id = Some(id);
                        }
                        Err(v) => job.result = Some(v),
                    },
                }
                gids.push(gid);
                st.jobs.push(job);
            }
        }
        if gids.is_empty() {
            return err("nothing to download at that link");
        }
        Ok(gids)
    }
}

fn pause_engine(engine: &Arc<MaglevEngine>, id: &str, torrent: bool) {
    if torrent {
        let _ = engine.pause(id);
    } else if !id.starts_with("ftp_") {
        let _ = engine.pause_download(id);
    }
}

/// The runner's last snapshot of a job (null before the first, or once it ended).
fn item_of(st: &State, j: &Job) -> Value {
    j.id.as_deref().and_then(|id| st.runner.last(id)).cloned().unwrap_or(Value::Null)
}

/// aria2's status word for a job: active, waiting, paused, complete, error or removed.
fn status_name(j: &Job, item: &Value) -> &'static str {
    let state = item["state"].as_str().unwrap_or("");
    if let Some(r) = &j.result {
        if j.removed {
            "removed"
        } else if r["ok"].as_bool() == Some(true) {
            "complete"
        } else {
            "error"
        }
    } else if j.torrent {
        if j.paused {
            "paused"
        } else if item.is_null() || state == "QUEUED" {
            "waiting"
        } else {
            "active"
        }
    } else if j.paused || state == "paused" {
        "paused"
    } else if item.is_null() || matches!(state, "queued" | "resolving") {
        "waiting"
    } else {
        "active"
    }
}

/// aria2's status object for a job, every number as a string.
fn status_of(st: &State, j: &Job) -> Value {
    let item = item_of(st, j);
    let num = |v: &Value| v.as_u64().unwrap_or(0).to_string();
    let status = status_name(j, &item);
    let (done, total, down, up, conns) = if let Some(r) = &j.result {
        let bytes = r["bytes"].as_u64().unwrap_or(0).to_string();
        (bytes.clone(), bytes, "0".into(), "0".into(), "0".into())
    } else if j.torrent {
        let total = item["included_bytes"].as_u64().filter(|b| *b > 0).or(item["total_bytes"].as_u64());
        (num(&item["progress_bytes"]), total.unwrap_or(0).to_string(), num(&item["down_bps"]), num(&item["up_bps"]), num(&item["peers_live"]))
    } else {
        let conns = item["connections"].as_u64().unwrap_or(if status == "active" { 1 } else { 0 });
        (num(&item["downloaded"]), num(&item["size"]), num(&item["down_bps"]), "0".into(), conns.to_string())
    };
    let dir = item["folder"].as_str().or(item["output_folder"].as_str()).map(str::to_string)
        .or_else(|| j.result.as_ref().and_then(|r| r["folder"].as_str().map(str::to_string)))
        .unwrap_or_else(|| j.dir.to_string_lossy().into_owned());
    let paths: Vec<String> = match &j.result {
        Some(r) => r["files"].as_array().map(|a| a.iter().map(s).collect()).unwrap_or_default(),
        None => item["name"].as_str().map(|n| vec![format!("{dir}/{n}")]).unwrap_or_default(),
    };
    let files: Vec<Value> = if paths.is_empty() {
        vec![json!({"index": "1", "path": "", "length": total, "completedLength": done, "selected": "true",
            "uris": j.uris.iter().map(|u| json!({"uri": u, "status": "used"})).collect::<Vec<_>>()})]
    } else {
        paths
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let one = paths.len() == 1;
                json!({"index": (i + 1).to_string(), "path": p,
                    "length": if one { total.clone() } else { std::fs::metadata(p).map(|m| m.len()).unwrap_or(0).to_string() },
                    "completedLength": if one { done.clone() } else { std::fs::metadata(p).map(|m| m.len()).unwrap_or(0).to_string() },
                    "selected": "true",
                    "uris": j.uris.iter().map(|u| json!({"uri": u, "status": "used"})).collect::<Vec<_>>()})
            })
            .collect()
    };
    let mut v = json!({
        "gid": j.gid, "status": status, "totalLength": total, "completedLength": done, "uploadLength": "0",
        "downloadSpeed": down, "uploadSpeed": up, "connections": conns, "dir": dir, "files": files,
        "numPieces": "0", "pieceLength": "1048576", "bitfield": "",
    });
    if let Some(r) = j.result.as_ref().filter(|r| r["ok"].as_bool() != Some(true)) {
        v["errorCode"] = json!(if j.removed { "0" } else { "1" });
        v["errorMessage"] = json!(format!("{}: {}", s(&r["code"]), s(&r["message"])));
    } else if j.result.is_some() {
        v["errorCode"] = json!("0");
    }
    if j.torrent {
        if let Some(id) = &j.id {
            v["infoHash"] = json!(id);
        }
        v["numSeeders"] = json!(num(&item["seeds_live"]));
        v["seeder"] = json!(if item["state"] == "SEEDING" { "true" } else { "false" });
        v["bittorrent"] = json!({"info": {"name": item["name"].as_str().unwrap_or("")}});
    }
    v
}

fn pick_keys(v: Value, keys: Option<&Value>) -> Value {
    let Some(keys) = keys.and_then(Value::as_array).filter(|k| !k.is_empty()) else { return v };
    let Value::Object(m) = v else { return v };
    Value::Object(m.into_iter().filter(|(k, _)| keys.iter().any(|x| x.as_str() == Some(k))).collect())
}

fn page(list: Vec<Value>, offset: i64, num: i64) -> Vec<Value> {
    let n = list.len() as i64;
    // A negative offset counts from the end, and the page is then read backwards (aria2's rule).
    if offset < 0 {
        let start = (n + offset).max(0);
        let mut v: Vec<Value> = list.into_iter().take((start + 1) as usize).collect();
        v.reverse();
        v.truncate(num.max(0) as usize);
        return v;
    }
    list.into_iter().skip(offset as usize).take(num.max(0) as usize).collect()
}

impl Server {
    fn find<'a>(st: &'a mut State, gid: &str) -> Result<&'a mut Job, RpcError> {
        st.jobs.iter_mut().find(|j| j.gid == gid).ok_or_else(|| RpcError(1, format!("GID {gid} is not found")))
    }

    fn call(&self, method: &str, mut params: Vec<Value>) -> Result<Value, RpcError> {
        // `token:<secret>` comes first when a secret is set; aria2 also drops one sent to a server without a secret.
        let token = params.first().and_then(Value::as_str).and_then(|t| t.strip_prefix("token:")).map(str::to_string);
        if token.is_some() {
            params.remove(0);
        }
        if method != "system.listMethods" && method != "system.listNotifications" && method != "system.multicall" {
            if let Some(secret) = &self.secret {
                if token.as_deref() != Some(secret.as_str()) {
                    return err("Unauthorized");
                }
            }
        }
        let p = |i: usize| params.get(i).cloned().unwrap_or(Value::Null);
        match method {
            "aria2.addUri" => {
                let uris: Vec<String> = p(0).as_array().map(|a| a.iter().map(s).filter(|u| !u.is_empty()).collect()).unwrap_or_default();
                let Some(first) = uris.first().cloned() else { return err("No URI to download") };
                let input = Input { link: first, mirrors: uris[1..].to_vec(), ..Default::default() };
                Ok(json!(self.add_inputs(vec![input], &p(1))?[0]))
            }
            "aria2.addTorrent" => {
                let bytes = b64(p(0).as_str().unwrap_or(""))?;
                let st = self.state.lock().unwrap();
                let folder = crate::state_root(&st.base).join("serve-torrents");
                drop(st);
                std::fs::create_dir_all(&folder).map_err(|e| RpcError(1, e.to_string()))?;
                let path = folder.join(format!("{:016x}.torrent", crate::fnv64(&String::from_utf8_lossy(&bytes))));
                std::fs::write(&path, &bytes).map_err(|e| RpcError(1, e.to_string()))?;
                let input = Input { link: path.to_string_lossy().into_owned(), ..Default::default() };
                Ok(json!(self.add_inputs(vec![input], &p(2))?[0]))
            }
            "aria2.addMetalink" => {
                let bytes = b64(p(0).as_str().unwrap_or(""))?;
                let inputs = crate::metalink::parse(&String::from_utf8_lossy(&bytes)).map_err(|e| RpcError(1, e))?;
                Ok(json!(self.add_inputs(inputs, &p(1))?))
            }
            "aria2.remove" | "aria2.forceRemove" => {
                let gid = s(&p(0));
                let mut st = self.state.lock().unwrap();
                let engine = st.engine.clone();
                let job = Self::find(&mut st, &gid)?;
                if job.result.is_some() {
                    return err(format!("Active Download not found for GID#{gid}"));
                }
                let (id, torrent) = (job.id.clone(), job.torrent);
                job.removed = true;
                job.result = Some(json!({"ok": false, "code": "REMOVED", "message": "removed"}));
                if let Some(id) = id {
                    if torrent {
                        let _ = engine.delete(&id, false);
                    } else if id.starts_with("ftp_") {
                        st.runner.cancel_ftp(&id);
                    } else {
                        let _ = engine.remove_download(&id, false);
                    }
                    st.runner.forget(&id);
                }
                Ok(json!(gid))
            }
            "aria2.pause" | "aria2.forcePause" => {
                let gid = s(&p(0));
                let mut st = self.state.lock().unwrap();
                let engine = st.engine.clone();
                let job = Self::find(&mut st, &gid)?;
                let (Some(id), None) = (job.id.clone(), &job.result) else { return err(format!("GID#{gid} cannot be paused now")) };
                if id.starts_with("ftp_") {
                    return err("pausing an FTP or SFTP download is not supported; remove it and add it again to resume");
                }
                job.paused = true;
                pause_engine(&engine, &id, job.torrent);
                st.runner.hold(&id);
                Ok(json!(gid))
            }
            "aria2.unpause" => {
                let gid = s(&p(0));
                let mut st = self.state.lock().unwrap();
                let engine = st.engine.clone();
                let job = Self::find(&mut st, &gid)?;
                let Some(id) = job.id.clone().filter(|_| job.paused) else { return err(format!("GID#{gid} cannot be unpaused now")) };
                job.paused = false;
                if job.torrent {
                    let _ = engine.resume(&id);
                } else {
                    let _ = engine.resume_download(&id);
                }
                Ok(json!(gid))
            }
            "aria2.pauseAll" | "aria2.forcePauseAll" | "aria2.unpauseAll" => {
                let gids: Vec<String> = {
                    let st = self.state.lock().unwrap();
                    st.jobs.iter().filter(|j| j.result.is_none()).map(|j| j.gid.clone()).collect()
                };
                let m = if method == "aria2.unpauseAll" { "aria2.unpause" } else { "aria2.pause" };
                let sec = token.map(|t| json!(format!("token:{t}")));
                for g in gids {
                    let mut ps: Vec<Value> = sec.iter().cloned().collect();
                    ps.push(json!(g));
                    let _ = self.call(m, ps);
                }
                Ok(json!("OK"))
            }
            "aria2.tellStatus" => {
                let gid = s(&p(0));
                let mut st = self.state.lock().unwrap();
                Self::find(&mut st, &gid)?;
                let j = st.jobs.iter().find(|j| j.gid == gid).unwrap();
                Ok(pick_keys(status_of(&st, j), params.get(1)))
            }
            "aria2.getFiles" | "aria2.getUris" | "aria2.getPeers" | "aria2.getServers" => {
                let gid = s(&p(0));
                let mut st = self.state.lock().unwrap();
                Self::find(&mut st, &gid)?;
                let j = st.jobs.iter().find(|j| j.gid == gid).unwrap();
                Ok(match method {
                    "aria2.getFiles" => status_of(&st, j)["files"].clone(),
                    "aria2.getUris" => json!(j.uris.iter().map(|u| json!({"uri": u, "status": "used"})).collect::<Vec<_>>()),
                    _ => json!([]),
                })
            }
            "aria2.tellActive" | "aria2.tellWaiting" | "aria2.tellStopped" => {
                let st = self.state.lock().unwrap();
                let all: Vec<Value> = st.jobs.iter().map(|j| status_of(&st, j)).collect();
                let want: &[&str] = match method {
                    "aria2.tellActive" => &["active"],
                    "aria2.tellWaiting" => &["waiting", "paused"],
                    _ => &["complete", "error", "removed"],
                };
                let list: Vec<Value> = all.into_iter().filter(|v| want.contains(&v["status"].as_str().unwrap_or(""))).collect();
                let (list, keys) = if method == "aria2.tellActive" {
                    (list, params.first())
                } else {
                    (page(list, p(0).as_i64().unwrap_or(0), p(1).as_i64().unwrap_or(1000)), params.get(2))
                };
                Ok(json!(list.into_iter().map(|v| pick_keys(v, keys)).collect::<Vec<_>>()))
            }
            "aria2.getGlobalStat" => {
                let st = self.state.lock().unwrap();
                let all: Vec<Value> = st.jobs.iter().map(|j| status_of(&st, j)).collect();
                let count = |w: &[&str]| all.iter().filter(|v| w.contains(&v["status"].as_str().unwrap_or(""))).count().to_string();
                let sum = |k: &str| all.iter().map(|v| v[k].as_str().and_then(|x| x.parse::<u64>().ok()).unwrap_or(0)).sum::<u64>().to_string();
                Ok(json!({
                    "downloadSpeed": sum("downloadSpeed"), "uploadSpeed": sum("uploadSpeed"),
                    "numActive": count(&["active"]), "numWaiting": count(&["waiting", "paused"]),
                    "numStopped": count(&["complete", "error", "removed"]), "numStoppedTotal": count(&["complete", "error", "removed"]),
                }))
            }
            "aria2.removeDownloadResult" => {
                let gid = s(&p(0));
                let mut st = self.state.lock().unwrap();
                let before = st.jobs.len();
                st.jobs.retain(|j| !(j.gid == gid && j.result.is_some()));
                if st.jobs.len() == before {
                    return err(format!("Could not remove download result of GID#{gid}"));
                }
                Ok(json!("OK"))
            }
            "aria2.purgeDownloadResult" => {
                self.state.lock().unwrap().jobs.retain(|j| j.result.is_none());
                Ok(json!("OK"))
            }
            "aria2.getVersion" => Ok(json!({
                "version": ARIA2_VERSION,
                "enabledFeatures": ["Async DNS", "BitTorrent", "GZip", "HTTPS", "Metalink", "FTP", "SFTP"],
                "dx": env!("CARGO_PKG_VERSION"),
            })),
            "aria2.getSessionInfo" => Ok(json!({"sessionId": self.session})),
            "aria2.getOption" | "aria2.getGlobalOption" => {
                let st = self.state.lock().unwrap();
                let o = &st.base;
                let dir = match method {
                    "aria2.getOption" => {
                        let gid = s(&p(0));
                        st.jobs.iter().find(|j| j.gid == gid).map(|j| j.dir.to_string_lossy().into_owned()).ok_or_else(|| RpcError(1, format!("GID {gid} is not found")))?
                    }
                    _ => base_dir(o).to_string_lossy().into_owned(),
                };
                Ok(json!({
                    "dir": dir, "split": o.segments.unwrap_or(8).to_string(),
                    "max-connection-per-server": o.segments.unwrap_or(8).to_string(),
                    "max-concurrent-downloads": o.jobs.unwrap_or(5).to_string(),
                    "max-overall-download-limit": o.limit_bps.unwrap_or(0).to_string(),
                    "rpc-listen-port": o.rpc_port.unwrap_or(6800).to_string(),
                }))
            }
            "aria2.changeOption" | "aria2.changeGlobalOption" => {
                // The ones that change later adds: the folder, connections, the rate limit for new downloads.
                if method == "aria2.changeGlobalOption" {
                    let mut st = self.state.lock().unwrap();
                    let o = opts_for(&st.base, &p(0))?;
                    st.base.dir = o.dir;
                    st.base.segments = o.segments;
                    st.base.limit_bps = o.limit_bps;
                }
                Ok(json!("OK"))
            }
            "aria2.saveSession" => Ok(json!("OK")),
            "aria2.shutdown" | "aria2.forceShutdown" => {
                self.quit.store(true, Ordering::SeqCst);
                Ok(json!("OK"))
            }
            "system.listMethods" => Ok(json!(METHODS)),
            "system.listNotifications" => Ok(json!(NOTIFICATIONS)),
            "system.multicall" => {
                let calls = p(0).as_array().cloned().unwrap_or_default();
                Ok(json!(calls
                    .iter()
                    .map(|c| {
                        let ps = c["params"].as_array().cloned().unwrap_or_default();
                        match self.call(c["methodName"].as_str().unwrap_or(""), ps) {
                            Ok(v) => json!([v]),
                            Err(RpcError(code, message)) => json!({"code": code, "message": message}),
                        }
                    })
                    .collect::<Vec<_>>()))
            }
            _ => Err(RpcError(-32601, "Method not found".into())),
        }
    }

    fn handle_one(&self, req: &Value) -> Value {
        let id = req.get("id").cloned().unwrap_or(Value::Null);
        let method = req["method"].as_str().unwrap_or("");
        let params = req["params"].as_array().cloned().unwrap_or_default();
        match self.call(method, params) {
            Ok(result) => json!({"id": id, "jsonrpc": "2.0", "result": result}),
            Err(RpcError(code, message)) => json!({"id": id, "jsonrpc": "2.0", "error": {"code": code, "message": message}}),
        }
    }

    fn handle_body(&self, body: &[u8]) -> Value {
        match serde_json::from_slice::<Value>(body) {
            Ok(Value::Array(batch)) => Value::Array(batch.iter().map(|r| self.handle_one(r)).collect()),
            Ok(req) => self.handle_one(&req),
            Err(_) => json!({"id": null, "jsonrpc": "2.0", "error": {"code": -32700, "message": "Parse error."}}),
        }
    }
}

const METHODS: &[&str] = &[
    "aria2.addUri", "aria2.addTorrent", "aria2.addMetalink", "aria2.remove", "aria2.forceRemove", "aria2.pause",
    "aria2.pauseAll", "aria2.forcePause", "aria2.forcePauseAll", "aria2.unpause", "aria2.unpauseAll",
    "aria2.tellStatus", "aria2.getUris", "aria2.getFiles", "aria2.getPeers", "aria2.getServers", "aria2.tellActive",
    "aria2.tellWaiting", "aria2.tellStopped", "aria2.getOption", "aria2.changeOption", "aria2.getGlobalOption",
    "aria2.changeGlobalOption", "aria2.getGlobalStat", "aria2.purgeDownloadResult", "aria2.removeDownloadResult",
    "aria2.getVersion", "aria2.getSessionInfo", "aria2.shutdown", "aria2.forceShutdown", "aria2.saveSession",
    "system.multicall", "system.listMethods", "system.listNotifications",
];

const NOTIFICATIONS: &[&str] = &[
    "aria2.onDownloadStart", "aria2.onDownloadPause", "aria2.onDownloadStop", "aria2.onDownloadComplete",
    "aria2.onDownloadError", "aria2.onBtDownloadComplete",
];

/// The notifications a pass owes: every job's status against the last pass. aria2 sends them as things happen; dx
/// sees state through the runner's poll, so a download that started and finished between two passes still gets its
/// `onDownloadStart` (then `onDownloadComplete`), and a torrent its `onBtDownloadComplete` before the final one.
fn transitions(st: &mut State) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    let mut seen = std::mem::take(&mut st.seen);
    for j in &st.jobs {
        let item = item_of(st, j);
        let now = status_name(j, &item);
        let s = seen.entry(j.gid.clone()).or_default();
        let before = s.status;
        if now == before {
            // Still active: a torrent that has every piece and goes on seeding.
            let seeding = item["state"] == "SEEDING" || item["finished"].as_bool() == Some(true);
            if j.torrent && now == "active" && seeding && !s.bt_done {
                s.bt_done = true;
                out.push(("aria2.onBtDownloadComplete", j.gid.clone()));
            }
            continue;
        }
        s.status = now;
        match now {
            "active" => {
                s.started = true;
                out.push(("aria2.onDownloadStart", j.gid.clone()));
            }
            // A download added paused was never running, so there is nothing to report as paused.
            "paused" if !before.is_empty() => out.push(("aria2.onDownloadPause", j.gid.clone())),
            "complete" => {
                if !s.started {
                    s.started = true;
                    out.push(("aria2.onDownloadStart", j.gid.clone()));
                }
                if j.torrent && !s.bt_done {
                    s.bt_done = true;
                    out.push(("aria2.onBtDownloadComplete", j.gid.clone()));
                }
                out.push(("aria2.onDownloadComplete", j.gid.clone()));
            }
            "error" => out.push(("aria2.onDownloadError", j.gid.clone())),
            "removed" => out.push(("aria2.onDownloadStop", j.gid.clone())),
            _ => {}
        }
    }
    // Results the client cleared are forgotten.
    seen.retain(|gid, _| st.jobs.iter().any(|j| &j.gid == gid));
    st.seen = seen;
    out
}

impl Server {
    /// Sends each notification to every open WebSocket. One that can't take it (gone, or stuck past the write
    /// timeout) is closed, which also ends its reader.
    fn notify(&self, events: &[(&'static str, String)]) {
        if events.is_empty() {
            return;
        }
        let sockets: Vec<(u64, WsWriter)> = self.sockets.lock().unwrap().clone();
        if sockets.is_empty() {
            return;
        }
        let frames: Vec<Vec<u8>> = events
            .iter()
            .map(|(method, gid)| ws_frame(OP_TEXT, json!({"jsonrpc": "2.0", "method": method, "params": [{"gid": gid}]}).to_string().as_bytes()))
            .collect();
        let mut dead = Vec::new();
        for (n, w) in &sockets {
            let mut w = w.lock().unwrap();
            if frames.iter().any(|f| w.write_all(f).is_err()) {
                let _ = w.shutdown(std::net::Shutdown::Both);
                dead.push(*n);
            }
        }
        if !dead.is_empty() {
            self.sockets.lock().unwrap().retain(|(n, _)| !dead.contains(n));
        }
    }
}

// WebSocket (RFC 6455), server side.

const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const OP_CONT: u8 = 0x0;
const OP_TEXT: u8 = 0x1;
const OP_BINARY: u8 = 0x2;
const OP_CLOSE: u8 = 0x8;
const OP_PING: u8 = 0x9;
const OP_PONG: u8 = 0xA;
/// The largest message taken, the same cap as an HTTP body.
const WS_MAX: usize = 64 << 20;

/// Standard base64 with padding (the handshake's accept key).
fn b64_encode(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            out.push(if i <= c.len() { T[(n >> (18 - 6 * i)) as usize & 63] as char } else { '=' });
        }
    }
    out
}

/// `Sec-WebSocket-Accept` for a client's `Sec-WebSocket-Key`.
fn ws_accept(key: &str) -> String {
    use sha1::Digest;
    b64_encode(&sha1::Sha1::digest(format!("{}{WS_GUID}", key.trim()).as_bytes()))
}

/// One server frame: final, unmasked (servers never mask).
fn ws_frame(op: u8, payload: &[u8]) -> Vec<u8> {
    let mut f = Vec::with_capacity(payload.len() + 10);
    f.push(0x80 | op);
    match payload.len() {
        n if n < 126 => f.push(n as u8),
        n if n <= 0xffff => {
            f.push(126);
            f.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            f.push(127);
            f.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    f.extend_from_slice(payload);
    f
}

struct WsFrame {
    fin: bool,
    op: u8,
    payload: Vec<u8>,
}

/// Why a socket gets closed: the close code sent to the client.
enum WsFail {
    /// The connection ended or broke; nothing to send.
    Gone,
    Close(u16),
}

/// Reads one client frame and unmasks it. Clients must mask, control frames must be short and whole, and the
/// reserved bits must be clear (no extension is negotiated).
fn ws_read(r: &mut impl Read) -> Result<WsFrame, WsFail> {
    let mut h = [0u8; 2];
    r.read_exact(&mut h).map_err(|_| WsFail::Gone)?;
    let (fin, op, masked) = (h[0] & 0x80 != 0, h[0] & 0x0f, h[1] & 0x80 != 0);
    let mut len = (h[1] & 0x7f) as u64;
    if len == 126 {
        let mut b = [0u8; 2];
        r.read_exact(&mut b).map_err(|_| WsFail::Gone)?;
        len = u16::from_be_bytes(b) as u64;
    } else if len == 127 {
        let mut b = [0u8; 8];
        r.read_exact(&mut b).map_err(|_| WsFail::Gone)?;
        len = u64::from_be_bytes(b);
    }
    if h[0] & 0x70 != 0 || !masked || (op >= OP_CLOSE && (!fin || len > 125)) {
        return Err(WsFail::Close(1002));
    }
    if len > WS_MAX as u64 {
        return Err(WsFail::Close(1009));
    }
    let mut mask = [0u8; 4];
    r.read_exact(&mut mask).map_err(|_| WsFail::Gone)?;
    let mut payload = vec![0u8; len as usize];
    r.read_exact(&mut payload).map_err(|_| WsFail::Gone)?;
    for (i, b) in payload.iter_mut().enumerate() {
        *b ^= mask[i & 3];
    }
    Ok(WsFrame { fin, op, payload })
}

/// A WebSocket after its handshake: requests in, answers and notifications out, until either side closes.
fn serve_ws(server: &Server, mut r: BufReader<TcpStream>, stream: TcpStream, key: &str) {
    let head = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
        ws_accept(key)
    );
    // An idle socket stays open as long as the client wants it; a client that stops reading is dropped.
    let _ = stream.set_read_timeout(None);
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let w: WsWriter = Arc::new(Mutex::new(stream));
    if w.lock().unwrap().write_all(head.as_bytes()).is_err() {
        return;
    }
    let n = server.socket_n.fetch_add(1, Ordering::Relaxed);
    server.sockets.lock().unwrap().push((n, w.clone()));
    let send = |op: u8, payload: &[u8]| w.lock().unwrap().write_all(&ws_frame(op, payload)).is_ok();
    // A message split over continuation frames, collected until its final frame.
    let mut partial: Option<Vec<u8>> = None;
    let close_code = loop {
        let f = match ws_read(&mut r) {
            Ok(f) => f,
            Err(WsFail::Gone) => break None,
            Err(WsFail::Close(code)) => break Some(code),
        };
        let message = match (f.op, partial.as_mut()) {
            (OP_CLOSE, _) => {
                // Echo the client's code (the first two bytes), as the closing handshake asks.
                let _ = send(OP_CLOSE, f.payload.get(..2).unwrap_or(&[]));
                break None;
            }
            (OP_PING, _) => {
                if !send(OP_PONG, &f.payload) {
                    break None;
                }
                continue;
            }
            (OP_PONG, _) => continue,
            (OP_TEXT | OP_BINARY, None) if f.fin => f.payload,
            (OP_TEXT | OP_BINARY, None) => {
                partial = Some(f.payload);
                continue;
            }
            (OP_CONT, Some(buf)) => {
                if buf.len() + f.payload.len() > WS_MAX {
                    break Some(1009);
                }
                buf.extend_from_slice(&f.payload);
                if !f.fin {
                    continue;
                }
                partial.take().unwrap_or_default()
            }
            // A continuation with nothing to continue, a new message inside another, an unknown opcode.
            _ => break Some(1002),
        };
        let out = server.handle_body(&message);
        if !send(OP_TEXT, out.to_string().as_bytes()) {
            break None;
        }
    };
    if let Some(code) = close_code {
        let _ = send(OP_CLOSE, &code.to_be_bytes());
    }
    server.sockets.lock().unwrap().retain(|(k, _)| *k != n);
    let _ = w.lock().unwrap().shutdown(std::net::Shutdown::Both);
}

fn respond(stream: &mut TcpStream, code: &str, body: &[u8], ctype: &str) {
    let head = format!(
        "HTTP/1.1 {code}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: POST, GET, OPTIONS\r\nAccess-Control-Allow-Headers: Content-Type, Authorization\r\nAccess-Control-Max-Age: 1728000\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
}

fn query_value(query: &str, key: &str) -> Option<String> {
    url::form_urlencoded::parse(query.as_bytes()).find(|(k, _)| k == key).map(|(_, v)| v.into_owned())
}

fn serve_conn(server: &Server, mut stream: TcpStream) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let mut r = BufReader::new(match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    });
    let mut line = String::new();
    if r.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = line.split_whitespace();
    let (method, target) = (parts.next().unwrap_or("").to_string(), parts.next().unwrap_or("/").to_string());
    let mut len = 0usize;
    let mut upgrade = false;
    let (mut ws_key, mut ws_version) = (None, String::new());
    loop {
        let mut h = String::new();
        if r.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
            break;
        }
        let (k, v) = h.split_once(':').unwrap_or((&h, ""));
        match k.trim().to_ascii_lowercase().as_str() {
            "content-length" => len = v.trim().parse().unwrap_or(0),
            "upgrade" => upgrade = v.trim().eq_ignore_ascii_case("websocket"),
            "sec-websocket-key" => ws_key = Some(v.trim().to_string()),
            "sec-websocket-version" => ws_version = v.trim().to_string(),
            _ => {}
        }
    }
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    if path != "/jsonrpc" {
        return respond(&mut stream, "404 Not Found", b"", "text/plain");
    }
    if upgrade {
        let Some(key) = ws_key.filter(|_| method == "GET") else {
            return respond(&mut stream, "400 Bad Request", b"a WebSocket handshake is a GET with Sec-WebSocket-Key", "text/plain");
        };
        if ws_version != "13" {
            let _ = stream.write_all(b"HTTP/1.1 426 Upgrade Required\r\nSec-WebSocket-Version: 13\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            return;
        }
        return serve_ws(server, r, stream, &key);
    }
    match method.as_str() {
        "OPTIONS" => respond(&mut stream, "200 OK", b"", "text/plain"),
        "POST" => {
            if len > 64 << 20 {
                return respond(&mut stream, "413 Payload Too Large", b"", "text/plain");
            }
            let mut body = vec![0u8; len];
            if r.read_exact(&mut body).is_err() {
                return;
            }
            let out = server.handle_body(&body);
            respond(&mut stream, "200 OK", out.to_string().as_bytes(), "application/json-rpc");
        }
        "GET" => {
            // aria2's GET form: method, id, and params as base64 of a JSON array.
            let params = query_value(query, "params").and_then(|p| b64(&p).ok()).and_then(|b| serde_json::from_slice::<Value>(&b).ok());
            let req = json!({"id": query_value(query, "id"), "method": query_value(query, "method").unwrap_or_default(), "params": params.unwrap_or(json!([]))});
            let out = server.handle_one(&req).to_string();
            match query_value(query, "jsoncallback") {
                Some(cb) => respond(&mut stream, "200 OK", format!("{cb}({out})").as_bytes(), "text/javascript"),
                None => respond(&mut stream, "200 OK", out.as_bytes(), "application/json-rpc"),
            }
        }
        _ => respond(&mut stream, "405 Method Not Allowed", b"", "text/plain"),
    }
}

pub fn run(o: &Opts) -> Outcome {
    let base = base_dir(o);
    let port = o.rpc_port.unwrap_or(6800);
    let host = if o.rpc_listen_all { "0.0.0.0" } else { "127.0.0.1" };
    let listener = match TcpListener::bind((host, port)) {
        Ok(l) => l,
        Err(e) => return Outcome::fail(1, "LISTEN_FAILED", format!("{host}:{port}: {e}")),
    };
    let eng = match start_engine(o, &format!("serve\n{}", base.display()), &base) {
        Ok(e) => e,
        Err(e) => return e,
    };
    let engine = eng.engine.clone();
    // No progress lines on stderr: clients ask for status.
    let mut runner = Runner::new(&engine, &Opts { progress: Some(0), ..o.clone() });
    // Downloads left in the engine by an earlier run come back as jobs (their gid is stable: a hash of the id).
    let mut jobs = Vec::new();
    if let Ok(list) = engine.list() {
        for (key, torrent) in [("torrents", true), ("downloads", false)] {
            for item in list[key].as_array().into_iter().flatten() {
                let Some(id) = item["id"].as_str() else { continue };
                let input = if torrent { format!("magnet:?xt=urn:btih:{id}") } else { item["url"].as_str().unwrap_or("").to_string() };
                let folder = PathBuf::from(item["folder"].as_str().or(item["output_folder"].as_str()).unwrap_or(""));
                runner.adopt(id, torrent, &input, folder.clone());
                jobs.push(Job {
                    gid: format!("{:016x}", crate::fnv64(id)),
                    id: Some(id.to_string()),
                    uris: vec![input],
                    dir: folder,
                    torrent,
                    paused: false,
                    result: None,
                    removed: false,
                });
            }
        }
    }
    let server = Arc::new(Server {
        state: Mutex::new(State { runner, jobs, base: o.clone(), engine: engine.clone(), seen: HashMap::new() }),
        secret: o.rpc_secret.clone().filter(|s| !s.is_empty()),
        session: format!("{:016x}", crate::fnv64(&format!("{:?}{}", std::time::SystemTime::now(), std::process::id()))),
        gids: AtomicU64::new(0),
        quit: AtomicBool::new(false),
        sockets: Mutex::new(Vec::new()),
        socket_n: AtomicU64::new(0),
    });
    eprintln!(
        "{}",
        json!({"event": "listening", "rpc": format!("http://{host}:{port}/jsonrpc"), "ws": format!("ws://{host}:{port}/jsonrpc"),
            "dir": base.to_string_lossy(), "secret": server.secret.is_some()})
    );

    // The runner's pass: ended jobs get their result, and status changes go out to the WebSockets.
    {
        let server = server.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_millis(200));
            let events = {
                let mut st = server.state.lock().unwrap();
                if let Ok(done) = st.runner.step() {
                    for (id, v) in done {
                        if let Some(j) = st.jobs.iter_mut().find(|j| j.id.as_deref() == Some(id.as_str()) && j.result.is_none()) {
                            j.result = Some(v);
                        }
                    }
                }
                transitions(&mut st)
            };
            server.notify(&events);
        });
    }
    let _ = listener.set_nonblocking(true);
    loop {
        if server.quit.load(Ordering::SeqCst) {
            break;
        }
        match listener.accept() {
            Ok((stream, _)) => {
                let _ = stream.set_nonblocking(false);
                let server = server.clone();
                std::thread::spawn(move || serve_conn(&server, stream));
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    // Let the shutdown answer go out, then stop the engine; unfinished downloads resume at the next `dx serve`.
    std::thread::sleep(Duration::from_millis(200));
    stop_engine(eng, false, true);
    Outcome::ok(json!({"event": "stopped"}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_and_paging() {
        assert_eq!(b64("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(b64("aGVsbG8").unwrap(), b"hello");
        assert_eq!(b64("-_8").unwrap(), vec![0xfb, 0xff]);
        let l: Vec<Value> = (0..5).map(|i| json!(i)).collect();
        assert_eq!(page(l.clone(), 1, 2), vec![json!(1), json!(2)]);
        assert_eq!(page(l, -1, 2), vec![json!(4), json!(3)]);
    }

    #[test]
    fn websocket_handshake_and_frames() {
        // RFC 6455's own example.
        assert_eq!(ws_accept("dGhlIHNhbXBsZSBub25jZQ=="), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
        for s in ["", "f", "fo", "foo", "foob", "fooba", "foobar"] {
            assert_eq!(b64(&b64_encode(s.as_bytes())).unwrap(), s.as_bytes());
        }
        assert_eq!(b64_encode(b"fo"), "Zm8=");
        // A masked client frame ("Hello", RFC 6455 5.7), then a 300-byte one with a 16-bit length.
        let mut bytes = vec![0x81, 0x85, 0x37, 0xfa, 0x21, 0x3d, 0x7f, 0x9f, 0x4d, 0x51, 0x58];
        let long: Vec<u8> = (0..300u32).map(|i| i as u8).collect();
        bytes.extend([0x02, 0xfe, 0x01, 0x2c, 1, 2, 3, 4]);
        bytes.extend(long.iter().enumerate().map(|(i, b)| b ^ [1, 2, 3, 4][i & 3]));
        let mut r = std::io::Cursor::new(bytes);
        let f = ws_read(&mut r).ok().unwrap();
        assert!(f.fin && f.op == OP_TEXT && f.payload == b"Hello");
        let f = ws_read(&mut r).ok().unwrap();
        assert!(!f.fin && f.op == OP_BINARY && f.payload == long);
        // Unmasked: a protocol error.
        assert!(matches!(ws_read(&mut std::io::Cursor::new(vec![0x81, 0x01, b'x'])), Err(WsFail::Close(1002))));
        assert_eq!(ws_frame(OP_TEXT, b"Hi"), vec![0x81, 2, b'H', b'i']);
        assert_eq!(&ws_frame(OP_TEXT, &[0; 200])[..4], &[0x81, 126, 0, 200]);
    }

    #[test]
    fn aria2_options() {
        let o = opts_for(&Opts::default(), &json!({"dir": "/tmp/x", "split": "16", "header": ["Cookie: a=b"], "max-download-limit": "1M", "select-file": "1,3"})).unwrap();
        assert_eq!(o.dir, Some(PathBuf::from("/tmp/x")));
        assert_eq!(o.segments, Some(16));
        assert_eq!(o.headers, vec![("Cookie".to_string(), "a=b".to_string())]);
        assert_eq!(o.limit_bps, Some(1 << 20));
        assert_eq!(o.files, Some(vec![1, 3]));
    }
}
