use super::*;

#[test]
fn address_in_use_is_detected_case_insensitively() {
    assert!(is_addr_in_use("error starting TCP listener: Address already in use (os error 98)"));
    assert!(is_addr_in_use("address already in use"));
    assert!(!is_addr_in_use("permission denied"));
}

#[test]
fn busy_port_warning_matches_the_contract() {
    assert_eq!(
        busy_port_warning(6881),
        "Port 6881 is used by another app, so Maglev picked a free port for now. Change it in Settings > Network > Incoming port if you need a fixed one."
    );
}

#[test]
fn warnings_join_with_a_space() {
    assert_eq!(join_warnings(None, "b".into()), "b");
    assert_eq!(join_warnings(Some("a.".into()), "b".into()), "a. b");
}

#[test]
fn free_port_config_changes_only_the_port() {
    let mut cfg = NativeConfig::default();
    cfg.listen_port = 6881;
    cfg.enable_upnp = !cfg.enable_upnp;
    cfg.download_limit_bps = 1234;
    let retry = free_port_config(&cfg);
    assert_eq!(retry.listen_port, 0);
    let mut expect = cfg.clone();
    expect.listen_port = 0;
    assert_eq!(retry, expect);
    assert_eq!(cfg.listen_port, 6881);
}

#[test]
fn session_start_error_keeps_the_busy_port_message_when_retry_fails() {
    let e = session_start_error("Address already in use");
    assert!(e.message.contains("already in use"));
    assert!(session_start_error("boom").message.contains("couldn't start"));
}

// A magnet's `xs` link is untrusted: it is never fetched over http or from the local network.
#[test]
fn a_magnet_exact_source_is_never_fetched_from_http_or_the_local_network() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    for url in [
        "http://example.com/a.torrent",
        "https://127.0.0.1/a.torrent",
        "https://192.168.1.1/a.torrent",
        "https://localhost/a.torrent",
        "https://[::1]/a.torrent",
        "https://127.1/a.torrent",
        "https://0x7f.0.0.1/a.torrent",
        "https://198.18.0.1/a.torrent",
        "ftp://example.com/a.torrent",
    ] {
        assert!(rt.block_on(super::add::fetch_exact_source(url, None)).is_err(), "{url} was fetched");
    }
    // Behind a proxy the name is resolved by the proxy, so the link is skipped rather than fetched unchecked.
    assert!(rt.block_on(super::add::fetch_exact_source("https://example.com/a.torrent", Some("socks5h://127.0.0.1:9"))).is_err());

    // A .torrent's `url-list` is as untrusted as a magnet's `ws`: local, http and credentialed seeds are dropped, and
    // the client the seed workers use refuses plain http (an IP literal skips the name resolver, so https only is
    // what stops it).
    let list = ["http://192.168.1.1/f", "http://127.0.0.1:8080/", "https://10.0.0.5/", "https://localhost/x",
        "https://user:pw@mirror.example.org/", "http://mirror.example.org/", "https://[::1]/", "https://198.18.0.1/", "https://[2001:db8::1]/", "https://mirror.example.org/pub/"];
    let mut bytes = b"d4:infod6:lengthi1e4:name1:a12:piece lengthi16384e6:pieces20:AAAAAAAAAAAAAAAAAAAAe8:url-listl".to_vec();
    for u in list {
        bytes.extend_from_slice(format!("{}:{}", u.len(), u).as_bytes());
    }
    bytes.extend_from_slice(b"ee");
    let kept = super::add::web_seeds_for(&["https://magnet.example.org/".to_string(), "https://192.168.1.1/".to_string(), "https://203.0.113.9/".to_string()], &bytes);
    assert_eq!(kept, vec!["https://magnet.example.org/".to_string(), "https://mirror.example.org/pub/".to_string()]);

    rt.block_on(async {
        let client = super::add::public_https_client(None, Some(Duration::from_secs(5))).unwrap();
        for url in ["http://localhost:9/", "http://127.0.0.1:9/", "http://mirror.example.org/"] {
            assert!(client.get(url).send().await.is_err(), "{url} was requested");
        }
    });
}

#[test]
fn file_urls_escape_url_syntax_characters() {
    assert_eq!(file_url("/a/b.txt"), "file:///a/b.txt");
    assert_eq!(file_url("/a b/c#d?e%f"), "file:///a%20b/c%23d%3Fe%25f");
}

#[test]
fn web_seed_host_drops_scheme_path_and_credentials() {
    assert_eq!(web_seed_host("https://mirror.example.org/pub/x.iso"), "mirror.example.org");
    assert_eq!(web_seed_host("http://u:p@host.test:8080/a?b=1"), "host.test:8080");
    assert_eq!(web_seed_host("http://[::1]:80/"), "[::1]:80");
    assert_eq!(web_seed_host("http://host.test"), "host.test");
}

#[test]
fn rates_need_a_sample_at_least_200ms_old() {
    let t0 = Instant::now();
    assert_eq!(rates_since(None, t0, 100, 50), (0, 0));
    assert_eq!(rates_since(Some(&(0, 0, t0)), t0, 100, 50), (0, 0));
    let later = t0 + Duration::from_secs(2);
    assert_eq!(rates_since(Some(&(100, 0, t0)), later, 300, 40), (100, 20));
}

#[test]
fn bps_zero_means_unlimited_and_large_values_clamp() {
    assert!(nonzero_bps(0).is_none());
    assert_eq!(nonzero_bps(1000).unwrap().get(), 1000);
    assert_eq!(nonzero_bps(u64::MAX).unwrap().get(), u32::MAX);
}

#[test]
fn apply_meta_action_skips_when_user_gen_changed() {
    let mut m = TorrentMeta::default();
    m.paused_by = Some(PAUSED_BY_USER.to_string());
    m.user_gen = 2;
    // Stale snapshot (gen 1) must not relabel a user pause as wifi_only or resume it.
    assert!(!apply_meta_action(
        &mut m,
        1,
        &Action::Pause { id: "a".into(), reason: "wifi_only".into() }
    ));
    assert_eq!(m.paused_by.as_deref(), Some(PAUSED_BY_USER));
    assert!(!apply_meta_action(&mut m, 1, &Action::Resume { id: "a".into() }));
    assert_eq!(m.paused_by.as_deref(), Some(PAUSED_BY_USER));
    assert!(!apply_meta_action(&mut m, 1, &Action::Queue { id: "a".into() }));
    assert!(!m.queued);
    assert!(!apply_meta_action(&mut m, 1, &Action::Park { id: "a".into() }));
    assert_eq!(m.paused_by.as_deref(), Some(PAUSED_BY_USER));

    // Matching generation applies cleanly.
    assert!(apply_meta_action(&mut m, 2, &Action::Queue { id: "a".into() }));
    assert_eq!(m.paused_by, None);
    assert!(m.queued);
    assert!(apply_meta_action(
        &mut m,
        2,
        &Action::Pause { id: "a".into(), reason: "wifi_only".into() }
    ));
    assert_eq!(m.paused_by.as_deref(), Some("wifi_only"));
    assert!(!m.queued);
}

#[test]
fn rules_apply_promptly_to_other_torrents_while_a_move_runs() {
    let base = std::env::temp_dir().join(format!("maglev-move-rules-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let sess = base.join("session");
    let dl = base.join("dl");
    std::fs::create_dir_all(&sess).unwrap();
    std::fs::create_dir_all(&dl).unwrap();

    let cfg = r#"{"listen_port":0,"enable_upnp":false,"enable_dht":false,"enable_lsd":false}"#;
    let engine = MaglevEngine::new(cfg, sess.to_str().unwrap(), dl.to_str().unwrap()).unwrap();
    engine.set_transfers_allowed(true, STARTUP_HOLD).unwrap();

    // Single-file local torrents with no trackers, so no network traffic runs.
    let add = |file: &str, bencoded: &[u8], queued: bool| -> String {
        let tpath = base.join(file);
        std::fs::write(&tpath, bencoded).unwrap();
        let resolved = engine
            .run(
                Duration::from_secs(10),
                engine.resolve_source(&Source::File(tpath.to_string_lossy().into_owned()), "", None),
            )
            .unwrap()
            .unwrap();
        let id = resolved.info_hash.clone();
        // Like a real add, stamp `added_at`. With the default 0 a governance tick that lands between this
        // insert and the add taking effect treats the entry as an orphan, sweeps it, and then rebuilds it
        // from the paused handle as a user pause.
        engine.meta.lock().insert(
            &id,
            TorrentMeta { added_at: now_secs(), timing: Timing::new(), queued, ..Default::default() },
        );
        engine
            .run(Duration::from_secs(10), engine.add_resolved(&resolved, &AddOptions::default()))
            .unwrap()
            .unwrap();
        id
    };
    let tid = add(
        "a.torrent",
        b"d4:infod6:lengthi16384e4:name5:a.bin12:piece lengthi16384e6:pieces20:01234567890123456789ee",
        true,
    );
    let mid = add(
        "b.torrent",
        b"d4:infod6:lengthi16384e4:name5:b.bin12:piece lengthi16384e6:pieces20:abcdefghijabcdefghijee",
        false,
    );
    assert_ne!(tid, mid);
    assert_eq!(engine.meta.lock().get(&tid).and_then(|m| m.paused_by.as_deref()), None);

    // The state a real move holds while it copies: the torrent is marked MOVING, its handle was paused
    // under the tick lock, and the tick lock has been let go (do_move's first locked step, then the copy).
    let (_, mhash) = MaglevEngine::parse_id(&mid).unwrap();
    let mh = engine.find(mhash).unwrap();
    engine.moves.lock().insert(
        mid.clone(),
        Arc::new(MoveEntry {
            progress: Arc::new(MoveProgress::new(16384)),
            name: "b.bin".to_string(),
            total_bytes: 16384,
            progress_bytes: 0,
            finished: false,
            folder: dl.to_string_lossy().into_owned(),
        }),
    );
    engine
        .run(OP_TIMEOUT, async {
            let _tick = engine.tick_lock.lock().await;
            engine.ensure_paused(&mh).await;
        })
        .unwrap();
    engine.meta.lock().update(&mid, |m| m.health = Some(HEALTH_STORAGE_FULL.to_string()));

    // Rules reach the other torrent at once, not after the copy (OP_TIMEOUT is 20 s).
    let quick = Duration::from_secs(5);
    let started = Instant::now();
    engine.set_transfers_allowed(false, "vpn_required").unwrap();
    assert!(started.elapsed() < quick, "a rule waited {:?}", started.elapsed());
    assert_eq!(
        engine.meta.lock().get(&tid).and_then(|m| m.paused_by.as_deref()),
        Some("vpn_required"),
    );

    let started = Instant::now();
    engine.set_transfers_allowed(true, "vpn_required").unwrap();
    assert!(started.elapsed() < quick, "a rule waited {:?}", started.elapsed());
    assert_eq!(
        engine.meta.lock().get(&tid).and_then(|m| m.paused_by.as_deref()),
        None,
    );

    // The copy frees space on the old folder, so the free-space poll may try to clear storage_full.
    // That must not restart the torrent mid-copy: it is refused and the tag stays.
    let busy = |r: Result<(), EngineError>| matches!(r, Err(e) if e.code == ErrorCode::Unsupported);
    assert!(busy(engine.set_health(&mid, "").map(|_| ())));
    assert_eq!(
        engine.meta.lock().get(&mid).and_then(|m| m.health.clone()).as_deref(),
        Some(HEALTH_STORAGE_FULL),
    );
    // Every path that takes the tick lock and then touches the handle checks for the move after the lock.
    // The file scan's recheck (files came back) is one of them.
    assert!(busy(engine.run(OP_TIMEOUT, engine.recheck_async(&mid, mhash, &mh, None, None, false)).unwrap()));
    assert!(busy(engine.run(OP_TIMEOUT, engine.restart_peer_sources(&mid, &mh)).unwrap()));
    assert!(busy(
        engine
            .run(OP_TIMEOUT, engine.with_paused(&mid, &mh, || Ok::<(), String>(())))
            .unwrap()
    ));
    assert!(engine.find(mhash).is_some(), "the moving torrent was forgotten");

    engine.moves.lock().clear();
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn magnet_pending_captures_sort_setting_at_add_time() {
    let base = std::env::temp_dir().join(format!("maglev-magnet-sort-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let sess = base.join("session");
    let dl = base.join("dl");
    std::fs::create_dir_all(&sess).unwrap();
    std::fs::create_dir_all(&dl).unwrap();

    let cfg = r#"{"listen_port":0,"enable_upnp":false,"enable_dht":false,"enable_lsd":false,"sort_by_type":{"enabled":true}}"#;
    let engine = MaglevEngine::new(cfg, sess.to_str().unwrap(), dl.to_str().unwrap()).unwrap();
    let added = engine
        .add_torrent("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567", r#"{"paused":true}"#)
        .unwrap();
    let off_cfg = r#"{"listen_port":0,"enable_upnp":false,"enable_dht":false,"enable_lsd":false,"sort_by_type":{"enabled":false}}"#;
    engine.apply_config(off_cfg).unwrap();
    let pending_sort = engine
        .meta
        .lock()
        .get(&added.id)
        .and_then(|m| m.pending.as_ref().and_then(|p| p.sort));
    assert_eq!(pending_sort, Some(true));

    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

fn debrid_test_engine(name: &str) -> (Arc<MaglevEngine>, std::path::PathBuf) {
    let base = std::env::temp_dir().join(format!("maglev-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let sess = base.join("session");
    let dl = base.join("dl");
    std::fs::create_dir_all(&sess).unwrap();
    std::fs::create_dir_all(&dl).unwrap();
    let cfg = r#"{"listen_port":0,"enable_upnp":false,"enable_dht":false,"enable_lsd":false}"#;
    (MaglevEngine::new(cfg, sess.to_str().unwrap(), dl.to_str().unwrap()).unwrap(), base)
}

fn debrid_job(n: u32, phase: crate::debrid::machine::Phase) -> crate::debrid::machine::Job {
    let hash = format!("{n:040x}");
    let mut j = crate::debrid::machine::Job::new(
        format!("dj_test_{n}"),
        crate::debrid::Service::TorBox,
        format!("magnet:?xt=urn:btih:{hash}"),
        hash,
        now_secs(),
    );
    j.phase = phase;
    j
}

// The snapshot (`list`) and "Download with Maglev instead" ran into each other: one held `meta` and waited for the
// job store, the other the reverse. Both run in a loop here; a deadlock fails on the timeout instead of hanging.
#[test]
fn list_and_a_debrid_hand_over_never_deadlock() {
    let (engine, base) = debrid_test_engine("debrid-abba");
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (tx, rx) = std::sync::mpsc::channel();
    let lister = {
        let (e, done) = (engine.clone(), done.clone());
        std::thread::spawn(move || {
            while !done.load(std::sync::atomic::Ordering::SeqCst) {
                e.list().unwrap();
            }
        })
    };
    let hander = {
        let e = engine.clone();
        std::thread::spawn(move || {
            for n in 1..=150 {
                let j = debrid_job(n, crate::debrid::machine::Phase::Ask);
                let id = j.id.clone();
                e.debrid.insert_for_test(j);
                e.debrid.hand_to_torrent(&id).unwrap();
            }
            let _ = tx.send(());
        })
    };
    let finished = rx.recv_timeout(Duration::from_secs(60));
    done.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(finished.is_ok(), "list and hand_to_torrent deadlocked");
    hander.join().unwrap();
    lister.join().unwrap();
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

// A .torrent file shows its hash only once read: one a debrid job already fetches is refused like its magnet.
#[test]
fn a_torrent_file_a_debrid_job_owns_is_refused() {
    let (engine, base) = debrid_test_engine("debrid-file-dup");
    let bytes: &[u8] = b"d4:infod6:lengthi16384e4:name5:a.bin12:piece lengthi16384e6:pieces20:01234567890123456789ee";
    let tpath = base.join("a.torrent");
    std::fs::write(&tpath, bytes).unwrap();
    let resolved = engine
        .run(Duration::from_secs(10), engine.resolve_source(&Source::File(tpath.to_string_lossy().into_owned()), "", None))
        .unwrap()
        .unwrap();
    let mut j = debrid_job(1, crate::debrid::machine::Phase::Cloud);
    j.infohash = resolved.info_hash.to_ascii_lowercase();
    engine.debrid.insert_for_test(j);
    let err = match engine.add_torrent(&tpath.to_string_lossy(), r#"{"paused":true}"#) {
        Err(e) => e,
        Ok(_) => panic!("the .torrent file was added beside its debrid job"),
    };
    assert_eq!(err.code, ErrorCode::Duplicate);
    assert_eq!(err.message, EngineError::duplicate_in_debrid("x").message);
    assert!(engine.meta.lock().get(&resolved.info_hash.to_ascii_lowercase()).is_none());
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

/// A single-file `.torrent` whose file is already in `dl`, read-only: an earlier install's file, as this
/// install sees it (it can't be opened for writing). Returns the torrent's path, its id and the file.
#[cfg(unix)]
fn foreign_setup(engine: &Arc<MaglevEngine>, base: &Path) -> (PathBuf, String, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let bytes: &[u8] = b"d4:infod6:lengthi16384e4:name5:f.bin12:piece lengthi16384e6:pieces20:ffffffffffffffffffffee";
    let tpath = base.join("f.torrent");
    std::fs::write(&tpath, bytes).unwrap();
    let resolved = engine
        .run(Duration::from_secs(10), engine.resolve_source(&Source::File(tpath.to_string_lossy().into_owned()), "", None))
        .unwrap()
        .unwrap();
    let file = base.join("dl").join("f.bin");
    std::fs::write(&file, b"old").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o444)).unwrap();
    (tpath, resolved.info_hash.to_ascii_lowercase(), file)
}

#[cfg(unix)]
fn unlock(file: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o644));
}

// An earlier install's file in the torrent's folder: the add holds the torrent for the user's choice. No numbered
// folder, nothing in the session, the file untouched. The same folder is refused; another folder adds it there.
#[cfg(unix)]
#[test]
fn a_foreign_file_holds_the_torrent_until_a_folder_is_picked() {
    let (engine, base) = debrid_test_engine("foreign-hold");
    // As the app does after its first governance pass: otherwise the add at the end is (rightly) held by it.
    engine.set_transfers_allowed(true, STARTUP_HOLD).unwrap();
    let (tpath, id, file) = foreign_setup(&engine, &base);
    if can_open_for_write(&file) {
        // Running as root: read-only files are still writable, so there is nothing to check.
        unlock(&file);
        let _ = engine.shutdown();
        let _ = std::fs::remove_dir_all(&base);
        return;
    }
    let dl = base.join("dl");
    let opts = serde_json::json!({ "output_folder": dl.to_string_lossy(), "sort": false }).to_string();
    let added = engine.add_torrent(&tpath.to_string_lossy(), &opts).unwrap();
    assert_eq!(added.needs_choice.as_deref(), Some(HEALTH_FILES_FOREIGN));
    let (_, hash) = MaglevEngine::parse_id(&id).unwrap();
    assert!(engine.find(hash).is_none(), "a held torrent never enters the session");
    assert!(!dl.join("f.bin (1)").exists(), "no numbered folder");
    assert_eq!(std::fs::read(&file).unwrap(), b"old");
    assert!(held_torrent_path(&engine.session_dir, &id).exists());
    {
        let meta = engine.meta.lock();
        let m = meta.get(&id).unwrap();
        assert_eq!(m.health.as_deref(), Some(HEALTH_FILES_FOREIGN));
        let p = m.pending.as_ref().unwrap();
        assert!(p.folder_exact && p.total_bytes == 16384);
        let (state, by, _) = pending_view(m.health.as_deref(), m.paused_by.as_deref(), false, None, now_ms());
        assert_eq!((state, by.as_deref()), (TorrentState::Paused, Some(HEALTH_FILES_FOREIGN)));
    }
    // A user Pause (Pause all reaches it the same way) leaves the hold's own tag, so Pick a folder still starts it.
    engine.pause(&id).unwrap();
    assert_eq!(engine.meta.lock().get(&id).unwrap().paused_by.as_deref(), Some(HEALTH_FILES_FOREIGN));
    // Only `folder` answers a held torrent, and its own folder again is refused.
    assert_eq!(engine.resolve_files(&id, "again", "[0]", "").unwrap_err().code, ErrorCode::InvalidArgument);
    let same = engine.resolve_files(&id, "folder", "[]", &dl.to_string_lossy()).unwrap_err();
    assert_eq!(same.code, ErrorCode::Permission);
    assert!(same.message.contains("holds the old files"), "{}", same.message);
    assert_eq!(engine.meta.lock().get(&id).unwrap().health.as_deref(), Some(HEALTH_FILES_FOREIGN));
    // The type folder recorded when it was held survives the add that follows the choice.
    engine.meta.lock().update(&id, |m| m.sorted_into = Some("Movies".to_string()));
    // Another folder: the torrent is added there, and the old folder is remembered for the page.
    let other = base.join("other");
    std::fs::create_dir_all(&other).unwrap();
    engine.resolve_files(&id, "folder", "[]", &other.to_string_lossy()).unwrap();
    {
        let meta = engine.meta.lock();
        let m = meta.get(&id).unwrap();
        assert_eq!(m.health, None);
        assert_eq!(m.old_folder.as_deref(), Some(dl.to_string_lossy().as_ref()));
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while engine.find(hash).is_none() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    let h = engine.find(hash).expect("added at the picked folder");
    assert_eq!(h.output_folder(), other.as_path());
    assert_eq!(std::fs::read(&file).unwrap(), b"old", "the earlier install's file stays as it was");
    // The record is written right after the add; give it a moment.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while engine.meta.lock().get(&id).is_some_and(|m| m.pending.is_some()) && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    {
        let meta = engine.meta.lock();
        let m = meta.get(&id).unwrap();
        assert!(m.pending.is_none());
        assert_eq!(m.sorted_into.as_deref(), Some("Movies"));
        assert_eq!(m.paused_by, None, "nothing left it paused");
    }
    assert!(!held_torrent_path(&engine.session_dir, &id).exists(), "the saved copy is gone once added");
    unlock(&file);
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

// An add records whether its files were already on disk, before librqbit opens them: a batch's Undo keeps
// them then. A torrent whose file is new says false; one added over a file of its name says true.
#[test]
fn an_add_records_whether_its_files_were_already_on_disk() {
    let (engine, base) = debrid_test_engine("files-were-there");
    let dl = base.join("dl");
    std::fs::create_dir_all(&dl).unwrap();
    let opts = serde_json::json!({ "output_folder": dl.to_string_lossy(), "sort": false }).to_string();
    let mut seen = Vec::new();
    for (name, there) in [("n.bin", false), ("o.bin", true)] {
        let bytes = format!("d4:infod6:lengthi16384e4:name5:{name}12:piece lengthi16384e6:pieces20:ffffffffffffffffffffee");
        let tpath = base.join(format!("{name}.torrent"));
        std::fs::write(&tpath, bytes).unwrap();
        if there {
            std::fs::write(dl.join(name), vec![7u8; 16384]).unwrap();
        }
        let added = engine.add_torrent(&tpath.to_string_lossy(), &opts).unwrap();
        assert!(added.needs_choice.is_none());
        seen.push(engine.meta.lock().get(&added.id).and_then(|m| m.files_were_there));
        let list = engine.list().unwrap();
        let row = list["torrents"].as_array().unwrap().iter().find(|t| t["id"] == added.id.as_str()).unwrap().clone();
        assert_eq!(row["files_were_there"], serde_json::json!(there), "the list sends it");
    }
    assert_eq!(seen, vec![Some(false), Some(true)]);
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

// A folder in staging mode is added with `keep_missing_files`: librqbit's check ends without making an empty file for a
// file that isn't there, so the user's own copy read into staging afterwards is not turned away by a file librqbit
// just made. Without the option the empty file is made at the add, as before.
#[test]
fn keep_missing_files_leaves_a_missing_file_missing_after_the_check() {
    let (engine, base) = debrid_test_engine("keep-missing");
    let dl = base.join("dl");
    std::fs::create_dir_all(&dl).unwrap();
    for (name, keep) in [("k.bin", true), ("m.bin", false)] {
        let bytes = format!("d4:infod6:lengthi16384e4:name5:{name}12:piece lengthi16384e6:pieces20:kkkkkkkkkkkkkkkkkkkkee");
        let tpath = base.join(format!("{name}.torrent"));
        std::fs::write(&tpath, bytes).unwrap();
        let opts = serde_json::json!({ "output_folder": dl.to_string_lossy(), "sort": false, "keep_missing_files": keep }).to_string();
        let added = engine.add_torrent(&tpath.to_string_lossy(), &opts).unwrap();
        assert!(added.needs_choice.is_none());
        let h = wait_added(&engine, MaglevEngine::parse_id(&added.id).unwrap().1).expect("added");
        engine.run(Duration::from_secs(20), h.wait_until_initialized()).unwrap().unwrap();
        assert_eq!(dl.join(name).exists(), !keep, "{name}");
    }
    // An empty file has no pieces for a write to make it, so it is still created with the option on.
    let multi = b"d4:infod5:filesld6:lengthi16384e4:pathl5:a.bineed6:lengthi0e4:pathl5:e.bineee4:name3:dir12:piece lengthi16384e6:pieces20:aaaaaaaaaaaaaaaaaaaaee";
    let tpath = base.join("dir.torrent");
    std::fs::write(&tpath, multi).unwrap();
    let opts = serde_json::json!({ "output_folder": dl.to_string_lossy(), "sort": false, "keep_missing_files": true }).to_string();
    let added = engine.add_torrent(&tpath.to_string_lossy(), &opts).unwrap();
    let h = wait_added(&engine, MaglevEngine::parse_id(&added.id).unwrap().1).expect("added");
    engine.run(Duration::from_secs(20), h.wait_until_initialized()).unwrap().unwrap();
    assert!(!dl.join("dir").join("a.bin").exists(), "a.bin stays missing");
    assert!(dl.join("dir").join("e.bin").exists(), "empty e.bin is created");
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

/// Waits until the torrent with `hash` is in the session, up to 20 seconds.
fn wait_added(engine: &Arc<MaglevEngine>, hash: Id20) -> Option<Handle20> {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(h) = engine.find(hash) {
            return Some(h);
        }
        if std::time::Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

// A file of the same name that is bigger than the torrent's file is never cut: librqbit would set it to the
// torrent's length before checking a piece. The torrent is held for the user's choice instead, with a reason
// the page can show; its own folder is refused again, and a folder without the file adds it there.
#[test]
fn a_longer_file_of_the_same_name_is_never_cut_and_holds_the_torrent() {
    let (engine, base) = debrid_test_engine("longer-hold");
    let bytes: &[u8] = b"d4:infod6:lengthi16384e4:name5:l.bin12:piece lengthi16384e6:pieces20:llllllllllllllllllllee";
    let tpath = base.join("l.torrent");
    std::fs::write(&tpath, bytes).unwrap();
    let dl = base.join("dl");
    let file = dl.join("l.bin");
    let theirs = vec![7u8; 20_000];
    std::fs::write(&file, &theirs).unwrap();
    let opts = serde_json::json!({ "output_folder": dl.to_string_lossy(), "sort": false }).to_string();
    let added = engine.add_torrent(&tpath.to_string_lossy(), &opts).unwrap();
    assert_eq!(added.needs_choice.as_deref(), Some(HEALTH_FILES_FOREIGN));
    assert_eq!(added.hold_reason.as_deref(), Some(HOLD_LONGER));
    let id = added.id.clone();
    let (_, hash) = MaglevEngine::parse_id(&id).unwrap();
    assert!(engine.find(hash).is_none(), "a held torrent never enters the session");
    assert_eq!(std::fs::read(&file).unwrap(), theirs, "the bigger file is untouched");
    {
        let meta = engine.meta.lock();
        let m = meta.get(&id).unwrap();
        assert_eq!(m.health.as_deref(), Some(HEALTH_FILES_FOREIGN));
        assert_eq!(hold_reason_of(m).as_deref(), Some(HOLD_LONGER));
    }
    {
        let meta = engine.meta.lock();
        let m = meta.get(&id).unwrap();
        let snap = engine.pending_snapshot(&id, m, m.pending.as_ref().unwrap());
        assert_eq!(snap.hold_reason.as_deref(), Some(HOLD_LONGER));
    }
    // Its own folder again would cut the same file.
    let same = engine.resolve_files(&id, "folder", "[]", &dl.to_string_lossy()).unwrap_err();
    assert_eq!(same.code, ErrorCode::Permission);
    assert!(same.message.contains("bigger file"), "{}", same.message);
    // Another folder that also has a bigger file of that name is refused the same way.
    let busy = base.join("busy");
    std::fs::create_dir_all(&busy).unwrap();
    std::fs::write(busy.join("l.bin"), vec![1u8; 16_385]).unwrap();
    let err = engine.resolve_files(&id, "folder", "[]", &busy.to_string_lossy()).unwrap_err();
    assert_eq!((err.code, err.message.clone()), (ErrorCode::Permission, longer_folder_error().message));
    assert_eq!(std::fs::read(busy.join("l.bin")).unwrap().len(), 16_385);
    // An empty folder: added there, and the reason goes with the hold.
    let other = base.join("other");
    std::fs::create_dir_all(&other).unwrap();
    engine.resolve_files(&id, "folder", "[]", &other.to_string_lossy()).unwrap();
    assert!(engine.meta.lock().get(&id).unwrap().hold_reason.is_none());
    let h = wait_added(&engine, hash).expect("added at the picked folder");
    assert_eq!(h.output_folder(), other.as_path());
    assert_eq!(std::fs::read(&file).unwrap(), theirs, "the bigger file stays as it was");
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

// A file of the same length, or a shorter one, is added as before: growing a file loses nothing, and librqbit
// checks the pieces already in it. A bigger file the user skipped is never opened, so it doesn't hold the torrent.
#[test]
fn equal_or_shorter_files_and_skipped_files_add_as_before() {
    let (engine, base) = debrid_test_engine("longer-fine");
    let dl = base.join("dl");
    let add = |tname: &str, bytes: &[u8], extra: serde_json::Value| {
        let tpath = base.join(tname);
        std::fs::write(&tpath, bytes).unwrap();
        let mut opts = serde_json::json!({ "output_folder": dl.to_string_lossy(), "sort": false });
        for (k, v) in extra.as_object().unwrap() {
            opts[k] = v.clone();
        }
        engine.add_torrent(&tpath.to_string_lossy(), &opts.to_string()).unwrap()
    };
    // Same length.
    std::fs::write(dl.join("e.bin"), vec![0u8; 16_384]).unwrap();
    let eq = add(
        "e.torrent",
        b"d4:infod6:lengthi16384e4:name5:e.bin12:piece lengthi16384e6:pieces20:eeeeeeeeeeeeeeeeeeeeee",
        serde_json::json!({}),
    );
    assert!(eq.needs_choice.is_none() && eq.hold_reason.is_none());
    assert!(wait_added(&engine, MaglevEngine::parse_id(&eq.id).unwrap().1).is_some());
    // Shorter.
    std::fs::write(dl.join("s.bin"), b"short").unwrap();
    let short = add(
        "s.torrent",
        b"d4:infod6:lengthi16384e4:name5:s.bin12:piece lengthi16384e6:pieces20:ssssssssssssssssssssee",
        serde_json::json!({}),
    );
    assert!(short.needs_choice.is_none());
    assert!(wait_added(&engine, MaglevEngine::parse_id(&short.id).unwrap().1).is_some());
    // Two files; the bigger `b.bin` sits in the folder but only `a.bin` is downloaded.
    let pack = dl.join("pack");
    std::fs::create_dir_all(&pack).unwrap();
    let theirs = vec![9u8; 40_000];
    std::fs::write(pack.join("b.bin"), &theirs).unwrap();
    let multi: &[u8] = b"d4:infod5:filesld6:lengthi16384e4:pathl5:a.bineed6:lengthi16384e4:pathl5:b.bineee4:name4:pack12:piece lengthi16384e6:pieces40:aaaaaaaaaaaaaaaaaaaabbbbbbbbbbbbbbbbbbbbee";
    let skipped = add("p.torrent", multi, serde_json::json!({ "only_files": [0] }));
    assert!(skipped.needs_choice.is_none(), "a skipped file never holds the torrent");
    assert!(wait_added(&engine, MaglevEngine::parse_id(&skipped.id).unwrap().1).is_some());
    assert_eq!(std::fs::read(pack.join("b.bin")).unwrap(), theirs, "the skipped file is untouched");
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

// A torrent named with spaces around it, added without a folder: the folder the check looked at is the one it
// is written in, not a spaced twin librqbit would pick for itself.
#[test]
fn a_name_with_spaces_is_written_where_it_was_checked() {
    let (engine, base) = debrid_test_engine("longer-spaced");
    let dl = base.join("dl");
    let multi: &[u8] = b"d4:infod5:filesld6:lengthi16384e4:pathl5:a.bineed6:lengthi16384e4:pathl5:b.bineee4:name6: Pack 12:piece lengthi16384e6:pieces40:aaaaaaaaaaaaaaaaaaaabbbbbbbbbbbbbbbbbbbbee";
    let tpath = base.join("sp.torrent");
    std::fs::write(&tpath, multi).unwrap();
    let added = engine.add_torrent(&tpath.to_string_lossy(), &serde_json::json!({ "sort": false }).to_string()).unwrap();
    assert!(added.needs_choice.is_none());
    let h = wait_added(&engine, MaglevEngine::parse_id(&added.id).unwrap().1).expect("added");
    assert_eq!(h.output_folder(), dl.join("Pack").as_path());
    // No name at all: librqbit would write under the longest file's name, the check looked at `Unnamed torrent`.
    let unnamed: &[u8] = b"d4:infod5:filesld6:lengthi16384e4:pathl5:c.bineed6:lengthi16384e4:pathl5:d.bineee12:piece lengthi16384e6:pieces40:ccccccccccccccccccccddddddddddddddddddddee";
    let upath = base.join("un.torrent");
    std::fs::write(&upath, unnamed).unwrap();
    let added = engine.add_torrent(&upath.to_string_lossy(), &serde_json::json!({ "sort": false }).to_string()).unwrap();
    assert!(added.needs_choice.is_none());
    let h = wait_added(&engine, MaglevEngine::parse_id(&added.id).unwrap().1).expect("added");
    assert_eq!(h.output_folder(), dl.join("Unnamed torrent").as_path());
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

// A second folder answer while the first one's add is still under way says so, instead of "gone".
#[test]
fn a_second_folder_answer_says_the_torrent_already_has_one() {
    let (engine, base) = debrid_test_engine("foreign-twice");
    let id = "1111111111111111111111111111111111111111".to_string();
    let pending = PendingAdd {
        source: held_torrent_path(&engine.session_dir, &id).to_string_lossy().into_owned(),
        name: None,
        only_files: None,
        output_folder: Some(base.join("picked").to_string_lossy().into_owned()),
        sequential: false,
        file_priorities: None,
        error: None,
        sort: Some(false),
        category: None,
        sort_folders: None,
        folder_exact: true,
        foreign_left: Vec::new(),
        total_bytes: 0,
    };
    engine
        .meta
        .lock()
        .insert(&id, TorrentMeta { added_at: now_secs(), pending: Some(pending), ..Default::default() });
    let err = engine.resolve_files(&id, "folder", "[]", &base.to_string_lossy()).unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidState);
    assert_eq!(err.message, "This torrent already has a folder.");
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

// Files skipped with per-file choices are never opened, so they don't count in a held torrent's checks.
#[test]
fn held_torrent_files_leave_out_skipped_files() {
    let bytes: &[u8] = b"d4:infod5:filesld6:lengthi8e4:pathl5:a.bineed6:lengthi8e4:pathl5:b.bineee4:name1:x12:piece lengthi16384e6:pieces20:01234567890123456789ee";
    let mut p = PendingAdd {
        source: String::new(),
        name: None,
        only_files: None,
        output_folder: None,
        sequential: false,
        file_priorities: Some(vec![crate::priority::FilePriorityEntry {
            index: 1,
            priority: crate::priority::FilePriority::Skip,
        }]),
        error: None,
        sort: None,
        category: None,
        sort_folders: None,
        folder_exact: true,
        foreign_left: Vec::new(),
        total_bytes: 0,
    };
    let (name, count, rel) = torrent_files(bytes, &p).unwrap();
    assert_eq!((name.as_str(), count, rel), ("x", 2, vec![("a.bin".to_string(), 8)]));
    p.file_priorities = None;
    p.only_files = Some(vec![1]);
    assert_eq!(torrent_files(bytes, &p).unwrap().2, vec![("b.bin".to_string(), 8)]);
    p.only_files = None;
    assert_eq!(torrent_files(bytes, &p).unwrap().2.len(), 2);
}

// Saved `.torrent` copies that no record reads any more are deleted at start; one still waiting stays.
#[test]
fn orphaned_held_copies_are_swept_at_start() {
    let base = std::env::temp_dir().join(format!("maglev-held-sweep-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let held = base.join("held");
    std::fs::create_dir_all(&held).unwrap();
    let mut meta = MetaStore::load(&base);
    let kept = held_torrent_path(&base, "aaaa");
    let orphan = held_torrent_path(&base, "bbbb");
    std::fs::write(&kept, b"x").unwrap();
    std::fs::write(&orphan, b"x").unwrap();
    meta.insert(
        "aaaa",
        TorrentMeta {
            pending: Some(PendingAdd {
                source: kept.to_string_lossy().into_owned(),
                name: None,
                only_files: None,
                output_folder: None,
                sequential: false,
                file_priorities: None,
                error: None,
                sort: None,
                category: None,
                sort_folders: None,
                folder_exact: true,
                foreign_left: Vec::new(),
                total_bytes: 0,
            }),
            ..Default::default()
        },
    );
    sweep_held_torrents(&base, &meta);
    assert!(kept.exists() && !orphan.exists());
    let _ = std::fs::remove_dir_all(&base);
}

// "Download directly" on a debrid job that meets an earlier install's files is a background add: held, no
// answer that asks (the hand-over returns only the id), and the folder can then be chosen, because the job
// that handed it over no longer owns it.
#[cfg(unix)]
#[test]
fn a_debrid_hand_over_onto_foreign_files_is_held() {
    let (engine, base) = debrid_test_engine("foreign-debrid");
    let (tpath, id, file) = foreign_setup(&engine, &base);
    if can_open_for_write(&file) {
        unlock(&file);
        let _ = engine.shutdown();
        let _ = std::fs::remove_dir_all(&base);
        return;
    }
    let mut j = debrid_job(7, crate::debrid::machine::Phase::Cloud);
    j.source = tpath.to_string_lossy().into_owned();
    j.infohash = id.clone();
    j.folder = base.join("dl").to_string_lossy().into_owned();
    let job_id = j.id.clone();
    engine.debrid.insert_for_test(j);
    assert!(engine.debrid.owns_hash(&id));
    assert_eq!(engine.debrid.hand_to_torrent(&job_id).unwrap(), id);
    let (_, hash) = MaglevEngine::parse_id(&id).unwrap();
    assert!(engine.find(hash).is_none());
    assert_eq!(engine.meta.lock().get(&id).unwrap().health.as_deref(), Some(HEALTH_FILES_FOREIGN));
    assert!(!engine.debrid.owns_hash(&id), "the job handed the torrent over");
    let other = base.join("other");
    std::fs::create_dir_all(&other).unwrap();
    engine.resolve_files(&id, "folder", "[]", &other.to_string_lossy()).unwrap();
    unlock(&file);
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

// A torrent a debrid job still fetches keeps its folder.
#[test]
fn a_folder_change_is_refused_while_a_debrid_job_owns_the_torrent() {
    let (engine, base) = debrid_test_engine("foreign-owned");
    let j = debrid_job(9, crate::debrid::machine::Phase::Cloud);
    let hash = j.infohash.clone();
    engine.debrid.insert_for_test(j);
    let err = engine.resolve_files(&hash, "folder", "[]", &base.to_string_lossy()).unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidState);
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn magnet_keeps_type_folder_name_from_add_time() {
    let base = std::env::temp_dir().join(format!("maglev-magnet-folder-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let sess = base.join("session");
    let dl = base.join("dl");
    std::fs::create_dir_all(&sess).unwrap();
    std::fs::create_dir_all(&dl).unwrap();

    let cfg = r#"{"listen_port":0,"enable_upnp":false,"enable_dht":false,"enable_lsd":false,"sort_by_type":{"enabled":true}}"#;
    let engine = MaglevEngine::new(cfg, sess.to_str().unwrap(), dl.to_str().unwrap()).unwrap();
    let added = engine
        .add_torrent("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567", r#"{"paused":true}"#)
        .unwrap();
    let renamed = r#"{"listen_port":0,"enable_upnp":false,"enable_dht":false,"enable_lsd":false,"sort_by_type":{"enabled":true,"folders":{"videos":"Films"}}}"#;
    engine.apply_config(renamed).unwrap();
    assert_eq!(engine.config.lock().sort_by_type.folders.videos, "Films");

    let frozen = engine
        .meta
        .lock()
        .get(&added.id)
        .and_then(|m| m.pending.as_ref().and_then(|p| p.sort_folders.clone()))
        .expect("folder names are kept with the pending add");
    let files = vec![crate::sort::PreviewFile { name: "clip.mp4".into(), size: 1 << 30 }];
    assert_eq!(pick_type_folder(&frozen, None, &files).as_deref(), Some("Videos"));
    assert_eq!(pick_type_folder(&frozen, Some("videos"), &files).as_deref(), Some("Videos"));
    let live = engine.config.lock().sort_by_type.folders.clone();
    assert_eq!(pick_type_folder(&live, None, &files).as_deref(), Some("Films"));

    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

// ---- files that were already Maglev's when the torrent was added -------------------------------------------------

/// SHA-1 of `data`, to build a torrent whose pieces really match the bytes written next to it.
fn sha1_of(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&((data.len() as u64) * 8).to_be_bytes());
    for chunk in msg.chunks(64) {
        let mut w = [0u32; 80];
        for (i, b) in chunk.chunks(4).enumerate() {
            w[i] = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = t;
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e]) {
            *x = x.wrapping_add(y);
        }
    }
    let mut out = [0u8; 20];
    for (i, x) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&x.to_be_bytes());
    }
    out
}

#[test]
fn the_test_sha1_matches_the_known_answer() {
    let hex: String = sha1_of(b"abc").iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(hex, "a9993e364706816aba3e25717850c26c9cd0d89d");
}

/// Three files of one piece each (16 KiB), named `a.bin`, `b.bin`, `c.bin`, in a torrent called `Show`.
fn three_file_torrent(pieces: &[Vec<u8>; 3]) -> Vec<u8> {
    let mut t = b"d4:infod5:filesl".to_vec();
    for name in ["a.bin", "b.bin", "c.bin"] {
        t.extend_from_slice(format!("d6:lengthi16384e4:pathl5:{name}ee").as_bytes());
    }
    t.extend_from_slice(b"e4:name4:Show12:piece lengthi16384e6:pieces60:");
    for p in pieces {
        t.extend_from_slice(&sha1_of(p));
    }
    t.extend_from_slice(b"ee");
    t
}

/// Adds the three-file torrent over what is already in `dl/Show`, and waits for the gate to be judged.
fn add_over_existing(
    name: &str,
    existing: &[(&str, Vec<u8>)],
) -> (Arc<MaglevEngine>, std::path::PathBuf, String, std::path::PathBuf) {
    let (engine, base) = debrid_test_engine(name);
    let pieces: [Vec<u8>; 3] = std::array::from_fn(|n| vec![n as u8 + 1; 16_384]);
    let dl = base.join("dl");
    let dir = dl.join("Show");
    std::fs::create_dir_all(&dir).unwrap();
    for (f, bytes) in existing {
        std::fs::write(dir.join(f), bytes).unwrap();
    }
    let tpath = base.join("s.torrent");
    std::fs::write(&tpath, three_file_torrent(&pieces)).unwrap();
    let opts = serde_json::json!({ "output_folder": dl.to_string_lossy(), "sort": false }).to_string();
    let added = engine.add_torrent(&tpath.to_string_lossy(), &opts).unwrap();
    assert!(added.needs_choice.is_none(), "Maglev's own files never hold the add");
    let (_, hash) = MaglevEngine::parse_id(&added.id).unwrap();
    wait_added(&engine, hash).expect("added");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let judged = engine.meta.lock().get(&added.id).is_some_and(|m| m.gate.is_empty());
        if judged {
            break;
        }
        assert!(Instant::now() < deadline, "the check never ended");
        let _ = engine.run(OP_TIMEOUT, engine.tick());
        std::thread::sleep(Duration::from_millis(100));
    }
    (engine, base, added.id, dir)
}

// Files of Maglev's own that all match continue with no question; the card counts them as ready.
#[test]
fn own_files_that_match_continue_without_a_question() {
    let right = vec![1u8; 16_384];
    let (engine, base, id, _) = add_over_existing("own-match", &[("a.bin", right)]);
    let meta = engine.meta.lock();
    let m = meta.get(&id).unwrap();
    assert_eq!(m.health, None);
    assert_eq!(m.ready, Some(ReadyFiles { ready: 1, of: 3 }));
    assert!(m.mismatch.is_empty());
    drop(meta);
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

// A file that is there, holds data and matches no piece is never written over: the torrent waits for Skip them or
// Replace. A file of zeros (what a torrent leaves when it never wrote to it) is not a question.
#[test]
fn a_file_that_matches_nothing_holds_the_torrent_and_skip_leaves_it_alone() {
    let theirs = vec![9u8; 16_384];
    let (engine, base, id, dir) = add_over_existing(
        "own-mismatch-skip",
        &[("a.bin", vec![1u8; 16_384]), ("b.bin", theirs.clone()), ("c.bin", vec![0u8; 16_384])],
    );
    {
        let meta = engine.meta.lock();
        let m = meta.get(&id).unwrap();
        assert_eq!(m.health.as_deref(), Some(HEALTH_FILES_MISMATCH));
        assert_eq!(m.mismatch, vec![1]);
        assert_eq!(m.ready, Some(ReadyFiles { ready: 1, of: 3 }));
        let h = engine.find(MaglevEngine::parse_id(&id).unwrap().1).unwrap();
        assert!(!is_running(rq_state(&h.stats())), "nothing is written before the answer");
        assert_eq!(mismatch_of(m), vec![1]);
    }
    assert_eq!(std::fs::read(dir.join("b.bin")).unwrap(), theirs);
    // Resume doesn't get around the question.
    assert_eq!(engine.resume(&id).unwrap_err().code, ErrorCode::Unsupported);
    // Another action is refused for a torrent that is not waiting.
    engine.resolve_files(&id, "skip_mismatch", "[]", "").unwrap();
    {
        let meta = engine.meta.lock();
        let m = meta.get(&id).unwrap();
        assert_eq!(m.health, None);
        assert!(m.mismatch.is_empty());
    }
    let h = engine.find(MaglevEngine::parse_id(&id).unwrap().1).unwrap();
    assert!(!h.only_files().unwrap().contains(&1), "the skipped file is left out");
    assert_eq!(std::fs::read(dir.join("b.bin")).unwrap(), theirs, "byte for byte as it was");
    assert_eq!(
        engine.resolve_files(&id, "skip_mismatch", "[]", "").unwrap_err().code,
        ErrorCode::InvalidState
    );
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn replace_deletes_the_file_that_matched_nothing_so_it_downloads_fresh() {
    let theirs = vec![9u8; 16_384];
    let (engine, base, id, dir) = add_over_existing("own-mismatch-replace", &[("b.bin", theirs.clone())]);
    assert_eq!(engine.meta.lock().get(&id).unwrap().health.as_deref(), Some(HEALTH_FILES_MISMATCH));
    engine.resolve_files(&id, "replace_mismatch", "[]", "").unwrap();
    let m = engine.meta.lock().get(&id).cloned().unwrap();
    assert_eq!(m.health, None);
    assert!(std::fs::read(dir.join("b.bin")).map(|b| b != theirs).unwrap_or(true), "the old bytes are gone");
    let h = engine.find(MaglevEngine::parse_id(&id).unwrap().1).unwrap();
    assert!(h.only_files().is_none_or(|o| o.contains(&1)), "it downloads again");
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

// ---- another app's files, taken over through the folder the user allowed ------------------------------------------

/// Stands in for Kotlin's provider side: opens read-only and deletes by path, as the provider's own process can.
struct PathIo;
impl ProviderIo for PathIo {
    fn open(&mut self, path: &str) -> Option<std::fs::File> {
        std::fs::File::open(path).ok()
    }
    fn delete(&mut self, path: &str) -> bool {
        std::fs::remove_file(path).is_ok()
    }
}

/// Adds the three-file torrent over files this process can read but not write (another app's, as Android sees it).
fn add_over_foreign(name: &str, theirs: &[(&str, Vec<u8>)]) -> (Arc<MaglevEngine>, std::path::PathBuf, String, std::path::PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let (engine, base) = debrid_test_engine(name);
    let pieces: [Vec<u8>; 3] = std::array::from_fn(|n| vec![n as u8 + 1; 16_384]);
    let dl = base.join("dl");
    let dir = dl.join("Show");
    std::fs::create_dir_all(&dir).unwrap();
    for (f, bytes) in theirs {
        std::fs::write(dir.join(f), bytes).unwrap();
        std::fs::set_permissions(dir.join(f), std::fs::Permissions::from_mode(0o444)).unwrap();
    }
    let tpath = base.join("s.torrent");
    std::fs::write(&tpath, three_file_torrent(&pieces)).unwrap();
    let opts = serde_json::json!({ "output_folder": dl.to_string_lossy(), "sort": false }).to_string();
    let added = engine.add_torrent(&tpath.to_string_lossy(), &opts).unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while engine.meta.lock().get(&added.id).and_then(|m| m.health.clone()).as_deref() != Some(HEALTH_FILES_FOREIGN) {
        assert!(Instant::now() < deadline, "never held");
        std::thread::sleep(Duration::from_millis(50));
    }
    (engine, base, added.id, dir)
}

// Continue: a matching file of another app's becomes Maglev's with the same bytes; one that matches nothing stays
// exactly as it was and is asked about once the torrent is added; no copy or journal is left behind.
#[test]
fn continue_takes_over_matching_files_and_leaves_the_rest_for_the_question() {
    let theirs = vec![9u8; 16_384];
    let (engine, base, id, dir) = add_over_foreign("take-over", &[("a.bin", vec![1u8; 16_384]), ("b.bin", theirs.clone())]);
    // Before anything is read the sheet's counts are there and the page can list the files.
    let detail = engine.detail(&id).unwrap();
    assert_eq!(detail.files.len(), 3);
    assert_eq!(detail.snapshot.existing.as_ref().map(|e| (e.files, e.foreign)), Some((2, 2)));
    let end = engine.take_over(&id, &mut PathIo).unwrap();
    assert_eq!(end, TakeoverEnd::Done { taken: 1, different: 1 });
    assert!(can_open_for_write(&dir.join("a.bin")), "now Maglev's own");
    assert_eq!(std::fs::read(dir.join("a.bin")).unwrap(), vec![1u8; 16_384]);
    assert_eq!(std::fs::read(dir.join("b.bin")).unwrap(), theirs, "byte for byte as it was");
    assert!(!crate::takeover::temp_path(&dir.join("a.bin"), &crate::takeover::run_tag(&id)).exists());
    assert!(!crate::takeover::journal_path(&engine.session_dir, &id).exists());
    let (_, hash) = MaglevEngine::parse_id(&id).unwrap();
    wait_added(&engine, hash).expect("added after the take-over");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let m = engine.meta.lock().get(&id).cloned().unwrap();
        if m.gate.is_empty() && m.health.as_deref() == Some(HEALTH_FILES_MISMATCH) {
            assert_eq!(m.mismatch, vec![1], "the file that matched nothing is the question");
            break;
        }
        assert!(Instant::now() < deadline, "the check never ended");
        let _ = engine.run(OP_TIMEOUT, engine.tick());
        std::thread::sleep(Duration::from_millis(100));
    }
    let h = engine.find(hash).unwrap();
    assert!(!h.only_files().unwrap().contains(&1), "kept out of the torrent: never opened");
    assert!(!is_running(rq_state(&h.stats())), "nothing is written before the answer");
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

// Every file of another app's differs from the torrent's: nothing is Maglev's to check, so the question is asked at
// once and the torrent never shows as finished with nothing selected. The files stay as they were.
#[test]
fn continue_with_no_matching_file_asks_and_never_finishes_with_nothing_selected() {
    let a = vec![8u8; 16_384];
    let b = vec![9u8; 16_384];
    let (engine, base, id, dir) = add_over_foreign("take-over-none", &[("a.bin", a.clone()), ("b.bin", b.clone())]);
    let end = engine.take_over(&id, &mut PathIo).unwrap();
    assert_eq!(end, TakeoverEnd::Done { taken: 0, different: 2 });
    let (_, hash) = MaglevEngine::parse_id(&id).unwrap();
    wait_added(&engine, hash).expect("added after the take-over");
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        let _ = engine.run(OP_TIMEOUT, engine.tick());
        std::thread::sleep(Duration::from_millis(100));
    }
    let m = engine.meta.lock().get(&id).cloned().unwrap();
    assert_eq!(m.health.as_deref(), Some(HEALTH_FILES_MISMATCH), "the question is kept");
    assert_eq!(m.mismatch, vec![0, 1]);
    let h = engine.find(hash).unwrap();
    assert!(!is_running(rq_state(&h.stats())), "not started, not finished");
    assert_eq!(std::fs::read(dir.join("a.bin")).unwrap(), a, "byte for byte as it was");
    assert_eq!(std::fs::read(dir.join("b.bin")).unwrap(), b, "byte for byte as it was");
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

// Another app makes a file again at a name right after Maglev deleted its original there, and a later file can't be
// deleted, so the run stops. Maglev's copy (the only one of the deleted file) is put beside the new file, and Continue
// again never writes over it.
#[test]
fn a_file_made_again_at_its_name_never_costs_the_only_copy() {
    use std::os::unix::fs::PermissionsExt;
    struct ComesBack;
    impl ProviderIo for ComesBack {
        fn open(&mut self, path: &str) -> Option<std::fs::File> {
            std::fs::File::open(path).ok()
        }
        fn delete(&mut self, path: &str) -> bool {
            if path.ends_with("a.bin") {
                std::fs::remove_file(path).unwrap();
                std::fs::write(path, vec![5u8; 16_384]).unwrap();
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o444)).unwrap();
                return true;
            }
            false
        }
    }
    let theirs_a = vec![1u8; 16_384];
    let (engine, base, id, dir) =
        add_over_foreign("take-over-back", &[("a.bin", theirs_a.clone()), ("b.bin", vec![2u8; 16_384])]);
    let end = engine.take_over(&id, &mut ComesBack).unwrap();
    assert_eq!(end, TakeoverEnd::Failed(crate::takeover::TakeoverFailed::new("access", 0)));
    // Continue again, with the provider working as it should.
    let _ = engine.take_over(&id, &mut PathIo);
    assert_eq!(std::fs::read(dir.join("a.bin")).unwrap(), vec![5u8; 16_384], "the new file is left as it is");
    assert_eq!(std::fs::read(dir.join("a (1).bin")).unwrap(), theirs_a, "Maglev's copy kept beside it");
    assert_eq!(engine.meta.lock().get(&id).unwrap().kept_aside, vec!["a (1).bin".to_string()]);
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

// The provider fails to open a matching file again just before its delete: the file isn't called different, the run
// stops as "No access", and no copy is left behind.
#[test]
fn a_provider_that_fails_on_the_second_look_never_marks_the_file_different() {
    struct SecondOpenFails(u32);
    impl ProviderIo for SecondOpenFails {
        fn open(&mut self, path: &str) -> Option<std::fs::File> {
            self.0 += 1;
            (self.0 < 2).then(|| std::fs::File::open(path).ok()).flatten()
        }
        fn delete(&mut self, path: &str) -> bool {
            std::fs::remove_file(path).is_ok()
        }
    }
    let (engine, base, id, dir) = add_over_foreign("take-over-look", &[("a.bin", vec![1u8; 16_384])]);
    let end = engine.take_over(&id, &mut SecondOpenFails(0)).unwrap();
    assert_eq!(end, TakeoverEnd::Failed(crate::takeover::TakeoverFailed::new("access", 0)));
    let m = engine.meta.lock().get(&id).cloned().unwrap();
    assert_eq!(m.health.as_deref(), Some(HEALTH_FILES_FOREIGN), "still waits for a choice");
    assert!(m.pending.unwrap().foreign_left.is_empty(), "never called different");
    assert_eq!(std::fs::read(dir.join("a.bin")).unwrap(), vec![1u8; 16_384]);
    assert!(!crate::takeover::temp_path(&dir.join("a.bin"), &crate::takeover::run_tag(&id)).exists());
    assert!(!crate::takeover::journal_path(&engine.session_dir, &id).exists());
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

// Another run (a second torrent, or a file link) is taking over the same file: this one waits, touching nothing.
#[test]
fn one_file_is_taken_over_by_one_run_at_a_time() {
    let (engine, base, id, dir) = add_over_foreign("take-over-shared", &[("a.bin", vec![1u8; 16_384])]);
    let other = crate::takeover::claim(vec![crate::takeover::claim_key(&dir.join("a.bin"))]).unwrap();
    assert_eq!(engine.take_over(&id, &mut PathIo).unwrap_err().code, ErrorCode::InvalidState);
    assert!(!can_open_for_write(&dir.join("a.bin")), "still the other app's");
    assert!(!crate::takeover::temp_path(&dir.join("a.bin"), &crate::takeover::run_tag(&id)).exists());
    assert!(engine.meta.lock().get(&id).unwrap().takeover.is_empty(), "not shown as checking");
    drop(other);
    assert_eq!(engine.take_over(&id, &mut PathIo).unwrap(), TakeoverEnd::Done { taken: 1, different: 0 });
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

// A take-over (of another torrent, or a file link) is working on a file: a new torrent with that file is refused and
// none of its files is made; once the take-over ends, the same add goes through.
#[test]
fn an_add_waits_while_a_take_over_works_on_its_files() {
    let (engine, base) = debrid_test_engine("take-over-busy-add");
    let pieces: [Vec<u8>; 3] = std::array::from_fn(|n| vec![n as u8 + 7; 16_384]);
    let dl = base.join("dl");
    let dir = dl.join("Show");
    let tpath = base.join("s.torrent");
    std::fs::write(&tpath, three_file_torrent(&pieces)).unwrap();
    let opts = serde_json::json!({ "output_folder": dl.to_string_lossy(), "sort": false }).to_string();
    let other = crate::takeover::claim(vec![crate::takeover::claim_key(&dir.join("b.bin"))]).unwrap();
    let Err(err) = engine.add_torrent(&tpath.to_string_lossy(), &opts) else { panic!("added while a take-over held a file") };
    assert_eq!(err.code, ErrorCode::InvalidState);
    assert!(!dir.join("a.bin").exists() && !dir.join("b.bin").exists(), "none of its files made");
    drop(other);
    let added = engine.add_torrent(&tpath.to_string_lossy(), &opts).unwrap();
    assert!(engine.meta.lock().get(&added.id).is_some());
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

// A file link's Continue claims its download and its file, the way `take_over_part` does, here through a symlinked
// spelling of the folder: a torrent with that file is still refused, so the claim is on the file, not on how its path
// was written.
#[test]
fn a_file_link_take_over_keeps_a_torrent_add_off_its_file() {
    let (engine, base) = debrid_test_engine("take-over-link-add");
    let pieces: [Vec<u8>; 3] = std::array::from_fn(|n| vec![n as u8 + 9; 16_384]);
    let dl = base.join("dl");
    let dir = dl.join("Show");
    std::fs::create_dir_all(&dir).unwrap();
    std::os::unix::fs::symlink(&dl, base.join("dl-link")).unwrap();
    let tpath = base.join("s.torrent");
    std::fs::write(&tpath, three_file_torrent(&pieces)).unwrap();
    let opts = serde_json::json!({ "output_folder": dl.to_string_lossy(), "sort": false }).to_string();
    let link = crate::takeover::claim(vec![
        "download:dl_test".to_string(),
        crate::takeover::claim_key(&base.join("dl-link/Show/c.bin/")),
    ])
    .unwrap();
    let Err(err) = engine.add_torrent(&tpath.to_string_lossy(), &opts) else { panic!("added while a file link held a file") };
    assert_eq!((err.code, err.message.as_str()), (ErrorCode::InvalidState, "Another transfer is using these files."));
    assert!(!dir.join("c.bin").exists(), "the file link's file untouched");
    drop(link);
    assert!(engine.add_torrent(&tpath.to_string_lossy(), &opts).is_ok());
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

// A magnet's metadata (or a debrid hand-over) arrives while a take-over holds one of its files: the pending add waits
// with no error on its row and goes through on its own once the take-over lets go.
#[test]
fn a_pending_add_waits_for_a_take_over_then_goes_through() {
    let (engine, base) = debrid_test_engine("take-over-pending-add");
    let pieces: [Vec<u8>; 3] = std::array::from_fn(|n| vec![n as u8 + 11; 16_384]);
    let dl = base.join("dl");
    let dir = dl.join("Show");
    let bytes = three_file_torrent(&pieces);
    let tpath = base.join("s.torrent");
    std::fs::write(&tpath, &bytes).unwrap();
    let id = librqbit::torrent_from_bytes(&bytes).unwrap().info_hash.as_string();
    let (_, hash) = MaglevEngine::parse_id(&id).unwrap();
    let pending = PendingAdd {
        source: tpath.to_string_lossy().into_owned(),
        name: None,
        only_files: None,
        output_folder: Some(dl.to_string_lossy().into_owned()),
        sequential: false,
        file_priorities: None,
        error: None,
        sort: Some(false),
        category: None,
        sort_folders: None,
        folder_exact: false,
        foreign_left: Vec::new(),
        total_bytes: 0,
    };
    engine.meta.lock().insert(&id, TorrentMeta { pending: Some(pending.clone()), ..Default::default() });
    let other = crate::takeover::claim(vec![crate::takeover::claim_key(&dir.join("a.bin"))]).unwrap();
    engine.spawn_pending(id.clone(), pending);
    std::thread::sleep(Duration::from_millis(1_500));
    assert!(engine.find(hash).is_none(), "added while a take-over held a file");
    let m = engine.meta.lock().get(&id).cloned().unwrap();
    assert!(m.pending.as_ref().is_some_and(|p| p.error.is_none()), "waits with no error");
    drop(other);
    assert!(wait_added(&engine, hash).is_some(), "went through once the take-over let go");
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

// The last look at the original and its delete follow each other with nothing saved between: the journal already says
// "deleting" when the original is looked at, so Android closing Maglev in between sends start-up to look again.
#[test]
fn the_journal_says_deleting_before_the_last_look() {
    struct Watch {
        journal: std::path::PathBuf,
        opens: u32,
        seen: Option<crate::takeover::Step>,
    }
    impl ProviderIo for Watch {
        fn open(&mut self, path: &str) -> Option<std::fs::File> {
            self.opens += 1;
            if self.opens == 2 {
                self.seen = crate::takeover::Journal::load(&self.journal).files.get(&0).map(|e| e.step);
            }
            std::fs::File::open(path).ok()
        }
        fn delete(&mut self, path: &str) -> bool {
            std::fs::remove_file(path).is_ok()
        }
    }
    let (engine, base, id, _dir) = add_over_foreign("take-over-order", &[("a.bin", vec![1u8; 16_384])]);
    let mut io = Watch { journal: crate::takeover::journal_path(&engine.session_dir, &id), opens: 0, seen: None };
    assert_eq!(engine.take_over(&id, &mut io).unwrap(), TakeoverEnd::Done { taken: 1, different: 0 });
    assert_eq!(io.seen, Some(crate::takeover::Step::Deleting));
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

// Removing a torrent whose take-over Android cut short leaves nothing behind: a copy whose original is gone is put in
// place first, one whose original is there is deleted, and the record goes.
#[test]
fn removing_a_torrent_clears_its_take_over() {
    use crate::takeover::{journal_path, run_tag, temp_path, Entry, Journal, Stamp, Step};
    let (engine, base, id, dir) = add_over_foreign("take-over-remove", &[("a.bin", vec![1u8; 16_384])]);
    let tag = run_tag(&id);
    std::fs::write(temp_path(&dir.join("a.bin"), &tag), vec![1u8; 16_384]).unwrap();
    std::fs::write(temp_path(&dir.join("b.bin"), &tag), vec![2u8; 16_384]).unwrap();
    let entry = |n: &str, step| Entry { path: dir.join(n).to_string_lossy().into_owned(), step, stamp: Stamp::default() };
    let mut j = Journal::default();
    j.files.insert(0, entry("a.bin", Step::Copied));
    j.files.insert(1, entry("b.bin", Step::Gone));
    j.save(&journal_path(&engine.session_dir, &id)).unwrap();
    // A record left after a run ended counts as waiting, so the next start runs it again.
    assert_eq!(engine.take_overs_waiting(), vec![id.clone()]);
    engine.delete(&id, false).unwrap();
    assert!(!journal_path(&engine.session_dir, &id).exists());
    assert!(!temp_path(&dir.join("a.bin"), &tag).exists());
    assert_eq!(std::fs::read(dir.join("a.bin")).unwrap(), vec![1u8; 16_384]);
    assert_eq!(std::fs::read(dir.join("b.bin")).unwrap(), vec![2u8; 16_384], "the only copy put in place");
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

// No access through the provider: nothing changes and the sheet can say why.
#[test]
fn continue_without_access_changes_nothing() {
    struct NoAccess;
    impl ProviderIo for NoAccess {
        fn open(&mut self, _: &str) -> Option<std::fs::File> {
            None
        }
        fn delete(&mut self, _: &str) -> bool {
            false
        }
    }
    let (engine, base, id, dir) = add_over_foreign("take-over-denied", &[("a.bin", vec![1u8; 16_384])]);
    let end = engine.take_over(&id, &mut NoAccess).unwrap();
    assert_eq!(end, TakeoverEnd::Failed(crate::takeover::TakeoverFailed::new("access", 0)));
    let snap = engine.detail(&id).unwrap().snapshot;
    assert_eq!(snap.health.as_deref(), Some(HEALTH_FILES_FOREIGN), "still waits for a choice");
    assert_eq!(snap.take_over_failed.map(|f| f.reason), Some("access".to_string()));
    assert!(!snap.taking_over);
    assert!(!can_open_for_write(&dir.join("a.bin")), "still the other app's");
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

// An error after `m.takeover` is persisted (such as journal persistence failing) clears `m.takeover`, leaves the
// torrent in its held choice state (not stuck in Checking), and lets a subsequent retry succeed.
#[test]
fn take_over_error_clears_checking_state_and_allows_retry() {
    struct BlockJournalOnOpen {
        jpath: std::path::PathBuf,
    }
    impl ProviderIo for BlockJournalOnOpen {
        fn open(&mut self, path: &str) -> Option<std::fs::File> {
            // Creating a directory at the journal file path after the initial empty save makes `save(&journal)` fail
            // once `m.takeover` has been persisted.
            std::fs::create_dir_all(&self.jpath).unwrap();
            std::fs::File::open(path).ok()
        }
        fn delete(&mut self, path: &str) -> bool {
            std::fs::remove_file(path).is_ok()
        }
    }
    let (engine, base, id, dir) = add_over_foreign("take-over-err-clear", &[("a.bin", vec![1u8; 16_384])]);
    let jpath = crate::takeover::journal_path(&engine.session_dir, &id);
    let mut io = BlockJournalOnOpen { jpath: jpath.clone() };
    assert!(engine.take_over(&id, &mut io).is_err(), "journal save failure returns Err");
    let snap = engine.detail(&id).unwrap().snapshot;
    assert!(!snap.taking_over, "not stuck in taking_over");
    assert_ne!(snap.state, TorrentState::Checking, "exited Checking state");
    assert_eq!(snap.health.as_deref(), Some(HEALTH_FILES_FOREIGN), "still waits for a choice");
    assert!(snap.take_over_failed.is_none(), "no TakeoverFailed modal state on internal Err");
    assert!(engine.meta.lock().get(&id).unwrap().takeover.is_empty(), "persisted takeover list cleared");
    assert!(!crate::takeover::temp_path(&dir.join("a.bin"), &crate::takeover::run_tag(&id)).exists());
    // Unblock the journal path and verify a retry completes normally.
    std::fs::remove_dir(&jpath).unwrap();
    assert_eq!(engine.take_over(&id, &mut PathIo).unwrap(), TakeoverEnd::Done { taken: 1, different: 0 });
    assert!(can_open_for_write(&dir.join("a.bin")));
    assert_eq!(std::fs::read(dir.join("a.bin")).unwrap(), vec![1u8; 16_384]);
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

// If journal persistence fails after a provider delete, unswapped `Copied` temp files are dropped and `m.takeover` is
// cleared, while the `Deleting`/`Gone` copy whose original was deleted stays intact for recovery on retry.
#[test]
fn take_over_error_after_delete_drops_unswapped_copies_and_keeps_gone_copy() {
    use std::os::unix::fs::PermissionsExt;
    struct FreezeJournalOnDelete {
        jdir: std::path::PathBuf,
    }
    impl ProviderIo for FreezeJournalOnDelete {
        fn open(&mut self, path: &str) -> Option<std::fs::File> {
            std::fs::File::open(path).ok()
        }
        fn delete(&mut self, path: &str) -> bool {
            let ok = std::fs::remove_file(path).is_ok();
            if ok && path.ends_with("a.bin") {
                // Make the journal directory read-only so `save(&journal)` for `Step::Gone` fails while the on-disk
                // journal retains `a.bin` at `Step::Deleting`.
                std::fs::set_permissions(&self.jdir, std::fs::Permissions::from_mode(0o555)).unwrap();
            }
            ok
        }
    }
    let a_bytes = vec![1u8; 16_384];
    let b_bytes = vec![2u8; 16_384];
    let (engine, base, id, dir) =
        add_over_foreign("take-over-err-gone", &[("a.bin", a_bytes.clone()), ("b.bin", b_bytes.clone())]);
    let jdir = crate::takeover::journal_dir(&engine.session_dir);
    let tag = crate::takeover::run_tag(&id);
    let mut io = FreezeJournalOnDelete { jdir: jdir.clone() };
    let res = engine.take_over(&id, &mut io);
    // Restore permissions right away so cleanup always succeeds even if an assertion fails.
    std::fs::set_permissions(&jdir, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(res.is_err(), "journal save after delete returns Err");
    let snap = engine.detail(&id).unwrap().snapshot;
    assert!(!snap.taking_over, "not stuck in taking_over");
    assert_ne!(snap.state, TorrentState::Checking, "exited Checking state");
    assert_eq!(snap.health.as_deref(), Some(HEALTH_FILES_FOREIGN), "still waits for a choice");
    assert!(snap.take_over_failed.is_none());
    assert!(crate::takeover::temp_path(&dir.join("a.bin"), &tag).exists(), "only copy of deleted a.bin kept");
    assert!(!crate::takeover::temp_path(&dir.join("b.bin"), &tag).exists(), "unswapped copy of b.bin dropped");
    assert_eq!(engine.take_overs_waiting(), vec![id.clone()], "saved journal keeps torrent eligible for recovery");
    // Retry recovers a.bin from its preserved copy and swaps b.bin cleanly.
    assert_eq!(engine.take_over(&id, &mut PathIo).unwrap(), TakeoverEnd::Done { taken: 1, different: 0 });
    assert_eq!(std::fs::read(dir.join("a.bin")).unwrap(), a_bytes, "a.bin bytes preserved");
    assert_eq!(std::fs::read(dir.join("b.bin")).unwrap(), b_bytes, "b.bin bytes preserved");
    assert!(can_open_for_write(&dir.join("a.bin")));
    assert!(can_open_for_write(&dir.join("b.bin")));
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

// Removing every file of a torrent keeps it with nothing selected. Empty must stay empty across a restart
// (a missing selection would mean "every file" and the torrent would download it all again), and the torrent
// must stay stopped: not downloading, not finished, no seeding.
#[test]
fn a_torrent_with_every_file_removed_stays_empty_and_stopped_after_a_restart() {
    let files: Vec<(&str, Vec<u8>)> = vec![
        ("a.bin", vec![1u8; 16_384]),
        ("b.bin", vec![2u8; 16_384]),
        ("c.bin", vec![3u8; 16_384]),
    ];
    let (engine, base, id, dir) = add_over_existing("remove-all-restart", &files);
    let (_, hash) = MaglevEngine::parse_id(&id).unwrap();
    let h = engine.find(hash).expect("added");
    engine.run(Duration::from_secs(20), h.wait_until_initialized()).unwrap().unwrap();
    engine.remove_files(&id, "[0,1,2]").unwrap();
    assert_eq!(h.only_files(), Some(vec![]));
    assert!(!dir.join("a.bin").exists() && !dir.join("b.bin").exists() && !dir.join("c.bin").exists());
    let _ = engine.run(OP_TIMEOUT, engine.tick());
    let stats = h.stats();
    assert!(!is_running(rq_state(&stats)), "nothing selected, nothing to run");
    assert!(!real_finished(&h, &stats), "nothing selected is not a finished download");
    let _ = engine.shutdown();
    drop(h);
    drop(engine);

    let cfg = r#"{"listen_port":0,"enable_upnp":false,"enable_dht":false,"enable_lsd":false}"#;
    let sess = base.join("session");
    let dl = base.join("dl");
    let engine = MaglevEngine::new(cfg, sess.to_str().unwrap(), dl.to_str().unwrap()).unwrap();
    let h = wait_added(&engine, hash).expect("restored after the restart");
    engine.run(Duration::from_secs(20), h.wait_until_initialized()).unwrap().unwrap();
    assert_eq!(h.only_files(), Some(vec![]), "an empty selection must not come back as every file");
    let _ = engine.run(OP_TIMEOUT, engine.tick());
    let stats = h.stats();
    assert_eq!(stats.total_bytes, 0, "no piece is selected");
    assert!(!is_running(rq_state(&stats)), "the torrent must not start downloading");
    assert!(!real_finished(&h, &stats));
    assert!(!dir.join("a.bin").exists(), "nothing was downloaded again");
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn ticking_a_file_back_on_in_a_finished_torrent_asks_the_trackers_again() {
    assert!(trackers::reopened(true, false), "finished, now has a file to fetch");
    assert!(!trackers::reopened(true, true), "a file turned off: still finished");
    assert!(!trackers::reopened(false, false), "it was still downloading: trackers already know");
    assert!(!trackers::reopened(false, true));
}

// ---- files deleted while Maglev is open ----------------------------------------------------------------------------

/// The three-file torrent, finished from files already in its folder, then `b.bin` deleted and the scan run: held as
/// `files_missing` with one file counted.
fn finished_then_b_deleted(name: &str) -> (Arc<MaglevEngine>, std::path::PathBuf, String, std::path::PathBuf, Id20) {
    let pieces: [Vec<u8>; 3] = std::array::from_fn(|n| vec![n as u8 + 1; 16_384]);
    let files: Vec<(&str, Vec<u8>)> = ["a.bin", "b.bin", "c.bin"].into_iter().zip(pieces).collect();
    let (engine, base, id, dir) = add_over_existing(name, &files);
    engine.set_transfers_allowed(true, STARTUP_HOLD).unwrap();
    let hash = MaglevEngine::parse_id(&id).unwrap().1;
    // The tick records the verified bytes the scan needs to tell a delete from a torrent that never started.
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let _ = engine.run(OP_TIMEOUT, engine.tick());
        let h = engine.find(hash).unwrap();
        let had = engine.meta.lock().get(&id).is_some_and(|m| m.max_progress_bytes > 0);
        if had && real_finished(&h, &h.stats()) {
            break;
        }
        assert!(Instant::now() < deadline, "never finished from the files on disk");
        std::thread::sleep(Duration::from_millis(100));
    }
    std::fs::remove_file(dir.join("b.bin")).unwrap();
    engine.run(OP_TIMEOUT, engine.scan_file_health()).unwrap();
    {
        let meta = engine.meta.lock();
        let m = meta.get(&id).unwrap();
        assert_eq!(m.health.as_deref(), Some(HEALTH_FILES_MISSING));
        assert_eq!(missing_of(m), 1, "the card says 1 file missing");
        assert!(m.lost_files.is_empty(), "lost_files stays for files found gone at engine start");
    }
    (engine, base, id, dir, hash)
}

/// Ticks and scans until the planner has started the torrent to download again; it must never be held again.
fn downloads_again(engine: &Arc<MaglevEngine>, id: &str, hash: Id20) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let _ = engine.run(OP_TIMEOUT, engine.tick());
        engine.run(OP_TIMEOUT, engine.scan_file_health()).unwrap();
        let h = engine.find(hash).unwrap();
        let m = engine.meta.lock().get(id).cloned().unwrap();
        assert_eq!(m.health, None, "held again after the answer");
        let stats = h.stats();
        if is_running(rq_state(&stats)) && !real_finished(&h, &stats) {
            assert_eq!(m.paused_by, None);
            return;
        }
        assert!(Instant::now() < deadline, "never started to download the missing file");
        std::thread::sleep(Duration::from_millis(100));
    }
}

// Recheck on a torrent whose file was deleted while Maglev was open: the tag and the count go as the torrent is added
// back, so neither a long check nor a later scan holds it again, and the deleted file downloads.
#[test]
fn a_recheck_after_a_delete_downloads_the_file_and_is_not_held_again() {
    let (engine, base, id, dir, hash) = finished_then_b_deleted("missing-recheck");
    engine.recheck(&id, true).unwrap();
    {
        let meta = engine.meta.lock();
        let m = meta.get(&id).unwrap();
        assert_eq!(m.health, None);
        assert!(m.missing.is_empty());
        assert_eq!(missing_of(m), 0);
    }
    assert!(dir.join("b.bin").exists(), "the add made the deleted file again for its pieces");
    downloads_again(&engine, &id, hash);
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

// Maglev's own check after reading a folder into staging is not the user's answer: it never waives the seed limit.
// The check itself leaves the seed-limit stop in place. A pass after it lets the stop go only because the torrent has
// something to download again (a seed-limit stop is only ever a finished torrent, `release_seed_stops`), and with no
// waiver the limit stops it again once it is finished.
#[test]
fn maglevs_own_recheck_waives_no_seed_limit() {
    let (engine, base, id, _dir, _hash) = finished_then_b_deleted("missing-own-recheck");
    engine.meta.lock().update(&id, |m| m.paused_by = Some(PAUSED_BY_SEED_LIMIT.to_string()));
    engine.recheck(&id, false).unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let m = engine.meta.lock().get(&id).cloned().unwrap();
        assert!(!m.limits_waived && !m.waiver_until_finished, "Maglev's own check waives nothing");
        if m.paused_by.is_none() {
            break;
        }
        assert_eq!(m.paused_by.as_deref(), Some(PAUSED_BY_SEED_LIMIT), "only the seed-limit stop holds it");
        assert!(Instant::now() < deadline, "a seed-limit stop with a file to download was never let go");
        let _ = engine.run(OP_TIMEOUT, engine.tick());
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

// The user had paused the torrent before its file was deleted. Recheck clears the tag and the count but keeps that
// pause: the planner leaves the torrent paused until the user resumes it.
#[test]
fn a_recheck_keeps_the_users_pause() {
    let (engine, base, id, _dir, _hash) = finished_then_b_deleted("missing-user-pause");
    engine.meta.lock().update(&id, |m| m.paused_by = Some(PAUSED_BY_USER.to_string()));
    engine.recheck(&id, true).unwrap();
    let _ = engine.run(OP_TIMEOUT, engine.tick());
    {
        let meta = engine.meta.lock();
        let m = meta.get(&id).unwrap();
        assert_eq!(m.health, None);
        assert_eq!(m.paused_by.as_deref(), Some(PAUSED_BY_USER));
        assert!(!m.queued);
        assert_eq!(missing_of(m), 0);
    }
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

// A seed limit had stopped the torrent before its file was deleted. Use same folder lifts that stop the way Resume
// does, so the missing file really downloads instead of waiting under the seed-limit pause.
#[test]
fn use_same_folder_under_a_seed_limit_stop_downloads_the_missing_file() {
    let (engine, base, id, _dir, hash) = finished_then_b_deleted("missing-seed-limit");
    engine.meta.lock().update(&id, |m| m.paused_by = Some(PAUSED_BY_SEED_LIMIT.to_string()));
    engine.resolve_files(&id, "again", "[1]", "").unwrap();
    {
        let meta = engine.meta.lock();
        let m = meta.get(&id).unwrap();
        assert_eq!(m.health, None);
        assert_eq!(m.paused_by, None);
        assert!(m.limits_waived, "the seed limit is waived like Resume waives it");
        assert!(m.waiver_until_finished, "only until the torrent is finished again");
        assert_eq!(missing_of(m), 0);
    }
    downloads_again(&engine, &id, hash);
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn a_resume_without_room_holds_the_torrent_as_storage_full() {
    let mut m = TorrentMeta::default();
    m.paused_by = Some(PAUSED_BY_USER.to_string());
    m.queued = true;
    let gen = m.user_gen;
    m.last_error = Some(crate::types::ErrorInfo { code: ErrorCode::Internal, message: "x".into() });
    control::hold_for_room(&mut m);
    // Shown as Storage full, never as an error: an error would show first, keep Resume all off the row and keep the
    // planner off it once the room is back.
    assert!(m.last_error.is_none());
    // A health tag: the planner keeps the torrent stopped until Kotlin's poll finds the room and clears it.
    assert_eq!(m.health.as_deref(), Some(HEALTH_STORAGE_FULL));
    assert!(crate::scheduler::is_health_tag(HEALTH_STORAGE_FULL));
    // Shown as Storage full, not as paused by the user, and no longer queued to start.
    assert_eq!(m.paused_by.as_deref(), Some(HEALTH_STORAGE_FULL));
    assert!(!m.queued);
    // A tick planned before the tap doesn't apply its old plan.
    assert_ne!(m.user_gen, gen);
}

// The free-space poll clearing a Storage full hold starts the torrent again: an error the hold sat on must not keep the
// planner off it (the planner never starts a torrent with an error).
#[test]
fn clearing_a_storage_full_hold_drops_the_error_it_sat_on() {
    let pieces: [Vec<u8>; 3] = std::array::from_fn(|n| vec![n as u8 + 1; 16_384]);
    let files: Vec<(&str, Vec<u8>)> = ["a.bin", "b.bin", "c.bin"].into_iter().zip(pieces).collect();
    let (engine, base, id, _dir) = add_over_existing("full-clear-error", &files);
    engine.meta.lock().update(&id, |m| {
        m.health = Some(HEALTH_STORAGE_FULL.to_string());
        m.paused_by = Some(HEALTH_STORAGE_FULL.to_string());
        m.last_error = Some(crate::types::ErrorInfo { code: ErrorCode::Internal, message: "x".into() });
    });
    let room = engine.set_health(&id, "").unwrap();
    assert!(!room.held);
    {
        let meta = engine.meta.lock();
        let m = meta.get(&id).unwrap();
        assert_eq!(m.health, None);
        assert!(m.last_error.is_none());
    }
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

// ---- Stop when done --------------------------------------------------------------------------------------------

/// The three-file torrent with every file already on disk and matching, so it is finished once checked.
fn finished_torrent(name: &str) -> (Arc<MaglevEngine>, std::path::PathBuf, String, Handle20) {
    let files: Vec<(&str, Vec<u8>)> = vec![
        ("a.bin", vec![1u8; 16_384]),
        ("b.bin", vec![2u8; 16_384]),
        ("c.bin", vec![3u8; 16_384]),
    ];
    let (engine, base, id, _) = add_over_existing(name, &files);
    let (_, hash) = MaglevEngine::parse_id(&id).unwrap();
    let h = engine.find(hash).expect("added");
    engine.run(Duration::from_secs(20), h.wait_until_initialized()).unwrap().unwrap();
    // Kotlin lifts the start-up hold once its rules are known; the planner does nothing before that.
    engine.set_transfers_allowed(true, STARTUP_HOLD).unwrap();
    (engine, base, id, h)
}

fn stop_when_done_config(on: bool) -> String {
    format!(r#"{{"listen_port":0,"enable_upnp":false,"enable_dht":false,"enable_lsd":false,"stop_when_done":{on}}}"#)
}

// With the switch on, a finished torrent stops as the seed-limit stop, librqbit is told to refuse upload, and Resume
// leaves it stopped without waiving anything. The effective config reports the switch.
#[test]
fn stop_when_done_stops_a_finished_torrent_and_resume_keeps_it_stopped() {
    let (engine, base, id, h) = finished_torrent("stop-when-done-resume");
    engine.apply_config(&stop_when_done_config(true)).unwrap();
    assert!(engine.effective_config().config.stop_when_done);
    for _ in 0..3 {
        let _ = engine.run(OP_TIMEOUT, engine.tick());
    }
    assert!(h.maglev_no_seed(), "librqbit refuses upload for it");
    assert_eq!(engine.meta.lock().get(&id).unwrap().paused_by.as_deref(), Some(PAUSED_BY_SEED_LIMIT));
    assert!(!is_running(rq_state(&h.stats())));

    let gen_before = engine.meta.lock().get(&id).unwrap().user_gen;
    engine.resume(&id).unwrap();
    {
        let meta = engine.meta.lock();
        let m = meta.get(&id).unwrap();
        assert_eq!(m.paused_by.as_deref(), Some(PAUSED_BY_SEED_LIMIT), "Resume keeps the finished stop");
        assert!(!m.queued);
        assert!(!m.limits_waived, "nothing is waived");
        assert_ne!(m.user_gen, gen_before, "a pass planned before the tap is dropped");
    }
    let _ = engine.run(OP_TIMEOUT, engine.tick());
    assert!(!is_running(rq_state(&h.stats())), "it never starts seeding");
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

// A torrent's own choice is saved with its metadata and outlives a restart; an unknown torrent is NOT_FOUND.
#[test]
fn a_torrents_own_stop_when_done_is_saved_and_unknown_ids_are_not_found() {
    let (engine, base, id, h) = finished_torrent("stop-when-done-own");
    let gen_before = engine.meta.lock().get(&id).unwrap().user_gen;
    engine.set_torrent_stop_when_done(&id, "true").unwrap();
    assert_ne!(engine.meta.lock().get(&id).unwrap().user_gen, gen_before);
    assert!(h.maglev_no_seed(), "Settings say off, the torrent's own choice wins");
    assert_eq!(
        engine.set_torrent_stop_when_done(&"0".repeat(40), "true").unwrap_err().code,
        ErrorCode::NotFound
    );
    assert!(engine.set_torrent_stop_when_done(&id, "maybe").is_err());
    let (_, hash) = MaglevEngine::parse_id(&id).unwrap();
    let _ = engine.shutdown();
    drop(h);
    drop(engine);

    let sess = base.join("session");
    let dl = base.join("dl");
    let engine = MaglevEngine::new(&stop_when_done_config(false), sess.to_str().unwrap(), dl.to_str().unwrap()).unwrap();
    let h = wait_added(&engine, hash).expect("restored after the restart");
    assert_eq!(engine.meta.lock().get(&id).unwrap().stop_when_done, Some(true));
    assert!(h.maglev_no_seed(), "set again when the engine starts, before any pass");
    engine.set_torrent_stop_when_done(&id, "null").unwrap();
    assert_eq!(engine.meta.lock().get(&id).unwrap().stop_when_done, None);
    assert!(!h.maglev_no_seed());
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

// An engine step that starts librqbit's torrent for a moment stops a seed-limit stop again.
#[test]
fn repause_if_held_stops_a_seed_limit_stop_again() {
    let (engine, base, id, h) = finished_torrent("stop-when-done-repause");
    engine.meta.lock().update(&id, |m| {
        m.paused_by = Some(PAUSED_BY_SEED_LIMIT.to_string());
        m.queued = false;
    });
    engine.run(OP_TIMEOUT, engine.ensure_paused(&h)).unwrap();
    engine.run(OP_TIMEOUT, engine.session.unpause(&h)).unwrap().unwrap();
    assert!(is_running(rq_state(&h.stats())));
    engine.run(OP_TIMEOUT, engine.repause_if_held(&id, &h)).unwrap();
    assert!(!is_running(rq_state(&h.stats())), "held torrents never stay running");
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

/// Two of the three files on disk with only those two ticked: finished, then stopped by the switch. The third file
/// was never downloaded, so ticking it gives the torrent something to download.
fn stopped_with_an_untouched_file(name: &str) -> (Arc<MaglevEngine>, std::path::PathBuf, String, Handle20) {
    let files: Vec<(&str, Vec<u8>)> = vec![("a.bin", vec![1u8; 16_384]), ("b.bin", vec![2u8; 16_384])];
    let (engine, base, id, _) = add_over_existing(name, &files);
    let (_, hash) = MaglevEngine::parse_id(&id).unwrap();
    let h = engine.find(hash).expect("added");
    engine.run(Duration::from_secs(20), h.wait_until_initialized()).unwrap().unwrap();
    engine.set_transfers_allowed(true, STARTUP_HOLD).unwrap();
    engine.set_included_files(&id, "[0,1]").unwrap();
    engine.apply_config(&stop_when_done_config(true)).unwrap();
    for _ in 0..3 {
        let _ = engine.run(OP_TIMEOUT, engine.tick());
    }
    assert_eq!(engine.meta.lock().get(&id).unwrap().paused_by.as_deref(), Some(PAUSED_BY_SEED_LIMIT));
    (engine, base, id, h)
}

// Ticking that file releases the stop in the pass right after: it is not done any more, so it is queued (and stops
// again once finished). Nothing is waived.
#[test]
fn a_ticked_file_releases_a_seed_limit_stop() {
    let (engine, base, id, _h) = stopped_with_an_untouched_file("stop-when-done-unskip");
    engine.set_included_files(&id, "[0,1,2]").unwrap();
    let _ = engine.run(OP_TIMEOUT, engine.tick());
    {
        let meta = engine.meta.lock();
        let m = meta.get(&id).unwrap();
        assert_ne!(m.paused_by.as_deref(), Some(PAUSED_BY_SEED_LIMIT), "an unfinished torrent is never the finished stop");
        assert_eq!(m.health, None);
        assert!(!m.limits_waived);
    }
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn torrents_the_tick_leaves_out_take_no_writer_slot() {
    use super::control::writer_line_key;
    let meta = |added_at: i64| TorrentMeta { added_at, ..Default::default() };
    // max_active_downloads = 3. The oldest torrent has no file ticked (the tick parks it), the next is moving, the
    // next waits for the check of files already on disk; then three run.
    let parked = meta(1);
    let moving = meta(2);
    let gated = TorrentMeta { gate: vec![0], ..meta(3) };
    let (r1, r2, r3) = (meta(4), meta(5), meta(6));
    let rows = [
        ("parked", Some(&parked), false),
        ("moving", Some(&moving), false),
        ("gated", Some(&gated), true),
        ("r1", Some(&r1), true),
        ("r2", Some(&r2), true),
        ("r3", Some(&r3), true),
    ];
    let mut line: Vec<(i64, &str)> =
        rows.iter().filter_map(|(id, m, planned)| writer_line_key(*m, *planned).map(|k| (k, *id))).collect();
    line.sort();
    let slots = crate::scheduler::download_slots(line, 3, |(_, id)| Some(*id));
    assert_eq!(slots, vec!["r1", "r2", "r3"], "every runner is counted");
    // Not in the meta yet: the newest in line. Paused by you or by a rule, or held by a health tag: out.
    assert_eq!(writer_line_key(None, true), Some(i64::MAX));
    let user = TorrentMeta { paused_by: Some(PAUSED_BY_USER.into()), ..meta(1) };
    let wifi = TorrentMeta { paused_by: Some("wifi_only".into()), ..meta(1) };
    let guard = TorrentMeta { paused_by: Some(crate::scheduler::TAG_STORAGE_FULL.into()), ..meta(1) };
    let held = TorrentMeta { health: Some(HEALTH_STORAGE_FULL.into()), ..guard.clone() };
    assert_eq!(writer_line_key(Some(&user), true), None);
    assert_eq!(writer_line_key(Some(&wifi), true), None);
    assert_eq!(writer_line_key(Some(&guard), true), Some(1), "the guard lets it go at the room a resume checks");
    assert_eq!(writer_line_key(Some(&held), true), None);
    // The startup hold's lift puts it back with no check, so a link download's rule lift checked first counts it.
    let boot = TorrentMeta { paused_by: Some(STARTUP_HOLD.into()), ..meta(1) };
    assert_eq!(writer_line_key(Some(&boot), true), Some(1));
}

#[test]
fn a_rule_lift_is_checked_but_the_startup_hold_is_not() {
    use super::tick::lifts_rule;
    let by = |t: Option<&str>| TorrentMeta { paused_by: t.map(str::to_string), ..Default::default() };
    for t in ["wifi_only", "vpn_required", "schedule", "battery"] {
        assert!(lifts_rule(&by(Some(t))), "{t}");
    }
    for t in [None, Some(PAUSED_BY_USER), Some(crate::scheduler::TAG_STORAGE_FULL), Some(STARTUP_HOLD)] {
        assert!(!lifts_rule(&by(t)), "{t:?}");
    }
    let tagged = TorrentMeta { health: Some(HEALTH_FILES_MISSING.into()), ..by(Some("wifi_only")) };
    assert!(!lifts_rule(&tagged), "a health tag holds it, not the rule");
}

// The same with a downloaded file gone since the stop (a staged copy freed once it was in the user's folder): the
// torrent goes to Needs your choice instead of being queued to download everything again.
#[test]
fn a_ticked_file_with_files_gone_needs_a_choice() {
    let (engine, base, id, h) = stopped_with_an_untouched_file("stop-when-done-unskip-gone");
    std::fs::remove_file(h.output_folder().join("a.bin")).unwrap();
    engine.set_included_files(&id, "[0,1,2]").unwrap();
    let _ = engine.run(OP_TIMEOUT, engine.tick());
    {
        let meta = engine.meta.lock();
        let m = meta.get(&id).unwrap();
        assert_eq!(m.health.as_deref(), Some(HEALTH_FILES_MISSING));
        assert!(!m.queued);
    }
    assert!(!is_running(rq_state(&h.stats())));
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

/// One file of one piece (16 KiB), named `one.bin`.
fn single_file_torrent(piece: &[u8]) -> Vec<u8> {
    let mut t = b"d4:infod6:lengthi16384e4:name7:one.bin12:piece lengthi16384e6:pieces20:".to_vec();
    t.extend_from_slice(&sha1_of(piece));
    t.extend_from_slice(b"ee");
    t
}

#[test]
fn new_folder_after_single_file_takeover_mismatch_restores_the_file() {
    use std::os::unix::fs::PermissionsExt;
    let (engine, base) = debrid_test_engine("mismatch-folder-single");
    let right = vec![1u8; 16_384];
    let theirs = vec![9u8; 16_384];
    let dl = base.join("dl");
    std::fs::create_dir_all(&dl).unwrap();
    std::fs::write(dl.join("one.bin"), &theirs).unwrap();
    std::fs::set_permissions(dl.join("one.bin"), std::fs::Permissions::from_mode(0o444)).unwrap();
    let tpath = base.join("one.torrent");
    std::fs::write(&tpath, single_file_torrent(&right)).unwrap();
    let opts = serde_json::json!({ "output_folder": dl.to_string_lossy(), "sort": false }).to_string();
    let added = engine.add_torrent(&tpath.to_string_lossy(), &opts).unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while engine.meta.lock().get(&added.id).and_then(|m| m.health.clone()).as_deref() != Some(HEALTH_FILES_FOREIGN) {
        assert!(Instant::now() < deadline, "never held");
        std::thread::sleep(Duration::from_millis(50));
    }
    let id = added.id;
    let (_, hash) = MaglevEngine::parse_id(&id).unwrap();
    assert_eq!(engine.take_over(&id, &mut PathIo).unwrap(), TakeoverEnd::Done { taken: 0, different: 1 });
    let added = wait_added(&engine, hash).expect("added after take-over");
    // A new folder is refused while the files are still being checked, so wait for the check to end.
    let deadline = Instant::now() + Duration::from_secs(20);
    while matches!(rq_state(&added.stats()), crate::scheduler::RqState::Initializing { .. }) {
        assert!(Instant::now() < deadline, "never checked");
        std::thread::sleep(Duration::from_millis(50));
    }
    engine.set_transfers_allowed(true, STARTUP_HOLD).unwrap();
    engine.meta.lock().update(&id, |m| {
        m.paused_by = Some(HEALTH_FILES_MISMATCH.to_string());
        m.kept_aside = vec!["one (1).bin".into()];
    });
    assert_eq!(engine.find(hash).unwrap().only_files(), Some(vec![]));

    // Same folder is refused without touching the old file or clearing the tag.
    assert_eq!(
        engine.resolve_files(&id, "folder", "[]", dl.to_str().unwrap()).unwrap_err().code,
        ErrorCode::Permission,
    );
    assert_eq!(engine.meta.lock().get(&id).unwrap().health.as_deref(), Some(HEALTH_FILES_MISMATCH));
    assert_eq!(std::fs::read(dl.join("one.bin")).unwrap(), theirs);

    // A target folder with a foreign or longer file for the restored index fails cleanly before deleting the handle.
    let foreign_dir = base.join("foreign");
    std::fs::create_dir_all(&foreign_dir).unwrap();
    std::fs::write(foreign_dir.join("one.bin"), &theirs).unwrap();
    std::fs::set_permissions(foreign_dir.join("one.bin"), std::fs::Permissions::from_mode(0o444)).unwrap();
    assert_eq!(
        engine.resolve_files(&id, "folder", "[]", foreign_dir.to_str().unwrap()).unwrap_err().code,
        ErrorCode::Permission,
    );
    let longer_dir = base.join("longer");
    std::fs::create_dir_all(&longer_dir).unwrap();
    std::fs::write(longer_dir.join("one.bin"), vec![7u8; 20_000]).unwrap();
    assert_eq!(
        engine.resolve_files(&id, "folder", "[]", longer_dir.to_str().unwrap()).unwrap_err().code,
        ErrorCode::Permission,
    );
    assert_eq!(engine.find(hash).unwrap().output_folder(), dl.as_path());
    assert_eq!(engine.meta.lock().get(&id).unwrap().health.as_deref(), Some(HEALTH_FILES_MISMATCH));

    // A clean new folder restores index 0 and clears mismatch metadata and pause state.
    let fresh = base.join("fresh");
    std::fs::create_dir_all(&fresh).unwrap();
    engine.resolve_files(&id, "folder", "[]", fresh.to_str().unwrap()).unwrap();
    let h = engine.find(hash).expect("re-added at fresh folder");
    assert_eq!(h.output_folder(), fresh.as_path());
    assert_eq!(h.only_files(), Some(vec![0]), "mismatched file is restored");
    let m = engine.meta.lock().get(&id).cloned().unwrap();
    assert_eq!(m.health, None);
    assert!(m.mismatch.is_empty());
    assert!(m.kept_aside.is_empty());
    assert_eq!(m.ready, None);
    assert_eq!(m.paused_by, None);
    assert_eq!(std::fs::read(dl.join("one.bin")).unwrap(), theirs, "old foreign file untouched");
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn new_folder_after_multi_file_takeover_mismatch_preserves_skipped_files_and_user_pause() {
    use std::os::unix::fs::PermissionsExt;
    let (engine, base) = debrid_test_engine("mismatch-folder-multi");
    let pieces: [Vec<u8>; 3] = std::array::from_fn(|n| vec![n as u8 + 1; 16_384]);
    let theirs = vec![9u8; 16_384];
    let dl = base.join("dl");
    let dir = dl.join("Show");
    std::fs::create_dir_all(&dir).unwrap();
    for (f, bytes) in [("a.bin", vec![1u8; 16_384]), ("b.bin", theirs.clone())] {
        std::fs::write(dir.join(f), bytes).unwrap();
        std::fs::set_permissions(dir.join(f), std::fs::Permissions::from_mode(0o444)).unwrap();
    }
    let tpath = base.join("s.torrent");
    std::fs::write(&tpath, three_file_torrent(&pieces)).unwrap();
    // User skipped c.bin (index 2) at add time.
    let opts = serde_json::json!({
        "output_folder": dl.to_string_lossy(),
        "sort": false,
        "only_files": [0, 1],
    })
    .to_string();
    let added = engine.add_torrent(&tpath.to_string_lossy(), &opts).unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while engine.meta.lock().get(&added.id).and_then(|m| m.health.clone()).as_deref() != Some(HEALTH_FILES_FOREIGN) {
        assert!(Instant::now() < deadline, "never held");
        std::thread::sleep(Duration::from_millis(50));
    }
    let id = added.id;
    let (_, hash) = MaglevEngine::parse_id(&id).unwrap();
    assert_eq!(engine.take_over(&id, &mut PathIo).unwrap(), TakeoverEnd::Done { taken: 1, different: 1 });
    wait_added(&engine, hash).expect("added after take-over");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let m = engine.meta.lock().get(&id).cloned().unwrap();
        if m.gate.is_empty() && m.health.as_deref() == Some(HEALTH_FILES_MISMATCH) {
            break;
        }
        assert!(Instant::now() < deadline, "gate never judged");
        let _ = engine.run(OP_TIMEOUT, engine.tick());
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(engine.find(hash).unwrap().only_files(), Some(vec![0]));
    engine.meta.lock().update(&id, |m| {
        m.paused_by = Some(PAUSED_BY_USER.to_string());
        m.kept_aside = vec!["a (1).bin".into()];
    });

    // Picking either the parent or the torrent folder itself is rejected while files_mismatch is active.
    assert_eq!(
        engine.resolve_files(&id, "folder", "[]", dl.to_str().unwrap()).unwrap_err().code,
        ErrorCode::Permission,
    );
    assert_eq!(
        engine.resolve_files(&id, "folder", "[]", dir.to_str().unwrap()).unwrap_err().code,
        ErrorCode::Permission,
    );

    let fresh = base.join("fresh");
    std::fs::create_dir_all(&fresh).unwrap();
    engine.resolve_files(&id, "folder", "[]", fresh.to_str().unwrap()).unwrap();
    let h = engine.find(hash).expect("re-added at fresh folder");
    assert_eq!(h.output_folder(), fresh.join("Show").as_path());
    assert_eq!(h.only_files(), Some(vec![0, 1]), "mismatched b.bin restored and user-skipped c.bin stays excluded");
    let m = engine.meta.lock().get(&id).cloned().unwrap();
    assert_eq!(m.health, None);
    assert!(m.mismatch.is_empty());
    assert!(m.kept_aside.is_empty());
    assert_eq!(m.ready, None);
    assert_eq!(m.paused_by.as_deref(), Some(PAUSED_BY_USER), "user pause stays");
    assert_eq!(std::fs::read(dir.join("b.bin")).unwrap(), theirs, "old foreign file untouched");
    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

// A governance or file health pass blocks its thread on folder reads, stats and flushes. It runs on the blocking pool,
// so even a runtime with a single worker keeps serving other tasks (transfers, the stream server) meanwhile, and the
// pass can still use timers and spawn on the runtime.
#[test]
fn a_blocking_pass_leaves_the_runtime_workers_free() {
    use std::sync::atomic::AtomicU64;
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    let beats = Arc::new(AtomicU64::new(0));
    let b = beats.clone();
    let beater = rt.spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(5)).await;
            b.fetch_add(1, Ordering::SeqCst);
        }
    });
    let seen = beats.clone();
    let (during, spawned) = rt.block_on(async {
        super::tick::off_workers(&Handle::current(), move || async move {
            let before = seen.load(Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(300));
            let during = seen.load(Ordering::SeqCst) - before;
            tokio::time::sleep(Duration::from_millis(1)).await;
            (during, tokio::spawn(async { 7 }).await.unwrap())
        })
        .await
        .unwrap()
    });
    beater.abort();
    assert_eq!(spawned, 7);
    assert!(during >= 10, "the worker stood still while the pass blocked: {during} beats");
}

// The loop itself must hand both passes to `off_workers`: a plain spawn would put their file IO back on a worker. The
// loop runs every second for the engine's whole life, so this reads its source rather than waiting on one.
#[test]
fn the_tick_loop_runs_both_passes_through_off_workers() {
    let src = include_str!("tick.rs");
    let start = src.find("fn start_tick_loop").expect("start_tick_loop");
    let body = &src[start..start + src[start..].find("\n    }\n").expect("its end")];
    let flat: String = body.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(flat.contains("off_workers(&handle, move || async move { e.tick().await })"), "the governance pass: {flat}");
    assert!(flat.contains("off_workers(&handle, move || async move { e.scan_file_health().await; })"), "the file health scan: {flat}");
    assert!(!flat.contains("tokio::spawn"), "a pass spawned on the workers: {flat}");
}

#[test]
fn torrent_snapshots_expose_boost_mobile_bytes_separately_from_regular_mobile() {
    let (engine, base) = debrid_test_engine("boost-snap");
    let id = "1111111111111111111111111111111111111111";
    let mut m = TorrentMeta {
        added_at: now_secs(),
        timing: Timing::new(),
        ..Default::default()
    };
    // Simulate torrent tick accounting: 20_000 verified bytes, 6_000 from Boost mobile peers on Wi-Fi, plus 2_000 on cellular.
    let mut seen = (0u64, 0u64);
    let boosted = crate::timing::mobile_share(&mut seen, 6_000, 20_000);
    m.timing.add_down(20_000 - boosted, false);
    m.timing.add_boost_down(boosted);
    m.timing.add_down(2_000, true);
    assert_eq!(m.timing.session_bytes, 22_000);
    assert_eq!(m.timing.bytes_wifi, 14_000);
    assert_eq!(m.timing.bytes_mobile, 8_000);
    assert_eq!(m.timing.boost_mobile_bytes, 6_000);

    let pending = PendingAdd {
        source: String::new(),
        name: Some("boosted.bin".into()),
        only_files: None,
        output_folder: None,
        sequential: false,
        file_priorities: None,
        error: None,
        sort: None,
        category: None,
        sort_folders: None,
        folder_exact: false,
        total_bytes: 22_000,
        foreign_left: vec![],
    };
    let psnap = engine.pending_snapshot(id, &m, &pending);
    assert_eq!(psnap.boost_mobile_bytes, 6_000);
    assert_eq!(psnap.bytes_mobile, 8_000);
    let json = serde_json::to_value(&psnap).unwrap();
    assert_eq!(json["boost_mobile_bytes"].as_u64(), Some(6_000));
    assert_eq!(json["bytes_mobile"].as_u64(), Some(8_000));

    let moving = MoveEntry {
        name: "boosted.bin".into(),
        folder: base.to_string_lossy().into_owned(),
        progress_bytes: 22_000,
        total_bytes: 22_000,
        finished: true,
        progress: Arc::new(MoveProgress::new(22_000)),
    };
    let msnap = engine.moving_snapshot(id, &m, &moving);
    assert_eq!(msnap.boost_mobile_bytes, 6_000);

    // Non-boosted cellular torrent keeps boost_mobile_bytes at 0.
    let mut plain = TorrentMeta {
        added_at: now_secs(),
        timing: Timing::new(),
        ..Default::default()
    };
    plain.timing.add_down(10_000, true);
    let plain_snap = engine.pending_snapshot(id, &plain, &pending);
    assert_eq!(plain_snap.bytes_mobile, 10_000);
    assert_eq!(plain_snap.boost_mobile_bytes, 0);

    let _ = engine.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}
