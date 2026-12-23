//! The probe's HTTP/1.1 connection carries the first part of a split download, as aria2c's first request is its
//! first part: one handshake fewer.
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const TOTAL: usize = 16 * 1024 * 1024;

/// Every request as (connection number, Range header).
type Log = Arc<std::sync::Mutex<Vec<(usize, String)>>>;

/// A keep-alive server: every connection answers requests until the client closes it.
async fn answer(mut sock: TcpStream, conn: usize, log: Log) -> std::io::Result<()> {
    let body = vec![7u8; 64 * 1024];
    loop {
        let mut head = Vec::new();
        let mut b = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            if sock.read(&mut b).await? == 0 {
                return Ok(());
            }
            head.push(b[0]);
        }
        let text = String::from_utf8_lossy(&head).into_owned();
        let range = text
            .lines()
            .find(|l| l.to_ascii_lowercase().starts_with("range:"))
            .and_then(|l| l.split_once(':').map(|x| x.1.trim().to_string()))
            .unwrap_or_default();
        log.lock().unwrap().push((conn, range.clone()));
        let (start, end) = range
            .strip_prefix("bytes=")
            .and_then(|r| r.split_once('-'))
            .and_then(|(a, b)| Some((a.parse::<usize>().ok()?, if b.is_empty() { TOTAL - 1 } else { b.parse::<usize>().ok()?.min(TOTAL - 1) })))
            .unwrap_or((0, TOTAL - 1));
        let len = end - start + 1;
        let status = if range.is_empty() { "200 OK".to_string() } else { format!("206 Partial Content\r\nContent-Range: bytes {start}-{end}/{TOTAL}") };
        let hdr = format!("HTTP/1.1 {status}\r\nContent-Length: {len}\r\nAccept-Ranges: bytes\r\nETag: \"v1\"\r\nConnection: keep-alive\r\n\r\n");
        sock.write_all(hdr.as_bytes()).await?;
        let mut left = len;
        while left > 0 {
            let n = left.min(body.len());
            sock.write_all(&body[..n]).await?;
            left -= n;
        }
    }
}

async fn serve() -> (u16, Log) {
    let log: Log = Default::default();
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (l, count) = (log.clone(), Arc::new(AtomicUsize::new(0)));
    tokio::spawn(async move {
        loop {
            let Ok((sock, _)) = listener.accept().await else { return };
            let (l, n) = (l.clone(), count.fetch_add(1, SeqCst));
            tokio::spawn(async move {
                let _ = answer(sock, n, l).await;
            });
        }
    });
    (port, log)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_probes_connection_carries_the_first_part() {
    let (port, log) = serve().await;
    let dir = std::env::temp_dir().join(format!("maglev-dl-probe-reuse-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let d = Downloads::build(tokio::runtime::Handle::current(), None, &dir, &dir, None, Vec::new());
    let id = d.add(&format!("http://127.0.0.1:{port}/a.bin"), r#"{"segments":4}"#).unwrap().id;
    let t0 = Instant::now();
    while d.state_of(&id) != Some(State::Finished) {
        assert!(t0.elapsed() < Duration::from_secs(30), "timed out in {:?}", d.state_of(&id));
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(std::fs::metadata(dir.join("a.bin")).unwrap().len(), TOTAL as u64);
    let log = log.lock().unwrap().clone();
    let probe = log.iter().find(|(_, r)| r == "bytes=0-0").map(|(c, _)| *c).expect("a probe");
    let first = log.iter().find(|(_, r)| r.starts_with("bytes=0-") && r != "bytes=0-0").map(|(c, _)| *c).expect("a first part");
    assert_eq!(first, probe, "{log:?}");
    d.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}
