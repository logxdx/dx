//! SFTP downloads (`sftp://[user[:pass]@]host[:port]/path`) over pure-Rust SSH (russh, on the aws-lc-rs crypto the
//! TLS stack already uses; no OpenSSL, no `ssh` binary).
//!
//! Like FTP: the size from a `stat`, the file split into ranges read in parallel (one open handle per range, each
//! with many reads in flight, which is what makes SFTP fast over a long link), bytes written at their offsets, and
//! the same `.dx-ftp.json` sidecar to resume from.
//!
//! Login: the password in the link; else the user's unencrypted keys (`~/.ssh/id_ed25519`, `id_ecdsa`, `id_rsa`);
//! else the keys in `ssh-agent` (`SSH_AUTH_SOCK`). Host keys: a host listed in `~/.ssh/known_hosts` must show a
//! listed key (anything else is refused as `HOST_KEY_MISMATCH`); an unlisted host is accepted and reported as
//! `host_key: "new"`. dx never writes to `known_hosts`.

use crate::ftp::{self, FtpJob, FtpProgress, Range};
use futures::stream::{FuturesOrdered, StreamExt};
use russh::keys::{Algorithm, HashAlg, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate};
use russh_sftp::client::error::Error as SftpErr;
use russh_sftp::client::RawSftpSession;
use russh_sftp::protocol::{FileAttributes, OpenFlags, StatusCode};
use std::borrow::Cow;
use std::fs::{File, OpenOptions};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(30);
/// The read size every server answers in full (OpenSSH goes up to 256 KiB, some servers stop at 32 KiB).
const CHUNK: u32 = 32 * 1024;
/// Reads in flight per open handle: 1 MiB, enough to fill a long, fast link.
const WINDOW: usize = 32;
const ATTEMPTS: u32 = 5;

#[derive(Debug, Clone, PartialEq)]
pub struct SftpUrl {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub pass: Option<String>,
    /// As sent to the server: absolute, or relative to the login folder for `sftp://host/~/path`.
    pub path: String,
}

pub fn parse_url(url: &str) -> Result<SftpUrl, String> {
    let u = url::Url::parse(url).map_err(|e| format!("bad SFTP link: {e}"))?;
    if u.scheme() != "sftp" {
        return Err(format!("not an SFTP link ({}://)", u.scheme()));
    }
    // No user in the link: the local one, as `ssh` does.
    let user = if u.username().is_empty() {
        std::env::var("USER").or_else(|_| std::env::var("LOGNAME")).map_err(|_| "the SFTP link names no user (sftp://user@host/path)".to_string())?
    } else {
        ftp::url_decode(u.username())
    };
    let raw = ftp::url_decode(u.path());
    let path = match raw.strip_prefix("/~/") {
        Some(rel) => rel.to_string(),
        None => raw,
    };
    if path.is_empty() || path.ends_with('/') || path == "/~" {
        return Err("the SFTP link names a folder, not a file".into());
    }
    let host = u.host_str().ok_or("SFTP link without a host")?.trim_start_matches('[').trim_end_matches(']').to_string();
    Ok(SftpUrl { host, port: u.port().unwrap_or(22), user, pass: u.password().map(ftp::url_decode), path })
}

/// What the server's host key was to `known_hosts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKey {
    /// Listed, and it matched.
    Known,
    /// The host isn't listed; the key was taken on first sight.
    New,
}

impl HostKey {
    pub fn as_str(self) -> &'static str {
        match self {
            HostKey::Known => "known",
            HostKey::New => "new",
        }
    }
}

pub struct SftpDone {
    pub path: PathBuf,
    pub host_key: HostKey,
    /// `SHA256:...`, as `ssh` prints it.
    pub fingerprint: String,
}

/// A failure with the code the caller reports (`LOGIN_REQUIRED`, `NOT_FOUND`, `HOST_KEY_MISMATCH`, ...).
#[derive(Debug)]
pub struct SftpError {
    pub code: &'static str,
    pub message: String,
}

fn fail(code: &'static str, message: impl Into<String>) -> SftpError {
    SftpError { code, message: message.into() }
}

/// The files SSH reads: `~/.ssh` for real downloads, a scratch folder in tests.
#[derive(Debug, Clone)]
pub(crate) struct SshFiles {
    known_hosts: Option<PathBuf>,
    keys: Vec<PathBuf>,
    agent: bool,
}

impl SshFiles {
    fn home() -> SshFiles {
        let ssh = std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".ssh"));
        SshFiles {
            known_hosts: ssh.as_ref().map(|d| d.join("known_hosts")),
            keys: ssh.map(|d| ["id_ed25519", "id_ecdsa", "id_rsa"].iter().map(|k| d.join(k)).collect()).unwrap_or_default(),
            agent: true,
        }
    }
}

// known_hosts.

fn b64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => continue,
            _ => return None,
        } as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

fn hmac_sha1(key: &[u8], msg: &[u8]) -> [u8; 20] {
    use sha1::{Digest, Sha1};
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..20].copy_from_slice(&Sha1::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha1::new();
    inner.update(k.map(|b| b ^ 0x36));
    inner.update(msg);
    let mut outer = Sha1::new();
    outer.update(k.map(|b| b ^ 0x5c));
    outer.update(inner.finalize());
    outer.finalize().into()
}

/// `*` and `?` wildcards, as in `known_hosts` host patterns.
fn glob(p: &[u8], s: &[u8]) -> bool {
    match (p.first(), s.first()) {
        (None, None) => true,
        (Some(b'*'), _) => glob(&p[1..], s) || (!s.is_empty() && glob(p, &s[1..])),
        (Some(b'?'), Some(_)) => glob(&p[1..], &s[1..]),
        (Some(a), Some(b)) if a == b => glob(&p[1..], &s[1..]),
        _ => false,
    }
}

/// Whether a line's host field names `name` (`host`, or `[host]:port` off port 22): plain names and patterns
/// (`!` negates), and hashed ones (`|1|salt|hmac`).
fn host_matches(field: &str, name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let mut hit = false;
    for p in field.split(',') {
        if let Some(h) = p.strip_prefix("|1|") {
            let mut it = h.split('|');
            if let (Some(salt), Some(want)) = (it.next().and_then(b64_decode), it.next().and_then(b64_decode)) {
                hit |= hmac_sha1(&salt, name.as_bytes())[..] == want[..];
            }
            continue;
        }
        let (neg, pat) = match p.strip_prefix('!') {
            Some(x) => (true, x),
            None => (false, p),
        };
        if glob(pat.to_ascii_lowercase().as_bytes(), name.as_bytes()) {
            if neg {
                return false;
            }
            hit = true;
        }
    }
    hit
}

/// The keys `known_hosts` lists for a host, and the ones it marks `@revoked`. Lines dx can't read (an unknown key
/// type, `@cert-authority`) are skipped.
fn listed_keys(path: &Path, host: &str, port: u16) -> (Vec<PublicKey>, Vec<PublicKey>) {
    let name = if port == 22 { host.to_string() } else { format!("[{host}]:{port}") };
    let (mut keys, mut revoked) = (Vec::new(), Vec::new());
    let Ok(text) = std::fs::read_to_string(path) else { return (keys, revoked) };
    for line in text.lines() {
        let mut f = line.split_whitespace();
        let Some(mut first) = f.next().filter(|w| !w.starts_with('#')) else { continue };
        let marker = first.strip_prefix('@').map(str::to_string);
        if marker.is_some() {
            let Some(next) = f.next() else { continue };
            first = next;
        }
        let (Some(_kind), Some(b64)) = (f.next(), f.next()) else { continue };
        if !host_matches(first, &name) {
            continue;
        }
        let Ok(key) = russh::keys::parse_public_key_base64(b64) else { continue };
        match marker.as_deref() {
            None => keys.push(key),
            Some("revoked") => revoked.push(key),
            Some(_) => {}
        }
    }
    (keys, revoked)
}

/// The host key algorithms to offer: the ones `known_hosts` has keys for first (as OpenSSH does), so a listed
/// host shows the key that was recorded rather than another of its keys.
fn key_order(listed: &[PublicKey]) -> Vec<Algorithm> {
    let all = russh::Preferred::DEFAULT.key.to_vec();
    let known = |a: &Algorithm| {
        listed.iter().any(|k| match (k.algorithm(), a) {
            (Algorithm::Rsa { .. }, Algorithm::Rsa { .. }) => true,
            (x, y) => x == *y,
        })
    };
    let (mut first, rest): (Vec<Algorithm>, Vec<Algorithm>) = all.into_iter().partition(known);
    first.extend(rest);
    first
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Verdict {
    Known,
    New,
    Mismatch,
    Revoked,
}

struct Client {
    listed: Vec<PublicKey>,
    revoked: Vec<PublicKey>,
    /// What the host key check decided, and the key's fingerprint, for the caller.
    seen: Arc<Mutex<Option<(Verdict, String)>>>,
}

impl russh::client::Handler for Client {
    type Error = russh::Error;

    async fn check_server_key(&mut self, server: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        // Host certificates are never asked for, so a bare key is all that can come.
        let PublicKeyOrCertificate::PublicKey { key, .. } = server else { return Ok(false) };
        let same = |k: &PublicKey| k.key_data() == key.key_data();
        let verdict = if self.revoked.iter().any(same) {
            Verdict::Revoked
        } else if self.listed.is_empty() {
            Verdict::New
        } else if self.listed.iter().any(same) {
            Verdict::Known
        } else {
            Verdict::Mismatch
        };
        *self.seen.lock().unwrap() = Some((verdict, key.fingerprint(HashAlg::Sha256).to_string()));
        Ok(matches!(verdict, Verdict::Known | Verdict::New))
    }
}

type Ssh = russh::client::Handle<Client>;

async fn connect(u: &SftpUrl, files: &SshFiles) -> Result<(Ssh, HostKey, String), SftpError> {
    let (listed, revoked) = files.known_hosts.as_deref().map(|p| listed_keys(p, &u.host, u.port)).unwrap_or_default();
    let mut config = russh::client::Config {
        inactivity_timeout: Some(Duration::from_secs(120)),
        keepalive_interval: Some(Duration::from_secs(15)),
        ..Default::default()
    };
    config.preferred.key = Cow::Owned(key_order(&listed));
    let seen = Arc::new(Mutex::new(None));
    let client = Client { listed, revoked, seen: seen.clone() };
    let r = tokio::time::timeout(TIMEOUT, russh::client::connect(Arc::new(config), (u.host.as_str(), u.port), client)).await;
    let verdict = seen.lock().unwrap().clone();
    let known_hosts = files.known_hosts.as_deref().map(|p| p.display().to_string()).unwrap_or_default();
    match (r, verdict) {
        (Ok(Ok(h)), Some((v, fp))) => Ok((h, if v == Verdict::Known { HostKey::Known } else { HostKey::New }, fp)),
        (_, Some((Verdict::Mismatch, fp))) => Err(fail(
            "HOST_KEY_MISMATCH",
            format!("{}:{} shows host key {fp}, not the one {known_hosts} lists for it; refusing to connect", u.host, u.port),
        )),
        (_, Some((Verdict::Revoked, fp))) => Err(fail("HOST_KEY_MISMATCH", format!("{}:{} shows host key {fp}, which {known_hosts} marks revoked", u.host, u.port))),
        (Err(_), _) => Err(fail("NETWORK", format!("SSH connect to {}:{} timed out", u.host, u.port))),
        (Ok(Err(e)), _) => Err(fail("NETWORK", format!("SSH connect to {}:{}: {e}", u.host, u.port))),
        (Ok(Ok(_)), None) => Err(fail("SFTP_FAILED", "SSH server sent no host key")),
    }
}

fn ssh_err(e: russh::Error) -> SftpError {
    fail("SFTP_FAILED", format!("SSH: {e}"))
}

/// Password if the link has one (also offered as keyboard-interactive, which servers that hand passwords to PAM
/// ask for), else each readable unencrypted key, else the agent's keys.
async fn login(h: &mut Ssh, u: &SftpUrl, files: &SshFiles) -> Result<(), SftpError> {
    if let Some(pass) = &u.pass {
        if h.authenticate_password(&u.user, pass).await.map_err(ssh_err)?.success() {
            return Ok(());
        }
        if keyboard_interactive(h, &u.user, pass).await {
            return Ok(());
        }
        return Err(fail("LOGIN_REQUIRED", format!("the SSH server refused the password for {}", u.user)));
    }
    let mut tried: Vec<String> = Vec::new();
    for path in files.keys.iter().filter(|p| p.exists()) {
        // An encrypted key can't be used without its passphrase; the agent may hold it unlocked.
        let Ok(key) = russh::keys::load_secret_key(path, None) else { continue };
        let hash = if key.algorithm().is_rsa() { h.best_supported_rsa_hash().await.ok().flatten().flatten() } else { None };
        if h.authenticate_publickey(&u.user, PrivateKeyWithHashAlg::new(Arc::new(key), hash)).await.map_err(ssh_err)?.success() {
            return Ok(());
        }
        tried.push(path.display().to_string());
    }
    if files.agent {
        if let Ok(mut agent) = russh::keys::agent::client::AgentClient::connect_env().await {
            let ids = agent.request_identities().await.unwrap_or_default();
            for id in &ids {
                let key = id.public_key().into_owned();
                let hash = if key.algorithm().is_rsa() { h.best_supported_rsa_hash().await.ok().flatten().flatten() } else { None };
                if matches!(h.authenticate_publickey_with(&u.user, key, hash, &mut agent).await, Ok(r) if r.success()) {
                    return Ok(());
                }
            }
            if !ids.is_empty() {
                tried.push(format!("{} agent key(s)", ids.len()));
            }
        }
    }
    let what = if tried.is_empty() { "no password in the link and no usable key".to_string() } else { format!("keys refused: {}", tried.join(", ")) };
    Err(fail("LOGIN_REQUIRED", format!("SSH login as {} failed ({what}); put the password in the link: sftp://user:pass@host/path", u.user)))
}

async fn keyboard_interactive(h: &mut Ssh, user: &str, pass: &str) -> bool {
    use russh::client::KeyboardInteractiveAuthResponse as R;
    let Ok(mut r) = h.authenticate_keyboard_interactive_start(user, None).await else { return false };
    // A few rounds at most: a password prompt, then perhaps an empty info round.
    for _ in 0..4 {
        match r {
            R::Success => return true,
            R::Failure { .. } => return false,
            R::InfoRequest { prompts, .. } => {
                let answers = prompts.iter().map(|_| pass.to_string()).collect();
                match h.authenticate_keyboard_interactive_respond(answers).await {
                    Ok(next) => r = next,
                    Err(_) => return false,
                }
            }
        }
    }
    false
}

fn sftp_err(e: SftpErr, path: &str) -> SftpError {
    match &e {
        SftpErr::Status(s) if s.status_code == StatusCode::NoSuchFile => fail("NOT_FOUND", format!("SFTP: no such file ({path})")),
        SftpErr::Status(s) if s.status_code == StatusCode::PermissionDenied => fail("PERMISSION", format!("SFTP: permission denied ({path})")),
        SftpErr::Timeout => fail("NETWORK", "SFTP server stopped answering"),
        _ => fail("SFTP_FAILED", format!("SFTP: {e}")),
    }
}

fn is_eof(e: &SftpErr) -> bool {
    matches!(e, SftpErr::Status(s) if s.status_code == StatusCode::Eof)
}

/// An SFTP session on a fresh SSH connection.
async fn open_session(u: &SftpUrl, files: &SshFiles) -> Result<(Ssh, RawSftpSession, HostKey, String), SftpError> {
    let (mut h, host_key, fingerprint) = connect(u, files).await?;
    login(&mut h, u, files).await?;
    let ch = h.channel_open_session().await.map_err(ssh_err)?;
    ch.request_subsystem(true, "sftp").await.map_err(|e| fail("SFTP_FAILED", format!("the SSH server has no SFTP: {e}")))?;
    let sftp = RawSftpSession::new(ch.into_stream());
    sftp.set_timeout(TIMEOUT.as_secs());
    sftp.init().await.map_err(|e| fail("SFTP_FAILED", format!("SFTP: {e}")))?;
    Ok((h, sftp, host_key, fingerprint))
}

/// Reads `[pos, end)` of one range through its own handle, `WINDOW` reads in flight, writing at the offsets and
/// moving `pos` as the bytes land in order (so the sidecar always describes what is on disk). With an unknown size
/// (`end == u64::MAX`) it reads to the server's end of file and sets `end` there.
async fn fetch_range(sftp: &RawSftpSession, path: &str, file: &File, ranges: &Mutex<Vec<Range>>, idx: usize, prog: &FtpProgress) -> Result<(), SftpError> {
    let handle = sftp.open(path, OpenFlags::READ, FileAttributes::default()).await.map_err(|e| sftp_err(e, path))?.handle;
    prog.connections.fetch_add(1, Ordering::Relaxed);
    let (mut next, mut end) = {
        let g = ranges.lock().unwrap();
        (g[idx].pos, g[idx].end)
    };
    let mut inflight = FuturesOrdered::new();
    let result = loop {
        if prog.cancel.load(Ordering::Relaxed) {
            break Err(fail("CANCELLED", "cancelled"));
        }
        while inflight.len() < WINDOW && next < end {
            let len = (end - next).min(CHUNK as u64) as u32;
            let (h, off) = (handle.clone(), next);
            inflight.push_back(async move { (off, len, sftp.read(h, off, len).await) });
            next += len as u64;
        }
        let Some((off, len, res)) = inflight.next().await else { break Ok(()) };
        let got = match land(sftp, &handle, path, file, off, len, res.map(|d| d.data), prog).await {
            Ok(n) => n,
            Err(e) => break Err(e),
        };
        ranges.lock().unwrap()[idx].pos = off + got;
        if got < len as u64 {
            // The file ends here: fine when its size wasn't known, an error when it was.
            if end != u64::MAX {
                break Err(fail("SFTP_FAILED", format!("SFTP: the file ended at {} of {end} bytes (it changed on the server?)", off + got)));
            }
            end = off + got;
            ranges.lock().unwrap()[idx].end = end;
            next = end;
            inflight.clear();
        }
    };
    drop(inflight);
    prog.connections.fetch_sub(1, Ordering::Relaxed);
    let _ = sftp.close(handle).await;
    result
}

/// Writes one read's bytes at their offset; returns how many landed. A short read is legal: the rest of that piece
/// is asked for at once, before the reads queued after it. Fewer than `len` bytes means the end of the file.
#[allow(clippy::too_many_arguments)]
async fn land(
    sftp: &RawSftpSession,
    handle: &russh_sftp::protocol::SftpHandle,
    path: &str,
    file: &File,
    off: u64,
    len: u32,
    first: Result<Vec<u8>, SftpErr>,
    prog: &FtpProgress,
) -> Result<u64, SftpError> {
    let mut got = 0u64;
    let mut res = first;
    loop {
        match res {
            Ok(data) if data.is_empty() => return Ok(got),
            Ok(data) => {
                file.write_all_at(&data, off + got).map_err(|e| fail("SFTP_FAILED", format!("write: {e}")))?;
                got += data.len() as u64;
                prog.done.fetch_add(data.len() as u64, Ordering::Relaxed);
                if got >= len as u64 {
                    return Ok(got);
                }
                res = sftp.read(handle.clone(), off + got, len - got as u32).await.map(|d| d.data);
            }
            Err(e) if is_eof(&e) => return Ok(got),
            Err(e) => return Err(sftp_err(e, path)),
        }
    }
}

/// Downloads the file; returns its path and what the host key check found. Blocks the calling thread (it runs its
/// own small runtime).
pub fn download(job: &FtpJob, prog: &Arc<FtpProgress>) -> Result<SftpDone, SftpError> {
    download_with(job, prog, &SshFiles::home())
}

pub(crate) fn download_with(job: &FtpJob, prog: &Arc<FtpProgress>, files: &SshFiles) -> Result<SftpDone, SftpError> {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| fail("INTERNAL", e.to_string()))?;
    rt.block_on(download_async(job, prog, files))
}

async fn download_async(job: &FtpJob, prog: &Arc<FtpProgress>, files: &SshFiles) -> Result<SftpDone, SftpError> {
    let u = parse_url(&job.url).map_err(|e| fail("USAGE", e))?;
    let name = u.path.rsplit('/').next().filter(|s| !s.is_empty()).unwrap_or("download").to_string();
    let p = ftp::paths_for(job, &name).map_err(|e| fail("SFTP_FAILED", e))?;
    let mut state: Option<(Arc<File>, Arc<Mutex<Vec<Range>>>, u64)> = None;
    let mut tries = 0;
    loop {
        // A dropped connection reconnects and goes on from where each range stopped.
        let (ssh, sftp, host_key, fingerprint) = open_session(&u, files).await?;
        if state.is_none() {
            let attrs = sftp.stat(u.path.as_str()).await.map_err(|e| sftp_err(e, &u.path))?.attrs;
            if attrs.permissions.is_some_and(|m| m & 0o170000 == 0o040000) {
                return Err(fail("SFTP_FAILED", format!("{} is a folder, not a file", u.path)));
            }
            let (file, ranges, total) = match attrs.size {
                Some(total) => {
                    let (file, ranges) = ftp::open_ranges(job, &p, total).map_err(|e| fail("SFTP_FAILED", e))?;
                    (file, ranges, total)
                }
                // No size: one read to the end, from scratch.
                None => {
                    let file = OpenOptions::new().write(true).create(true).truncate(true).open(&p.part).map_err(|e| fail("SFTP_FAILED", format!("{}: {e}", p.part.display())))?;
                    (file, vec![Range { start: 0, end: u64::MAX, pos: 0 }], 0)
                }
            };
            prog.total.store(total, Ordering::Relaxed);
            prog.done.store(ranges.iter().map(|r| r.pos - r.start).sum(), Ordering::Relaxed);
            state = Some((Arc::new(file), Arc::new(Mutex::new(ranges)), total));
        }
        let (file, ranges, total) = state.clone().unwrap();
        let open: Vec<usize> = {
            let g = ranges.lock().unwrap();
            (0..g.len()).filter(|&i| g[i].pos < g[i].end).collect()
        };
        let save = || ftp::save_ranges(&p.side, &job.url, total, &ranges.lock().unwrap());
        let tasks = open.iter().map(|&i| fetch_range(&sftp, &u.path, &file, &ranges, i, prog));
        let saver = async {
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
        };
        let results = tokio::select! {
            r = futures::future::join_all(tasks) => r,
            _ = saver => Vec::new(),
        };
        save();
        let _ = sftp.close_session();
        let _ = ssh.disconnect(russh::Disconnect::ByApplication, "", "en").await;
        if prog.cancel.load(Ordering::Relaxed) {
            return Err(fail("CANCELLED", "stopped; run again to resume"));
        }
        if ranges.lock().unwrap().iter().all(|r| r.pos >= r.end) {
            let path = ftp::finish(&file, &p).map_err(|e| fail("SFTP_FAILED", e))?;
            return Ok(SftpDone { path, host_key, fingerprint });
        }
        let err = results.into_iter().find_map(Result::err).unwrap_or_else(|| fail("SFTP_FAILED", "SFTP: the transfer stopped"));
        tries += 1;
        if tries >= ATTEMPTS || matches!(err.code, "NOT_FOUND" | "PERMISSION") {
            return Err(err);
        }
        tokio::time::sleep(Duration::from_secs(1 << tries.min(4))).await;
    }
}

/// For callers that only need the file name an SFTP link will be saved as.
pub fn default_name(url: &str) -> Option<String> {
    parse_url(url).ok().and_then(|u| u.path.rsplit('/').next().filter(|s| !s.is_empty()).map(str::to_string))
}

#[cfg(test)]
mod tests {
    use super::*;
    use russh::server::{Auth, Msg, Session, VerifiedPublicKey};
    use russh::{Channel, ChannelId};
    use russh_sftp::protocol::{Attrs, Data, Handle, SftpHandle, Status};
    use std::collections::HashMap;
    use std::sync::atomic::AtomicU64;

    #[test]
    fn urls() {
        let u = parse_url("sftp://me:p%40ss@host:2222/srv/a%20b.iso").unwrap();
        assert_eq!((u.host.as_str(), u.port, u.user.as_str(), u.pass.as_deref(), u.path.as_str()), ("host", 2222, "me", Some("p@ss"), "/srv/a b.iso"));
        let u = parse_url("sftp://me@host/~/dl/x.bin").unwrap();
        assert_eq!((u.port, u.pass, u.path.as_str()), (22, None, "dl/x.bin"));
        assert!(parse_url("sftp://me@host/dir/").is_err());
        assert!(parse_url("ftp://me@host/x").is_err());
        assert_eq!(default_name("sftp://me@h/a/b.tar"), Some("b.tar".into()));
    }

    fn b64_encode(b: &[u8]) -> String {
        const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut o = String::new();
        for c in b.chunks(3) {
            let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
            for i in 0..4 {
                o.push(if i <= c.len() { T[(n >> (18 - 6 * i)) as usize & 63] as char } else { '=' });
            }
        }
        o
    }

    #[test]
    fn known_hosts_patterns() {
        assert!(host_matches("a.example,b.example", "b.example"));
        assert!(host_matches("*.example", "x.example"));
        assert!(!host_matches("*.example,!bad.example", "bad.example"));
        assert!(host_matches("[127.0.0.1]:2222", "[127.0.0.1]:2222"));
        assert!(!host_matches("127.0.0.1", "[127.0.0.1]:2222"));
        // A hashed entry, as `ssh-keygen -H` writes it: HMAC-SHA1 of the name keyed with the salt.
        let salt = [7u8; 20];
        let field = format!("|1|{}|{}", b64_encode(&salt), b64_encode(&hmac_sha1(&salt, b"host.example")));
        assert!(host_matches(&field, "host.example"));
        assert!(!host_matches(&field, "other.example"));
        // RFC 2202, test case 2.
        assert_eq!(hmac_sha1(b"Jefe", b"what do ya want for nothing?")[..4], [0xef, 0xfc, 0xdf, 0x6a]);
    }

    /// The files the test SFTP server holds, and what it saw.
    #[derive(Default)]
    struct TestFs {
        files: HashMap<String, Arc<Vec<u8>>>,
        served: AtomicU64,
        open_now: AtomicU64,
        open_max: AtomicU64,
    }

    struct SshSide {
        fs: Arc<TestFs>,
        user_key: PublicKey,
        channels: HashMap<ChannelId, Channel<Msg>>,
    }

    impl russh::server::Handler for SshSide {
        type Error = russh::Error;

        async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
            Ok(if user == "me" && password == "secret" { Auth::Accept } else { Auth::reject() })
        }

        async fn auth_publickey(&mut self, user: &str, key: VerifiedPublicKey<'_>) -> Result<Auth, Self::Error> {
            Ok(if user == "me" && key.public_key.key_data() == self.user_key.key_data() { Auth::Accept } else { Auth::reject() })
        }

        async fn channel_open_session(&mut self, channel: Channel<Msg>, reply: russh::server::ChannelOpenHandle, _: &mut Session) -> Result<(), Self::Error> {
            self.channels.insert(channel.id(), channel);
            reply.accept().await;
            Ok(())
        }

        async fn subsystem_request(&mut self, id: ChannelId, name: &str, session: &mut Session) -> Result<(), Self::Error> {
            match self.channels.remove(&id).filter(|_| name == "sftp") {
                Some(ch) => {
                    session.channel_success(id)?;
                    russh_sftp::server::run(ch.into_stream(), SftpSide { fs: self.fs.clone() }).await;
                }
                None => session.channel_failure(id)?,
            }
            Ok(())
        }
    }

    struct SftpSide {
        fs: Arc<TestFs>,
    }

    impl russh_sftp::server::Handler for SftpSide {
        type Error = StatusCode;

        fn unimplemented(&self) -> Self::Error {
            StatusCode::OpUnsupported
        }

        async fn open(&mut self, id: u32, filename: String, _: OpenFlags, _: FileAttributes) -> Result<Handle, Self::Error> {
            if !self.fs.files.contains_key(&filename) {
                return Err(StatusCode::NoSuchFile);
            }
            let n = self.fs.open_now.fetch_add(1, Ordering::SeqCst) + 1;
            self.fs.open_max.fetch_max(n, Ordering::SeqCst);
            Ok(Handle { id, handle: SftpHandle::from(filename) })
        }

        async fn read(&mut self, id: u32, handle: SftpHandle, offset: u64, len: u32) -> Result<Data, Self::Error> {
            let name = String::from_utf8_lossy(handle.as_bytes()).into_owned();
            let data = self.fs.files.get(&name).ok_or(StatusCode::Failure)?;
            if offset >= data.len() as u64 {
                return Err(StatusCode::Eof);
            }
            // Every fifth piece comes back short, which servers may do.
            let len = if (offset / CHUNK as u64) % 5 == 3 { len / 2 } else { len };
            let end = (offset + len as u64).min(data.len() as u64);
            self.fs.served.fetch_add(end - offset, Ordering::Relaxed);
            Ok(Data { id, data: data[offset as usize..end as usize].to_vec() })
        }

        async fn close(&mut self, id: u32, _: SftpHandle) -> Result<Status, Self::Error> {
            self.fs.open_now.fetch_sub(1, Ordering::SeqCst);
            Ok(Status { id, status_code: StatusCode::Ok, error_message: "Ok".into(), language_tag: "en-US".into() })
        }

        async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
            let data = self.fs.files.get(&path).ok_or(StatusCode::NoSuchFile)?;
            Ok(Attrs { id, attrs: FileAttributes { size: Some(data.len() as u64), permissions: Some(0o100644), ..Default::default() } })
        }
    }

    fn key(seed: u8) -> russh::keys::PrivateKey {
        russh::keys::PrivateKey::from(russh::keys::ssh_key::private::Ed25519Keypair::from_seed(&[seed; 32]))
    }

    /// An SSH server with SFTP on a random port, on its own runtime thread.
    fn serve(fs: Arc<TestFs>, host_key: russh::keys::PrivateKey, user_key: PublicKey) -> u16 {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        l.set_nonblocking(true).unwrap();
        let config = Arc::new(russh::server::Config {
            keys: vec![host_key],
            auth_rejection_time: Duration::from_millis(10),
            auth_rejection_time_initial: Some(Duration::ZERO),
            ..Default::default()
        });
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
            rt.block_on(async move {
                let l = tokio::net::TcpListener::from_std(l).unwrap();
                loop {
                    let Ok((s, _)) = l.accept().await else { continue };
                    let h = SshSide { fs: fs.clone(), user_key: user_key.clone(), channels: HashMap::new() };
                    let _ = russh::server::run_stream(config.clone(), s, h).await;
                }
            });
        });
        port
    }

    fn files_in(dir: &Path, known_hosts: Option<String>, keys: Vec<PathBuf>) -> SshFiles {
        let kh = dir.join("known_hosts");
        let _ = std::fs::remove_file(&kh);
        if let Some(t) = known_hosts {
            std::fs::write(&kh, t).unwrap();
        }
        SshFiles { known_hosts: Some(kh), keys, agent: false }
    }

    fn job(url: String, folder: PathBuf, connections: u32) -> FtpJob {
        FtpJob { url, folder, name: None, connections, tls: Default::default() }
    }

    #[test]
    fn downloads_over_sftp() {
        let data: Arc<Vec<u8>> = Arc::new((0..(20u32 << 20) + 12345).map(|i| (i % 249) as u8).collect());
        let mut fs = TestFs::default();
        fs.files.insert("/srv/f.bin".into(), data.clone());
        let fs = Arc::new(fs);
        let (host, user) = (key(1), key(2));
        let port = serve(fs.clone(), host.clone(), user.public_key().clone());
        let dir = std::env::temp_dir().join(format!("dx-sftp-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let url = |cred: &str, path: &str| format!("sftp://{cred}@127.0.0.1:{port}{path}");
        // `ssh-ed25519 AAAA...` for a key, and a known_hosts line naming this server with it.
        let openssh = |k: &russh::keys::PrivateKey| k.public_key().to_openssh().unwrap();
        let line = |k: &russh::keys::PrivateKey| format!("[127.0.0.1]:{port} {}\n", openssh(k));

        // Password, 4 handles in parallel, a host not in known_hosts.
        let prog = Arc::new(FtpProgress::default());
        let done = download_with(&job(url("me:secret", "/srv/f.bin"), dir.join("a"), 4), &prog, &files_in(&dir, None, vec![])).unwrap();
        assert_eq!(std::fs::read(&done.path).unwrap(), *data);
        assert_eq!(done.host_key, HostKey::New);
        assert!(done.fingerprint.starts_with("SHA256:"), "{}", done.fingerprint);
        assert_eq!(prog.done.load(Ordering::Relaxed), data.len() as u64);
        assert_eq!(fs.open_max.load(Ordering::SeqCst), 4, "four handles at once");
        assert!(!dir.join("a/f.bin.dx-ftp.json").exists());

        // Listed with this key (after another host's line): known. Listed with another key, or revoked: refused.
        let files = files_in(&dir, Some(format!("# hosts\nother.example {}\n{}", openssh(&key(9)), line(&host))), vec![]);
        let done = download_with(&job(url("me:secret", "/srv/f.bin"), dir.join("b"), 2), &Arc::default(), &files).unwrap();
        assert_eq!(done.host_key, HostKey::Known);
        let files = files_in(&dir, Some(line(&key(3))), vec![]);
        let e = download_with(&job(url("me:secret", "/srv/f.bin"), dir.join("c"), 2), &Arc::default(), &files).err().unwrap();
        assert_eq!(e.code, "HOST_KEY_MISMATCH", "{}", e.message);
        let files = files_in(&dir, Some(format!("@revoked * {}\n", openssh(&host))), vec![]);
        let e = download_with(&job(url("me:secret", "/srv/f.bin"), dir.join("c"), 2), &Arc::default(), &files).err().unwrap();
        assert_eq!(e.code, "HOST_KEY_MISMATCH", "{}", e.message);

        // Wrong password; no password and no key; a key file; a missing file.
        let files = files_in(&dir, None, vec![]);
        let e = download_with(&job(url("me:nope", "/srv/f.bin"), dir.join("d"), 1), &Arc::default(), &files).err().unwrap();
        assert_eq!(e.code, "LOGIN_REQUIRED", "{}", e.message);
        let e = download_with(&job(url("me", "/srv/f.bin"), dir.join("d"), 1), &Arc::default(), &files).err().unwrap();
        assert_eq!(e.code, "LOGIN_REQUIRED", "{}", e.message);
        let key_file = dir.join("id_ed25519");
        std::fs::write(&key_file, user.to_openssh(russh::keys::ssh_key::LineEnding::LF).unwrap().as_bytes()).unwrap();
        let files = files_in(&dir, None, vec![dir.join("id_ecdsa"), key_file]);
        let done = download_with(&job(url("me", "/srv/f.bin"), dir.join("e"), 3), &Arc::default(), &files).unwrap();
        assert_eq!(std::fs::read(&done.path).unwrap(), *data);
        let e = download_with(&job(url("me:secret", "/srv/missing.bin"), dir.join("f"), 1), &Arc::default(), &files).err().unwrap();
        assert_eq!(e.code, "NOT_FOUND", "{}", e.message);

        // Resume: a .part whose ranges are half done (as a stopped run leaves it) only fetches the rest.
        let g = dir.join("g");
        std::fs::create_dir_all(&g).unwrap();
        let total = data.len() as u64;
        let mut ranges = ftp::plan(total, 2);
        for r in ranges.iter_mut() {
            r.pos = r.start + (r.end - r.start) / 2;
        }
        let mut part = data.to_vec();
        for r in &ranges {
            part[r.pos as usize..r.end as usize].fill(0);
        }
        std::fs::write(g.join("f.bin.part"), &part).unwrap();
        let j = job(url("me:secret", "/srv/f.bin"), g.clone(), 2);
        ftp::save_ranges(&g.join("f.bin.dx-ftp.json"), &j.url, total, &ranges);
        let before = fs.served.load(Ordering::Relaxed);
        let done = download_with(&j, &Arc::default(), &files_in(&dir, None, vec![])).unwrap();
        assert_eq!(std::fs::read(&done.path).unwrap(), *data);
        let fetched = fs.served.load(Ordering::Relaxed) - before;
        let left: u64 = ranges.iter().map(|r| r.end - r.pos).sum();
        assert_eq!(fetched, left, "only the missing halves were read");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
