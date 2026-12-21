use super::*;

fn tags(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("maglev-dl-timing-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap()
}

fn manager(rt: &tokio::runtime::Runtime, dir: &Path, blocked: &[&str]) -> Arc<Downloads> {
    Downloads::build(rt.handle().clone(), None, dir, dir, None, tags(blocked))
}

fn put(d: &Arc<Downloads>, id: &str, state: State, f: impl FnOnce(&mut DlRecord)) {
    let mut rec = DlRecord {
        id: id.into(),
        url: "https://x.test/a.bin".into(),
        state,
        folder: d.default_dir.to_string_lossy().into_owned(),
        timing: Timing::new(),
        ..DlRecord::default()
    };
    f(&mut rec);
    let mut inner = d.inner.lock();
    inner.live.insert(id.into(), Live::default());
    inner.records.insert(id.into(), rec);
}

fn snap(d: &Arc<Downloads>, id: &str) -> Value {
    d.snapshots().into_iter().find(|s| s["id"] == id).unwrap()
}

fn set_held(d: &Arc<Downloads>, id: &str, held: u64) {
    d.update(id, |r, _| r.held = held).unwrap();
}

const SEC: Duration = Duration::from_secs(1);

#[test]
fn downloading_counts_time_and_bytes_and_finishing_counts_time_only() {
    let (rt, dir) = (rt(), tmp("only"));
    let d = manager(&rt, &dir, &[]);
    put(&d, "dl_d", State::Downloading, |r| r.held = 1000);
    for (id, st) in [
        ("dl_paused", State::Paused(PauseReason::User)),
        ("dl_wifi", State::Paused(PauseReason::Network)),
        ("dl_queued", State::Queued),
        ("dl_resolving", State::Resolving),
        ("dl_verifying", State::Verifying),
        ("dl_error", State::Error(DlError::Network)),
        ("dl_done", State::Finished),
    ] {
        put(&d, id, st, |r| r.held = 1000);
    }
    d.account(SEC, false); // first reading is the baseline
    for id in ["dl_d", "dl_paused", "dl_wifi", "dl_queued", "dl_resolving", "dl_verifying", "dl_error", "dl_done"] {
        set_held(&d, id, 1500);
    }
    d.account(SEC, true);
    let s = snap(&d, "dl_d");
    assert_eq!(s["active_secs"], 2);
    assert_eq!(s["session_bytes"], 500);
    assert_eq!((s["bytes_wifi"].as_u64(), s["bytes_mobile"].as_u64()), (Some(0), Some(500)));
    // Joining video and audio: the time is part of "Done in", but no byte is downloaded.
    let s = snap(&d, "dl_verifying");
    assert_eq!((s["active_secs"].as_i64(), s["session_bytes"].as_u64()), (Some(2), Some(0)));
    for id in ["dl_paused", "dl_wifi", "dl_queued", "dl_resolving", "dl_error", "dl_done"] {
        let s = snap(&d, id);
        assert_eq!((s["active_secs"].as_i64(), s["session_bytes"].as_u64()), (Some(0), Some(0)), "{id}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wifi_and_mobile_split_follows_the_network_at_the_time() {
    let (rt, dir) = (rt(), tmp("split"));
    let d = manager(&rt, &dir, &[]);
    put(&d, "dl_a", State::Downloading, |r| r.held = 0);
    d.account(SEC, false);
    set_held(&d, "dl_a", 700);
    d.account(SEC, false);
    set_held(&d, "dl_a", 1000);
    d.account(SEC, true);
    let s = snap(&d, "dl_a");
    assert_eq!((s["bytes_wifi"].as_u64(), s["bytes_mobile"].as_u64(), s["session_bytes"].as_u64()), (Some(700), Some(300), Some(1000)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn bytes_on_disk_at_a_resume_are_not_counted_and_the_tail_before_a_pause_is() {
    let (rt, dir) = (rt(), tmp("resume"));
    let d = manager(&rt, &dir, &[]);
    put(&d, "dl_a", State::Downloading, |r| r.held = 5000);
    d.update("dl_a", |_, l| l.acct = Some(5000)).unwrap();
    set_held(&d, "dl_a", 5400);
    // The user pauses before the next one-second pass: the 400 bytes still count.
    d.dispatch("dl_a", Event::UserPause);
    assert_eq!(d.state_of("dl_a"), Some(State::Paused(PauseReason::User)));
    assert_eq!(snap(&d, "dl_a")["session_bytes"], 400);
    // Paused: nothing counts, the baseline follows the file.
    set_held(&d, "dl_a", 9000);
    d.account(SEC, false);
    assert_eq!(snap(&d, "dl_a")["session_bytes"], 400);
    assert_eq!(snap(&d, "dl_a")["active_secs"], 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn finished_at_is_set_once_by_the_state_change() {
    let mut rec = DlRecord { state: State::Downloading, timing: Timing::new(), ..DlRecord::default() };
    let mut live = Live::default();
    account_settle(&mut rec, &mut live, 100);
    assert_eq!(rec.timing.finished_at, 0);
    rec.state = State::Finished;
    account_settle(&mut rec, &mut live, 200);
    account_settle(&mut rec, &mut live, 300);
    assert_eq!(rec.timing.finished_at, 200);
}

#[test]
fn a_failed_item_that_the_old_file_never_finished_can_still_finish_after_restore() {
    let (rt, dir) = (rt(), tmp("old"));
    // Records as 0.25 wrote them: no `timing` key at all.
    let mut done = serde_json::to_value(DlRecord { id: "dl_done".into(), state: State::Finished, ..DlRecord::default() }).unwrap();
    let mut open = serde_json::to_value(DlRecord { id: "dl_open".into(), state: State::Queued, ..DlRecord::default() }).unwrap();
    done.as_object_mut().unwrap().remove("timing");
    open.as_object_mut().unwrap().remove("timing");
    std::fs::write(dir.join(STORE_FILE), json!({ "version": 1, "downloads": [done, open] }).to_string()).unwrap();
    let d = manager(&rt, &dir, &[]);
    for id in ["dl_done", "dl_open"] {
        let s = snap(&d, id);
        assert_eq!((s["active_secs"].as_i64(), s["finished_at"].as_i64(), s["session_bytes"].as_u64()), (Some(0), Some(0), Some(0)));
    }
    // The old finished one never gets a made-up time; the old unfinished one stamps when it really finishes.
    d.update("dl_done", |r, l| account_settle(r, l, 500)).unwrap();
    assert_eq!(snap(&d, "dl_done")["finished_at"], 0);
    d.update("dl_open", |r, l| {
        r.state = State::Finished;
        account_settle(r, l, 600)
    })
    .unwrap();
    assert_eq!(snap(&d, "dl_open")["finished_at"], 600);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn timing_survives_a_restart_and_the_timing_pass_saves_by_itself() {
    let (rt, dir) = (rt(), tmp("persist"));
    let d = manager(&rt, &dir, &[]);
    put(&d, "dl_a", State::Downloading, |r| r.held = 10);
    d.account(SEC, true);
    // A recent save: the pass does not write again.
    assert!(!std::fs::read_to_string(dir.join(STORE_FILE)).unwrap_or_default().contains("dl_a"));
    // Older than the save interval: the pass writes the list, so a kill loses at most that long.
    *d.last_save.lock() = Instant::now().checked_sub(TIMING_SAVE_EVERY + SEC).unwrap_or_else(Instant::now);
    d.account(SEC, true);
    drop(d);
    let d2 = manager(&rt, &dir, &[]);
    assert_eq!(snap(&d2, "dl_a")["active_secs"], 2);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn file_changed_retry_resets_the_counters_but_other_retries_keep_them() {
    let (rt, dir) = (rt(), tmp("reset"));
    let d = manager(&rt, &dir, &["battery"]);
    let counted = |r: &mut DlRecord| {
        r.timing.active_ms = 9000;
        r.timing.finished_at = 5;
        r.timing.session_bytes = 100;
        r.timing.bytes_wifi = 60;
        r.timing.bytes_mobile = 40;
        r.timing.boost_mobile_bytes = 40;
    };
    put(&d, "dl_changed", State::Error(DlError::FileChanged), counted);
    put(&d, "dl_net", State::Error(DlError::Network), counted);
    d.retry("dl_changed").unwrap();
    d.retry("dl_net").unwrap();
    let s = snap(&d, "dl_changed");
    assert_eq!(
        (
            s["active_secs"].as_i64(),
            s["finished_at"].as_i64(),
            s["session_bytes"].as_u64(),
            s["bytes_wifi"].as_u64(),
            s["bytes_mobile"].as_u64(),
            s["boost_mobile_bytes"].as_u64(),
        ),
        (Some(0), Some(0), Some(0), Some(0), Some(0), Some(0))
    );
    let s = snap(&d, "dl_net");
    assert_eq!(
        (
            s["active_secs"].as_i64(),
            s["finished_at"].as_i64(),
            s["session_bytes"].as_u64(),
            s["boost_mobile_bytes"].as_u64(),
        ),
        (Some(9), Some(5), Some(100), Some(40))
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn boost_mobile_bytes_is_tracked_separately_from_regular_metered_traffic() {
    let (rt, dir) = (rt(), tmp("boost-split"));
    let d = manager(&rt, &dir, &[]);
    put(&d, "dl_boost", State::Downloading, |r| r.held = 0);
    put(&d, "dl_cell", State::Downloading, |r| r.held = 0);
    d.account(SEC, false); // baseline
    // Boost downloads 1000 bytes over Wi-Fi + 300 bytes fetched over Boost mobile.
    d.update("dl_boost", |r, l| {
        r.held = 1000;
        l.mobile_bytes.fetch_add(300, Ordering::Relaxed);
    })
    .unwrap();
    d.account(SEC, false);
    // Regular cellular downloads 500 bytes with no Boost mobile bytes.
    set_held(&d, "dl_cell", 500);
    d.account(SEC, true);
    let sb = snap(&d, "dl_boost");
    assert_eq!(sb["session_bytes"].as_u64(), Some(1000));
    assert_eq!(sb["bytes_wifi"].as_u64(), Some(700));
    assert_eq!(sb["bytes_mobile"].as_u64(), Some(300));
    assert_eq!(sb["boost_mobile_bytes"].as_u64(), Some(300));
    let sc = snap(&d, "dl_cell");
    assert_eq!(sc["session_bytes"].as_u64(), Some(500));
    assert_eq!(sc["bytes_wifi"].as_u64(), Some(0));
    assert_eq!(sc["bytes_mobile"].as_u64(), Some(500));
    assert_eq!(sc["boost_mobile_bytes"].as_u64(), Some(0));
    let _ = std::fs::remove_dir_all(&dir);
}
