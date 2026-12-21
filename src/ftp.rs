//! FTP downloads (`ftp://[user[:pass]@]host[:port]/path`), the way aria2c does them: passive mode, binary, the file
//! split into ranges fetched over several connections at once (`REST` + `RETR`), resumable from a small sidecar.
//! A server that refuses extra connections just gets fewer. Anonymous login unless the link names a user.

use std::fs::{File, OpenOptions};
use std::io;
use std::net::SocketAddr;
use std::os::unix::fs::FileExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::TcpStream;

/// A file is split only from this size up, and no range is smaller than `MIN_RANGE`.
const MIN_SPLIT: u64 = 8 << 20;
const MIN_RANGE: u64 = 2 << 20;
const TIMEOUT: Duration = Duration::from_secs(30);
const ATTEMPTS: u32 = 5;

/// Live progress of one FTP download, read by the caller while it runs.
#[derive(Default)]
pub struct FtpProgress {
    pub done: AtomicU64,
    /// 0 until the size is known.
    pub total: AtomicU64,
    pub connections: AtomicU64,
    /// Set by the caller to stop; the download keeps its sidecar and can resume.
    pub cancel: AtomicBool,
}

#[derive(Debug, Clone)]
pub struct FtpJob {
    pub url: String,
    pub folder: PathBuf,
    pub name: Option<String>,
    pub connections: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FtpUrl {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub pass: String,
    pub path: String,
}

pub fn parse_url(url: &str) -> Result<FtpUrl, String> {
    let u = url::Url::parse(url).map_err(|e| format!("bad FTP link: {e}"))?;
    match u.scheme() {
        "ftp" => {}
        "ftps" => return Err("FTPS (FTP over TLS) is not supported yet".into()),
        s => return Err(format!("not an FTP link ({s}://)")),
    }
    let dec = |s: &str| url::form_urlencoded::parse(format!("x={}", s.replace('+', "%2B")).as_bytes()).next().map(|(_, v)| v.into_owned()).unwrap_or_default();
    let user = if u.username().is_empty() { "anonymous".to_string() } else { dec(u.username()) };
    let pass = u.password().map(dec).unwrap_or_else(|| if user == "anonymous" { "dx@".into() } else { String::new() });
    let path = dec(u.path());
    if path.is_empty() || path.ends_with('/') {
        return Err("the FTP link names a folder, not a file".into());
    }
    Ok(FtpUrl { host: u.host_str().ok_or("FTP link without a host")?.to_string(), port: u.port().unwrap_or(21), user, pass, path })
}

struct Control {
    r: BufReader<OwnedReadHalf>,
    w: OwnedWriteHalf,
    peer: SocketAddr,
}

/// An FTP reply: code and the text of its last line.
async fn reply(r: &mut BufReader<OwnedReadHalf>) -> io::Result<(u32, String)> {
    let mut line = String::new();
    let mut first: Option<String> = None;
    loop {
        line.clear();
        if tokio::time::timeout(TIMEOUT, r.read_line(&mut line)).await.map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "FTP server went quiet"))?? == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "FTP server closed the connection"));
        }
        let l = line.trim_end().to_string();
        let code = l.get(..3).filter(|c| c.chars().all(|ch| ch.is_ascii_digit()));
        match (&first, code) {
            // "123-" opens a multi-line reply that ends with "123 ".
            (None, Some(c)) if l.as_bytes().get(3) == Some(&b'-') => first = Some(c.to_string()),
            (None, Some(c)) => return Ok((c.parse().unwrap_or(0), l[3..].trim().to_string())),
            (Some(f), Some(c)) if c == f && l.as_bytes().get(3) == Some(&b' ') => return Ok((c.parse().unwrap_or(0), l[3..].trim().to_string())),
            _ => {}
        }
    }
}

impl Control {
    async fn connect(u: &FtpUrl) -> Result<Control, String> {
        let s = tokio::time::timeout(TIMEOUT, TcpStream::connect((u.host.as_str(), u.port)))
            .await
            .map_err(|_| "FTP connect timed out".to_string())?
            .map_err(|e| format!("FTP connect: {e}"))?;
        let peer = s.peer_addr().map_err(|e| e.to_string())?;
        let (r, w) = s.into_split();
        let mut c = Control { r: BufReader::new(r), w, peer };
        let (code, text) = reply(&mut c.r).await.map_err(|e| e.to_string())?;
        if code != 220 {
            return Err(format!("FTP server refused the connection: {code} {text}"));
        }
        let (code, text) = c.cmd(&format!("USER {}", u.user)).await?;
        let code = if code == 331 { c.cmd(&format!("PASS {}", u.pass)).await?.0 } else { code };
        if code != 230 && code != 202 {
            return Err(if code == 421 || text.to_ascii_lowercase().contains("too many") {
                "TOO_MANY".into()
            } else {
                format!("FTP login refused: {code} {text}")
            });
        }
        let (code, text) = c.cmd("TYPE I").await?;
        if code != 200 {
            return Err(format!("FTP binary mode refused: {code} {text}"));
        }
        Ok(c)
    }

    async fn cmd(&mut self, line: &str) -> Result<(u32, String), String> {
        self.w.write_all(format!("{line}\r\n").as_bytes()).await.map_err(|e| format!("FTP: {e}"))?;
        reply(&mut self.r).await.map_err(|e| format!("FTP: {e}"))
    }

    /// A passive data connection: EPSV, else PASV (always to the control connection's address: a server behind NAT
    /// often reports its private one).
    async fn data(&mut self) -> Result<TcpStream, String> {
        let (code, text) = self.cmd("EPSV").await?;
        let port = if code == 229 {
            text.split('|').filter_map(|p| p.parse::<u16>().ok()).next()
        } else {
            let (code, text) = self.cmd("PASV").await?;
            if code != 227 {
                return Err(format!("FTP passive mode refused: {code} {text}"));
            }
            let inner = text.split(['(', ')']).nth(1).unwrap_or("");
            let n: Vec<u16> = inner.split(',').filter_map(|x| x.trim().parse().ok()).collect();
            (n.len() == 6).then(|| n[4] * 256 + n[5])
        }
        .ok_or("FTP passive reply without a port")?;
        tokio::time::timeout(TIMEOUT, TcpStream::connect((self.peer.ip(), port)))
            .await
            .map_err(|_| "FTP data connection timed out".to_string())?
            .map_err(|e| format!("FTP data connection: {e}"))
    }
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq)]
struct Range {
    start: u64,
    /// Exclusive.
    end: u64,
    pos: u64,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Side {
    url: String,
    total: u64,
    ranges: Vec<Range>,
}

fn plan(total: u64, n: u32) -> Vec<Range> {
    let n = if total < MIN_SPLIT { 1 } else { (n.max(1) as u64).min(total / MIN_RANGE).max(1) };
    let step = total / n;
    (0..n)
        .map(|i| {
            let start = i * step;
            let end = if i == n - 1 { total } else { start + step };
            Range { start, end, pos: start }
        })
        .collect()
}

/// Fetches `[r.pos, r.end)` over one connection, writing at the file offsets; moves `r.pos` as bytes land.
async fn fetch_range(u: &FtpUrl, file: &File, ranges: &Mutex<Vec<Range>>, idx: usize, whole: bool, prog: &FtpProgress) -> Result<(), String> {
    let mut c = Control::connect(u).await?;
    let mut data = c.data().await?;
    let pos = ranges.lock().unwrap()[idx].pos;
    if pos > 0 {
        let (code, text) = c.cmd(&format!("REST {pos}")).await?;
        if code != 350 {
            return Err(format!("FTP server can't resume (REST): {code} {text}"));
        }
    }
    let (code, text) = c.cmd(&format!("RETR {}", u.path)).await?;
    if code != 150 && code != 125 {
        return Err(if code == 550 { format!("FTP: no such file ({text})") } else { format!("FTP RETR refused: {code} {text}") });
    }
    prog.connections.fetch_add(1, Ordering::Relaxed);
    let mut buf = vec![0u8; 256 * 1024];
    let mut at = pos;
    let result = loop {
        if prog.cancel.load(Ordering::Relaxed) {
            break Err("cancelled".to_string());
        }
        let end = ranges.lock().unwrap()[idx].end;
        if !whole && at >= end {
            break Ok(());
        }
        let n = match tokio::time::timeout(TIMEOUT, data.read(&mut buf)).await {
            Err(_) => break Err("FTP data stalled".into()),
            Ok(Err(e)) => break Err(format!("FTP data: {e}")),
            Ok(Ok(0)) => break if whole || at >= end { Ok(()) } else { Err("FTP data ended early".into()) },
            Ok(Ok(n)) => n,
        };
        let take = if whole { n } else { n.min((end - at) as usize) };
        if let Err(e) = file.write_all_at(&buf[..take], at) {
            break Err(format!("write: {e}"));
        }
        at += take as u64;
        ranges.lock().unwrap()[idx].pos = at;
        prog.done.fetch_add(take as u64, Ordering::Relaxed);
    };
    prog.connections.fetch_sub(1, Ordering::Relaxed);
    // A range that stopped before the end of the file leaves the transfer half done: the server's complaint after
    // the data connection closes is expected, so the control connection is just dropped.
    if whole && result.is_ok() {
        drop(data);
        let _ = tokio::time::timeout(Duration::from_secs(5), reply(&mut c.r)).await;
    }
    let _ = c.w.write_all(b"QUIT\r\n").await;
    result
}

fn file_name_of(u: &FtpUrl) -> String {
    u.path.rsplit('/').next().filter(|s| !s.is_empty()).unwrap_or("download").to_string()
}

/// Downloads the file; returns its path. Blocks the calling thread (it runs its own small runtime).
pub fn download(job: &FtpJob, prog: &Arc<FtpProgress>) -> Result<PathBuf, String> {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())?;
    rt.block_on(download_async(job, prog))
}

async fn download_async(job: &FtpJob, prog: &Arc<FtpProgress>) -> Result<PathBuf, String> {
    let u = parse_url(&job.url)?;
    let name = crate::extract::util::sanitize_filename(&job.name.clone().unwrap_or_else(|| file_name_of(&u)));
    std::fs::create_dir_all(&job.folder).map_err(|e| format!("{}: {e}", job.folder.display()))?;
    let target = job.folder.join(&name);
    let part = job.folder.join(format!("{name}.part"));
    let side_path = job.folder.join(format!("{name}.dx-ftp.json"));

    // The size (and whether the server is there at all) from one control connection.
    let mut c = Control::connect(&u).await.map_err(|e| if e == "TOO_MANY" { "FTP server: too many connections".into() } else { e })?;
    let size = match c.cmd(&format!("SIZE {}", u.path)).await? {
        (213, t) => t.trim().parse::<u64>().ok(),
        (550, t) => return Err(format!("FTP: no such file ({t})")),
        _ => None,
    };
    let _ = c.w.write_all(b"QUIT\r\n").await;
    drop(c);

    let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&part).map_err(|e| format!("{}: {e}", part.display()))?;
    let ranges: Vec<Range> = match size {
        Some(total) => {
            prog.total.store(total, Ordering::Relaxed);
            let saved = std::fs::read(&side_path).ok().and_then(|b| serde_json::from_slice::<Side>(&b).ok());
            match saved {
                Some(s) if s.url == job.url && s.total == total => s.ranges,
                _ => {
                    file.set_len(total).map_err(|e| format!("{}: {e}", part.display()))?;
                    plan(total, job.connections)
                }
            }
        }
        // No SIZE: one connection to the end, from scratch.
        None => {
            file.set_len(0).map_err(|e| e.to_string())?;
            vec![Range { start: 0, end: u64::MAX, pos: 0 }]
        }
    };
    let whole = size.is_none();
    prog.done.store(ranges.iter().map(|r| r.pos - r.start).sum(), Ordering::Relaxed);
    let ranges = Arc::new(Mutex::new(ranges));
    let file = Arc::new(file);
    let total = size.unwrap_or(0);

    // Workers take ranges from a queue; one refused for "too many connections" puts its range back and stops.
    let open: Vec<usize> = {
        let g = ranges.lock().unwrap();
        (0..g.len()).rev().filter(|&i| g[i].pos < g[i].end).collect()
    };
    let queue: Arc<Mutex<Vec<usize>>> = Arc::new(Mutex::new(open));
    let workers = (job.connections.max(1) as usize).min(queue.lock().unwrap().len().max(1));
    let errors: Arc<Mutex<Vec<String>>> = Arc::default();
    let save = {
        let ranges = ranges.clone();
        let side_path = side_path.clone();
        let url = job.url.clone();
        move || {
            if total > 0 {
                let s = Side { url: url.clone(), total, ranges: ranges.lock().unwrap().clone() };
                let _ = std::fs::write(&side_path, serde_json::to_vec(&s).unwrap_or_default());
            }
        }
    };
    let mut tasks = Vec::new();
    for w in 0..workers {
        let (u, file, ranges, queue, prog, errors) = (u.clone(), file.clone(), ranges.clone(), queue.clone(), prog.clone(), errors.clone());
        tasks.push(async move {
            // Staggered starts: some servers refuse a burst of logins.
            tokio::time::sleep(Duration::from_millis(150 * w as u64)).await;
            loop {
                let Some(idx) = queue.lock().unwrap().pop() else { return };
                let mut tries = 0;
                loop {
                    match fetch_range(&u, &file, &ranges, idx, whole, &prog).await {
                        Ok(()) => break,
                        Err(e) if e == "cancelled" => return,
                        Err(e) if e == "TOO_MANY" && w > 0 => {
                            queue.lock().unwrap().push(idx);
                            return;
                        }
                        Err(e) => {
                            tries += 1;
                            if tries >= ATTEMPTS || whole || e.contains("no such file") {
                                errors.lock().unwrap().push(e);
                                return;
                            }
                            tokio::time::sleep(Duration::from_secs(1 << tries.min(4))).await;
                        }
                    }
                }
            }
        });
    }
    let saver = {
        let prog = prog.clone();
        let save = save.clone();
        async move {
            let mut last = Instant::now();
            loop {
                tokio::time::sleep(Duration::from_millis(500)).await;
                if prog.cancel.load(Ordering::Relaxed) {
                    return;
                }
                if last.elapsed() >= Duration::from_secs(5) {
                    last = Instant::now();
                    save();
                }
            }
        }
    };
    tokio::select! {
        _ = futures::future::join_all(tasks) => {}
        _ = saver => {}
    }
    save();
    if prog.cancel.load(Ordering::Relaxed) {
        return Err("stopped; run again to resume".into());
    }
    let done = ranges.lock().unwrap().iter().all(|r| r.pos >= r.end) || (whole && errors.lock().unwrap().is_empty());
    if !done {
        let e = errors.lock().unwrap().first().cloned().unwrap_or_else(|| "the FTP server refused every connection".into());
        return Err(if e == "TOO_MANY" { "FTP server: too many connections".into() } else { e });
    }
    let _ = file.sync_all();
    std::fs::rename(&part, &target).map_err(|e| format!("{}: {e}", target.display()))?;
    let _ = std::fs::remove_file(&side_path);
    Ok(target)
}

/// For callers that only need the file name an FTP link will be saved as.
pub fn default_name(url: &str) -> Option<String> {
    parse_url(url).ok().map(|u| file_name_of(&u))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        let u = parse_url("ftp://ftp.example.org/pub/a%20b.iso").unwrap();
        assert_eq!((u.user.as_str(), u.pass.as_str(), u.port, u.path.as_str()), ("anonymous", "dx@", 21, "/pub/a b.iso"));
        let u = parse_url("ftp://me:p%40ss@h:2121/x").unwrap();
        assert_eq!((u.user.as_str(), u.pass.as_str(), u.port), ("me", "p@ss", 2121));
        assert!(parse_url("ftp://h/dir/").is_err());
        assert!(parse_url("ftps://h/x").is_err());
    }

    #[test]
    fn plans() {
        assert_eq!(plan(1000, 8), vec![Range { start: 0, end: 1000, pos: 0 }]);
        let p = plan(64 << 20, 4);
        assert_eq!(p.len(), 4);
        assert_eq!(p[3].end, 64 << 20);
        assert_eq!(p[1].start, p[0].end);
    }

    /// A tiny FTP server in a thread: anonymous login, SIZE, EPSV, REST, RETR of one file.
    fn serve(data: Arc<Vec<u8>>) -> u16 {
        use std::io::{BufRead, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let Ok(s) = s else { continue };
                let data = data.clone();
                std::thread::spawn(move || {
                    let mut w = s.try_clone().unwrap();
                    let mut r = std::io::BufReader::new(s);
                    let _ = w.write_all(b"220-hello\r\n220 ready\r\n");
                    let mut rest = 0usize;
                    let mut pasv: Option<std::net::TcpListener> = None;
                    let mut line = String::new();
                    while r.read_line(&mut line).map(|n| n > 0).unwrap_or(false) {
                        let cmd = line.trim().to_string();
                        line.clear();
                        let up = cmd.to_ascii_uppercase();
                        let out: String = if up.starts_with("USER") {
                            "331 pass\r\n".into()
                        } else if up.starts_with("PASS") {
                            "230 ok\r\n".into()
                        } else if up.starts_with("TYPE") {
                            "200 ok\r\n".into()
                        } else if up.starts_with("SIZE") {
                            format!("213 {}\r\n", data.len())
                        } else if up.starts_with("EPSV") {
                            let d = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                            let p = d.local_addr().unwrap().port();
                            pasv = Some(d);
                            format!("229 Entering Extended Passive Mode (|||{p}|)\r\n")
                        } else if up.starts_with("REST") {
                            rest = cmd[5..].trim().parse().unwrap();
                            "350 ok\r\n".into()
                        } else if up.starts_with("RETR") {
                            let _ = w.write_all(b"150 sending\r\n");
                            let (mut ds, _) = pasv.take().unwrap().accept().unwrap();
                            let _ = ds.write_all(&data[rest..]);
                            drop(ds);
                            "226 done\r\n".into()
                        } else if up.starts_with("QUIT") {
                            let _ = w.write_all(b"221 bye\r\n");
                            return;
                        } else {
                            "502 no\r\n".into()
                        };
                        if w.write_all(out.as_bytes()).is_err() {
                            return;
                        }
                    }
                });
            }
        });
        port
    }

    #[test]
    fn downloads_split_and_whole() {
        let data: Arc<Vec<u8>> = Arc::new((0..(20u32 << 20)).map(|i| (i % 251) as u8).collect());
        let port = serve(data.clone());
        let dir = std::env::temp_dir().join(format!("dx-ftp-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for n in [1, 4] {
            let prog = Arc::new(FtpProgress::default());
            let job = FtpJob { url: format!("ftp://127.0.0.1:{port}/pub/f.bin"), folder: dir.join(n.to_string()), name: None, connections: n };
            let p = download(&job, &prog).unwrap();
            assert_eq!(std::fs::read(&p).unwrap(), *data, "{n} connections");
            assert_eq!(prog.done.load(Ordering::Relaxed), data.len() as u64);
            assert!(!p.with_file_name("f.bin.dx-ftp.json").exists());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
