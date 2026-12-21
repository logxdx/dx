//! FTP downloads (`ftp://[user[:pass]@]host[:port]/path`), the way aria2c does them: passive mode, binary, the file
//! split into ranges fetched over several connections at once (`REST` + `RETR`), resumable from a small sidecar.
//! A server that refuses extra connections just gets fewer. Anonymous login unless the link names a user.
//!
//! FTPS too: `ftps://` is implicit TLS (port 990), or explicit `AUTH TLS` when the link names another port;
//! `ftpes://` is always explicit. Once logged in, `PBSZ 0` + `PROT P` put every data connection under TLS as well,
//! resuming the control connection's TLS session (servers such as vsftpd with `require_ssl_reuse` refuse a data
//! connection that doesn't). Certificates are checked against the bundled Mozilla roots, plus `--ca-certificate`.

use std::fs::{File, OpenOptions};
use std::io;
use std::net::SocketAddr;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use rustls::pki_types::ServerName;
use rustls::ClientConfig;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, ReadBuf};
use tokio::net::TcpStream;

/// A file is split only from this size up, and no range is smaller than `MIN_RANGE`.
const MIN_SPLIT: u64 = 8 << 20;
const MIN_RANGE: u64 = 2 << 20;
const TIMEOUT: Duration = Duration::from_secs(30);
const ATTEMPTS: u32 = 5;

/// Live progress of one FTP (or SFTP) download, read by the caller while it runs.
#[derive(Default)]
pub struct FtpProgress {
    pub done: AtomicU64,
    /// 0 until the size is known.
    pub total: AtomicU64,
    pub connections: AtomicU64,
    /// Set by the caller to stop; the download keeps its sidecar and can resume.
    pub cancel: AtomicBool,
}

/// One FTP, FTPS or SFTP download.
#[derive(Debug, Clone)]
pub struct FtpJob {
    pub url: String,
    pub folder: PathBuf,
    pub name: Option<String>,
    pub connections: u32,
    pub tls: TlsOptions,
}

/// How an FTPS server's certificate is checked.
#[derive(Debug, Clone, Default)]
pub struct TlsOptions {
    /// PEM certificates trusted on top of the bundled Mozilla roots (aria2's `--ca-certificate`).
    pub ca_file: Option<PathBuf>,
    /// No certificate check at all (aria2's `--check-certificate=false`), for self-signed servers.
    pub insecure: bool,
}

/// Where TLS starts on the control connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Security {
    Plain,
    /// TLS from the first byte (`ftps://`, port 990).
    Implicit,
    /// Plain greeting, then `AUTH TLS` (`ftpes://`, or `ftps://` on a port other than 990).
    Explicit,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FtpUrl {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub pass: String,
    pub path: String,
    pub security: Security,
}

/// Percent-decoding of one URL part (`+` stays a plus).
pub(crate) fn url_decode(s: &str) -> String {
    url::form_urlencoded::parse(format!("x={}", s.replace('+', "%2B")).as_bytes()).next().map(|(_, v)| v.into_owned()).unwrap_or_default()
}

pub fn parse_url(url: &str) -> Result<FtpUrl, String> {
    let u = url::Url::parse(url).map_err(|e| format!("bad FTP link: {e}"))?;
    let (security, default_port) = match u.scheme() {
        "ftp" => (Security::Plain, 21),
        "ftps" if u.port().is_some_and(|p| p != 990) => (Security::Explicit, 990),
        "ftps" => (Security::Implicit, 990),
        "ftpes" => (Security::Explicit, 21),
        s => return Err(format!("not an FTP link ({s}://)")),
    };
    let user = if u.username().is_empty() { "anonymous".to_string() } else { url_decode(u.username()) };
    let pass = u.password().map(url_decode).unwrap_or_else(|| if user == "anonymous" { "dx@".into() } else { String::new() });
    let path = url_decode(u.path());
    if path.is_empty() || path.ends_with('/') {
        return Err("the FTP link names a folder, not a file".into());
    }
    let host = u.host_str().ok_or("FTP link without a host")?.trim_start_matches('[').trim_end_matches(']').to_string();
    Ok(FtpUrl { host, port: u.port().unwrap_or(default_port), user, pass, path, security })
}

/// A connection, plain or under TLS: FTPS starts TLS on a plain control connection (`AUTH TLS`) and on each data
/// connection after the transfer command, so one type holds either.
enum Conn {
    Plain(TcpStream),
    Tls(Box<tokio_rustls::client::TlsStream<TcpStream>>),
}

impl AsyncRead for Conn {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Conn::Plain(s) => Pin::new(s).poll_read(cx, buf),
            Conn::Tls(s) => Pin::new(s.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for Conn {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Conn::Plain(s) => Pin::new(s).poll_write(cx, buf),
            Conn::Tls(s) => Pin::new(s.as_mut()).poll_write(cx, buf),
        }
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Conn::Plain(s) => Pin::new(s).poll_flush(cx),
            Conn::Tls(s) => Pin::new(s.as_mut()).poll_flush(cx),
        }
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Conn::Plain(s) => Pin::new(s).poll_shutdown(cx),
            Conn::Tls(s) => Pin::new(s.as_mut()).poll_shutdown(cx),
        }
    }
}

/// Accepts any certificate (`--check-certificate=false`), but still checks the handshake signatures.
#[derive(Debug)]
struct NoCertCheck(Arc<rustls::crypto::CryptoProvider>);

impl rustls::client::danger::ServerCertVerifier for NoCertCheck {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// The TLS client setup for one download.
fn tls_config(opts: &TlsOptions) -> Result<Arc<ClientConfig>, String> {
    // Named explicitly: the tree builds rustls with more than one provider, so there's no process default.
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let builder = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("TLS setup: {e}"))?;
    let config = if opts.insecure {
        builder.dangerous().with_custom_certificate_verifier(Arc::new(NoCertCheck(provider))).with_no_client_auth()
    } else {
        let mut roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
        if let Some(f) = &opts.ca_file {
            use rustls::pki_types::pem::PemObject;
            let certs = rustls::pki_types::CertificateDer::pem_file_iter(f).map_err(|e| format!("{}: {e}", f.display()))?;
            let mut n = 0;
            for c in certs {
                roots.add(c.map_err(|e| format!("{}: {e}", f.display()))?).map_err(|e| format!("{}: {e}", f.display()))?;
                n += 1;
            }
            if n == 0 {
                return Err(format!("{}: no PEM certificate in it", f.display()));
            }
        }
        builder.with_root_certificates(roots).with_no_client_auth()
    };
    Ok(Arc::new(config))
}

/// TLS for one control connection and its data connections: a copy of the download's config with a session cache of
/// its own, so a data connection resumes exactly this control connection's session (not a sibling's).
#[derive(Clone)]
struct Tls {
    config: Arc<ClientConfig>,
    name: ServerName<'static>,
}

impl Tls {
    fn new(base: &Arc<ClientConfig>, host: &str) -> Result<Tls, String> {
        let mut config = (**base).clone();
        config.resumption = rustls::client::Resumption::in_memory_sessions(8);
        let name = ServerName::try_from(host.to_string()).map_err(|e| format!("FTPS: bad host name {host}: {e}"))?;
        Ok(Tls { config: Arc::new(config), name })
    }

    async fn wrap(&self, s: TcpStream) -> Result<Conn, String> {
        let c = tokio_rustls::TlsConnector::from(self.config.clone());
        match tokio::time::timeout(TIMEOUT, c.connect(self.name.clone(), s)).await {
            Err(_) => Err("FTPS: TLS handshake timed out".into()),
            Ok(Err(e)) if e.to_string().contains("certificate") => Err(format!(
                "FTPS certificate rejected: {e} (--ca-certificate FILE trusts its CA, --check-certificate=false skips the check)"
            )),
            Ok(Err(e)) => Err(format!("FTPS: TLS handshake: {e}")),
            Ok(Ok(t)) => Ok(Conn::Tls(Box::new(t))),
        }
    }
}

struct Control {
    s: BufReader<Conn>,
    peer: SocketAddr,
    /// Set when the data connections go under TLS (`PROT P`).
    tls: Option<Tls>,
}

/// An FTP reply: code and the text of its last line.
async fn reply(r: &mut BufReader<Conn>) -> io::Result<(u32, String)> {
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

async fn send(s: &mut BufReader<Conn>, line: &str) -> Result<(u32, String), String> {
    let w = s.get_mut();
    w.write_all(format!("{line}\r\n").as_bytes()).await.map_err(|e| format!("FTP: {e}"))?;
    w.flush().await.map_err(|e| format!("FTP: {e}"))?;
    reply(s).await.map_err(|e| format!("FTP: {e}"))
}

impl Control {
    async fn connect(u: &FtpUrl, tls: Option<&Arc<ClientConfig>>) -> Result<Control, String> {
        let tcp = tokio::time::timeout(TIMEOUT, TcpStream::connect((u.host.as_str(), u.port)))
            .await
            .map_err(|_| "FTP connect timed out".to_string())?
            .map_err(|e| format!("FTP connect: {e}"))?;
        let peer = tcp.peer_addr().map_err(|e| e.to_string())?;
        let tls = match (u.security, tls) {
            (Security::Plain, _) => None,
            (_, Some(base)) => Some(Tls::new(base, &u.host)?),
            (_, None) => return Err("FTPS without a TLS setup".into()),
        };
        let mut s = BufReader::new(match (&tls, u.security) {
            (Some(t), Security::Implicit) => t.wrap(tcp).await?,
            _ => Conn::Plain(tcp),
        });
        let (code, text) = reply(&mut s).await.map_err(|e| e.to_string())?;
        if code != 220 {
            return Err(if code == 421 || text.to_ascii_lowercase().contains("too many") {
                "TOO_MANY".into()
            } else {
                format!("FTP server refused the connection: {code} {text}")
            });
        }
        if let (Some(t), Security::Explicit) = (&tls, u.security) {
            let (code, text) = send(&mut s, "AUTH TLS").await?;
            if code != 234 {
                return Err(format!("FTP server refused TLS (AUTH TLS): {code} {text}"));
            }
            let Conn::Plain(tcp) = s.into_inner() else { unreachable!() };
            s = BufReader::new(t.wrap(tcp).await?);
        }
        let mut c = Control { s, peer, tls: None };
        let (code, text) = c.cmd(&format!("USER {}", u.user)).await?;
        let (code, text) = if code == 331 { c.cmd(&format!("PASS {}", u.pass)).await? } else { (code, text) };
        if code != 230 && code != 202 {
            return Err(if code == 421 || text.to_ascii_lowercase().contains("too many") {
                "TOO_MANY".into()
            } else {
                format!("FTP login refused: {code} {text}")
            });
        }
        if let Some(t) = tls {
            // Data connections under TLS too: no buffer size (TLS frames itself), then "private".
            let (code, text) = c.cmd("PBSZ 0").await?;
            if code != 200 {
                return Err(format!("FTPS: PBSZ refused: {code} {text}"));
            }
            let (code, text) = c.cmd("PROT P").await?;
            if code != 200 {
                return Err(format!("FTPS: protected data connections refused (PROT P): {code} {text}"));
            }
            c.tls = Some(t);
        }
        let (code, text) = c.cmd("TYPE I").await?;
        if code != 200 {
            return Err(format!("FTP binary mode refused: {code} {text}"));
        }
        Ok(c)
    }

    async fn cmd(&mut self, line: &str) -> Result<(u32, String), String> {
        send(&mut self.s, line).await
    }

    async fn quit(&mut self) {
        let w = self.s.get_mut();
        if w.write_all(b"QUIT\r\n").await.is_ok() {
            let _ = w.flush().await;
        }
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

    /// The data connection as the transfer needs it. TLS starts only after the server accepted the command (its
    /// 150 reply): servers begin their side of the handshake then, so starting earlier would wait forever.
    async fn secure(&self, s: TcpStream) -> Result<Conn, String> {
        match &self.tls {
            Some(t) => t.wrap(s).await,
            None => Ok(Conn::Plain(s)),
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq)]
pub(crate) struct Range {
    pub start: u64,
    /// Exclusive.
    pub end: u64,
    pub pos: u64,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Side {
    url: String,
    total: u64,
    ranges: Vec<Range>,
}

pub(crate) fn plan(total: u64, n: u32) -> Vec<Range> {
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

/// Where a download writes: the finished file, the `.part` it grows in, and the resume sidecar.
pub(crate) struct Paths {
    pub target: PathBuf,
    pub part: PathBuf,
    pub side: PathBuf,
}

pub(crate) fn paths_for(job: &FtpJob, default_name: &str) -> Result<Paths, String> {
    let name = crate::extract::util::sanitize_filename(&job.name.clone().unwrap_or_else(|| default_name.to_string()));
    std::fs::create_dir_all(&job.folder).map_err(|e| format!("{}: {e}", job.folder.display()))?;
    Ok(Paths {
        target: job.folder.join(&name),
        part: job.folder.join(format!("{name}.part")),
        side: job.folder.join(format!("{name}.dx-ftp.json")),
    })
}

/// The `.part` file and its ranges for a file of `total` bytes: the sidecar's when it belongs to the same link and
/// size (a resumed run), else a fresh plan over `connections`.
pub(crate) fn open_ranges(job: &FtpJob, p: &Paths, total: u64) -> Result<(File, Vec<Range>), String> {
    let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&p.part).map_err(|e| format!("{}: {e}", p.part.display()))?;
    let saved = std::fs::read(&p.side).ok().and_then(|b| serde_json::from_slice::<Side>(&b).ok());
    let ranges = match saved {
        Some(s) if s.url == job.url && s.total == total => s.ranges,
        _ => {
            file.set_len(total).map_err(|e| format!("{}: {e}", p.part.display()))?;
            plan(total, job.connections)
        }
    };
    Ok((file, ranges))
}

pub(crate) fn save_ranges(side: &Path, url: &str, total: u64, ranges: &[Range]) {
    if total > 0 {
        let s = Side { url: url.to_string(), total, ranges: ranges.to_vec() };
        let _ = std::fs::write(side, serde_json::to_vec(&s).unwrap_or_default());
    }
}

/// The `.part` becomes the file and the sidecar goes.
pub(crate) fn finish(file: &File, p: &Paths) -> Result<PathBuf, String> {
    let _ = file.sync_all();
    std::fs::rename(&p.part, &p.target).map_err(|e| format!("{}: {e}", p.target.display()))?;
    let _ = std::fs::remove_file(&p.side);
    Ok(p.target.clone())
}

/// Fetches `[r.pos, r.end)` over one connection, writing at the file offsets; moves `r.pos` as bytes land.
async fn fetch_range(
    u: &FtpUrl,
    tls: Option<&Arc<ClientConfig>>,
    file: &File,
    ranges: &Mutex<Vec<Range>>,
    idx: usize,
    whole: bool,
    prog: &FtpProgress,
) -> Result<(), String> {
    let mut c = Control::connect(u, tls).await?;
    let data = c.data().await?;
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
    let mut data = c.secure(data).await?;
    let tls_data = matches!(data, Conn::Tls(_));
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
            // Many FTPS servers close the data connection without TLS's close_notify; the end of the stream is
            // still the end of the file (the server's 226 confirms it below).
            Ok(Err(e)) if tls_data && e.kind() == io::ErrorKind::UnexpectedEof => 0,
            Ok(Err(e)) => break Err(format!("FTP data: {e}")),
            Ok(Ok(n)) => n,
        };
        if n == 0 {
            break if whole || at >= end { Ok(()) } else { Err("FTP data ended early".into()) };
        }
        let take = if whole { n } else { n.min((end - at) as usize) };
        if let Err(e) = file.write_all_at(&buf[..take], at) {
            break Err(format!("write: {e}"));
        }
        at += take as u64;
        ranges.lock().unwrap()[idx].pos = at;
        prog.done.fetch_add(take as u64, Ordering::Relaxed);
    };
    prog.connections.fetch_sub(1, Ordering::Relaxed);
    // A data connection cut short usually comes with the reason on the control connection (vsftpd's "522 SSL
    // connection failed: session reuse required", a 426, ...).
    let result = match result {
        Err(e) if e == "FTP data ended early" => match tokio::time::timeout(Duration::from_secs(2), reply(&mut c.s)).await {
            Ok(Ok((code, text))) if code >= 400 => Err(format!("FTP transfer failed: {code} {text}")),
            _ => Err(e),
        },
        r => r,
    };
    // A range that stopped before the end of the file leaves the transfer half done: the server's complaint after
    // the data connection closes is expected, so the control connection is just dropped.
    if whole && result.is_ok() {
        let _ = tokio::time::timeout(Duration::from_secs(5), data.shutdown()).await;
        drop(data);
        let _ = tokio::time::timeout(Duration::from_secs(5), reply(&mut c.s)).await;
    }
    c.quit().await;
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
    download_parsed(job, parse_url(&job.url)?, prog).await
}

async fn download_parsed(job: &FtpJob, u: FtpUrl, prog: &Arc<FtpProgress>) -> Result<PathBuf, String> {
    let tls = if u.security == Security::Plain { None } else { Some(tls_config(&job.tls)?) };
    let p = paths_for(job, &file_name_of(&u))?;

    // The size (and whether the server is there at all) from one control connection.
    let mut c = Control::connect(&u, tls.as_ref()).await.map_err(|e| if e == "TOO_MANY" { "FTP server: too many connections".into() } else { e })?;
    let size = match c.cmd(&format!("SIZE {}", u.path)).await? {
        (213, t) => t.trim().parse::<u64>().ok(),
        (550, t) => return Err(format!("FTP: no such file ({t})")),
        _ => None,
    };
    c.quit().await;
    drop(c);

    let (file, ranges) = match size {
        Some(total) => {
            prog.total.store(total, Ordering::Relaxed);
            open_ranges(job, &p, total)?
        }
        // No SIZE: one connection to the end, from scratch.
        None => {
            let file = OpenOptions::new().write(true).create(true).truncate(true).open(&p.part).map_err(|e| format!("{}: {e}", p.part.display()))?;
            (file, vec![Range { start: 0, end: u64::MAX, pos: 0 }])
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
        let side = p.side.clone();
        let url = job.url.clone();
        move || save_ranges(&side, &url, total, &ranges.lock().unwrap())
    };
    let mut tasks = Vec::new();
    for w in 0..workers {
        let (u, tls, file, ranges, queue, prog, errors) = (u.clone(), tls.clone(), file.clone(), ranges.clone(), queue.clone(), prog.clone(), errors.clone());
        tasks.push(async move {
            // Staggered starts: some servers refuse a burst of logins.
            tokio::time::sleep(Duration::from_millis(150 * w as u64)).await;
            loop {
                let Some(idx) = queue.lock().unwrap().pop() else { return };
                let mut tries = 0;
                loop {
                    match fetch_range(&u, tls.as_ref(), &file, &ranges, idx, whole, &prog).await {
                        Ok(()) => break,
                        Err(e) if e == "cancelled" => return,
                        Err(e) if e == "TOO_MANY" && w > 0 => {
                            queue.lock().unwrap().push(idx);
                            return;
                        }
                        Err(e) => {
                            tries += 1;
                            let fatal = e.contains("no such file") || e.contains("login refused") || e.contains("certificate");
                            if tries >= ATTEMPTS || whole || fatal {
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
    finish(&file, &p)
}

/// For callers that only need the file name an FTP link will be saved as.
pub fn default_name(url: &str) -> Option<String> {
    parse_url(url).ok().map(|u| file_name_of(&u))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn urls() {
        let u = parse_url("ftp://ftp.example.org/pub/a%20b.iso").unwrap();
        assert_eq!((u.user.as_str(), u.pass.as_str(), u.port, u.path.as_str()), ("anonymous", "dx@", 21, "/pub/a b.iso"));
        assert_eq!(u.security, Security::Plain);
        let u = parse_url("ftp://me:p%40ss@h:2121/x").unwrap();
        assert_eq!((u.user.as_str(), u.pass.as_str(), u.port), ("me", "p@ss", 2121));
        assert!(parse_url("ftp://h/dir/").is_err());
        let u = parse_url("ftps://h/x").unwrap();
        assert_eq!((u.port, u.security), (990, Security::Implicit));
        let u = parse_url("ftps://h:990/x").unwrap();
        assert_eq!((u.port, u.security), (990, Security::Implicit));
        let u = parse_url("ftps://h:2121/x").unwrap();
        assert_eq!((u.port, u.security), (2121, Security::Explicit));
        let u = parse_url("ftpes://me@h/x").unwrap();
        assert_eq!((u.port, u.security, u.user.as_str()), (21, Security::Explicit, "me"));
        assert!(parse_url("sftp://h/x").is_err());
    }

    #[test]
    fn plans() {
        assert_eq!(plan(1000, 8), vec![Range { start: 0, end: 1000, pos: 0 }]);
        let p = plan(64 << 20, 4);
        assert_eq!(p.len(), 4);
        assert_eq!(p[3].end, 64 << 20);
        assert_eq!(p[1].start, p[0].end);
    }

    trait Rw: Read + Write + Send {}
    impl<T: Read + Write + Send> Rw for T {}

    fn read_line(s: &mut dyn Rw) -> Option<String> {
        let mut out = Vec::new();
        let mut b = [0u8; 1];
        loop {
            match s.read(&mut b) {
                Ok(1) if b[0] == b'\n' => return Some(String::from_utf8_lossy(&out).trim().to_string()),
                Ok(1) => out.push(b[0]),
                _ => return None,
            }
        }
    }

    /// What the test server does about TLS.
    #[derive(Clone)]
    struct TlsSide {
        config: Arc<rustls::ServerConfig>,
        implicit: bool,
        /// Data connections that resumed the session / that didn't (and were refused, as vsftpd's
        /// `require_ssl_reuse` does).
        resumed: Arc<AtomicU64>,
        refused: Arc<AtomicU64>,
    }

    fn tls_accept(t: &TlsSide, s: std::net::TcpStream) -> Option<rustls::StreamOwned<rustls::ServerConnection, std::net::TcpStream>> {
        let mut st = rustls::StreamOwned::new(rustls::ServerConnection::new(t.config.clone()).ok()?, s);
        while st.conn.is_handshaking() {
            st.conn.complete_io(&mut st.sock).ok()?;
        }
        Some(st)
    }

    /// A tiny FTP server in a thread: login, SIZE, EPSV, REST, RETR of one file; with `tls`, FTPS (implicit or
    /// `AUTH TLS`, `PBSZ`/`PROT P`, and data connections that must resume the control connection's session).
    fn serve(data: Arc<Vec<u8>>, tls: Option<TlsSide>) -> u16 {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let Ok(tcp) = s else { continue };
                let (data, tls) = (data.clone(), tls.clone());
                std::thread::spawn(move || {
                    let mut c: Box<dyn Rw> = match &tls {
                        Some(t) if t.implicit => match tls_accept(t, tcp.try_clone().unwrap()) {
                            Some(st) => Box::new(st),
                            None => return,
                        },
                        _ => Box::new(tcp.try_clone().unwrap()),
                    };
                    let _ = c.write_all(b"220-hello\r\n220 ready\r\n");
                    let mut rest = 0usize;
                    let mut pasv: Option<std::net::TcpListener> = None;
                    let mut prot_p = false;
                    while let Some(cmd) = read_line(c.as_mut()) {
                        let up = cmd.to_ascii_uppercase();
                        let out: String = if up.starts_with("AUTH TLS") && tls.is_some() {
                            let _ = c.write_all(b"234 go\r\n");
                            match tls_accept(tls.as_ref().unwrap(), tcp.try_clone().unwrap()) {
                                Some(st) => c = Box::new(st),
                                None => return,
                            }
                            continue;
                        } else if up.starts_with("USER") {
                            "331 pass\r\n".into()
                        } else if up.starts_with("PASS") {
                            if cmd.ends_with("wrong") { "530 Login incorrect.\r\n".into() } else { "230 ok\r\n".into() }
                        } else if up.starts_with("PBSZ") {
                            "200 PBSZ=0\r\n".into()
                        } else if up == "PROT P" {
                            prot_p = true;
                            "200 PROT now Private.\r\n".into()
                        } else if up.starts_with("TYPE") {
                            "200 ok\r\n".into()
                        } else if up.starts_with("SIZE") {
                            if cmd.ends_with("missing.bin") { "550 No such file.\r\n".into() } else { format!("213 {}\r\n", data.len()) }
                        } else if up.starts_with("EPSV") {
                            let d = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                            let p = d.local_addr().unwrap().port();
                            pasv = Some(d);
                            format!("229 Entering Extended Passive Mode (|||{p}|)\r\n")
                        } else if up.starts_with("REST") {
                            rest = cmd[5..].trim().parse().unwrap();
                            "350 ok\r\n".into()
                        } else if up.starts_with("RETR") {
                            let _ = c.write_all(b"150 sending\r\n");
                            let (ds, _) = pasv.take().unwrap().accept().unwrap();
                            let mut ds: Box<dyn Rw> = match (&tls, prot_p) {
                                (Some(t), true) => {
                                    let Some(st) = tls_accept(t, ds) else { return };
                                    if st.conn.handshake_kind() != Some(rustls::HandshakeKind::Resumed) {
                                        t.refused.fetch_add(1, Ordering::Relaxed);
                                        let _ = c.write_all(b"522 SSL connection failed: session reuse required\r\n");
                                        continue;
                                    }
                                    t.resumed.fetch_add(1, Ordering::Relaxed);
                                    Box::new(st)
                                }
                                _ => Box::new(ds),
                            };
                            let _ = ds.write_all(&data[rest..]);
                            let _ = ds.flush();
                            drop(ds);
                            "226 done\r\n".into()
                        } else if up.starts_with("QUIT") {
                            let _ = c.write_all(b"221 bye\r\n");
                            return;
                        } else {
                            "502 no\r\n".into()
                        };
                        if c.write_all(out.as_bytes()).is_err() {
                            return;
                        }
                    }
                });
            }
        });
        port
    }

    fn test_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dx-ftp-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn job(url: String, folder: PathBuf, connections: u32, tls: TlsOptions) -> FtpJob {
        FtpJob { url, folder, name: None, connections, tls }
    }

    #[test]
    fn downloads_split_and_whole() {
        let data: Arc<Vec<u8>> = Arc::new((0..(20u32 << 20)).map(|i| (i % 251) as u8).collect());
        let port = serve(data.clone(), None);
        let dir = test_dir("plain");
        for n in [1, 4] {
            let prog = Arc::new(FtpProgress::default());
            let j = job(format!("ftp://127.0.0.1:{port}/pub/f.bin"), dir.join(n.to_string()), n, TlsOptions::default());
            let p = download(&j, &prog).unwrap();
            assert_eq!(std::fs::read(&p).unwrap(), *data, "{n} connections");
            assert_eq!(prog.done.load(Ordering::Relaxed), data.len() as u64);
            assert!(!p.with_file_name("f.bin.dx-ftp.json").exists());
        }
        let e = download(&job(format!("ftp://127.0.0.1:{port}/missing.bin"), dir.join("m"), 1, TlsOptions::default()), &Arc::default()).unwrap_err();
        assert!(e.contains("no such file"), "{e}");
        let e = download(&job(format!("ftp://u:wrong@127.0.0.1:{port}/f.bin"), dir.join("w"), 1, TlsOptions::default()), &Arc::default()).unwrap_err();
        assert!(e.contains("login refused"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A CA and a server certificate for 127.0.0.1 signed by it; the CA's PEM goes to `ca_pem`.
    fn test_tls(implicit: bool, ca_pem: &Path) -> TlsSide {
        use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair};
        let ca_key = KeyPair::generate().unwrap();
        let mut ca = CertificateParams::new(Vec::<String>::new()).unwrap();
        ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        ca.distinguished_name.push(DnType::CommonName, "dx test CA");
        let ca_cert = ca.self_signed(&ca_key).unwrap();
        std::fs::write(ca_pem, ca_cert.pem()).unwrap();
        let issuer = Issuer::new(ca, ca_key);
        let key = KeyPair::generate().unwrap();
        let cert = CertificateParams::new(vec!["127.0.0.1".to_string(), "localhost".to_string()]).unwrap().signed_by(&key, &issuer).unwrap();
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert.der().clone()], rustls::pki_types::PrivateKeyDer::Pkcs8(key.serialize_der().into()))
            .unwrap();
        TlsSide { config: Arc::new(config), implicit, resumed: Arc::default(), refused: Arc::default() }
    }

    #[test]
    fn ftps_explicit_and_implicit() {
        let data: Arc<Vec<u8>> = Arc::new((0..(12u32 << 20)).map(|i| (i % 253) as u8).collect());
        let dir = test_dir("tls");
        std::fs::create_dir_all(&dir).unwrap();
        let ca = dir.join("ca.pem");
        for implicit in [false, true] {
            let side = test_tls(implicit, &ca);
            let port = serve(data.clone(), Some(side.clone()));
            // `ftps://` on this random port parses as explicit; the implicit run overrides that (see below).
            let scheme = if implicit { "ftps" } else { "ftpes" };
            let url = format!("{scheme}://127.0.0.1:{port}/pub/f.bin");
            for n in [1, 3] {
                let prog = Arc::new(FtpProgress::default());
                let tls = TlsOptions { ca_file: Some(ca.clone()), insecure: false };
                let j = job(url.clone(), dir.join(format!("{implicit}-{n}")), n, tls);
                let res = if implicit { download_implicit_on(&j, &prog) } else { download(&j, &prog) };
                let p = res.unwrap();
                assert_eq!(std::fs::read(&p).unwrap(), *data, "{scheme} {n} connections");
            }
            assert!(side.resumed.load(Ordering::Relaxed) >= 4, "every data connection resumed the session");
            assert_eq!(side.refused.load(Ordering::Relaxed), 0);
            // Not trusted without the CA; fine with the check off.
            let j = job(url.clone(), dir.join(format!("{implicit}-untrusted")), 1, TlsOptions::default());
            let e = if implicit { download_implicit_on(&j, &Arc::default()) } else { download(&j, &Arc::default()) }.unwrap_err();
            assert!(e.contains("certificate"), "{e}");
            let j = job(url, dir.join(format!("{implicit}-insecure")), 2, TlsOptions { ca_file: None, insecure: true });
            let p = if implicit { download_implicit_on(&j, &Arc::default()) } else { download(&j, &Arc::default()) }.unwrap();
            assert_eq!(std::fs::read(&p).unwrap(), *data);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `ftps://` on a port other than 990 means explicit TLS; the implicit test server listens on a random port, so
    /// this runs the same download with the parsed link set to implicit.
    fn download_implicit_on(job: &FtpJob, prog: &Arc<FtpProgress>) -> Result<PathBuf, String> {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let mut u = parse_url(&job.url).unwrap();
        u.security = Security::Implicit;
        rt.block_on(download_parsed(job, u, prog))
    }
}
