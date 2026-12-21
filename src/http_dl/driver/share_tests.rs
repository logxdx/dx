//! Share links in the transfer: a file address that runs out is read again from the share link, a second refusal
//! straight after a read ends on an error, a long download outlives several expiries, a restored download reads the
//! share link before its first byte, and the password typed for the link never reaches the file's server.
//!
//! The Drive id of each test is served from 127.0.0.1 (`share_link::test_first`): every read of the share link gets
//! a new address `/file?gen=N`, as a host's signed address would.
use super::*;
use crate::http_dl::share_link::test_first;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const LEN: usize = 3000;

/// How the file addresses answer a request for bytes (the read and the `bytes=0-0` probe always succeed).
#[derive(Clone, Copy)]
enum Kind {
    /// The first address refuses (403); every later one serves the file.
    RefuseFirst,
    /// Every address refuses (403).
    RefuseAll,
    /// Each address sends this many bytes once and then answers 404, like a signature that ran out.
    OneUseEach(usize),
    /// No ETag or date (a bare record, as Drive's large files are). The first address serves what it is asked for until
    /// it has been asked to resume (an open range from past byte 0), and then refuses (403): its signature ran out just
    /// before the final look. Every later address serves any range.
    BareExpiresAtEnd,
    /// The first address sends this many bytes once and then answers any request with a web page (200, `text/html`),
    /// as an expired share address does; later addresses serve the file.
    PageOnResumeFirst(usize),
    /// Every address sends this many bytes from the start, and answers any resume with a web page (200).
    PageOnResumeAll(usize),
    /// A part request (a closed range) that starts at this offset answers 404 on every address; anything else is served.
    PartGone(usize),
    /// Each address serves this many part requests (closed ranges, each after a short pause so the part that is
    /// served has written its bytes) and then answers 404, as a signed address that runs out does.
    PartsExpire(u32),
    /// Like `PageOnResumeAll`, but the page comes as a 206 with a `Content-Range`.
    PartialPageOnResumeAll(usize),
}

struct Host {
    kind: Kind,
    /// The file's length.
    len: usize,
    /// One line per request: `<gen> <range or ->`.
    log: std::sync::Mutex<Vec<String>>,
    gens: std::sync::Mutex<HashSet<u32>>,
    uses: std::sync::Mutex<HashMap<u32, u32>>,
    auth_seen: AtomicBool,
}

fn body() -> Vec<u8> {
    body_of(LEN)
}

fn body_of(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i % 251) as u8).collect()
}

async fn answer(mut sock: TcpStream, host: Arc<Host>) -> std::io::Result<()> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 2048];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = sock.read(&mut tmp).await?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    let text = String::from_utf8_lossy(&buf).into_owned();
    let header = |name: &str| {
        text.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim().eq_ignore_ascii_case(name).then(|| v.trim().to_string())
        })
    };
    if header("authorization").is_some() {
        host.auth_seen.store(true, SeqCst);
    }
    let path = text.split_whitespace().nth(1).unwrap_or("").to_string();
    let gen: u32 = path.split("gen=").nth(1).and_then(|g| g.parse().ok()).unwrap_or(0);
    let range = header("range");
    host.log.lock().unwrap().push(format!("{gen} {}", range.as_deref().unwrap_or("-")));
    let first = host.gens.lock().unwrap().insert(gen);
    let bare = matches!(host.kind, Kind::BareExpiresAtEnd);
    let common = if bare {
        "Content-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=\"a.bin\"\r\nAccept-Ranges: bytes\r\nConnection: close"
    } else {
        "Content-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=\"a.bin\"\r\nAccept-Ranges: bytes\r\nETag: \"v1\"\r\nConnection: close"
    };
    let len = host.len;
    let data = body_of(len);
    if range.as_deref() == Some("bytes=0-0") {
        let head = format!("HTTP/1.1 206 Partial Content\r\nContent-Length: 1\r\nContent-Range: bytes 0-0/{len}\r\n{common}\r\n\r\n");
        sock.write_all(head.as_bytes()).await?;
        sock.write_all(&data[..1]).await?;
        return sock.shutdown().await;
    }
    if first {
        // The read of the share link: the host answers with the file, which the read drops unread.
        let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {len}\r\n{common}\r\n\r\n");
        sock.write_all(head.as_bytes()).await?;
        let _ = sock.write_all(&data).await;
        return sock.shutdown().await;
    }
    // Asked before this request: an open range from past byte 0 on the first address (the transfer's resume).
    let resumed_on_first = {
        let log = host.log.lock().unwrap();
        log[..log.len() - 1].iter().any(|l| l.starts_with("1 bytes=") && l.ends_with('-') && !l.starts_with("1 bytes=0-"))
    };
    let n = {
        let mut u = host.uses.lock().unwrap();
        let n = u.entry(gen).or_insert(0);
        *n += 1;
        *n
    };
    let start = range
        .as_deref()
        .and_then(|r| r.strip_prefix("bytes="))
        .and_then(|r| r.split('-').next())
        .and_then(|n| n.parse::<usize>().ok())
        .unwrap_or(0);
    let end = range.as_deref().and_then(|r| r.rsplit('-').next()).and_then(|n| n.parse::<usize>().ok());
    let (refuse, cut) = match host.kind {
        Kind::RefuseFirst => (gen == 1, len),
        Kind::RefuseAll => (true, len),
        Kind::OneUseEach(chunk) => (n > 1, chunk),
        Kind::BareExpiresAtEnd => (gen == 1 && resumed_on_first, len),
        Kind::PartGone(at) => (end.is_some() && start == at, len),
        Kind::PartsExpire(k) => (end.is_some() && n > k, len),
        Kind::PageOnResumeFirst(chunk) | Kind::PageOnResumeAll(chunk) | Kind::PartialPageOnResumeAll(chunk) => (false, chunk),
    };
    let page = match host.kind {
        Kind::PageOnResumeFirst(_) => gen == 1 && n > 1,
        Kind::PageOnResumeAll(_) | Kind::PartialPageOnResumeAll(_) => start > 0,
        _ => false,
    };
    if page {
        let html = "<html><title>Sign in</title></html>";
        let (status, range) = match host.kind {
            Kind::PartialPageOnResumeAll(_) => ("206 Partial Content", format!("Content-Range: bytes {start}-{}/{len}\r\n", start + html.len() - 1)),
            _ => ("200 OK", String::new()),
        };
        let head = format!("HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\n{range}Content-Length: {}\r\nConnection: close\r\n\r\n", html.len());
        sock.write_all(head.as_bytes()).await?;
        sock.write_all(html.as_bytes()).await?;
        return sock.shutdown().await;
    }
    if refuse {
        if matches!(host.kind, Kind::PartsExpire(_)) {
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        let status = if matches!(host.kind, Kind::OneUseEach(_) | Kind::PartGone(_) | Kind::PartsExpire(_)) { "404 Not Found" } else { "403 Forbidden" };
        sock.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await?;
        return sock.shutdown().await;
    }
    // A closed range is answered exactly (the final look of a bare download asks for slices, and each part asks for
    // its own range).
    if let Some(end) = end {
        let end = end.min(len - 1);
        let head = format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{end}/{len}\r\n{common}\r\n\r\n",
            end + 1 - start
        );
        sock.write_all(head.as_bytes()).await?;
        sock.write_all(&data[start..=end]).await?;
        sock.flush().await?;
        return sock.shutdown().await;
    }
    let head = if start == 0 {
        format!("HTTP/1.1 200 OK\r\nContent-Length: {len}\r\n{common}\r\n\r\n")
    } else {
        format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{}/{len}\r\n{common}\r\n\r\n",
            len - start,
            len - 1
        )
    };
    sock.write_all(head.as_bytes()).await?;
    sock.write_all(&data[start..(start + cut).min(len)]).await?;
    sock.flush().await?;
    sock.shutdown().await
}

/// Serves Drive id `id` from 127.0.0.1.
async fn serve(id: &str, kind: Kind) -> Arc<Host> {
    serve_len(id, kind, LEN).await
}

/// `serve` with a file of `len` bytes.
async fn serve_len(id: &str, kind: Kind, len: usize) -> Arc<Host> {
    let host = Arc::new(Host {
        kind,
        len,
        log: std::sync::Mutex::new(Vec::new()),
        gens: std::sync::Mutex::new(HashSet::new()),
        uses: std::sync::Mutex::new(HashMap::new()),
        auth_seen: AtomicBool::new(false),
    });
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    test_first::serve(id, &format!("http://127.0.0.1:{port}/file"));
    let h = host.clone();
    tokio::spawn(async move {
        loop {
            let Ok((sock, _)) = listener.accept().await else { return };
            let h = h.clone();
            tokio::spawn(async move {
                let _ = answer(sock, h).await;
            });
        }
    });
    host
}

fn tmpdir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("maglev-dl-share-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn build(dir: &Path) -> Arc<Downloads> {
    Downloads::build(tokio::runtime::Handle::current(), None, dir, dir, None, Vec::new())
}

async fn wait_until(d: &Arc<Downloads>, states: &[&str]) -> Value {
    let t0 = Instant::now();
    loop {
        let cur = d.snapshots().first().cloned().unwrap_or(Value::Null);
        if states.iter().any(|s| cur["state"] == *s) {
            return cur;
        }
        assert!(t0.elapsed() < Duration::from_secs(40), "timed out in {}: {cur}", cur["state"]);
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn link(id: &str) -> String {
    format!("https://drive.google.com/file/d/{id}/view?usp=sharing")
}

/// The reads of the share link so far (each read is the first request on its address).
fn reads(h: &Host) -> usize {
    h.gens.lock().unwrap().len()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_file_address_is_read_again_and_the_download_finishes() {
    let id = "shareRefuseFirst01";
    let (dir, host) = (tmpdir("refuse-first"), serve(id, Kind::RefuseFirst).await);
    let d = build(&dir);
    d.add(&link(id), r#"{"segments":1}"#).unwrap();
    wait_until(&d, &["finished"]).await;
    assert_eq!(std::fs::read(dir.join("a.bin")).unwrap(), body());
    // The probe's read, then one more after the 403.
    assert_eq!(reads(&host), 2, "{:?}", host.log.lock().unwrap());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refusal_right_after_a_fresh_read_ends_on_an_error() {
    let id = "shareRefuseAll0001";
    let (dir, host) = (tmpdir("refuse-all"), serve(id, Kind::RefuseAll).await);
    let d = build(&dir);
    d.add(&link(id), r#"{"segments":1}"#).unwrap();
    let snap = wait_until(&d, &["error", "needs_link"]).await;
    assert!(snap["error"]["code"].is_string(), "{snap}");
    assert!(!dir.join("a.bin").exists());
    // Every request for bytes went to an address read just before it: none was asked twice.
    let uses = host.uses.lock().unwrap();
    assert!(uses.values().all(|n| *n == 1), "{uses:?}");
    assert!(uses.len() >= 2, "{uses:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_long_download_outlives_an_address_that_runs_out_again_and_again() {
    let id = "shareOneUseEach001";
    // Each address gives 700 bytes and then answers 404: five addresses for the whole file.
    let (dir, host) = (tmpdir("one-use"), serve(id, Kind::OneUseEach(700)).await);
    let d = build(&dir);
    d.add(&link(id), r#"{"segments":1}"#).unwrap();
    wait_until(&d, &["finished"]).await;
    assert_eq!(std::fs::read(dir.join("a.bin")).unwrap(), body());
    assert!(reads(&host) >= 5, "{:?}", host.log.lock().unwrap());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restored_share_download_reads_the_share_link_before_its_first_byte() {
    let id = "shareRestored00001";
    let (dir, host) = (tmpdir("restored"), serve(id, Kind::RefuseFirst).await);
    let d = build(&dir);
    // As after Android closed Maglev: the record holds the share link, and no address is in memory.
    let rec = DlRecord {
        id: "dl_s".into(),
        url: link(id),
        name: "a.bin".into(),
        folder: dir.to_string_lossy().into_owned(),
        state: State::Paused(PauseReason::User),
        paused_tag: Some("user".into()),
        size: Some(LEN as u64),
        validator: Some("\"v1\"".into()),
        resumable: true,
        ..DlRecord::default()
    };
    {
        let mut inner = d.inner.lock();
        inner.live.insert("dl_s".into(), Live::default());
        inner.records.insert("dl_s".into(), rec);
    }
    d.resume("dl_s").unwrap();
    wait_until(&d, &["finished"]).await;
    assert_eq!(std::fs::read(dir.join("a.bin")).unwrap(), body());
    let log = host.log.lock().unwrap();
    // The very first request is a read of the share link (the first on address 1), not a request for bytes.
    assert_eq!(log.first().map(String::as_str), Some("1 -"), "{log:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_password_typed_for_a_share_link_never_reaches_the_file_server() {
    let id = "sharePassword00001";
    let (dir, host) = (tmpdir("password"), serve(id, Kind::RefuseFirst).await);
    let d = build(&dir);
    d.add(&format!("https://me:secret@drive.google.com/file/d/{id}/view"), r#"{"segments":1}"#).unwrap();
    wait_until(&d, &["finished"]).await;
    assert_eq!(std::fs::read(dir.join("a.bin")).unwrap(), body());
    assert!(!host.auth_seen.load(SeqCst), "{:?}", host.log.lock().unwrap());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bare_share_download_whose_address_ran_out_at_the_end_reads_the_link_again_and_finishes() {
    let id = "shareBareAtEnd0001";
    let (dir, host) = (tmpdir("bare-end"), serve(id, Kind::BareExpiresAtEnd).await);
    let d = build(&dir);
    // A record with no ETag or date that resumes with a plain Range, holding the first half of the file: the bytes are
    // stitched from two answers, so the finished file is looked at again.
    use crate::http_dl::sidecar::{sidecar_path, Sidecar};
    const HALF: usize = LEN / 2;
    std::fs::write(part_path(&dir, "a.bin"), &body()[..HALF]).unwrap();
    let mut sc = Sidecar::new(&link(id), "a.bin", Some(LEN as u64), None);
    sc.set_single_pos(HALF as u64);
    sc.save(&sidecar_path(&dir, "a.bin")).unwrap();
    let rec = DlRecord {
        id: "dl_b".into(),
        url: link(id),
        name: "a.bin".into(),
        folder: dir.to_string_lossy().into_owned(),
        state: State::Paused(PauseReason::User),
        paused_tag: Some("user".into()),
        size: Some(LEN as u64),
        held: HALF as u64,
        validator: None,
        resumable: true,
        ..DlRecord::default()
    };
    {
        let mut inner = d.inner.lock();
        inner.live.insert("dl_b".into(), Live::default());
        inner.records.insert("dl_b".into(), rec);
    }
    d.resume("dl_b").unwrap();
    // The rest came from address 1, which then refuses the final look: never "changed while downloading".
    let snap = wait_until(&d, &["finished", "error"]).await;
    assert_eq!(snap["state"], "finished", "{snap} {:?}", host.log.lock().unwrap());
    assert_eq!(std::fs::read(dir.join("a.bin")).unwrap(), body());
    // The transfer's read, then one more after the refused final look, which asked address 1 for a slice.
    assert_eq!(reads(&host), 2, "{:?}", host.log.lock().unwrap());
    let log = host.log.lock().unwrap();
    assert!(log.iter().any(|l| l.starts_with("1 bytes=")) && log.iter().any(|l| l.starts_with("2 bytes=")), "{log:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_page_sent_to_a_resume_reads_the_share_link_again_and_keeps_the_bytes_held() {
    let id = "sharePageResume001";
    let (dir, host) = (tmpdir("page-resume"), serve(id, Kind::PageOnResumeFirst(1200)).await);
    let d = build(&dir);
    d.add(&link(id), r#"{"segments":1}"#).unwrap();
    let snap = wait_until(&d, &["finished", "error"]).await;
    assert_eq!(snap["state"], "finished", "{snap} {:?}", host.log.lock().unwrap());
    assert_eq!(std::fs::read(dir.join("a.bin")).unwrap(), body());
    let log = host.log.lock().unwrap();
    // The new address was asked to go on from the bytes held, never for the whole file again.
    assert!(log.iter().any(|l| l.starts_with("2 bytes=") && !l.starts_with("2 bytes=0-")), "{log:?}");
    assert_eq!(log.iter().filter(|l| l.as_str() == "2 -").count(), 1, "only the read asks address 2 without a range: {log:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_page_again_right_after_a_fresh_read_ends_on_an_error_and_never_empties_the_part_file() {
    let id = "sharePageAgain0001";
    let (dir, host) = (tmpdir("page-again"), serve(id, Kind::PageOnResumeAll(1200)).await);
    let d = build(&dir);
    d.add(&link(id), r#"{"segments":1}"#).unwrap();
    let snap = wait_until(&d, &["error", "finished"]).await;
    assert_eq!(snap["error"]["code"], "SHARE_CHANGED", "{snap} {:?}", host.log.lock().unwrap());
    let rid = snap["id"].as_str().unwrap().to_string();
    let held = d.inner.lock().records.get(&rid).map(|r| r.held).unwrap_or(0);
    assert!(held >= 1200, "held {held}: {snap}");
    // No request after the first one started the file over.
    let log = host.log.lock().unwrap();
    assert!(!log.iter().any(|l| l.starts_with("2 bytes=0-") || l.starts_with("3 ")), "{log:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_part_refused_for_good_falls_back_to_one_connection_after_a_few_reads() {
    let id = "sharePartGone0001";
    // 8 MiB in two parts; the second part's range answers 404 on every address, an open range is always served.
    let len = 8 * 1024 * 1024;
    let (dir, host) = (tmpdir("part-gone"), serve_len(id, Kind::PartGone(len / 2), len).await);
    let d = build(&dir);
    d.add(&link(id), r#"{"segments":2}"#).unwrap();
    let snap = wait_until(&d, &["finished", "error"]).await;
    assert_eq!(snap["state"], "finished", "{snap}");
    assert_eq!(std::fs::read(dir.join("a.bin")).unwrap(), body_of(len));
    // The probe's read, then at most `MAX_PART_READS` reads for the refused part.
    assert!(reads(&host) <= 1 + super::transfer::MAX_PART_READS as usize, "{} reads", reads(&host));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_expiries_on_a_working_address_never_drop_the_split() {
    let id = "sharePartsExpire01";
    // 8 MiB in eight parts; each address serves one part and then runs out, so the share link is read again and
    // again: more reads than the cap that judges a part refused for good, because bytes moved after every one.
    let len = 8 * 1024 * 1024;
    let (dir, host) = (tmpdir("parts-expire"), serve_len(id, Kind::PartsExpire(1), len).await);
    let d = build(&dir);
    d.add(&link(id), r#"{"segments":8}"#).unwrap();
    let snap = wait_until(&d, &["finished", "error"]).await;
    assert_eq!(snap["state"], "finished", "{snap} {:?}", host.log.lock().unwrap());
    assert_eq!(std::fs::read(dir.join("a.bin")).unwrap(), body_of(len));
    assert!(reads(&host) > 1 + super::transfer::MAX_PART_READS as usize, "{} reads", reads(&host));
    assert!(d.inner.lock().records.values().all(|r| !r.split_off), "the split was dropped");
    // No request went out for an open range or the whole file again: that is one connection from the prefix.
    let log = host.log.lock().unwrap();
    assert!(!log.iter().any(|l| l.ends_with('-') && !l.ends_with(" -")), "{log:?}");
    for gen in 1..=reads(&host) {
        let whole = log.iter().filter(|l| l.as_str() == format!("{gen} -")).count();
        assert!(whole <= 1, "address {gen} asked for the whole file: {log:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_page_sent_as_a_206_after_a_fresh_read_keeps_the_part_file() {
    let id = "sharePage206Again01";
    let (dir, host) = (tmpdir("page-206"), serve(id, Kind::PartialPageOnResumeAll(1200)).await);
    let d = build(&dir);
    d.add(&link(id), r#"{"segments":1}"#).unwrap();
    let snap = wait_until(&d, &["error", "finished"]).await;
    assert_eq!(snap["error"]["code"], "SHARE_CHANGED", "{snap} {:?}", host.log.lock().unwrap());
    let rid = snap["id"].as_str().unwrap().to_string();
    let held = d.inner.lock().records.get(&rid).map(|r| r.held).unwrap_or(0);
    assert!(held >= 1200, "held {held}: {snap}");
    // The bytes held are still on disk.
    let on_disk: u64 = std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()?.metadata().ok()).map(|m| m.len()).sum();
    assert!(on_disk >= 1200, "{on_disk} bytes on disk");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_file_addresss_cookie_is_not_overridden_by_a_browser_cookie_for_its_host() {
    let h = LinkHeaders {
        cookie: Some("link=1".into()),
        host_cookies: vec![("example.test".into(), "session=stale".into()), ("other.test".into(), "o=1".into())],
        ..LinkHeaders::default()
    };
    let d = Resolved { url: "https://files.example.test/f?sig=1".into(), cookie: Some("session=fresh; theme=dark".into()) };
    let direct = h.for_direct(&d);
    assert_eq!(direct.cookie_for_url(&d.url), Some("session=fresh; theme=dark"));
    // An unrelated host's entry stays for a redirect that lands there.
    assert_eq!(direct.cookie_for_url("https://other.test/x"), Some("o=1"));
}
