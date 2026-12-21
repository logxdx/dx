//! A link with no ETag or date vouches for its bytes only through slices of itself. These tests use a file big
//! enough for the slices to be spread out, and a server that changes one spot of it on demand: a change in the
//! middle is caught when the download resumes, a change after the last resume is caught when it finishes, and
//! a split layout survives a link with no ETag.
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const NONE: usize = usize::MAX;

/// The server's file: `total` bytes of a pattern, 100 of them flipped from `change_at` on. When a request asks
/// for a range that starts at `flip_on_start`, the change is switched on for the requests after it.
struct Server {
    total: usize,
    change_at: AtomicUsize,
    flip_on_start: AtomicUsize,
    flip_to: usize,
    /// The next request with no Range stops after this many bytes (a dropped connection), then this is `NONE` again.
    cut: AtomicUsize,
    /// Once the request at `flip_on_start` came, this many slices (closed ranges) are answered with `refuse`.
    armed: std::sync::atomic::AtomicBool,
    refuse: AtomicUsize,
    refusals: AtomicUsize,
    /// The next resume (an open range past byte 0) gets the whole file as a 200 with no length: a node that ignores Range.
    whole_once: std::sync::atomic::AtomicBool,
    asked: std::sync::Mutex<Vec<String>>,
}

fn byte(pos: usize) -> u8 {
    ((pos * 31 + pos / 251) % 253) as u8
}

fn content(from: usize, to: usize, change_at: usize) -> Vec<u8> {
    (from..to).map(|p| if p >= change_at && p < change_at + 100 { !byte(p) } else { byte(p) }).collect()
}

async fn answer(mut sock: TcpStream, srv: Arc<Server>) -> std::io::Result<()> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 2048];
    loop {
        let n = sock.read(&mut chunk).await?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    let text = String::from_utf8_lossy(&buf).into_owned();
    let range = text
        .lines()
        .find(|l| l.to_ascii_lowercase().starts_with("range:"))
        .and_then(|l| l.split_once(':').map(|x| x.1.trim().to_string()));
    let total = srv.total;
    let asked = range.as_deref().and_then(|r| r.strip_prefix("bytes=")).and_then(|r| {
        let (a, b) = r.split_once('-')?;
        let start: usize = a.parse().ok()?;
        let end: usize = if b.is_empty() { total - 1 } else { b.parse::<usize>().ok()?.min(total - 1) };
        Some((start, end))
    });
    if let Some(r) = &range {
        srv.asked.lock().unwrap().push(r.clone());
    }
    // This answer is made from the file as it is now; the change shows from the next request on.
    let change_at = srv.change_at.load(SeqCst);
    if let Some((a, _)) = asked {
        if a == srv.flip_on_start.load(SeqCst) {
            srv.change_at.store(srv.flip_to, SeqCst);
            srv.armed.store(true, SeqCst);
        }
    }
    let open = range.as_deref().is_some_and(|r| r.ends_with('-'));
    if range.is_some() && !open && srv.armed.load(SeqCst) && srv.refusals.load(SeqCst) > 0 {
        srv.refusals.fetch_sub(1, SeqCst);
        let s = srv.refuse.load(SeqCst);
        sock.write_all(format!("HTTP/1.1 {s} No\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await?;
        return sock.shutdown().await;
    }
    let whole = open && matches!(asked, Some((a, _)) if a > 0) && srv.whole_once.swap(false, SeqCst);
    let (head, from, to) = match asked {
        _ if whole => (
            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n".to_string(),
            0,
            total,
        ),
        Some((a, b)) if a <= b => (
            format!("HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {a}-{b}/{total}\r\nContent-Type: application/octet-stream\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n", b - a + 1),
            a,
            b + 1,
        ),
        _ => (
            format!("HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n"),
            0,
            total,
        ),
    };
    sock.write_all(head.as_bytes()).await?;
    let to = match srv.cut.load(SeqCst) {
        c if asked.is_none() && c != NONE => srv.cut.swap(NONE, SeqCst).min(to),
        _ => to,
    };
    let mut at = from;
    while at < to {
        let next = (at + 64 * 1024).min(to);
        if sock.write_all(&content(at, next, change_at)).await.is_err() {
            break;
        }
        at = next;
    }
    sock.shutdown().await
}

async fn serve(total: usize, flip_on_start: usize, flip_to: usize) -> (u16, Arc<Server>) {
    let srv = Arc::new(Server {
        total,
        change_at: AtomicUsize::new(NONE),
        flip_on_start: AtomicUsize::new(flip_on_start),
        flip_to,
        cut: AtomicUsize::new(NONE),
        armed: Default::default(),
        refuse: AtomicUsize::new(0),
        refusals: AtomicUsize::new(0),
        whole_once: Default::default(),
        asked: std::sync::Mutex::new(Vec::new()),
    });
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let s = srv.clone();
    tokio::spawn(async move {
        loop {
            let Ok((sock, _)) = listener.accept().await else { return };
            let s = s.clone();
            tokio::spawn(async move {
                let _ = answer(sock, s).await;
            });
        }
    });
    (port, srv)
}

fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("maglev-dl-spread-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn build(dir: &Path) -> Arc<Downloads> {
    Downloads::build(tokio::runtime::Handle::current(), None, dir, dir, None, Vec::new())
}

fn rec(d: &Arc<Downloads>) -> DlRecord {
    d.inner.lock().records.get("dl_a").cloned().unwrap()
}

async fn wait_for(d: &Arc<Downloads>, want: State) -> DlRecord {
    let t0 = Instant::now();
    loop {
        let r = rec(d);
        if r.state == want {
            return r;
        }
        assert!(t0.elapsed() < Duration::from_secs(30), "timed out in {:?}", r.state);
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// A paused download of the first `layout` ranges of a `total` byte file, written as the real file reads,
/// under an ETag the server below does not send (a mirror on another host).
fn put(d: &Arc<Downloads>, dir: &Path, total: usize, layout: &[Segment], segments: u32) {
    let f = File::create(part_path(dir, "a.bin")).unwrap();
    f.set_len(total as u64).unwrap();
    for s in layout {
        let hi = (s.pos.min(s.end + 1)) as usize;
        if hi > s.start as usize {
            write_all_at(&f, &content(s.start as usize, hi, NONE), s.start).unwrap();
        }
    }
    let mut sc = Sidecar::new("http://127.0.0.1/old.bin", "a.bin", Some(total as u64), Some("\"old\"".into()));
    sc.segments = layout.to_vec();
    sc.save(&sidecar_path(dir, "a.bin")).unwrap();
    let rec = DlRecord {
        id: "dl_a".into(),
        url: "http://127.0.0.1:9/old.bin".into(),
        name: "a.bin".into(),
        folder: dir.to_string_lossy().into_owned(),
        state: State::Paused(PauseReason::User),
        paused_tag: Some("user".to_string()),
        size: Some(total as u64),
        validator: Some("\"old\"".into()),
        resumable: true,
        parts_ok: true,
        segments,
        held: crate::http_dl::sidecar::held_of(layout),
        ..DlRecord::default()
    };
    let mut inner = d.inner.lock();
    inner.live.insert("dl_a".into(), Live::default());
    inner.records.insert("dl_a".into(), rec);
}

fn one(total: usize, pos: u64) -> Vec<Segment> {
    vec![Segment { start: 0, end: total as u64 - 1, pos }]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_in_the_middle_of_the_held_bytes_is_caught_when_the_download_resumes() {
    let total = 1_000_000;
    let (dir, (port, srv)) = (tmp("middle"), serve(total, NONE, NONE).await);
    let d = build(&dir);
    put(&d, &dir, total, &one(total, 500_000), 1);
    d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/bare.bin"), "").await.unwrap();
    let r = rec(&d);
    assert_eq!(r.validator, None);
    assert_eq!(r.held, 500_000);
    // The file changes in the middle of what is held, far from the last 64 KiB the old check read.
    srv.change_at.store(270_000, SeqCst);
    d.resume("dl_a").unwrap();
    let r = wait_for(&d, State::Error(DlError::FileChanged)).await;
    assert_eq!(r.held, 500_000);
    let part = std::fs::read(part_path(&dir, "a.bin")).unwrap();
    assert_eq!(&part[..500_000], &content(0, 500_000, NONE)[..], "the held bytes are untouched");
    assert!(
        !srv.asked.lock().unwrap().contains(&"bytes=500000-".to_string()),
        "nothing of the changed file was asked for"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_after_the_last_resume_is_caught_when_the_download_finishes() {
    let total = 1_000_000;
    // The change switches on when the continuing request arrives, so the resume check saw the old file.
    let (dir, (port, srv)) = (tmp("finish"), serve(total, 500_000, 233_700).await);
    let d = build(&dir);
    put(&d, &dir, total, &one(total, 500_000), 1);
    d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/bare.bin"), "").await.unwrap();
    d.resume("dl_a").unwrap();
    let r = wait_for(&d, State::Error(DlError::ChangedWhileDownloading)).await;
    assert_eq!(r.error.as_ref().map(|e| e.code.as_str()), Some("CHANGED_WHILE_DOWNLOADING"));
    assert!(!final_path(&dir, "a.bin").exists(), "a file that changed meanwhile is never reported as done");
    assert!(part_path(&dir, "a.bin").exists(), "the file is kept until the user downloads again");
    assert!(srv.asked.lock().unwrap().contains(&"bytes=500000-".to_string()));
    // Download again starts from zero.
    d.retry("dl_a").unwrap();
    assert_eq!(rec(&d).held, 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unchanged_link_with_no_etag_still_finishes() {
    let total = 1_000_000;
    let (dir, (port, _srv)) = (tmp("same"), serve(total, NONE, NONE).await);
    let d = build(&dir);
    put(&d, &dir, total, &one(total, 500_000), 1);
    d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/bare.bin"), "").await.unwrap();
    d.resume("dl_a").unwrap();
    wait_for(&d, State::Finished).await;
    assert_eq!(std::fs::read(final_path(&dir, "a.bin")).unwrap(), content(0, total, NONE));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_split_download_keeps_every_complete_segment_on_a_link_with_no_etag() {
    let total = 9 * 1024 * 1024;
    let (dir, (port, _srv)) = (tmp("split"), serve(total, NONE, NONE).await);
    let d = build(&dir);
    let q = total as u64 / 4;
    // Four parts: the first complete, the second half done, the third untouched, the fourth a quarter done.
    let layout = vec![
        Segment { start: 0, end: q - 1, pos: q },
        Segment { start: q, end: 2 * q - 1, pos: q + q / 2 },
        Segment { start: 2 * q, end: 3 * q - 1, pos: 2 * q },
        Segment { start: 3 * q, end: total as u64 - 1, pos: 3 * q + q / 4 },
    ];
    put(&d, &dir, total, &layout, 4);
    d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/bare.bin"), "").await.unwrap();
    let r = rec(&d);
    assert_eq!(r.validator, None);
    let sc = Sidecar::load(&sidecar_path(&dir, "a.bin")).unwrap();
    assert_eq!(sc.segments, layout, "the saved record holds every segment, not only the first run");
    // The parts run goes on from the same offsets: nothing that was complete is cut back to the prefix.
    match d.choose_parts("dl_a") {
        Parts::Split { segs, fresh } => {
            assert!(!fresh);
            assert_eq!(segs, layout);
        }
        Parts::Single => panic!("the split layout was thrown away"),
    }
    assert_eq!(Sidecar::load(&sidecar_path(&dir, "a.bin")).unwrap().segments, layout);
    // And it finishes the real file, every byte in place.
    d.resume("dl_a").unwrap();
    wait_for(&d, State::Finished).await;
    assert_eq!(std::fs::read(final_path(&dir, "a.bin")).unwrap(), content(0, total, NONE));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Waits until download `id` is in `want`.
async fn wait_id(d: &Arc<Downloads>, id: &str, want: State) -> DlRecord {
    let t0 = Instant::now();
    loop {
        let r = d.inner.lock().records.get(id).cloned().unwrap();
        if r.state == want {
            return r;
        }
        assert!(t0.elapsed() < Duration::from_secs(30), "timed out in {:?}", r.state);
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_download_from_a_server_with_no_etag_resumes_after_a_drop_and_is_looked_at_once_finished() {
    // The server answers the probe with a 206 and the total, and sends no ETag or date (issue #930).
    let total = 9 * 1024 * 1024;
    let (dir, (port, srv)) = (tmp("first-bare"), serve(total, NONE, NONE).await);
    srv.cut.store(3_000_000, SeqCst);
    let d = build(&dir);
    // Four connections asked for: with no If-Range a new download still uses one.
    let id = d.add(&format!("http://127.0.0.1:{port}/bare.bin"), r#"{"segments":4}"#).unwrap().id;
    let r = wait_id(&d, &id, State::Finished).await;
    assert_eq!(r.validator, None);
    assert!(r.resumable);
    assert_eq!(std::fs::read(final_path(&dir, &r.name)).unwrap(), content(0, total, NONE));
    let asked = srv.asked.lock().unwrap().clone();
    // It went on from the byte where the connection dropped, not from 0.
    let resumed = asked.iter().position(|a| a == "bytes=3000000-").unwrap_or_else(|| panic!("{asked:?}"));
    // One connection: no part of a split (a closed range longer than a 64 KiB slice) was ever asked for.
    let closed = |a: &String| a.strip_prefix("bytes=").and_then(|r| r.split_once('-')).and_then(|(s, e)| Some((s.parse::<u64>().ok()?, e.parse::<u64>().ok()?)));
    assert!(!asked.iter().filter_map(closed).any(|(s, e)| e - s + 1 > 64 * 1024), "split: {asked:?}");
    // The bytes came from two answers, so slices were read again once every byte was in.
    assert!(asked[resumed + 1..].iter().any(|a| closed(a).is_some()), "no final look: {asked:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_download_with_no_etag_sent_whole_by_one_answer_needs_no_final_look() {
    let total = 1_000_000;
    let (dir, (port, srv)) = (tmp("first-bare-whole"), serve(total, NONE, NONE).await);
    let d = build(&dir);
    let id = d.add(&format!("http://127.0.0.1:{port}/bare.bin"), r#"{"segments":1}"#).unwrap().id;
    let r = wait_id(&d, &id, State::Finished).await;
    assert!(r.resumable);
    assert_eq!(std::fs::read(final_path(&dir, &r.name)).unwrap(), content(0, total, NONE));
    // Only the probe asked for a range: one answer sent every byte, so there was nothing to stitch or look at.
    assert_eq!(*srv.asked.lock().unwrap(), vec!["bytes=0-0".to_string()]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A new download from a server with no ETag or date, cut at 3,000,000 bytes so it resumes once (its bytes come from
/// two answers and get the final look); the final look's slices are answered with `refuse`, `refusals` times.
async fn finish_with_a_refused_look(tag: &str, refuse: usize, refusals: usize) -> (PathBuf, Arc<Downloads>, String, Arc<Server>) {
    let total = 9 * 1024 * 1024;
    let (dir, (port, srv)) = (tmp(tag), serve(total, 3_000_000, NONE).await);
    srv.cut.store(3_000_000, SeqCst);
    srv.refuse.store(refuse, SeqCst);
    srv.refusals.store(refusals, SeqCst);
    let d = build(&dir);
    let id = d.add(&format!("http://127.0.0.1:{port}/bare.bin"), r#"{"segments":1}"#).unwrap().id;
    (dir, d, id, srv)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_final_look_waits_for_a_new_link_with_every_byte() {
    for (status, tag) in [(403, "end-403"), (404, "end-404")] {
        let (dir, d, id, _srv) = finish_with_a_refused_look(tag, status, usize::MAX).await;
        let r = wait_id(&d, &id, State::NeedsLink).await;
        assert_eq!(r.held, 9 * 1024 * 1024, "{status}: every byte is kept");
        assert_eq!(r.status, if status == 403 { Some(403) } else { None }, "{status}");
        assert!(!final_path(&dir, &r.name).exists(), "{status}: a file nothing vouched for is not reported done");
        assert_eq!(std::fs::read(part_path(&dir, &r.name)).unwrap(), content(0, 9 * 1024 * 1024, NONE), "{status}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_403_at_the_final_look_is_asked_again_and_the_file_finishes() {
    let (dir, d, id, srv) = finish_with_a_refused_look("end-403-once", 403, 1).await;
    let r = wait_id(&d, &id, State::Finished).await;
    assert_eq!(srv.refusals.load(SeqCst), 0, "the look met the refusal once");
    assert_eq!(std::fs::read(final_path(&dir, &r.name)).unwrap(), content(0, 9 * 1024 * 1024, NONE));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_403s_at_the_final_look_are_asked_again_and_the_file_finishes() {
    let (dir, d, id, srv) = finish_with_a_refused_look("end-403-twice", 403, 2).await;
    let r = wait_id(&d, &id, State::Finished).await;
    assert_eq!(srv.refusals.load(SeqCst), 0, "the look met both refusals");
    assert_eq!(std::fs::read(final_path(&dir, &r.name)).unwrap(), content(0, 9 * 1024 * 1024, NONE));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_third_403_at_the_final_look_waits_for_a_link_and_a_401_waits_at_once() {
    // Three refusals in a row end in the wait with the 403 kept, so the file was asked about three times.
    let (dir, d, id, srv) = finish_with_a_refused_look("end-403-third", 403, 3).await;
    let r = wait_id(&d, &id, State::NeedsLink).await;
    assert_eq!(r.status, Some(403));
    assert_eq!(srv.refusals.load(SeqCst), 0, "three refusals were met before the wait");
    assert_eq!(r.held, 9 * 1024 * 1024, "every byte is kept");
    let _ = std::fs::remove_dir_all(&dir);
    // A 401 does not get the retries: one refusal is the wait.
    let (dir, d, id, srv) = finish_with_a_refused_look("end-401", 401, usize::MAX).await;
    let r = wait_id(&d, &id, State::NeedsLink).await;
    assert_eq!(r.status, Some(401));
    assert_eq!(srv.refusals.load(SeqCst), usize::MAX - 1, "one refusal was enough");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_busy_host_at_the_final_look_is_asked_again_and_the_file_finishes() {
    let (dir, d, id, srv) = finish_with_a_refused_look("end-503", 503, 1).await;
    let r = wait_id(&d, &id, State::Finished).await;
    assert_eq!(srv.refusals.load(SeqCst), 0, "the look met the busy host once");
    assert_eq!(std::fs::read(final_path(&dir, &r.name)).unwrap(), content(0, 9 * 1024 * 1024, NONE));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_resume_sent_the_whole_file_by_a_node_that_ignores_range_starts_over_by_itself() {
    // One node answers ranges (the probe got a 206 and the total, no ETag or date), another sends the whole file
    // as a 200 with no length: the download starts over from byte 0 instead of waiting for a new link.
    let total = 9 * 1024 * 1024;
    let (dir, (port, srv)) = (tmp("mixed-nodes"), serve(total, NONE, NONE).await);
    srv.cut.store(3_000_000, SeqCst);
    srv.whole_once.store(true, SeqCst);
    let d = build(&dir);
    let id = d.add(&format!("http://127.0.0.1:{port}/bare.bin"), r#"{"segments":1}"#).unwrap().id;
    let r = wait_id(&d, &id, State::Finished).await;
    assert_eq!(std::fs::read(final_path(&dir, &r.name)).unwrap(), content(0, total, NONE));
    let asked = srv.asked.lock().unwrap().clone();
    let resumed = asked.iter().position(|a| a == "bytes=3000000-").unwrap_or_else(|| panic!("{asked:?}"));
    // The file came whole from byte 0 in one answer after that, so nothing was stitched or looked at again.
    assert!(asked[resumed + 1..].is_empty(), "{asked:?}");
    let _ = std::fs::remove_dir_all(&dir);
}
