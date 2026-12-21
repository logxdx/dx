use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn tmp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("maglev-dl-sort-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

async fn serve_bytes(
    body: &'static [u8],
    content_disposition: Option<&'static str>,
    content_type: &'static str,
) -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { return };
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let _ = sock.read(&mut buf).await;
                let cd_hdr = content_disposition
                    .map(|v| format!("Content-Disposition: {v}\r\n"))
                    .unwrap_or_default();
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: {content_type}\r\n{cd_hdr}Connection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(hdr.as_bytes()).await;
                if !String::from_utf8_lossy(&buf).starts_with("HEAD ") {
                    let _ = sock.write_all(body).await;
                }
                let _ = sock.shutdown().await;
            });
        }
    });
    port
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sort_by_type_applies_custom_names_defers_probe_and_falls_back() {
    let dir = tmp_dir("all");
    let dl = Downloads::build(tokio::runtime::Handle::current(), None, &dir, &dir, None, Vec::new());

    let mut cfg = crate::config::SortByTypeConfig::default();
    cfg.enabled = true;
    cfg.folders.videos = "Films".into();
    cfg.folders.music = "Tunes".into();
    dl.set_sort_config(cfg);

    // 1. Sort decision and folder creation wait until probe/first byte (paused add creates no folder yet).
    let a1 = dl
        .add("http://127.0.0.1:9/x", r#"{"paused":true,"name":"clip.mp4"}"#)
        .unwrap();
    let r1 = dl.inner.lock().records.get(&a1.id).cloned().unwrap();
    assert_eq!(PathBuf::from(&r1.folder), dir);
    assert!(r1.sort_pending);
    assert_eq!(r1.sorted_into, None);
    assert!(!r1.sort_fallback);
    assert!(!dir.join("Films").exists());
    dl.finalize_pending_sort(&a1.id, "clip.mp4", None).unwrap();
    let r1_done = dl.inner.lock().records.get(&a1.id).cloned().unwrap();
    assert_eq!(PathBuf::from(&r1_done.folder), dir.join("Films"));
    assert_eq!(r1_done.sorted_into.as_deref(), Some("Films"));
    assert!(!r1_done.sort_fallback);
    assert!(!r1_done.sort_pending);

    // 2. Explicit sort=false keeps the root folder.
    let a2 = dl
        .add("http://127.0.0.1:9/y", r#"{"paused":true,"name":"clip2.mp4","sort":false}"#)
        .unwrap();
    let r2 = dl.inner.lock().records.get(&a2.id).cloned().unwrap();
    assert_eq!(PathBuf::from(&r2.folder), dir);
    assert_eq!(r2.sorted_into, None);
    assert!(!r2.sort_fallback);

    // 3. Deferred probe classifies from Content-Type / Content-Disposition before writing bytes.
    let port = serve_bytes(b"hello-audio", Some("attachment; filename=\"track.mp3\""), "audio/mpeg").await;
    let a3 = dl
        .add(&format!("http://127.0.0.1:{port}/download?id=7"), "{}")
        .unwrap();
    let mut finished = None;
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(5) {
        if let Some(rec) = dl.inner.lock().records.get(&a3.id).cloned() {
            if rec.state == State::Finished {
                finished = Some(rec);
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let r3 = finished.expect("deferred sort download finished");
    assert_eq!(PathBuf::from(&r3.folder), dir.join("Tunes"));
    assert_eq!(r3.sorted_into.as_deref(), Some("Tunes"));
    assert!(!r3.sort_fallback);
    assert!(final_path(&dir.join("Tunes"), "track.mp3").is_file());

    // 4. Unwritable type folder falls back cleanly when probe/first-byte resolves it (never at Add).
    std::fs::write(dir.join("Documents"), b"blocker").unwrap();
    let a4 = dl
        .add("http://127.0.0.1:9/z", r#"{"paused":true,"name":"book.pdf"}"#)
        .unwrap();
    let r4_pre = dl.inner.lock().records.get(&a4.id).cloned().unwrap();
    assert!(r4_pre.sort_pending);
    assert!(!r4_pre.sort_fallback);
    dl.finalize_pending_sort(&a4.id, "book.pdf", None).unwrap();
    let r4 = dl.inner.lock().records.get(&a4.id).cloned().unwrap();
    assert_eq!(PathBuf::from(&r4.folder), dir);
    assert_eq!(r4.sorted_into.as_deref(), Some("Documents"));
    assert!(r4.sort_fallback);

    let _ = std::fs::remove_dir_all(&dir);
}
