//! FC2 Video (`video.fc2.com/[<lang>/][a/]content/<id>`, the old `flv2.swf?i=<id>` embeds) and FC2 Live
//! (`live.fc2.com/<channel>`), as yt-dlp's FC2 extractors. A video's file comes from the `api/v3/videoplaylist`
//! API (an MP4, or an HLS playlist when its `type` is 2). A live channel hands out its HLS playlists over the
//! control WebSocket the site's player opens; the player keeps that socket alive with a heartbeat while it plays,
//! and so does dx (in the background, for as long as dx runs), as yt-dlp's FC2 live downloader does.

use super::common::{media, rx, search, unescape};
use crate::extract::util::{html_title, jstr, meta, query_param, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};
use serde_json::Value;

#[derive(Debug, PartialEq)]
enum Kind {
    Video(String),
    /// (id, title from the link)
    Embed(String, Option<String>),
    Live(String),
}

fn kind(url: &str) -> Option<Kind> {
    if let Some(c) = rx(r"^(?:https?://video\.fc2\.com/(?:[^/]+/)*content/|fc2:)([^/?#]+)").captures(url) {
        return Some(Kind::Video(c[1].to_string()));
    }
    if rx(r"^https?://video\.fc2\.com/flv2\.swf\?.+").is_match(url) {
        // The last `i=` is the video (the first is the player's own).
        let u = url::Url::parse(url).ok()?;
        let id = u.query_pairs().filter(|(k, _)| k == "i").map(|(_, v)| v.into_owned()).last()?;
        return Some(Kind::Embed(id, query_param(url, "tl")));
    }
    if let Some(c) = rx(r"^https?://live\.fc2\.com/(\d+)").captures(url) {
        return Some(Kind::Live(c[1].to_string()));
    }
    None
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

async fn video(http: &Http, url: Option<&str>, id: &str, link_title: Option<String>) -> Result<Extracted> {
    let mut title = link_title;
    let (mut thumbnail, mut description) = (None, None);
    let page_url = format!("https://video.fc2.com/content/{id}");
    if let Some(url) = url {
        // Some videos send visitors without an account to the login page; the API still answers for them.
        if let Ok((final_url, page)) = http.get_text(&url.replacen("http://", "https://", 1), &[]).await {
            if final_url.contains("/content/") {
                title = title.or_else(|| {
                    search(
                        &page,
                        &[
                            r#"<h2\s+class="videoCnt_title">([^<]+?)</h2>"#,
                            r#"\s+href="[^"]+"\s*title="([^"]+?)"\s*rel="nofollow">\s*<img"#,
                        ],
                    )
                    .map(|t| unescape(t.trim()))
                });
                thumbnail = meta(&page, &["og:image"]);
                description = meta(&page, &["og:description"]).map(|d| unescape(&d));
            }
        }
    }
    let pl = http.get_json(&format!("https://video.fc2.com/api/v3/videoplaylist/{id}?sh=1&fs=0"), &[("Referer", &page_url)]).await?;
    let nq = jstr(&pl, &["playlist", "nq"]).ok_or_else(|| ExtractError::unavailable("FC2: the video has no playable file"))?;
    let u = url_join("https://video.fc2.com/", &nq);
    let f = if pl["type"] == 2 { Format::hls("hls", &u) } else { Format::http("mp4", &u, "mp4") };
    let mut m = media("fc2", id, &title.unwrap_or_else(|| id.to_string()), &page_url);
    m.age_limit = None;
    m.thumbnail = thumbnail;
    m.description = description;
    m.formats = vec![f];
    Ok(Extracted::Video(m))
}

async fn live(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let page_url = format!("https://live.fc2.com/{id}/");
    let (_, page) = http.get_text(&page_url, &[]).await.unwrap_or_default();
    let member_body = http
        .post_form(
            "https://live.fc2.com/api/memberApi.php",
            &[("channel", "1"), ("profile", "1"), ("user", "1"), ("streamid", id)],
            &[("Referer", &page_url)],
        )
        .await?;
    let member: Value = serde_json::from_str(&member_body).map_err(|e| ExtractError::parse(format!("FC2 Live: member info ({e})")))?;
    let ch = &member["data"]["channel_data"];
    let version = ch["version"].as_str().map(str::to_string).or_else(|| ch["version"].as_u64().map(|v| v.to_string())).unwrap_or_default();
    let cs_body = http
        .post_form(
            "https://live.fc2.com/api/getControlServer.php",
            &[
                ("channel_id", id),
                ("mode", "play"),
                ("orz", ""),
                ("channel_version", &version),
                ("client_version", "2.1.0\n [1]"),
                ("client_type", "pc"),
                ("client_app", "browser_hls"),
                ("ipv6", ""),
            ],
            &[("X-Requested-With", "XMLHttpRequest"), ("Referer", &page_url)],
        )
        .await?;
    let cs: Value = serde_json::from_str(&cs_body).map_err(|e| ExtractError::parse(format!("FC2 Live: control server ({e})")))?;
    let token = cs["control_token"].as_str();
    if token.is_none() {
        if cs["status"].as_i64().unwrap_or(0) != 0 || cs["status"].as_str().is_some_and(|s| s != "0") {
            return Err(ExtractError::new("NOT_LIVE", format!("FC2 Live: channel {id} is not live now")));
        }
        return Err(ExtractError::parse("FC2 Live: no control token"));
    }
    let ws_base = jstr(&cs, &["url"]).ok_or_else(|| ExtractError::parse("FC2 Live: no control server"))?;
    let sep = if ws_base.contains('?') { '&' } else { '?' };
    let ws_url = format!("{ws_base}{sep}control_token={}", crate::extract::util::enc(token.unwrap_or_default()));

    let mut ws = ws::Ws::connect(&ws_url, "https://live.fc2.com", &http.user_agent)
        .await
        .map_err(|e| ExtractError::new("NETWORK", format!("FC2 Live: control socket: {e}")))?;
    let deadline = std::time::Duration::from_secs(20);
    let wait = async {
        loop {
            let msg = ws.recv().await?;
            if serde_json::from_str::<Value>(&msg).ok().is_some_and(|d| d["name"] == "connect_complete") {
                break;
            }
        }
        ws.send(r#"{"name":"get_hls_information","arguments":{},"id":1}"#).await?;
        loop {
            let msg = ws.recv().await?;
            if let Ok(d) = serde_json::from_str::<Value>(&msg) {
                if d["name"] == "_response_" && d["id"] == 1 {
                    return Ok::<Value, String>(d);
                }
            }
        }
    };
    let info = tokio::time::timeout(deadline, wait)
        .await
        .map_err(|_| ExtractError::parse("FC2 Live: no answer on the control socket"))?
        .map_err(|e| ExtractError::new("NETWORK", format!("FC2 Live: control socket: {e}")))?;
    let mut formats = Vec::new();
    for (name, lists) in info["arguments"].as_object().into_iter().flatten() {
        for pl in lists.as_array().into_iter().flatten() {
            let Some(u) = pl["url"].as_str() else { continue };
            if pl["status"] == 0 && u.contains("master_playlist") {
                formats.push(Format::hls(name, u).header("Origin", "https://live.fc2.com").header("Referer", url));
            }
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("FC2 Live: the channel offers no playlist"));
    }
    ws.keep_alive();

    let mut title = meta(&page, &["og:title", "twitter:title"])
        .or_else(|| html_title(&page).map(|t| rx(r"\s+-\s+.+$").replace(&t, "").to_string()))
        .map(|t| unescape(&t));
    let mut uploader = None;
    if let Some(t) = &title {
        if let Some(c) = rx(r"^(.+?)\s*\[(.+?)\]$").captures(t) {
            uploader = Some(c[2].to_string());
            title = Some(c[1].to_string());
        }
    }
    let mut m = media("fc2:live", id, &title.or_else(|| jstr(ch, &["title"]).map(|t| unescape(&t))).unwrap_or_else(|| id.to_string()), &page_url);
    m.age_limit = Some(if ch["adult"].as_i64().unwrap_or(0) != 0 { 18 } else { 0 });
    m.description = meta(&page, &["og:description", "twitter:description"]).map(|d| unescape(&d)).or_else(|| jstr(ch, &["info"]).map(|d| unescape(&d)));
    m.uploader = uploader.or_else(|| jstr(&member, &["data", "profile_data", "name"]));
    m.uploader_id = Some(id.to_string());
    m.thumbnail = jstr(ch, &["image"]);
    m.is_live = Some(true);
    m.formats = formats;
    Ok(Extracted::Video(m))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Video(id) => video(http, (!url.starts_with("fc2:")).then_some(url), &id, None).await,
        Kind::Embed(id, title) => video(http, None, &id, title.or_else(|| Some(format!("FC2 video {id}")))).await,
        Kind::Live(id) => live(http, url, &id).await,
    }
}

/// A minimal WebSocket client (RFC 6455) over TLS: text messages in and out, pings answered.
mod ws {
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;
    use tokio_rustls::client::TlsStream;

    pub struct Ws {
        s: TlsStream<TcpStream>,
        next_id: u64,
    }

    fn mask_key() -> [u8; 4] {
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let x = (n as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (n >> 64) as u64;
        (x as u32).to_be_bytes()
    }

    /// Standard base 64 with padding (the handshake key).
    pub fn base64(data: &[u8]) -> String {
        const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for c in data.chunks(3) {
            let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
            for i in 0..4 {
                if i <= c.len() {
                    out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
                } else {
                    out.push('=');
                }
            }
        }
        out
    }

    /// One client frame (always masked).
    pub fn frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![0x80 | opcode];
        let n = payload.len();
        if n < 126 {
            out.push(0x80 | n as u8);
        } else if n < 65536 {
            out.push(0x80 | 126);
            out.extend_from_slice(&(n as u16).to_be_bytes());
        } else {
            out.push(0x80 | 127);
            out.extend_from_slice(&(n as u64).to_be_bytes());
        }
        let key = mask_key();
        out.extend_from_slice(&key);
        out.extend(payload.iter().enumerate().map(|(i, b)| b ^ key[i % 4]));
        out
    }

    impl Ws {
        pub async fn connect(url: &str, origin: &str, ua: &str) -> Result<Ws, String> {
            let u = url::Url::parse(url).map_err(|e| e.to_string())?;
            if u.scheme() != "wss" {
                return Err(format!("unsupported socket scheme {}", u.scheme()));
            }
            let host = u.host_str().ok_or("no host")?.to_string();
            let port = u.port().unwrap_or(443);
            let tcp = tokio::time::timeout(std::time::Duration::from_secs(20), TcpStream::connect((host.as_str(), port)))
                .await
                .map_err(|_| "connect timed out".to_string())?
                .map_err(|e| e.to_string())?;
            let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
            let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
            let mut config = rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .map_err(|e| e.to_string())?
                .with_root_certificates(roots)
                .with_no_client_auth();
            config.alpn_protocols = vec![b"http/1.1".to_vec()];
            let name = rustls::pki_types::ServerName::try_from(host.clone()).map_err(|e| e.to_string())?;
            let mut s = tokio_rustls::TlsConnector::from(Arc::new(config)).connect(name, tcp).await.map_err(|e| e.to_string())?;
            let key = base64(&[mask_key(), mask_key(), mask_key(), mask_key()].concat());
            let path = match u.query() {
                Some(q) => format!("{}?{q}", u.path()),
                None => u.path().to_string(),
            };
            let req = format!(
                "GET {path} HTTP/1.1\r\nHost: {host}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\nOrigin: {origin}\r\nUser-Agent: {ua}\r\n\r\n"
            );
            s.write_all(req.as_bytes()).await.map_err(|e| e.to_string())?;
            let mut head = Vec::new();
            let mut b = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") {
                if s.read(&mut b).await.map_err(|e| e.to_string())? == 0 || head.len() > 16384 {
                    return Err("the socket closed during the handshake".into());
                }
                head.push(b[0]);
            }
            let head = String::from_utf8_lossy(&head);
            if !head.starts_with("HTTP/1.1 101") {
                return Err(format!("handshake refused: {}", head.lines().next().unwrap_or("")));
            }
            Ok(Ws { s, next_id: 1 })
        }

        pub async fn send(&mut self, text: &str) -> Result<(), String> {
            self.s.write_all(&frame(1, text.as_bytes())).await.map_err(|e| e.to_string())
        }

        /// The next text message (pings answered on the way).
        pub async fn recv(&mut self) -> Result<String, String> {
            let mut msg = Vec::new();
            loop {
                let mut h = [0u8; 2];
                self.s.read_exact(&mut h).await.map_err(|e| e.to_string())?;
                let (fin, op, masked) = (h[0] & 0x80 != 0, h[0] & 0x0f, h[1] & 0x80 != 0);
                let mut len = (h[1] & 0x7f) as u64;
                if len == 126 {
                    let mut l = [0u8; 2];
                    self.s.read_exact(&mut l).await.map_err(|e| e.to_string())?;
                    len = u16::from_be_bytes(l) as u64;
                } else if len == 127 {
                    let mut l = [0u8; 8];
                    self.s.read_exact(&mut l).await.map_err(|e| e.to_string())?;
                    len = u64::from_be_bytes(l);
                }
                if len > 16 << 20 {
                    return Err("message too large".into());
                }
                let mut key = [0u8; 4];
                if masked {
                    self.s.read_exact(&mut key).await.map_err(|e| e.to_string())?;
                }
                let mut payload = vec![0u8; len as usize];
                self.s.read_exact(&mut payload).await.map_err(|e| e.to_string())?;
                if masked {
                    payload.iter_mut().enumerate().for_each(|(i, b)| *b ^= key[i % 4]);
                }
                match op {
                    0x8 => return Err("the socket was closed".into()),
                    0x9 => self.s.write_all(&frame(0xA, &payload)).await.map_err(|e| e.to_string())?,
                    0xA => {}
                    0x0 | 0x1 | 0x2 => {
                        msg.extend_from_slice(&payload);
                        if fin {
                            return Ok(String::from_utf8_lossy(&msg).into_owned());
                        }
                    }
                    _ => {}
                }
            }
        }

        /// Keeps the socket open in the background, sending the player's heartbeat every 30 s, until it closes or
        /// dx exits.
        pub fn keep_alive(mut self) {
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(std::time::Duration::from_secs(30));
                tick.tick().await;
                loop {
                    tokio::select! {
                        r = self.recv() => if r.is_err() { break },
                        _ = tick.tick() => {
                            self.next_id += 1;
                            let hb = format!(r#"{{"name":"heartbeat","arguments":{{}},"id":{}}}"#, self.next_id);
                            if self.send(&hb).await.is_err() {
                                break;
                            }
                        }
                    }
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        assert_eq!(kind("http://video.fc2.com/en/content/20121103kUan1KHs"), Some(Kind::Video("20121103kUan1KHs".into())));
        assert_eq!(kind("http://video.fc2.com/en/content/20150125cEva0hDn/"), Some(Kind::Video("20150125cEva0hDn".into())));
        assert_eq!(kind("http://video.fc2.com/en/a/content/20130926eZpARwsF"), Some(Kind::Video("20130926eZpARwsF".into())));
        assert_eq!(kind("fc2:20121209FP73fxDx"), Some(Kind::Video("20121209FP73fxDx".into())));
        assert_eq!(
            kind("http://video.fc2.com/flv2.swf?t=2014&i=20130316kwishtf&i=201403223kCqB3Ez&d=2625&sj=11&tl=%E3%83%97%E3%83%AA%E3%82%BA%E3%83%B3"),
            Some(Kind::Embed("201403223kCqB3Ez".into(), Some("プリズン".into())))
        );
        assert_eq!(kind("https://live.fc2.com/57892267/"), Some(Kind::Live("57892267".into())));
        assert!(kind("https://video.fc2.com/").is_none());
    }

    #[test]
    fn ws_frame() {
        let f = ws::frame(1, b"hi");
        assert_eq!(f[0], 0x81);
        assert_eq!(f[1], 0x82);
        let key = &f[2..6];
        assert_eq!([f[6] ^ key[0], f[7] ^ key[1]], *b"hi");
        assert_eq!(ws::base64(b"any carnal pleas"), "YW55IGNhcm5hbCBwbGVhcw==");
        assert_eq!(ws::base64(b"ab"), "YWI=");
        let big = ws::frame(1, &[0u8; 300]);
        assert_eq!(big[1], 0x80 | 126);
        assert_eq!(u16::from_be_bytes([big[2], big[3]]), 300);
    }
}
