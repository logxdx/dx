//! A minimal WebSocket client (RFC 6455) over TLS, for the live sites whose player gets its stream link on a socket
//! (FC2 Live, Niconico Live): text frames out (masked), text frames in, pings answered. It goes through `--proxy`
//! like every other request: an `http://` proxy by `CONNECT`, a `socks5://` / `socks5h://` one by SOCKS5 (the host
//! name resolved by the proxy), with `user:password@` in the proxy link when it needs a login.

use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;

pub struct Ws {
    s: TlsStream<TcpStream>,
    buf: Vec<u8>,
}

/// A few random bytes (the frame masks and the handshake key need not be secret).
fn rand_bytes<const N: usize>() -> [u8; N] {
    use std::sync::atomic::{AtomicU64, Ordering};
    static CTR: AtomicU64 = AtomicU64::new(0x9e37_79b9_7f4a_7c15);
    let mut out = [0u8; N];
    for chunk in out.chunks_mut(8) {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
        let mut z = t ^ CTR.fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::Relaxed);
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        chunk.copy_from_slice(&z.to_le_bytes()[..chunk.len()]);
    }
    out
}

/// Standard base 64 with padding (the handshake key, a proxy's Basic login).
pub fn b64(data: &[u8]) -> String {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = (u32::from(c[0]) << 16) | (u32::from(*c.get(1).unwrap_or(&0)) << 8) | u32::from(*c.get(2).unwrap_or(&0));
        for k in 0..4 {
            out.push(if k <= c.len() { A[((n >> (18 - 6 * k)) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

/// One client frame: FIN, `opcode`, masked `payload`.
pub fn frame(opcode: u8, payload: &[u8], mask: [u8; 4]) -> Vec<u8> {
    let mut f = vec![0x80 | opcode];
    let n = payload.len();
    if n < 126 {
        f.push(0x80 | n as u8);
    } else if n < 65536 {
        f.push(0x80 | 126);
        f.extend_from_slice(&(n as u16).to_be_bytes());
    } else {
        f.push(0x80 | 127);
        f.extend_from_slice(&(n as u64).to_be_bytes());
    }
    f.extend_from_slice(&mask);
    f.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    f
}

/// A whole frame at the start of `buf`: (FIN, opcode, payload, bytes used), or None if more bytes are needed.
pub fn parse(buf: &[u8]) -> Option<(bool, u8, Vec<u8>, usize)> {
    if buf.len() < 2 {
        return None;
    }
    let (fin, op, masked) = (buf[0] & 0x80 != 0, buf[0] & 0x0f, buf[1] & 0x80 != 0);
    let (mut len, mut at) = (u64::from(buf[1] & 0x7f), 2usize);
    if len == 126 {
        len = u64::from(u16::from_be_bytes(buf.get(2..4)?.try_into().ok()?));
        at = 4;
    } else if len == 127 {
        len = u64::from_be_bytes(buf.get(2..10)?.try_into().ok()?);
        at = 10;
    }
    let mask: Option<[u8; 4]> = if masked {
        let m = buf.get(at..at + 4)?.try_into().ok()?;
        at += 4;
        Some(m)
    } else {
        None
    };
    let end = at.checked_add(usize::try_from(len).ok()?)?;
    let mut payload = buf.get(at..end)?.to_vec();
    if let Some(m) = mask {
        payload.iter_mut().enumerate().for_each(|(i, b)| *b ^= m[i % 4]);
    }
    Some((fin, op, payload, end))
}

fn io(e: std::io::Error) -> String {
    e.to_string()
}

/// Reads until the end of an HTTP head; returns the head and any bytes after it.
async fn read_head(s: &mut TcpStream) -> Result<(String, Vec<u8>), String> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..end]).to_string();
            return Ok((head, buf[end + 4..].to_vec()));
        }
        if buf.len() > 16384 {
            return Err("the proxy's answer is too long".into());
        }
        let n = s.read(&mut chunk).await.map_err(io)?;
        if n == 0 {
            return Err("the proxy closed the connection".into());
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

/// A TCP stream to `host:port`, directly or through the proxy.
async fn tcp_to(host: &str, port: u16, proxy: Option<&str>) -> Result<TcpStream, String> {
    let Some(p) = proxy.filter(|p| !p.trim().is_empty()) else {
        return TcpStream::connect((host, port)).await.map_err(io);
    };
    let pu = url::Url::parse(p).map_err(|e| format!("bad proxy link: {e}"))?;
    let (ph, pp) = (pu.host_str().ok_or("the proxy link has no host")?.to_string(), pu.port_or_known_default().unwrap_or(1080));
    let user = (!pu.username().is_empty()).then(|| {
        let dec = |s: &str| percent_decode(s);
        (dec(pu.username()), dec(pu.password().unwrap_or("")))
    });
    let mut s = TcpStream::connect((ph.as_str(), pp)).await.map_err(|e| format!("can't reach the proxy: {e}"))?;
    match pu.scheme() {
        "http" => {
            let auth = user.map(|(u, pw)| format!("Proxy-Authorization: Basic {}\r\n", b64(format!("{u}:{pw}").as_bytes()))).unwrap_or_default();
            let req = format!("CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\n{auth}\r\n");
            s.write_all(req.as_bytes()).await.map_err(io)?;
            let (head, rest) = read_head(&mut s).await?;
            let status = head.lines().next().unwrap_or("");
            if !status.split_whitespace().nth(1).is_some_and(|c| c == "200") || !rest.is_empty() {
                return Err(format!("the proxy refused the tunnel ({status})"));
            }
            Ok(s)
        }
        "socks5" | "socks5h" => {
            s.write_all(if user.is_some() { &[5, 2, 0, 2] } else { &[5, 1, 0] }).await.map_err(io)?;
            let mut r = [0u8; 2];
            s.read_exact(&mut r).await.map_err(io)?;
            match (r[0], r[1], &user) {
                (5, 0, _) => {}
                (5, 2, Some((u, pw))) => {
                    let (u, pw) = (u.as_bytes(), pw.as_bytes());
                    if u.len() > 255 || pw.len() > 255 {
                        return Err("the proxy login is too long".into());
                    }
                    let mut m = vec![1, u.len() as u8];
                    m.extend_from_slice(u);
                    m.push(pw.len() as u8);
                    m.extend_from_slice(pw);
                    s.write_all(&m).await.map_err(io)?;
                    s.read_exact(&mut r).await.map_err(io)?;
                    if r[1] != 0 {
                        return Err("the SOCKS proxy refused the login".into());
                    }
                }
                _ => return Err("the SOCKS proxy wants a login method dx doesn't have".into()),
            }
            if host.len() > 255 {
                return Err("host name too long for SOCKS".into());
            }
            let mut req = vec![5, 1, 0, 3, host.len() as u8];
            req.extend_from_slice(host.as_bytes());
            req.extend_from_slice(&port.to_be_bytes());
            s.write_all(&req).await.map_err(io)?;
            let mut h = [0u8; 4];
            s.read_exact(&mut h).await.map_err(io)?;
            if h[1] != 0 {
                return Err(format!("the SOCKS proxy refused the connection (code {})", h[1]));
            }
            let skip = match h[3] {
                1 => 4,
                4 => 16,
                3 => {
                    let mut l = [0u8; 1];
                    s.read_exact(&mut l).await.map_err(io)?;
                    l[0] as usize
                }
                _ => return Err("the SOCKS proxy answered badly".into()),
            };
            let mut bound = vec![0u8; skip + 2];
            s.read_exact(&mut bound).await.map_err(io)?;
            Ok(s)
        }
        other => Err(format!("a {other}:// proxy can't carry the live socket (use http:// or socks5://)")),
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Some(v) = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

impl Ws {
    /// Opens `url` (`wss://` only) with the player's `Origin` and `User-Agent`, through `proxy` when given.
    pub async fn connect(url: &str, origin: &str, user_agent: &str, proxy: Option<&str>) -> Result<Ws, String> {
        let u = url::Url::parse(url).map_err(|e| e.to_string())?;
        if u.scheme() != "wss" {
            return Err(format!("not a wss link: {url}"));
        }
        let host = u.host_str().ok_or("no host")?.to_string();
        let port = u.port().unwrap_or(443);
        let path = match u.query() {
            Some(q) => format!("{}?{q}", u.path()),
            None => u.path().to_string(),
        };
        let tcp = tokio::time::timeout(Duration::from_secs(20), tcp_to(&host, port, proxy))
            .await
            .map_err(|_| "connection timed out".to_string())??;
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
        let mut config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| e.to_string())?
            .with_root_certificates(roots)
            .with_no_client_auth();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        let name = rustls::pki_types::ServerName::try_from(host.clone()).map_err(|e| e.to_string())?;
        let s = tokio::time::timeout(Duration::from_secs(20), tokio_rustls::TlsConnector::from(Arc::new(config)).connect(name, tcp))
            .await
            .map_err(|_| "TLS handshake timed out".to_string())?
            .map_err(io)?;
        let mut ws = Ws { s, buf: Vec::new() };
        let key = b64(&rand_bytes::<16>());
        let req = format!(
            "GET {path} HTTP/1.1\r\nHost: {host}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\nOrigin: {origin}\r\nUser-Agent: {user_agent}\r\n\r\n"
        );
        ws.s.write_all(req.as_bytes()).await.map_err(io)?;
        loop {
            if let Some(end) = ws.buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&ws.buf[..end]).to_string();
                ws.buf.drain(..end + 4);
                let status = head.lines().next().unwrap_or("");
                if !status.contains(" 101") {
                    return Err(format!("the server refused the WebSocket ({status})"));
                }
                return Ok(ws);
            }
            if ws.buf.len() > 16384 {
                return Err("the WebSocket handshake answer is too long".into());
            }
            ws.fill().await?;
        }
    }

    async fn fill(&mut self) -> Result<(), String> {
        let mut chunk = [0u8; 8192];
        let n = tokio::time::timeout(Duration::from_secs(60), self.s.read(&mut chunk)).await.map_err(|_| "timed out".to_string())?.map_err(io)?;
        if n == 0 {
            return Err("connection closed".into());
        }
        self.buf.extend_from_slice(&chunk[..n]);
        Ok(())
    }

    pub async fn send(&mut self, text: &str) -> Result<(), String> {
        self.s.write_all(&frame(0x1, text.as_bytes(), rand_bytes::<4>())).await.map_err(io)
    }

    /// The next text message (pings answered on the way); None once the server closes.
    pub async fn recv(&mut self) -> Result<Option<String>, String> {
        let mut msg: Vec<u8> = Vec::new();
        loop {
            let Some((fin, op, payload, used)) = parse(&self.buf) else {
                if self.buf.len() > 16 << 20 {
                    return Err("message too large".into());
                }
                self.fill().await?;
                continue;
            };
            self.buf.drain(..used);
            match op {
                0x8 => return Ok(None),
                0x9 => self.s.write_all(&frame(0xA, &payload, rand_bytes::<4>())).await.map_err(io)?,
                0x0..=0x2 => {
                    msg.extend_from_slice(&payload);
                    if fin {
                        return Ok(Some(String::from_utf8_lossy(&msg).into_owned()));
                    }
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip() {
        let f = frame(1, b"hi", [1, 2, 3, 4]);
        assert_eq!((f[0], f[1]), (0x81, 0x82));
        let (fin, op, payload, used) = parse(&f).unwrap();
        assert!(fin && op == 1 && payload == b"hi" && used == f.len());
        let big = frame(1, &[7u8; 300], [9, 9, 9, 9]);
        assert_eq!(big[1], 0x80 | 126);
        assert_eq!(parse(&big).unwrap().2, vec![7u8; 300]);
        assert!(parse(&big[..big.len() - 1]).is_none());
        // A server frame (unmasked) of 70000 bytes.
        let mut s = vec![0x82, 127];
        s.extend_from_slice(&70000u64.to_be_bytes());
        s.extend(std::iter::repeat_n(5u8, 70000));
        assert_eq!(parse(&s).unwrap().2.len(), 70000);
    }

    #[test]
    fn base64_and_proxy_logins() {
        assert_eq!(b64(b"any carnal pleas"), "YW55IGNhcm5hbCBwbGVhcw==");
        assert_eq!(b64(b"ab"), "YWI=");
        assert_eq!(percent_decode("p%40ss%3Aword"), "p@ss:word");
        assert_eq!(percent_decode("100%"), "100%");
    }

    /// An HTTP proxy that answers CONNECT and then relays: the tunnel reaches the target through it.
    #[tokio::test]
    async fn http_proxy_tunnel() {
        let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tport = target.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut c, _) = target.accept().await.unwrap();
            let mut one = [0u8; 1];
            c.read_exact(&mut one).await.unwrap();
            c.write_all(b"hello").await.unwrap();
        });
        let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let pport = proxy.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut c, _) = proxy.accept().await.unwrap();
            let (head, _) = read_head(&mut c).await.unwrap();
            assert!(head.starts_with(&format!("CONNECT 127.0.0.1:{tport} HTTP/1.1")));
            assert!(head.contains("Proxy-Authorization: Basic dTpwQHc="));
            let mut up = TcpStream::connect(("127.0.0.1", tport)).await.unwrap();
            c.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n").await.unwrap();
            let _ = tokio::io::copy_bidirectional(&mut c, &mut up).await;
        });
        let mut s = tcp_to("127.0.0.1", tport, Some(&format!("http://u:p%40w@127.0.0.1:{pport}"))).await.unwrap();
        s.write_all(b"x").await.unwrap();
        let mut got = [0u8; 5];
        s.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, b"hello");
    }
}
