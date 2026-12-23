//! A new link for a paused download: the same file keeps its bytes and stays paused, another file or a server
//! that can't continue changes nothing, Start over drops the old bytes, and `needs_link` is as it was.
use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const LEN: usize = 4000;

/// Every ranged request the server saw: (path, Range header). Tests filter by their own path.
static RANGES: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());

/// Paths that sent `If-Range` on a ranged request, so a test can see a plain `Range` was used.
static IF_RANGES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
/// What `/bare-bytes.bin` is filled with and how long `/bare-total.bin` is now: a test changes them to play a
/// server whose file changes after the link was accepted.
static BARE_FILL: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(7);
static BARE_LEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(LEN);

/// `/same.bin`: the stored file (ETag "v1"), resumable. `/other.bin`: another file (other size and ETag).
/// `/stuck.bin`: the stored file, but the server can't continue (no ranges). `/lm.bin`: a mirror that sends a
/// weak ETag and the stored Last-Modified. `/lm-other.bin`: the same size with another Last-Modified and other
/// bytes. `/mirror.bin`: another host's copy of the stored file (same bytes, another ETag); `/mirror-diff.bin`:
/// the same size and another ETag with other bytes; `/mirror-bare.bin`: the same bytes with no ETag or date;
/// `/mirror-stuck.bin`: another ETag and no ranges. `/split-mirror.bin` is `/mirror.bin` for the split test.
/// The stored bytes are all 7; a file of other bytes is all 9. Any other path is the stored file.
async fn answer(mut sock: TcpStream) -> std::io::Result<()> {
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
    let path = text.split_whitespace().nth(1).unwrap_or("/").to_string();
    // `/slow-…`: the stored file, answered late, so a test can act while a link to it is probed.
    if path.starts_with("/slow-") {
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
    }
    let range = text
        .lines()
        .find(|l| l.to_ascii_lowercase().starts_with("range:"))
        .map(|l| l.split_once(':').map(|x| x.1.trim().to_string()).unwrap_or_default());
    if let Some(r) = &range {
        RANGES.lock().unwrap().push((path.clone(), r.clone()));
        if text.lines().any(|l| l.to_ascii_lowercase().starts_with("if-range:")) {
            IF_RANGES.lock().unwrap().push(path.clone());
        }
    }
    let (len, tag, ranges, fill) = match path.as_str() {
        "/other.bin" => (LEN + 7, "ETag: \"v2\"", true, 7u8),
        "/stuck.bin" => (LEN, "ETag: \"v1\"", false, 7),
        "/lm.bin" => (LEN, "ETag: W/\"weak\"\r\nLast-Modified: Wed, 01 Jan 2025 00:00:00 GMT", true, 7),
        "/lm-other.bin" => (LEN, "ETag: W/\"weak\"\r\nLast-Modified: Thu, 02 Jan 2025 00:00:00 GMT", true, 9),
        "/mirror.bin" | "/split-mirror.bin" => (LEN, "ETag: \"m1\"", true, 7),
        "/mirror-diff.bin" => (LEN, "ETag: \"m2\"", true, 9),
        "/mirror-bare.bin" => (LEN, "", true, 7),
        "/bare-bytes.bin" => (LEN, "", true, BARE_FILL.load(std::sync::atomic::Ordering::SeqCst)),
        "/bare-total.bin" => (BARE_LEN.load(std::sync::atomic::Ordering::SeqCst), "", true, 7),
        "/mirror-stuck.bin" => (LEN, "ETag: \"m3\"", false, 7),
        _ => (LEN, "ETag: \"v1\"", true, 7),
    };
    let tag_line = if tag.is_empty() { String::new() } else { format!("{tag}\r\n") };
    // `bytes=S-E` or `bytes=S-`, as asked; a transfer from 0 sends no Range and gets the whole file.
    let asked = range.as_deref().and_then(|r| r.strip_prefix("bytes=")).and_then(|r| {
        let (a, b) = r.split_once('-')?;
        let start: usize = a.parse().ok()?;
        let end: usize = if b.is_empty() { len - 1 } else { b.parse::<usize>().ok()?.min(len - 1) };
        Some((start, end))
    });
    let (head, n) = match asked {
        Some((a, b)) if ranges && a <= b => (
            format!("HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {a}-{b}/{len}\r\nContent-Type: application/octet-stream\r\nAccept-Ranges: bytes\r\n{tag_line}Connection: close\r\n\r\n", b - a + 1),
            b - a + 1,
        ),
        _ => (
            format!("HTTP/1.1 200 OK\r\nContent-Length: {len}\r\nContent-Type: application/octet-stream\r\n{tag_line}Connection: close\r\n\r\n"),
            len,
        ),
    };
    sock.write_all(head.as_bytes()).await?;
    let _ = sock.write_all(&vec![fill; n]).await;
    sock.shutdown().await
}

async fn serve() -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((sock, _)) = listener.accept().await else { return };
            tokio::spawn(async move {
                let _ = answer(sock).await;
            });
        }
    });
    port
}

fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("maglev-dl-relink-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A download of `/old.bin` with 1000 of its 4000 bytes on disk.
fn put(d: &Arc<Downloads>, dir: &Path, port: u16, state: State) {
    std::fs::write(part_path(dir, "a.bin"), vec![7u8; 1000]).unwrap();
    let rec = DlRecord {
        id: "dl_a".into(),
        url: format!("http://127.0.0.1:{port}/old.bin"),
        name: "a.bin".into(),
        folder: dir.to_string_lossy().into_owned(),
        state,
        paused_tag: matches!(state, State::Paused(_)).then(|| "user".to_string()),
        size: Some(LEN as u64),
        validator: Some("\"v1\"".into()),
        resumable: true,
        held: 1000,
        ..DlRecord::default()
    };
    let mut inner = d.inner.lock();
    inner.live.insert("dl_a".into(), Live::default());
    inner.records.insert("dl_a".into(), rec);
}

fn rec(d: &Arc<Downloads>) -> DlRecord {
    d.inner.lock().records.get("dl_a").cloned().unwrap()
}

fn build(dir: &Path, blocked: &[&str]) -> Arc<Downloads> {
    let tags = blocked.iter().map(|t| t.to_string()).collect();
    Downloads::build(tokio::runtime::Handle::current(), None, dir, dir, None, tags)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_paused_download_takes_a_link_to_the_same_file_and_stays_paused_with_its_bytes() {
    let (dir, port) = (tmp("same"), serve().await);
    let d = build(&dir, &[]);
    put(&d, &dir, port, State::Paused(PauseReason::User));
    let opts = r#"{"headers":{"Cookie":"sid=1","Referer":"https://page.test/p"},"page_url":"https://page.test/p"}"#;
    d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/same.bin"), opts).await.unwrap();
    let r = rec(&d);
    assert_eq!(r.state, State::Paused(PauseReason::User));
    assert!(r.url.ends_with("/same.bin"), "{}", r.url);
    assert_eq!(r.held, 1000);
    assert_eq!(r.validator.as_deref(), Some("\"v1\""));
    assert_eq!(r.page_url.as_deref(), Some("https://page.test/p"));
    assert!(r.needs_login, "a cookie is only in memory, so a restart asks for a link again");
    assert_eq!(std::fs::metadata(part_path(&dir, "a.bin")).unwrap().len(), 1000);
    // The browser's headers go with the link.
    let live_cookie = d.inner.lock().live.get("dl_a").and_then(|l| l.cookie.clone());
    assert_eq!(live_cookie.as_deref(), Some("sid=1"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_file_leaves_a_paused_download_as_it_was() {
    let (dir, port) = (tmp("other"), serve().await);
    let d = build(&dir, &[]);
    put(&d, &dir, port, State::Paused(PauseReason::User));
    let e = d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/other.bin"), "").await.unwrap_err();
    assert_eq!(e.code, ErrorCode::FileChanged);
    assert_eq!(e.message, FILE_CHANGED_MSG);
    let r = rec(&d);
    assert_eq!(r.state, State::Paused(PauseReason::User));
    assert!(r.url.ends_with("/old.bin"));
    assert_eq!(r.held, 1000);
    assert!(r.error.is_none());
    assert_eq!(std::fs::metadata(part_path(&dir, "a.bin")).unwrap().len(), 1000);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_that_cannot_continue_is_refused_like_another_file() {
    let (dir, port) = (tmp("stuck"), serve().await);
    let d = build(&dir, &[]);
    put(&d, &dir, port, State::Paused(PauseReason::User));
    let e = d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/stuck.bin"), "").await.unwrap_err();
    assert_eq!(e.code, ErrorCode::FileChanged);
    assert_eq!(e.message, CANT_CONTINUE_MSG);
    let r = rec(&d);
    assert!(r.url.ends_with("/old.bin"));
    assert_eq!(r.held, 1000);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A download you paused (by hand, or with Stop Maglev) that a restart sent to wait for its link: the fresh link (the
/// app reads a video-site page again as soon as it opens) is taken with the bytes, and the download stays paused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_download_paused_before_the_restart_takes_its_new_link_and_stays_paused() {
    let (dir, port) = (tmp("paused-before"), serve().await);
    let d = build(&dir, &[]);
    put(&d, &dir, port, State::NeedsLink);
    d.update("dl_a", |r, _| r.resume_paused = true);
    d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/same.bin"), r#"{"from_read":true}"#).await.unwrap();
    let r = rec(&d);
    assert_eq!(r.state, State::Paused(PauseReason::User));
    assert_eq!(r.paused_tag.as_deref(), Some("user"));
    assert!(r.url.ends_with("/same.bin"), "{}", r.url);
    assert_eq!(r.held, 1000);
    assert!(!r.resume_paused, "the mark is spent with the link");
    assert!(!r.start_paused, "the hold it took with the link is spent by the pause");
    // Another file is refused as before, and the mark goes with the wait.
    put(&d, &dir, port, State::NeedsLink);
    d.update("dl_a", |r, _| r.resume_paused = true);
    assert_eq!(d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/other.bin"), "").await.unwrap_err().code, ErrorCode::FileChanged);
    assert!(!rec(&d).resume_paused);
    // The same link added again as a plain Download (Kotlin's `giveWaitingLink` sends `start`) is you starting it: it
    // runs, and the mark goes with the link, so nothing leaves it paused with no Not started mark.
    put(&d, &dir, port, State::NeedsLink);
    d.update("dl_a", |r, _| r.resume_paused = true);
    d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/same.bin"), r#"{"start":true}"#).await.unwrap();
    let r = rec(&d);
    assert!(!matches!(r.state, State::Paused(_) | State::NeedsLink), "{:?}", r.state);
    assert!(!r.resume_paused && !r.start_paused);
    d.pause("dl_a").unwrap();
    // Added again with Add to queue, it stays paused, and the mark goes too.
    put(&d, &dir, port, State::NeedsLink);
    d.update("dl_a", |r, _| r.resume_paused = true);
    d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/same.bin"), r#"{"paused":true}"#).await.unwrap();
    let r = rec(&d);
    assert_eq!(r.state, State::Paused(PauseReason::User));
    assert!(!r.resume_paused && !r.start_paused);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The whole way through a restart: a download you paused, whose link lived in memory only, waits for its link with
/// the mark after Android closes Maglev. The page read's link leaves it paused; a plain Download of the link starts it.
/// A pause while it waits (Stop Maglev's pause owed from a stop that couldn't pause) sets the same mark.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_download_paused_across_a_restart_stays_paused_for_the_page_read_and_runs_for_a_plain_add() {
    let (dir, port) = (tmp("paused-restart"), serve().await);
    let d = build(&dir, &[]);
    put(&d, &dir, port, State::Paused(PauseReason::User));
    d.update("dl_a", |r, _| {
        r.needs_login = true;
        r.from_read = true;
    });
    d.save();
    drop(d);
    let d = build(&dir, &[]);
    let r = rec(&d);
    assert_eq!(r.state, State::NeedsLink);
    assert!(r.resume_paused);
    // The row says Paused while the app reads the page again, not Link expired.
    assert_eq!(d.snapshots()[0]["keeps_pause"], true);
    d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/same.bin"), r#"{"from_read":true}"#).await.unwrap();
    assert_eq!(rec(&d).state, State::Paused(PauseReason::User));
    assert_eq!(d.snapshots()[0]["keeps_pause"], false);

    // Running when Android closed Maglev (a stop whose pause was refused): it waits with no mark, until the pause
    // owed from the stop marks it. Then the page read leaves it paused too.
    d.update("dl_a", |r, _| {
        r.state = State::Downloading;
        r.needs_login = true;
    });
    d.save();
    drop(d);
    let d = build(&dir, &[]);
    assert!(!rec(&d).resume_paused);
    d.pause("dl_a").unwrap();
    let r = rec(&d);
    assert_eq!(r.state, State::NeedsLink);
    assert!(r.resume_paused);
    // Resume (and Resume all) takes the mark away and saves that; the wait goes on. Pause all marks it again.
    d.resume("dl_a").unwrap();
    assert_eq!(rec(&d).state, State::NeedsLink);
    assert!(!rec(&d).resume_paused);
    assert_eq!(d.snapshots()[0]["keeps_pause"], false);
    d.pause("dl_a").unwrap();
    d.pause("dl_a").unwrap();
    assert!(rec(&d).resume_paused);
    d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/same.bin"), r#"{"from_read":true}"#).await.unwrap();
    assert_eq!(rec(&d).state, State::Paused(PauseReason::User));

    // Paused again across a restart, then added again as a plain Download: it runs.
    d.update("dl_a", |r, _| r.needs_login = true);
    d.save();
    drop(d);
    let d = build(&dir, &[]);
    assert!(rec(&d).resume_paused);
    d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/same.bin"), r#"{"start":true}"#).await.unwrap();
    let r = rec(&d);
    assert!(!matches!(r.state, State::Paused(_) | State::NeedsLink), "{:?}", r.state);
    assert!(!r.resume_paused && !r.start_paused);
    d.pause("dl_a").unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A download that waited for its link while it held `start_paused`, given its link again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_plain_re_add_clears_the_hold_and_does_not_pause_while_add_to_queue_keeps_it() {
    let (dir, port) = (tmp("hold"), serve().await);
    let d = build(&dir, &[]);
    put(&d, &dir, port, State::NeedsLink);
    d.update("dl_a", |r, _| r.start_paused = true);
    d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/same.bin"), "").await.unwrap();
    let r = rec(&d);
    assert!(!r.start_paused, "the hold is spent with the link");
    assert_ne!(r.state, State::Paused(PauseReason::User));
    let _ = std::fs::remove_dir_all(&dir);

    let (dir, port) = (tmp("hold_queue"), serve().await);
    let d = build(&dir, &[]);
    put(&d, &dir, port, State::NeedsLink);
    d.update("dl_a", |r, _| r.start_paused = true);
    d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/same.bin"), r#"{"paused":true}"#).await.unwrap();
    let r = rec(&d);
    assert!(!r.start_paused);
    assert_eq!(r.state, State::Paused(PauseReason::User));
    let _ = std::fs::remove_dir_all(&dir);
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn start_over_under_a_rule_drops_the_old_file_and_probes_when_the_rule_clears() {
    let (dir, port) = (tmp("restart"), serve().await);
    // The battery rule holds it, so the start over ends paused for that rule and nothing is fetched yet.
    let d = build(&dir, &["battery"]);
    put(&d, &dir, port, State::Paused(PauseReason::User));
    d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/other.bin"), r#"{"restart":true}"#).await.unwrap();
    let r = rec(&d);
    assert_eq!(r.state, State::Paused(PauseReason::Battery));
    assert_eq!(r.paused_tag.as_deref(), Some("battery"));
    assert!(r.url.ends_with("/other.bin"));
    assert_eq!(r.held, 0);
    // The new file's facts, and no name: the transfer probes before it writes.
    assert_eq!(r.size, Some((LEN + 7) as u64));
    assert_eq!(r.validator.as_deref(), Some("\"v2\""));
    assert!(r.resumable);
    assert_eq!(r.name, "");
    assert!(!part_path(&dir, "a.bin").exists());
    // The rule clears: it probes, takes the new file's name, and downloads it whole.
    d.set_blocked(&[]);
    let r = wait_for(&d, State::Finished).await;
    assert_eq!(r.name, "other.bin");
    assert_eq!(std::fs::metadata(dir.join("other.bin")).unwrap().len(), (LEN + 7) as u64);
    assert!(!dir.join("a.bin").exists(), "the new file must not take the old file's name");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn start_over_runs_the_new_file_under_its_own_name() {
    let (dir, port) = (tmp("restart-run"), serve().await);
    let d = build(&dir, &[]);
    put(&d, &dir, port, State::Paused(PauseReason::User));
    d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/other.bin"), r#"{"restart":true}"#).await.unwrap();
    let r = wait_for(&d, State::Finished).await;
    assert_eq!(r.name, "other.bin");
    assert_eq!(std::fs::metadata(dir.join("other.bin")).unwrap().len(), (LEN + 7) as u64);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn start_over_keeps_a_name_the_user_typed() {
    let (dir, port) = (tmp("restart-typed"), serve().await);
    let d = build(&dir, &[]);
    put(&d, &dir, port, State::Paused(PauseReason::User));
    d.inner.lock().records.get_mut("dl_a").unwrap().requested_name = Some("mine.bin".into());
    d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/other.bin"), r#"{"restart":true}"#).await.unwrap();
    let r = wait_for(&d, State::Finished).await;
    assert_eq!(r.name, "mine.bin");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The race the one-lock commit closes: the download left its pause after the link was checked.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn start_over_on_a_download_resumed_meanwhile_changes_nothing() {
    let (dir, port) = (tmp("restart-race"), serve().await);
    let d = build(&dir, &["battery"]);
    put(&d, &dir, port, State::Queued);
    let url = reqwest::Url::parse(&format!("http://127.0.0.1:{port}/other.bin")).unwrap();
    let opts = DownloadOptions::default();
    let bind = NewLinkBind { clean: &url, final_url: url.as_str(), auth: None, opts: &opts, allow_lan: false, pinned: vec![] };
    let info = ProbeInfo { size: Some((LEN + 7) as u64), validator: Some("\"v2\"".into()), resumable: true, probe_was_206: true };
    let reply = ProbeReply { info, ranges_ok: true, name: "other.bin".into(), final_url: url.to_string(), content_type: None, landed: url.to_string(), warm: false };
    let e = d.start_over("dl_a", &bind, &reply).unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidState);
    let r = rec(&d);
    assert_eq!(r.state, State::Queued);
    assert!(r.url.ends_with("/old.bin"));
    assert_eq!(r.held, 1000);
    assert_eq!(r.name, "a.bin");
    assert!(part_path(&dir, "a.bin").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_record_that_never_knew_its_size_or_etag_does_not_keep_its_bytes_on_a_new_link() {
    let (dir, port) = (tmp("unknown"), serve().await);
    let d = build(&dir, &[]);
    put(&d, &dir, port, State::Paused(PauseReason::User));
    d.update("dl_a", |r, _| {
        r.size = None;
        r.validator = None;
    });
    let e = d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/other.bin"), "").await.unwrap_err();
    assert_eq!(e.code, ErrorCode::FileChanged);
    assert_eq!(e.message, CANT_CONTINUE_MSG);
    assert!(rec(&d).url.ends_with("/old.bin"));
    // A size alone is no proof by itself: another file of that size is a different file.
    d.update("dl_a", |r, _| r.size = Some(LEN as u64));
    let e = d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/mirror-diff.bin"), "").await.unwrap_err();
    assert_eq!(e.message, FILE_CHANGED_MSG);
    assert!(rec(&d).url.ends_with("/old.bin"));
    // With no bytes there is nothing to keep: it takes the link and the file's facts from it.
    d.update("dl_a", |r, _| {
        r.held = 0;
        r.size = None;
    });
    d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/other.bin"), "").await.unwrap();
    let r = rec(&d);
    assert!(r.url.ends_with("/other.bin"));
    assert_eq!(r.size, Some((LEN + 7) as u64));
    assert_eq!(r.validator.as_deref(), Some("\"v2\""));
    assert_eq!(r.state, State::Paused(PauseReason::User));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mirror_with_a_weak_etag_matches_on_last_modified() {
    let (dir, port) = (tmp("lm"), serve().await);
    let d = build(&dir, &[]);
    put(&d, &dir, port, State::Paused(PauseReason::User));
    d.update("dl_a", |r, _| r.validator = Some("Wed, 01 Jan 2025 00:00:00 GMT".into()));
    let e = d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/lm-other.bin"), "").await.unwrap_err();
    assert_eq!(e.code, ErrorCode::FileChanged);
    assert_eq!(e.message, FILE_CHANGED_MSG);
    d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/lm.bin"), "").await.unwrap();
    let r = rec(&d);
    assert!(r.url.ends_with("/lm.bin"));
    assert_eq!(r.held, 1000);
    assert!(r.resumable);
    assert!(r.parts_ok);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The Range headers the server saw for one path.
fn ranges_of(path: &str) -> Vec<String> {
    RANGES.lock().unwrap().iter().filter(|(p, _)| p == path).map(|(_, r)| r.clone()).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mirror_with_another_etag_and_the_same_bytes_keeps_its_progress() {
    let (dir, port) = (tmp("mirror"), serve().await);
    let d = build(&dir, &[]);
    put(&d, &dir, port, State::Paused(PauseReason::User));
    d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/mirror.bin"), "").await.unwrap();
    let r = rec(&d);
    assert_eq!(r.state, State::Paused(PauseReason::User));
    assert!(r.url.ends_with("/mirror.bin"), "{}", r.url);
    assert_eq!(r.held, 1000, "the bytes so far stay");
    assert_eq!(r.validator.as_deref(), Some("\"m1\""));
    assert!(r.resumable);
    assert_eq!(std::fs::metadata(part_path(&dir, "a.bin")).unwrap().len(), 1000);
    // The resume record carries the new validator, so the transfer continues from the held bytes.
    let sc = Sidecar::load(&sidecar_path(&dir, "a.bin")).unwrap();
    assert_eq!(sc.validator.as_deref(), Some("\"m1\""));
    assert_eq!(sc.resume_offset(), 1000);
    // 1000 bytes on disk: one slice of the 1000 bytes (plus the probe's own 0-0).
    let asked = ranges_of("/mirror.bin");
    assert!(asked.contains(&"bytes=0-999".to_string()), "{asked:?}");
    assert!(asked.iter().all(|r| r == "bytes=0-0" || r == "bytes=0-999"), "{asked:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_same_size_with_other_bytes_is_a_different_file_and_asks() {
    let (dir, port) = (tmp("mirror-diff"), serve().await);
    let d = build(&dir, &[]);
    put(&d, &dir, port, State::Paused(PauseReason::User));
    let e = d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/mirror-diff.bin"), "").await.unwrap_err();
    assert_eq!(e.code, ErrorCode::FileChanged);
    assert_eq!(e.message, FILE_CHANGED_MSG);
    let r = rec(&d);
    assert_eq!(r.state, State::Paused(PauseReason::User));
    assert!(r.url.ends_with("/old.bin"));
    assert_eq!(r.held, 1000);
    assert_eq!(r.validator.as_deref(), Some("\"v1\""));
    assert_eq!(std::fs::metadata(part_path(&dir, "a.bin")).unwrap().len(), 1000);
    assert!(!sidecar_path(&dir, "a.bin").exists(), "nothing is recorded for a link that was refused");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_record_with_no_etag_keeps_its_bytes_when_the_new_link_has_the_same_ones() {
    let (dir, port) = (tmp("bare-record"), serve().await);
    let d = build(&dir, &[]);
    put(&d, &dir, port, State::Paused(PauseReason::User));
    d.update("dl_a", |r, _| r.validator = None);
    d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/mirror.bin"), "").await.unwrap();
    let r = rec(&d);
    assert!(r.url.ends_with("/mirror.bin"));
    assert_eq!(r.held, 1000);
    assert_eq!(r.validator.as_deref(), Some("\"m1\""));
    assert_eq!(Sidecar::load(&sidecar_path(&dir, "a.bin")).unwrap().resume_offset(), 1000);
    // The same record against other bytes still asks.
    let (dir2, port2) = (tmp("bare-record-diff"), serve().await);
    let d2 = build(&dir2, &[]);
    put(&d2, &dir2, port2, State::Paused(PauseReason::User));
    d2.update("dl_a", |r, _| r.validator = None);
    let e = d2.refresh_url("dl_a", &format!("http://127.0.0.1:{port2}/mirror-diff.bin"), "").await.unwrap_err();
    assert_eq!(e.message, FILE_CHANGED_MSG);
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&dir2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_link_with_no_etag_or_date_keeps_its_progress_when_the_bytes_match_and_resumes_with_a_plain_range() {
    let (dir, port) = (tmp("bare"), serve().await);
    let d = build(&dir, &[]);
    put(&d, &dir, port, State::Paused(PauseReason::User));
    d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/mirror-bare.bin"), "").await.unwrap();
    let r = rec(&d);
    assert_eq!(r.state, State::Paused(PauseReason::User));
    assert!(r.url.ends_with("/mirror-bare.bin"));
    assert_eq!(r.held, 1000);
    assert_eq!(r.validator, None);
    assert!(r.resumable, "the bytes vouch for the link, so it continues from them");
    // The record on disk has no validator either, which is what lets a resume trust it.
    let sc = Sidecar::load(&sidecar_path(&dir, "a.bin")).unwrap();
    assert_eq!(sc.validator, None);
    assert_eq!(sc.resume_offset(), 1000);
    // Resume: the transfer continues from byte 1000 and finishes the same file.
    d.resume("dl_a").unwrap();
    wait_for(&d, State::Finished).await;
    let bytes = std::fs::read(final_path(&dir, "a.bin")).unwrap();
    assert_eq!(bytes.len(), LEN);
    assert!(bytes.iter().all(|b| *b == 7));
    let asked = ranges_of("/mirror-bare.bin");
    assert!(asked.contains(&"bytes=1000-".to_string()), "{asked:?}");
    assert!(!IF_RANGES.lock().unwrap().iter().any(|p| p == "/mirror-bare.bin"), "no validator, no If-Range");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_link_with_no_etag_whose_bytes_change_before_a_later_resume_asks_and_writes_nothing() {
    let (dir, port) = (tmp("bare-bytes"), serve().await);
    let d = build(&dir, &[]);
    put(&d, &dir, port, State::Paused(PauseReason::User));
    d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/bare-bytes.bin"), "").await.unwrap();
    assert_eq!(rec(&d).held, 1000);
    // The server's file changes (same size) after the link was accepted.
    BARE_FILL.store(9, std::sync::atomic::Ordering::SeqCst);
    d.resume("dl_a").unwrap();
    let r = wait_for(&d, State::Error(DlError::FileChanged)).await;
    assert_eq!(r.held, 1000);
    // The old bytes are as they were and nothing of the changed file is after them.
    let part = std::fs::read(part_path(&dir, "a.bin")).unwrap();
    assert_eq!(part.len(), 1000);
    assert!(part.iter().all(|b| *b == 7), "no mixed bytes");
    assert!(!ranges_of("/bare-bytes.bin").contains(&"bytes=1000-".to_string()), "the file was never asked to continue");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_link_with_no_etag_whose_total_size_changes_before_a_later_resume_asks() {
    let (dir, port) = (tmp("bare-total"), serve().await);
    let d = build(&dir, &[]);
    put(&d, &dir, port, State::Paused(PauseReason::User));
    d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/bare-total.bin"), "").await.unwrap();
    assert_eq!(rec(&d).held, 1000);
    // The same first bytes, but the file is longer now.
    BARE_LEN.store(LEN + 500, std::sync::atomic::Ordering::SeqCst);
    d.resume("dl_a").unwrap();
    wait_for(&d, State::Error(DlError::FileChanged)).await;
    let part = std::fs::read(part_path(&dir, "a.bin")).unwrap();
    assert_eq!(part.len(), 1000);
    assert!(!ranges_of("/bare-total.bin").contains(&"bytes=1000-".to_string()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_link_that_cannot_serve_ranges_cannot_continue_and_is_not_compared() {
    let (dir, port) = (tmp("mirror-stuck"), serve().await);
    let d = build(&dir, &[]);
    put(&d, &dir, port, State::Paused(PauseReason::User));
    let e = d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/mirror-stuck.bin"), "").await.unwrap_err();
    assert_eq!(e.code, ErrorCode::FileChanged);
    assert_eq!(e.message, CANT_CONTINUE_MSG);
    let r = rec(&d);
    assert!(r.url.ends_with("/old.bin"));
    assert_eq!(r.held, 1000);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_different_size_is_a_different_file_and_nothing_is_compared() {
    let (dir, port) = (tmp("size"), serve().await);
    let d = build(&dir, &[]);
    put(&d, &dir, port, State::Paused(PauseReason::User));
    let e = d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/other.bin"), "").await.unwrap_err();
    assert_eq!(e.message, FILE_CHANGED_MSG);
    assert!(ranges_of("/other.bin").iter().all(|r| r == "bytes=0-0"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_split_download_compares_only_the_bytes_that_are_written() {
    let (dir, port) = (tmp("split"), serve().await);
    let d = build(&dir, &[]);
    put(&d, &dir, port, State::Paused(PauseReason::User));
    // Four parts of 1000 bytes: part 0 is done, part 1 has written nothing, part 2 has 500 bytes, part 3
    // nothing. The unwritten stretches hold junk, which must never be compared.
    let mut file = vec![1u8; LEN];
    file[..1000].fill(7);
    file[2000..2500].fill(7);
    std::fs::write(part_path(&dir, "a.bin"), &file).unwrap();
    let segs = vec![
        Segment { start: 0, end: 999, pos: 1000 },
        Segment { start: 1000, end: 1999, pos: 1000 },
        Segment { start: 2000, end: 2999, pos: 2500 },
        Segment { start: 3000, end: 3999, pos: 3000 },
    ];
    let mut sc = Sidecar::new("http://127.0.0.1/old.bin", "a.bin", Some(LEN as u64), Some("\"v1\"".into()));
    sc.segments = segs.clone();
    sc.save(&sidecar_path(&dir, "a.bin")).unwrap();
    d.update("dl_a", |r, _| r.held = 1500);
    d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/split-mirror.bin"), "").await.unwrap();
    let r = rec(&d);
    assert!(r.url.ends_with("/split-mirror.bin"));
    assert_eq!(r.held, 1500);
    let asked = ranges_of("/split-mirror.bin");
    let fetched: Vec<(u64, u64)> = asked
        .iter()
        .filter(|r| r.as_str() != "bytes=0-0")
        .map(|r| {
            let (a, b) = r.strip_prefix("bytes=").unwrap().split_once('-').unwrap();
            (a.parse().unwrap(), b.parse::<u64>().unwrap() + 1)
        })
        .collect();
    assert!(!fetched.is_empty());
    for f in &fetched {
        assert!(
            f.1 <= 1000 || (f.0 >= 2000 && f.1 <= 2500),
            "asked for {f:?}, which holds bytes that are not written yet"
        );
    }
    // The split layout and the new validator are what a resume finds.
    let side = Sidecar::load(&sidecar_path(&dir, "a.bin")).unwrap();
    assert_eq!(side.validator.as_deref(), Some("\"m1\""));
    assert_eq!(side.segments, segs);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bytes_that_changed_while_the_link_was_compared_refuse_the_swap() {
    let (dir, port) = (tmp("moved"), serve().await);
    let d = build(&dir, &[]);
    put(&d, &dir, port, State::Paused(PauseReason::User));
    let info = ProbeInfo { size: Some(LEN as u64), validator: Some("\"m1\"".into()), resumable: true, probe_was_206: true };
    let plan = {
        let g = d.inner.lock();
        let (rec, live) = (g.records.get("dl_a").unwrap(), g.live.get("dl_a").unwrap());
        OverlapPlan::take(rec, live, &info).unwrap()
    };
    assert!(plan.still_holds(&rec(&d)));
    d.update("dl_a", |r, _| r.held = 1200);
    assert!(!plan.still_holds(&rec(&d)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_device_the_user_allowed_stays_allowed_for_a_new_link_to_it() {
    let (dir, port) = (tmp("lan"), serve().await);
    let d = build(&dir, &[]);
    put(&d, &dir, port, State::Paused(PauseReason::User));
    d.update("dl_a", |r, _| r.allow_lan = true);
    d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/same.bin"), "").await.unwrap();
    assert!(rec(&d).allow_lan, "the same host keeps the permission");
    // Another host was never allowed: the permission does not travel there.
    d.refresh_url("dl_a", &format!("http://localhost:{port}/same.bin"), "").await.unwrap();
    assert!(!rec(&d).allow_lan);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn start_over_through_a_pasted_link_is_for_a_paused_download_only() {
    let (dir, port) = (tmp("restart-nl"), serve().await);
    let d = build(&dir, &[]);
    // A stream never starts over (its segments are proven one by one): it takes a fresh link, and nothing changes.
    put(&d, &dir, port, State::NeedsLink);
    d.inner.lock().records.get_mut("dl_a").unwrap().stream =
        Some(StreamRec { segment_query: None, key_query: None, playlist_query: None, kind: StreamKind::Hls, variant_id: "v".into(), audio_id: None, segments_done: 1, segments_total: 4, chunks: 6 });
    let e = d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/index.m3u8"), r#"{"restart":true}"#).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidState);
    assert_eq!(rec(&d).state, State::NeedsLink);
    assert_eq!(std::fs::metadata(part_path(&dir, "a.bin")).unwrap().len(), 1000);
    d.inner.lock().records.get_mut("dl_a").unwrap().stream = None;
    // Waiting for a link with nothing held: nothing to start over from.
    put(&d, &dir, port, State::NeedsLink);
    d.inner.lock().records.get_mut("dl_a").unwrap().held = 0;
    let e = d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/other.bin"), r#"{"restart":true}"#).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidState);
    assert_eq!(rec(&d).state, State::NeedsLink);
    // With bytes held it is refused too: only a paused download starts over through a pasted link, and the bytes stay.
    put(&d, &dir, port, State::NeedsLink);
    let e = d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/other.bin"), r#"{"restart":true}"#).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidState);
    assert_eq!(rec(&d).state, State::NeedsLink);
    assert_eq!(std::fs::metadata(part_path(&dir, "a.bin")).unwrap().len(), 1000);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn start_over_on_its_own_link_only_for_a_whole_file_no_link_can_prove() {
    let (dir, port) = (tmp("retry-nl"), serve().await);
    let d = build(&dir, &[]);
    let offered = |d: &Arc<Downloads>| d.snapshots()[0]["unproven_whole"] == true;
    // An ordinary wait (a page, a 404): Retry is refused as before, and the bytes stay for a new link.
    put(&d, &dir, port, State::NeedsLink);
    assert!(!offered(&d));
    assert_eq!(d.retry("dl_a").unwrap_err().code, ErrorCode::InvalidState);
    assert_eq!(rec(&d).state, State::NeedsLink);
    assert_eq!(std::fs::metadata(part_path(&dir, "a.bin")).unwrap().len(), 1000);
    // The link sent the file whole with nothing to prove it, but the saved link may be cut or run out: a sign-in,
    // cookie or secret query, a debrid link, a video-site read's link, a stream. Not offered, and refused.
    type Mark = fn(&mut DlRecord);
    let cut: [(&str, Mark); 4] = [
        ("needs_login", |r| r.needs_login = true),
        ("secret_link", |r| r.secret_link = true),
        ("from_read", |r| r.from_read = true),
        ("stream", |r| {
            r.stream = Some(StreamRec { segment_query: None, key_query: None, playlist_query: None, kind: StreamKind::Hls, variant_id: "v".into(), audio_id: None, segments_done: 1, segments_total: 4, chunks: 6 })
        }),
    ];
    for (what, mark) in cut {
        put(&d, &dir, port, State::NeedsLink);
        {
            let mut inner = d.inner.lock();
            let r = inner.records.get_mut("dl_a").unwrap();
            r.unproven_whole = true;
            mark(r);
        }
        assert!(!offered(&d), "{what}");
        assert_eq!(d.retry("dl_a").unwrap_err().code, ErrorCode::InvalidState, "{what}");
        assert_eq!(rec(&d).state, State::NeedsLink, "{what}");
        assert_eq!(std::fs::metadata(part_path(&dir, "a.bin")).unwrap().len(), 1000, "{what}");
    }
    // A plain link that sent the file whole: offered, and Start over drops the bytes and downloads it from 0.
    put(&d, &dir, port, State::NeedsLink);
    d.inner.lock().records.get_mut("dl_a").unwrap().unproven_whole = true;
    assert!(offered(&d));
    d.retry("dl_a").unwrap();
    assert!(!part_path(&dir, "a.bin").exists());
    assert!(!offered(&d));
    // The old name went with the bytes: the probe named the file again and it downloaded whole.
    let r = wait_for(&d, State::Finished).await;
    assert_eq!(r.name, "old.bin");
    assert_eq!(std::fs::metadata(dir.join("old.bin")).unwrap().len(), LEN as u64);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn needs_link_works_as_before() {
    // Another file: FILE_CHANGED, the bytes kept for Restart.
    let (dir, port) = (tmp("nl-other"), serve().await);
    let d = build(&dir, &["battery"]);
    put(&d, &dir, port, State::NeedsLink);
    let e = d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/other.bin"), "").await.unwrap_err();
    assert_eq!(e.code, ErrorCode::FileChanged);
    let r = rec(&d);
    assert_eq!(r.state, State::Error(DlError::FileChanged));
    assert_eq!(r.held, 1000);
    // The same file: back in the queue (the battery rule then holds it).
    put(&d, &dir, port, State::NeedsLink);
    d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/same.bin"), "").await.unwrap();
    let r = rec(&d);
    assert!(matches!(r.state, State::Queued | State::Paused(_)), "{:?}", r.state);
    assert!(r.url.ends_with("/same.bin"));
    assert_eq!(r.held, 1000);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_running_download_is_refused_untouched() {
    let (dir, port) = (tmp("running"), serve().await);
    let d = build(&dir, &[]);
    for s in [State::Queued, State::Downloading, State::Finished, State::Error(DlError::Network)] {
        put(&d, &dir, port, s);
        let e = d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/same.bin"), "").await.unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidState);
        assert!(rec(&d).url.ends_with("/old.bin"));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_paused_stream_does_not_take_a_new_link() {
    let (dir, port) = (tmp("stream"), serve().await);
    let d = build(&dir, &[]);
    put(&d, &dir, port, State::Paused(PauseReason::User));
    d.inner.lock().records.get_mut("dl_a").unwrap().stream = Some(StreamRec { segment_query: None, key_query: None, playlist_query: None,
        kind: StreamKind::Hls,
        variant_id: "v".into(),
        audio_id: None,
        segments_done: 1,
        segments_total: 4,
        chunks: 6,
    });
    let e = d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/same.bin"), "").await.unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidState);
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- files already in the folder ------------------------------------------------------------------------------

fn only(d: &Arc<Downloads>) -> DlRecord {
    d.inner.lock().records.values().next().cloned().unwrap()
}

async fn wait_until(d: &Arc<Downloads>, f: impl Fn(&DlRecord) -> bool) -> DlRecord {
    let t0 = Instant::now();
    loop {
        let r = only(d);
        if f(&r) {
            return r;
        }
        assert!(t0.elapsed() < Duration::from_secs(30), "timed out in {:?}", r.state);
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_finished_file_that_matches_the_link_waits_for_keep_or_download_again() {
    let (dir, port) = (tmp("fin-same"), serve().await);
    std::fs::write(dir.join("same.bin"), vec![7u8; LEN]).unwrap();
    let d = build(&dir, &[]);
    d.add(&format!("http://127.0.0.1:{port}/same.bin"), &format!(r#"{{"folder":"{}"}}"#, dir.display())).unwrap();
    let r = wait_until(&d, |r| r.existing.is_some()).await;
    let e = r.existing.clone().unwrap();
    assert_eq!((r.name.as_str(), e.own, e.checked, e.size), ("same.bin", true, true, Some(LEN as u64)));
    wait_for_paused(&d).await;
    // A resume does not skip the question.
    d.resume(&r.id).unwrap();
    assert!(matches!(only(&d).state, State::Paused(_)));
    d.resolve_existing(&r.id, "keep").unwrap();
    let done = only(&d);
    assert_eq!((done.state, done.existing.is_none(), done.name.as_str()), (State::Finished, true, "same.bin"));
    // The list says the file was kept, not fetched, so a list's Undo leaves it on disk.
    assert!(done.kept_existing);
    assert_eq!(d.snapshots().iter().find(|row| row["id"] == done.id.as_str()).map(|row| row["kept_existing"].clone()), Some(serde_json::json!(true)));
    assert_eq!(std::fs::read(dir.join("same.bin")).unwrap(), vec![7u8; LEN]);
    let _ = std::fs::remove_dir_all(&dir);
}

async fn wait_for_paused(d: &Arc<Downloads>) {
    wait_until(d, |r| matches!(r.state, State::Paused(_))).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn download_again_saves_under_a_new_name_and_leaves_the_old_file() {
    let (dir, port) = (tmp("fin-again"), serve().await);
    std::fs::write(dir.join("same.bin"), vec![7u8; LEN]).unwrap();
    let d = build(&dir, &[]);
    d.add(&format!("http://127.0.0.1:{port}/same.bin"), &format!(r#"{{"folder":"{}"}}"#, dir.display())).unwrap();
    let r = wait_until(&d, |r| r.existing.is_some()).await;
    wait_for_paused(&d).await;
    d.resolve_existing(&r.id, "again").unwrap();
    let done = wait_until(&d, |r| r.state == State::Finished).await;
    assert_eq!(done.name, "same (1).bin");
    assert!(dir.join("same.bin").is_file() && dir.join("same (1).bin").is_file());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_of_the_same_name_and_size_with_other_bytes_is_never_taken_for_the_link() {
    let (dir, port) = (tmp("fin-diff"), serve().await);
    std::fs::write(dir.join("same.bin"), vec![9u8; LEN]).unwrap();
    let d = build(&dir, &[]);
    d.add(&format!("http://127.0.0.1:{port}/same.bin"), &format!(r#"{{"folder":"{}"}}"#, dir.display())).unwrap();
    let done = wait_until(&d, |r| r.state == State::Finished).await;
    assert_eq!(done.name, "same (1).bin");
    assert_eq!(std::fs::read(dir.join("same.bin")).unwrap(), vec![9u8; LEN]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn maglevs_own_part_of_the_same_link_is_continued_under_its_name() {
    let (dir, port) = (tmp("part-adopt"), serve().await);
    let url = format!("http://127.0.0.1:{port}/same.bin");
    std::fs::write(part_path(&dir, "same.bin"), vec![7u8; LEN]).unwrap();
    let mut sc = Sidecar::new(&url, "same.bin", Some(LEN as u64), Some("\"v1\"".into()));
    sc.set_single_pos(1000);
    sc.save(&sidecar_path(&dir, "same.bin")).unwrap();
    let d = build(&dir, &[]);
    d.add(&url, &format!(r#"{{"folder":"{}"}}"#, dir.display())).unwrap();
    let done = wait_until(&d, |r| r.state == State::Finished).await;
    assert_eq!(done.name, "same.bin");
    assert!(done.existing.is_none());
    // The part was there before the add, so a list's Undo keeps the file.
    assert!(done.kept_existing);
    let ranges: Vec<String> = RANGES.lock().unwrap().iter().filter(|(p, _)| p == "/same.bin").map(|x| x.1.clone()).collect();
    assert!(ranges.iter().any(|r| r.starts_with("bytes=1000-")), "{ranges:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_playlist_add_skips_a_finished_video_file_without_asking() {
    let (dir, port) = (tmp("skip"), serve().await);
    std::fs::write(dir.join("clip.mp4"), vec![1u8; 10]).unwrap();
    let d = build(&dir, &[]);
    let opts = format!(r#"{{"folder":"{}","sort":false,"name":"clip.mp4","video":{{"origin":"youtube:a","key":"1080","skip_existing":true}}}}"#, dir.display());
    let e = d.add(&format!("http://127.0.0.1:{port}/same.bin"), &opts).unwrap_err();
    assert_eq!(e.code, ErrorCode::Duplicate);
    assert!(d.inner.lock().records.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- another app's shorter file, taken over through the folder the user allowed --------------------------------

/// Opens read-only and deletes by path, as the provider's own process can.
struct PathIo;
impl crate::takeover::ProviderIo for PathIo {
    fn open(&mut self, path: &str) -> Option<File> {
        File::open(path).ok()
    }
    fn delete(&mut self, path: &str) -> bool {
        std::fs::remove_file(path).is_ok()
    }
}

/// A download of `/same.bin` held for another app's file of 1000 of its 4000 bytes, and left inert (no state that a
/// pump would start) so the test sees the files as the take-over leaves them.
fn held_for_theirs(dir: &Path, port: u16) -> Arc<Downloads> {
    std::fs::write(dir.join("same.bin"), vec![7u8; 1000]).unwrap();
    let d = build(dir, &[]);
    let rec = DlRecord {
        id: "dl_a".into(),
        url: format!("http://127.0.0.1:{port}/same.bin"),
        name: "same.bin".into(),
        folder: dir.to_string_lossy().into_owned(),
        state: State::Error(DlError::Network),
        size: Some(LEN as u64),
        validator: Some("\"v1\"".into()),
        resumable: true,
        existing: Some(crate::http_dl::existing::Existing {
            kind: crate::http_dl::existing::Kind::Part,
            own: false,
            checked: false,
            size: Some(LEN as u64),
            height: None,
            duration_secs: None,
            tracks: Vec::new(),
        }),
        ..DlRecord::default()
    };
    let mut inner = d.inner.lock();
    inner.live.insert("dl_a".into(), Live::default());
    inner.records.insert("dl_a".into(), rec);
    drop(inner);
    d
}

// Two Continues for one file at once: the second is refused while the first runs, so neither deletes what the other
// still needs, and the file's bytes end in Maglev's part.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_continues_of_one_file_never_lose_it() {
    struct Overlap {
        d: Arc<Downloads>,
        opens: u32,
        second: Option<Result<(), EngineError>>,
    }
    impl crate::takeover::ProviderIo for Overlap {
        fn open(&mut self, path: &str) -> Option<File> {
            self.opens += 1;
            // The second open is the look before the delete: another Continue runs right then.
            if self.opens == 2 {
                self.second = Some(self.d.take_over_part("dl_a", &mut PathIo));
            }
            File::open(path).ok()
        }
        fn delete(&mut self, path: &str) -> bool {
            std::fs::remove_file(path).is_ok()
        }
    }
    let (dir, port) = (tmp("take-two"), serve().await);
    let d = held_for_theirs(&dir, port);
    let d2 = d.clone();
    let (first, second) = tokio::task::spawn_blocking(move || {
        let mut io = Overlap { d: d2.clone(), opens: 0, second: None };
        (d2.take_over_part("dl_a", &mut io), io.second)
    })
    .await
    .unwrap();
    assert!(second.is_some_and(|r| r.is_err()), "the second Continue waits for the first");
    first.unwrap();
    assert_eq!(std::fs::read(part_path(&dir, "same.bin")).unwrap(), vec![7u8; 1000], "the bytes are in Maglev's part");
    assert!(!dir.join("same.bin").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

// A part at the download's name that isn't provably Maglev's leftover copy is never deleted to make room.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_part_that_is_not_maglevs_leftover_is_left_alone() {
    let (dir, port) = (tmp("take-part"), serve().await);
    let d = held_for_theirs(&dir, port);
    std::fs::write(part_path(&dir, "same.bin"), b"someone's").unwrap();
    let d2 = d.clone();
    let r = tokio::task::spawn_blocking(move || d2.take_over_part("dl_a", &mut PathIo)).await.unwrap();
    assert!(r.is_err());
    assert_eq!(std::fs::read(part_path(&dir, "same.bin")).unwrap(), b"someone's");
    assert_eq!(std::fs::read(dir.join("same.bin")).unwrap(), vec![7u8; 1000]);
    let _ = std::fs::remove_dir_all(&dir);
}

// Android closing Maglev after a Continue saved its record and before its copy took the part's name leaves the record
// and the copy under this download's temp name. The next Continue carries on from there, and Start over clears both.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_continue_cut_short_before_its_rename_can_be_tried_again() {
    let (dir, port) = (tmp("take-cut"), serve().await);
    let leftovers = |dir: &Path| {
        let temp = crate::takeover::temp_path(&part_path(dir, "same.bin"), &crate::takeover::run_tag("dl_a"));
        std::fs::write(&temp, vec![7u8; 1000]).unwrap();
        let mut sc = Sidecar::new(&format!("http://127.0.0.1:{port}/same.bin"), "same.bin", Some(LEN as u64), Some("\"v1\"".into()));
        sc.set_single_pos(1000);
        sc.save(&sidecar_path(dir, "same.bin")).unwrap();
        temp
    };
    let d = held_for_theirs(&dir, port);
    let temp = leftovers(&dir);
    let d2 = d.clone();
    tokio::task::spawn_blocking(move || d2.take_over_part("dl_a", &mut PathIo)).await.unwrap().unwrap();
    assert_eq!(std::fs::read(part_path(&dir, "same.bin")).unwrap(), vec![7u8; 1000]);
    assert!(sidecar_path(&dir, "same.bin").exists());
    assert!(!temp.exists());
    assert!(!dir.join("same.bin").exists());
    let _ = std::fs::remove_dir_all(&dir);

    let (dir, port2) = (tmp("take-cut-over"), port);
    let d = held_for_theirs(&dir, port2);
    let temp = leftovers(&dir);
    d.resolve_existing("dl_a", "start_over").unwrap();
    assert!(!sidecar_path(&dir, "same.bin").exists());
    assert!(!temp.exists());
    assert_eq!(std::fs::read(dir.join("same.bin")).unwrap(), vec![7u8; 1000], "the other app's file stays");
    let _ = std::fs::remove_dir_all(&dir);
}

// A Continue cut short after its copy and before the delete leaves Maglev's part and record beside the other app's
// file. Start over removes them (the original still holds those bytes) and saves under a new name.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn start_over_clears_a_leftover_copy_beside_the_original() {
    let (dir, port) = (tmp("take-left"), serve().await);
    let d = held_for_theirs(&dir, port);
    std::fs::write(part_path(&dir, "same.bin"), vec![7u8; 1000]).unwrap();
    let mut sc = Sidecar::new(&format!("http://127.0.0.1:{port}/same.bin"), "same.bin", Some(LEN as u64), Some("\"v1\"".into()));
    sc.set_single_pos(1000);
    sc.save(&sidecar_path(&dir, "same.bin")).unwrap();
    d.resolve_existing("dl_a", "start_over").unwrap();
    assert!(!part_path(&dir, "same.bin").exists());
    assert!(!sidecar_path(&dir, "same.bin").exists());
    assert_eq!(std::fs::read(dir.join("same.bin")).unwrap(), vec![7u8; 1000], "the other app's file stays");
    assert_ne!(rec(&d).name, "same.bin");
    let _ = std::fs::remove_dir_all(&dir);
}


// ---- a link read from another page --------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn needs_link_keeps_its_page_when_the_new_link_is_another_file() {
    // Paste new link on a video-site download, with another video's page: the engine refuses the file, so the page the
    // download refreshes from stays its own.
    let (dir, port) = (tmp("nl-page"), serve().await);
    let d = build(&dir, &["battery"]);
    put(&d, &dir, port, State::NeedsLink);
    d.inner.lock().records.get_mut("dl_a").unwrap().page_url = Some("https://page.test/video/1".into());
    let opts = r#"{"page_url":"https://page.test/video/2","from_read":true}"#;
    let e = d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/other.bin"), opts).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::FileChanged);
    let r = rec(&d);
    assert_eq!(r.page_url.as_deref(), Some("https://page.test/video/1"));
    assert!(r.url.ends_with("/old.bin"));
    assert_eq!(r.held, 1000);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn needs_link_that_never_knew_its_file_starts_the_new_link_from_the_first_byte() {
    // No size and no ETag or date were ever known, so the new link can't be compared and is taken (as it always was),
    // but the bytes on disk can't be continued either: the transfer starts at 0, so another video is never appended.
    let (dir, port) = (tmp("nl-unknown"), serve().await);
    let d = build(&dir, &[]);
    put(&d, &dir, port, State::NeedsLink);
    {
        let mut inner = d.inner.lock();
        let r = inner.records.get_mut("dl_a").unwrap();
        r.size = None;
        r.validator = None;
        r.resumable = false;
    }
    // The stored bytes are all 7; this file is all 9.
    d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/lm-other.bin"), "").await.unwrap();
    let r = wait_until(&d, |r| r.state == State::Finished).await;
    let saved = std::fs::read(final_path(&dir, &r.name)).unwrap();
    assert_eq!(saved.len(), LEN);
    assert!(saved.iter().all(|b| *b == 9), "old bytes were kept in front of the new file");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stream_never_continues_its_segments_from_another_page() {
    // Two clips of one length split into the same number of segments: the count can't tell them apart, the page can.
    let (dir, port) = (tmp("nl-stream-page"), serve().await);
    let d = build(&dir, &[]);
    put(&d, &dir, port, State::NeedsLink);
    {
        let mut inner = d.inner.lock();
        let r = inner.records.get_mut("dl_a").unwrap();
        r.page_url = Some("https://page.test/video/1".into());
        r.stream = Some(StreamRec { segment_query: None, key_query: None, playlist_query: None, kind: StreamKind::Hls, variant_id: "v".into(), audio_id: None, segments_done: 1, segments_total: 4, chunks: 6 });
    }
    let opts = r#"{"page_url":"https://page.test/video/2","from_read":true}"#;
    let e = d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/index.m3u8"), opts).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::FileChanged);
    let r = rec(&d);
    assert_eq!(r.state, State::NeedsLink);
    assert_eq!(r.page_url.as_deref(), Some("https://page.test/video/1"));
    assert_eq!(r.stream.as_ref().map(|s| s.segments_done), Some(1));
    assert!(r.url.ends_with("/old.bin"));
    assert_eq!(std::fs::metadata(part_path(&dir, "a.bin")).unwrap().len(), 1000);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn needs_link_that_never_knew_its_size_refuses_a_link_from_another_video() {
    // No size and no ETag: `link_matches` can't tell the files apart, so the page does. The bytes, the link and the
    // page stay, and the download still waits for a link to its own video.
    let (dir, port) = (tmp("nl-unknown-page"), serve().await);
    let d = build(&dir, &[]);
    put(&d, &dir, port, State::NeedsLink);
    {
        let mut inner = d.inner.lock();
        let r = inner.records.get_mut("dl_a").unwrap();
        r.size = None;
        r.validator = None;
        r.page_url = Some("https://page.test/video/1".into());
    }
    let opts = r#"{"page_url":"https://page.test/video/2","from_read":true}"#;
    let e = d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/lm-other.bin"), opts).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::FileChanged);
    let r = rec(&d);
    assert_eq!(r.state, State::NeedsLink);
    assert_eq!(r.page_url.as_deref(), Some("https://page.test/video/1"));
    assert!(r.url.ends_with("/old.bin"));
    assert_eq!(r.held, 1000);
    assert_eq!(std::fs::metadata(part_path(&dir, "a.bin")).unwrap().len(), 1000);
    // The same page spelled another way is the same video: the link is taken.
    let opts = r#"{"page_url":"https://www.page.test/video/1/?utm_source=share","from_read":true}"#;
    d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/lm-other.bin"), opts).await.unwrap();
    assert!(rec(&d).url.ends_with("/lm-other.bin"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn needs_link_refuses_another_video_by_the_read_id() {
    let (dir, port) = (tmp("nl-video-id"), serve().await);
    let d = build(&dir, &[]);
    put(&d, &dir, port, State::NeedsLink);
    {
        let mut inner = d.inner.lock();
        let r = inner.records.get_mut("dl_a").unwrap();
        r.size = None;
        r.validator = None;
        r.page_url = Some("https://page.test/video/1".into());
        r.video = Some(crate::http_dl::existing::VideoMark { origin: "Site:1".into(), ..Default::default() });
    }
    let opts = r#"{"page_url":"https://page.test/video/1","from_read":true,"video":{"origin":"Site:2"}}"#;
    let e = d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/lm-other.bin"), opts).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::FileChanged);
    assert!(rec(&d).url.ends_with("/old.bin"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stream_takes_its_own_page_spelled_another_way() {
    // The saved page and the pasted share link are one video: the page check lets it through to the playlist.
    let (dir, port) = (tmp("nl-stream-same-page"), serve().await);
    let d = build(&dir, &[]);
    put(&d, &dir, port, State::NeedsLink);
    {
        let mut inner = d.inner.lock();
        let r = inner.records.get_mut("dl_a").unwrap();
        r.page_url = Some("https://www.youtube.com/watch?v=abc".into());
        r.stream = Some(StreamRec { segment_query: None, key_query: None, playlist_query: None, kind: StreamKind::Hls, variant_id: "v".into(), audio_id: None, segments_done: 1, segments_total: 4, chunks: 6 });
    }
    let opts = r#"{"page_url":"https://youtu.be/abc?si=x","from_read":true}"#;
    let res = d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/index.m3u8"), opts).await;
    assert!(!matches!(&res, Err(e) if e.code == ErrorCode::FileChanged), "{res:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_record_with_no_id_takes_the_short_link_of_its_own_video() {
    // An older record names no video; the TikTok app's vm. link is its own video, which the read's id says.
    let (dir, port) = (tmp("nl-short-link"), serve().await);
    let d = build(&dir, &[]);
    put(&d, &dir, port, State::NeedsLink);
    {
        let mut inner = d.inner.lock();
        let r = inner.records.get_mut("dl_a").unwrap();
        r.size = None;
        r.validator = None;
        r.page_url = Some("https://www.tiktok.com/@a/video/1".into());
    }
    let opts = r#"{"page_url":"https://vm.tiktok.com/x","from_read":true,"video":{"origin":"TikTok:1"}}"#;
    d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/lm-other.bin"), opts).await.unwrap();
    let r = rec(&d);
    assert!(r.url.ends_with("/lm-other.bin"));
    assert_eq!(r.video.as_ref().map(|v| v.origin.as_str()), Some("TikTok:1"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_relink_keeps_the_audio_link_of_the_one_that_won() {
    // The download left `needs_link` while the second relink was being read: it is refused, and its audio link must
    // not replace the winner's, or the video would be joined with the wrong sound.
    let (dir, port) = (tmp("refused-parts"), serve().await);
    let d = build(&dir, &[]);
    put(&d, &dir, port, State::Queued);
    let won = PartsSpec {
        video: crate::http_dl::stream::PartLink { url: format!("http://127.0.0.1:{port}/won-video.mp4"), size: Some(10) },
        audio: crate::http_dl::stream::PartLink { url: format!("http://127.0.0.1:{port}/won-audio.m4a"), size: Some(5) },
    };
    {
        let mut inner = d.inner.lock();
        inner.records.get_mut("dl_a").unwrap().stream =
            Some(StreamRec { segment_query: None, key_query: None, playlist_query: None, kind: StreamKind::Parts, variant_id: "parts".into(), audio_id: None, segments_done: 0, segments_total: 0, chunks: 0 });
        inner.live.get_mut("dl_a").unwrap().two_files = Some(won.clone());
    }
    let before = rec(&d);
    let late = format!(r#"{{"parts":{{"video":{{"url":"http://127.0.0.1:{port}/late-video.mp4"}},"audio":{{"url":"http://127.0.0.1:{port}/late-audio.m4a"}}}}}}"#);
    let opts = parse_options(&late).unwrap();
    let (clean, auth) = parse_http_url(&format!("http://127.0.0.1:{port}/late-video.mp4")).unwrap();
    let e = d.refresh_stream_url("dl_a", clean, auth, opts).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidState);
    let after = rec(&d);
    assert_eq!(after.url, before.url);
    assert_eq!(after.state, before.state);
    assert_eq!(d.inner.lock().live.get("dl_a").unwrap().two_files.as_ref(), Some(&won));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_link_pasted_while_a_kept_link_is_probed_wins_and_the_kept_link_changes_nothing() {
    // A restart couldn't give this download its kept link (the Keystore failed for a moment). Kotlin gives it back
    // later; while that link is probed you paste a link to the same file. Yours is taken, and the kept link, checked
    // again in the step that would take it, is refused and changes nothing.
    let (dir, port) = (tmp("kept-race"), serve().await);
    let d = build(&dir, &[]);
    put(&d, &dir, port, State::NeedsLink);
    {
        let mut inner = d.inner.lock();
        let r = inner.records.get_mut("dl_a").unwrap();
        r.url = format!("http://127.0.0.1:{port}/slow-a.bin");
        r.paused_tag = None;
        r.keep_link = true;
        r.error = Some(not_kept_info());
    }
    assert!(lost_kept_link(&rec(&d)));
    let given = {
        let d = d.clone();
        tokio::spawn(async move {
            d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/slow-a.bin?token=kept"), r#"{"kept_link":true}"#).await
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    d.refresh_url("dl_a", &format!("http://127.0.0.1:{port}/same.bin?token=pasted"), r#"{"paused":true}"#).await.unwrap();
    let e = given.await.unwrap().unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidState);
    let r = rec(&d);
    assert_ne!(r.state, State::NeedsLink);
    assert!(r.url.contains("token=pasted"), "{}", r.url);
    assert_eq!(r.held, 1000);
    assert!(!lost_kept_link(&r));
    let _ = std::fs::remove_dir_all(&dir);
}
