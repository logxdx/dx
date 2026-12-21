use super::*;

fn info(size: Option<u64>, validator: Option<&str>) -> ProbeInfo {
    ProbeInfo { size, validator: validator.map(str::to_string), resumable: true, probe_was_206: true }
}

#[test]
fn display_url_drops_credentials_query_and_fragment() {
    assert_eq!(
        display_url("https://user:secret@files.example.com:8443/a/b%20c.zip?token=abc#frag"),
        "https://files.example.com:8443/a/b%20c.zip"
    );
    assert_eq!(display_url("not a url"), "");
}

#[test]
fn credentials_are_split_from_the_stored_link() {
    let (u, auth) = parse_http_url("https://me:p%40ss@x.test/f.bin#top").unwrap();
    assert_eq!(u.as_str(), "https://x.test/f.bin");
    assert_eq!(auth, Some(("me".to_string(), "p@ss".to_string())));
    let (u, auth) = parse_http_url("http://x.test/f.bin?a=1").unwrap();
    assert_eq!(u.as_str(), "http://x.test/f.bin?a=1");
    assert_eq!(auth, None);
}

#[test]
fn other_schemes_are_rejected_as_invalid_source() {
    for bad in ["ftp://x.test/a", "magnet:?xt=urn:btih:abc", "file:///etc/passwd", "javascript:alert(1)", "nope", ""] {
        let e = parse_http_url(bad).unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidSource, "{bad}");
    }
}

#[test]
fn governance_tags_map_to_pause_reasons() {
    assert_eq!(reason_for_tag("wifi_only"), PauseReason::Network);
    assert_eq!(reason_for_tag("vpn_required"), PauseReason::Network);
    assert_eq!(reason_for_tag("battery"), PauseReason::Battery);
    assert_eq!(reason_for_tag("charging_only"), PauseReason::Battery);
    assert_eq!(reason_for_tag("schedule"), PauseReason::Schedule);
    assert_eq!(reason_for_tag("storage_full"), PauseReason::Storage);
    assert_eq!(reason_for_tag("offline"), PauseReason::Offline);
}

fn tags(t: &[&str]) -> Vec<String> {
    t.iter().map(|s| s.to_string()).collect()
}

#[test]
fn offline_pauses_working_and_waiting_downloads_with_its_own_reason() {
    let b = tags(&["offline"]);
    for st in [State::Downloading, State::Queued, State::Resolving] {
        assert_eq!(
            gov_event(st, &b),
            Some((Event::GovBlock(PauseReason::Offline), "offline".to_string())),
            "{st:?}"
        );
    }
    assert_eq!(gov_event(State::Finished, &b), None);
    assert_eq!(gov_event(State::Paused(PauseReason::User), &b), None);
    assert_eq!(gov_event(State::Downloading, &tags(&[])), None);
}

#[test]
fn every_tag_now_pauses_a_queued_or_probing_download() {
    let b = tags(&["wifi_only"]);
    for st in [State::Downloading, State::Queued, State::Resolving] {
        assert_eq!(
            gov_event(st, &b),
            Some((Event::GovBlock(PauseReason::Network), "wifi_only".to_string())),
            "{st:?}"
        );
    }
}

#[test]
fn the_most_actionable_tag_wins() {
    let top = |t: &[&str]| gov_event(State::Queued, &tags(t)).map(|(_, tag)| tag);
    assert_eq!(top(&["offline", "wifi_only"]).as_deref(), Some("wifi_only"));
    assert_eq!(top(&["wifi_only", "offline"]).as_deref(), Some("wifi_only"));
    assert_eq!(top(&["schedule", "battery"]).as_deref(), Some("battery"));
    assert_eq!(top(&["offline", "schedule"]).as_deref(), Some("schedule"));
    assert_eq!(top(&["battery", "wifi_only"]).as_deref(), Some("wifi_only"));
    assert_eq!(top(&["wifi_only", "storage_full"]).as_deref(), Some("storage_full"));
    assert_eq!(top(&["storage_full", "storage_unavailable", "offline"]).as_deref(), Some("storage_unavailable"));
    assert_eq!(top(&[]), None);
}

#[test]
fn a_storage_pause_keeps_its_real_tag() {
    assert_eq!(storage_pause_tag(Some("storage_unavailable"), None), "storage_unavailable");
    assert_eq!(storage_pause_tag(Some("storage_full"), Some("storage_unavailable")), "storage_full");
    assert_eq!(storage_pause_tag(None, Some("storage_unavailable")), "storage_unavailable");
    assert_eq!(storage_pause_tag(None, None), "storage_full");
    assert_eq!(storage_pause_tag(Some("wifi_only"), Some("offline")), "storage_full");
}

#[test]
fn wifi_and_vpn_tags_block_the_network_but_offline_does_not() {
    assert!(blocks_network(&tags(&["wifi_only"])));
    assert!(blocks_network(&tags(&["offline", "vpn_required"])));
    assert!(!blocks_network(&tags(&["offline"])));
    assert!(!blocks_network(&tags(&["battery", "schedule", "storage_full"])));
    assert!(!blocks_network(&tags(&[])));
}

#[test]
fn the_redirect_refusal_is_found_in_an_error_chain() {
    let inner = io::Error::new(io::ErrorKind::Other, LOCAL_REDIRECT_MSG);
    assert!(chain_contains(&inner, LOCAL_REDIRECT_MSG));
    let other = io::Error::new(io::ErrorKind::Other, "timed out");
    assert!(!chain_contains(&other, LOCAL_REDIRECT_MSG));
}

#[cfg(unix)]
#[test]
fn free_space_reads_the_nearest_existing_folder() {
    let d = std::env::temp_dir();
    assert!(free_space(&d).is_some());
    assert!(free_space(&d.join("maglev-not-created-yet").join("sub")).is_some());
}

#[test]
fn state_names_match_the_snapshot_contract() {
    assert_eq!(state_name(State::Resolving), "resolving");
    assert_eq!(state_name(State::Paused(PauseReason::User)), "paused");
    assert_eq!(state_name(State::NeedsLink), "needs_link");
    assert_eq!(state_name(State::Error(DlError::Network)), "error");
    assert_eq!(state_name(State::Finished), "finished");
}

#[test]
fn a_new_link_must_match_size_and_validator() {
    assert!(link_matches(Some(100), Some("\"a\""), &info(Some(100), Some("\"a\""))));
    assert!(!link_matches(Some(100), Some("\"a\""), &info(Some(101), Some("\"a\""))));
    assert!(!link_matches(Some(100), Some("\"a\""), &info(Some(100), Some("\"b\""))));
    // The stored validator cannot be proven by the new link.
    assert!(!link_matches(Some(100), Some("\"a\""), &info(Some(100), None)));
    // Nothing stored to compare.
    assert!(link_matches(None, None, &info(Some(100), Some("\"a\""))));
    assert!(!link_matches(Some(100), None, &info(None, None)));
}

#[test]
fn options_accept_the_contract_shape() {
    let o = parse_options(
        r#"{"name":"a.zip","folder":"/x","paused":true,"segments":4,
                "headers":{"Cookie":"a=b","Referer":"https://r.test","User-Agent":"UA"},"down_limit_bps":1000}"#,
    )
    .unwrap();
    assert_eq!(o.name.as_deref(), Some("a.zip"));
    assert!(o.paused);
    assert_eq!(o.segments, Some(4));
    let h = o.headers.unwrap();
    assert_eq!(h.cookie.as_deref(), Some("a=b"));
    assert_eq!(h.user_agent.as_deref(), Some("UA"));
    assert_eq!(o.down_limit_bps, Some(1000));
    assert!(parse_options("").unwrap().name.is_none());
    assert!(parse_options("null").is_ok());
}

#[test]
fn options_accept_video_site_parts() {
    let o = parse_options(
        r#"{"parts":{"video":{"url":"https://v.test/v","size":1000,"headers":{"User-Agent":"UA"}},"audio":{"url":"https://a.test/a"}},
                "headers":{"User-Agent":"UA"}}"#,
    )
    .unwrap();
    let p = o.parts.unwrap();
    assert_eq!(p.video.size, Some(1000));
    assert_eq!(p.audio.url, "https://a.test/a");
    assert!(parse_options("{}").unwrap().parts.is_none());
    assert_eq!(parse_options(r#"{"parts":{"video":{"url":"https://v.test/v"}}}"#).unwrap_err().code, ErrorCode::InvalidArgument);
}

#[test]
fn options_reject_bad_segments_and_unsupported_hash() {
    assert_eq!(parse_options(r#"{"segments":0}"#).unwrap_err().code, ErrorCode::InvalidArgument);
    assert_eq!(parse_options(r#"{"segments":33}"#).unwrap_err().code, ErrorCode::InvalidArgument);
    assert_eq!(parse_options(r#"{"segments":32}"#).unwrap().segments, Some(32));
    assert_eq!(parse_options(r#"{"segments":17}"#).unwrap().segments, Some(17));
    // The stream chunk count is pulled into 1 to 12, never refused.
    assert_eq!(parse_options("{}").unwrap().stream_chunks, None);
    assert_eq!(parse_options(r#"{"stream_chunks":9}"#).unwrap().stream_chunks, Some(9));
    assert_eq!(parse_options(r#"{"stream_chunks":0}"#).unwrap().stream_chunks, Some(1));
    assert_eq!(parse_options(r#"{"stream_chunks":40}"#).unwrap().stream_chunks, Some(12));
    assert_eq!(
        parse_options(r#"{"expected_hash":{"alg":"sha256","hex":"ab"}}"#).unwrap_err().code,
        ErrorCode::Unsupported
    );
    assert_eq!(parse_options("{bad").unwrap_err().code, ErrorCode::InvalidArgument);
}

#[test]
fn io_errors_map_to_events() {
    assert_eq!(io_event(&io::Error::from_raw_os_error(28), 3), Event::Enospc);
    assert_eq!(io_event(&io::Error::from_raw_os_error(13), 3), Event::Eacces);
    assert_eq!(io_event(&io::Error::new(io::ErrorKind::PermissionDenied, "x"), 3), Event::Eacces);
    assert_eq!(io_event(&io::Error::new(io::ErrorKind::Other, "x"), 3), Event::Transient { attempts: 3 });
    // Read-only storage and a full quota.
    assert_eq!(io_event(&io::Error::from_raw_os_error(30), 0), Event::Eacces);
    assert_eq!(io_event(&io::Error::from_raw_os_error(122), 0), Event::Enospc);
}

#[test]
fn storage_faults_do_not_become_network_errors() {
    // ENOENT, EIO, ENXIO, ENODEV, ENOTDIR, ESTALE: the folder or the card is gone.
    for code in [2, 5, 6, 19, 20, 116] {
        assert_eq!(io_event(&io::Error::from_raw_os_error(code), 4), Event::StorageGone, "{code}");
    }
    assert_eq!(io_event(&io::Error::new(io::ErrorKind::NotFound, "x"), 4), Event::StorageGone);
    // EFBIG: FAT32 4 GB limit.
    assert_eq!(io_event(&io::Error::from_raw_os_error(27), 4), Event::FileTooLarge);
}

#[test]
fn new_error_copy_is_plain_english() {
    assert_eq!(
        error_message(DlError::StorageUnavailable, None),
        "The folder isn't available. Is the SD card in?"
    );
    assert_eq!(
        error_message(DlError::FileTooLarge, None),
        "This file is bigger than the card's format allows (4 GB). Use phone storage."
    );
    assert_eq!(
        error_message(DlError::LocalRedirect, None),
        "A redirect tried to send Maglev to a device on your network, so it stopped."
    );
    assert_eq!(error_message(DlError::LanAddress, None), "This address points to a device on your network.");
}

#[test]
fn finishing_renames_to_a_free_name_and_drops_the_sidecar() {
    let d = std::env::temp_dir().join(format!("maglev-dl-finish-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("a.bin.part"), b"12345").unwrap();
    std::fs::write(d.join("a.bin.maglev-dl.json"), b"{}").unwrap();
    std::fs::write(d.join("a.bin"), b"other").unwrap();
    let mut rec = DlRecord {
        name: "a.bin".into(),
        folder: d.to_string_lossy().into_owned(),
        size: Some(5),
        ..DlRecord::default()
    };
    finish_files(&mut rec).unwrap();
    assert_eq!(rec.name, "a (1).bin");
    assert_eq!(std::fs::read(d.join("a (1).bin")).unwrap(), b"12345");
    assert_eq!(std::fs::read(d.join("a.bin")).unwrap(), b"other");
    assert!(!d.join("a.bin.part").exists());
    assert!(!d.join("a.bin.maglev-dl.json").exists());
    let _ = std::fs::remove_dir_all(&d);
}

fn finish_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("maglev-dl-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn finish_with(d: &Path, name: &str, bytes: &[u8]) -> String {
    std::fs::write(part_path(d, name), bytes).unwrap();
    let mut rec = DlRecord { name: name.into(), folder: d.to_string_lossy().into_owned(), size: Some(bytes.len() as u64), ..DlRecord::default() };
    finish_files(&mut rec).unwrap();
    rec.name
}

#[test]
fn finishing_gives_a_bare_name_the_extension_of_its_bytes() {
    let d = finish_dir("finish-sniff");
    let mut ts = vec![0u8; 400];
    for i in [0, 188, 376] {
        ts[i] = 0x47;
    }
    let mut mp4 = vec![0, 0, 0, 0x18];
    mp4.extend_from_slice(b"ftypisom");
    let mut m4a = vec![0, 0, 0, 0x18];
    m4a.extend_from_slice(b"ftypM4A ");
    let mut webm = vec![0x1A, 0x45, 0xDF, 0xA3, 0x9F];
    webm.extend_from_slice(b"webm");
    let cases: Vec<(&str, Vec<u8>, &str)> = vec![
        ("video", mp4, "video.mp4"),
        ("песня", m4a, "песня.m4a"),
        ("動画", ts, "動画.ts"),
        ("a", b"ID3\x04\0\0\0".to_vec(), "a.mp3"),
        ("b", vec![0xFF, 0xF1, 0x50, 0x80], "b.aac"),
        ("c", webm, "c.webm"),
        ("d", b"OggS\0\x02".to_vec(), "d.ogg"),
        ("e", b"fLaC\0".to_vec(), "e.flac"),
        ("f", vec![0xFF, 0xD8, 0xFF, 0xE0], "f.jpg"),
        ("g", vec![0x89, b'P', b'N', b'G'], "g.png"),
        ("h", b"GIF89a".to_vec(), "h.gif"),
        ("i", b"RIFF\x24\0\0\0WEBPVP8 ".to_vec(), "i.webp"),
        ("j", b"%PDF-1.4".to_vec(), "j.pdf"),
        ("k", vec![b'P', b'K', 3, 4], "k.zip"),
    ];
    for (name, bytes, want) in cases {
        assert_eq!(finish_with(&d, name, &bytes), want);
        assert!(final_path(&d, want).is_file());
        assert!(!part_path(&d, name).exists());
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn finishing_never_renames_a_name_that_has_an_extension_or_an_unknown_start() {
    let d = finish_dir("finish-keep");
    assert_eq!(finish_with(&d, "clip.bin", b"%PDF-1.4"), "clip.bin");
    assert_eq!(finish_with(&d, "movie.mkv", &[0xFF, 0xD8, 0xFF]), "movie.mkv");
    assert_eq!(finish_with(&d, "notes", b"just text"), "notes");
    // A taken name gets a number before the new extension, never a second extension.
    std::fs::write(final_path(&d, "video.mp4"), b"x").unwrap();
    let mut mp4 = vec![0, 0, 0, 0x18];
    mp4.extend_from_slice(b"ftypisom");
    assert_eq!(finish_with(&d, "video", &mp4), "video (1).mp4");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_stop_while_the_new_name_is_stored_leaves_a_part_file_under_the_stored_name() {
    let d = finish_dir("finish-stage");
    std::fs::write(part_path(&d, "clip"), b"abc").unwrap();
    std::fs::write(sidecar_path(&d, "clip"), b"{}").unwrap();
    let leftovers = stage_name(&d, "clip", "clip.mp4").unwrap();
    // Stopped before the record was saved: the old name is still whole.
    assert_eq!(std::fs::read(part_path(&d, "clip")).unwrap(), b"abc");
    assert!(sidecar_path(&d, "clip").exists());
    // Stopped after the save, before the old names went: the new name is whole too.
    assert_eq!(std::fs::read(part_path(&d, "clip.mp4")).unwrap(), b"abc");
    assert!(sidecar_path(&d, "clip.mp4").exists());
    for f in leftovers {
        let _ = std::fs::remove_file(f);
    }
    assert!(!part_path(&d, "clip").exists());
    assert_eq!(std::fs::read(part_path(&d, "clip.mp4")).unwrap(), b"abc");
    assert!(stage_name(&d, "missing", "missing.mp4").is_none());
    // A link that can't be made changes nothing: the old name stays whole and no half-made new name is left.
    std::fs::write(part_path(&d, "talk"), b"xyz").unwrap();
    std::fs::write(sidecar_path(&d, "talk"), b"{}").unwrap();
    std::fs::write(sidecar_path(&d, "talk.mp3"), b"other").unwrap();
    assert!(stage_name(&d, "talk", "talk.mp3").is_none());
    assert_eq!(std::fs::read(part_path(&d, "talk")).unwrap(), b"xyz");
    assert!(sidecar_path(&d, "talk").exists());
    assert!(!part_path(&d, "talk.mp3").exists());
    std::fs::write(part_path(&d, "talk.ogg"), b"other").unwrap();
    assert!(stage_name(&d, "talk", "talk.ogg").is_none());
    assert_eq!(std::fs::read(part_path(&d, "talk")).unwrap(), b"xyz");
    assert_eq!(std::fs::read(part_path(&d, "talk.ogg")).unwrap(), b"other");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn remove_keeps_or_deletes_the_files() {
    let d = std::env::temp_dir().join(format!("maglev-dl-remove-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let rec = DlRecord { name: "a.bin".into(), folder: d.to_string_lossy().into_owned(), ..DlRecord::default() };
    std::fs::write(d.join("a.bin.part"), b"1").unwrap();
    std::fs::write(d.join("a.bin.maglev-dl.json"), b"{}").unwrap();
    delete_files(&rec, false, false);
    assert!(d.join("a.bin.part").exists());
    assert!(d.join("a.bin.maglev-dl.json").exists(), "a kept part keeps its resume record");
    delete_files(&rec, true, false);
    assert!(!d.join("a.bin.part").exists());
    assert!(!d.join("a.bin.maglev-dl.json").exists());
    std::fs::write(d.join("a.bin"), b"done").unwrap();
    delete_files(&rec, false, true);
    assert!(d.join("a.bin").exists());
    delete_files(&rec, true, true);
    assert!(!d.join("a.bin").exists());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn error_copy_is_plain_english() {
    assert_eq!(error_message(DlError::NotAFile, None), "This link opens a web page, not a file.");
    assert_eq!(error_message(DlError::FileChanged, None), "That link points to a different file");
    assert_eq!(error_message(DlError::HttpStatus, Some(404)), "The file isn't there anymore (404).");
    assert_eq!(error_message(DlError::HttpStatus, Some(500)), "The server returned an error (500).");
}

// ---- second hardening round ----

fn rec_json(id: &str, url: &str) -> serde_json::Value {
    serde_json::to_value(DlRecord { id: id.into(), url: url.into(), ..DlRecord::default() }).unwrap()
}

#[test]
fn one_bad_saved_entry_keeps_the_good_ones() {
    let file = json!({
        "version": 1,
        "downloads": [
            rec_json("dl_a", "https://x.test/a.bin"),
            { "id": "dl_bad", "state": "NotAState", "url": "https://secret.example/?token=1" },
            { "id": "dl_worse", "size": "huge" },
            rec_json("dl_b", "https://x.test/b.bin"),
            { "url": "https://x.test/noid.bin" },
        ],
    });
    let p = parse_store(file.to_string().as_bytes());
    assert!(!p.unreadable);
    assert_eq!(p.records.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), vec!["dl_a", "dl_b"]);
    assert_eq!(p.skipped, 3);
}

#[test]
fn a_clean_saved_list_skips_nothing_and_old_files_still_load() {
    // An entry written before `needs_login` and `stalled` existed.
    let old = r#"{"version":1,"downloads":[{"id":"dl_old","url":"https://x.test/a.bin","state":"Queued","held":5}]}"#;
    let p = parse_store(old.as_bytes());
    assert!(!p.unreadable);
    assert_eq!(p.skipped, 0);
    assert_eq!(p.records.len(), 1);
    assert_eq!(p.records[0].held, 5);
    assert!(!p.records[0].needs_login);
}

#[test]
fn a_broken_file_is_unreadable_not_empty() {
    for bad in ["", "{", "not json", "[]", r#"{"version":1}"#, r#"{"downloads":3}"#] {
        let p = parse_store(bad.as_bytes());
        assert!(p.unreadable, "{bad}");
        assert!(p.records.is_empty());
    }
}

#[test]
fn the_backup_name_carries_the_time() {
    assert_eq!(corrupt_backup_name(1700000000), "maglev-downloads.corrupt-1700000000.json");
}

#[test]
fn saved_copies_never_hold_a_signed_query_or_the_final_query() {
    let rec = DlRecord {
        id: "dl_a".into(),
        url: "https://cdn.test/f.zip?X-Amz-Signature=abc&id=1".into(),
        final_url: Some("https://edge.test/f.zip?token=zzz".into()),
        ..DlRecord::default()
    };
    let p = persisted(&rec);
    assert_eq!(p.url, "https://cdn.test/f.zip");
    assert_eq!(p.final_url.as_deref(), Some("https://edge.test/f.zip"));
    assert!(p.needs_login);
    let text = serde_json::to_string(&p).unwrap();
    assert!(!text.contains("abc") && !text.contains("zzz"));
    // The copy in memory keeps what it needs to go on.
    assert!(rec.url.contains("X-Amz-Signature"));
}

// A debrid link is a secret even when its query looks harmless: the saved copy keeps only host and path.
#[test]
fn a_secret_link_is_saved_without_its_query_and_waits_for_a_fresh_one() {
    let rec = DlRecord {
        id: "dl_a".into(),
        url: "https://cdn.test/dl/abc123?id=1".into(),
        secret_link: true,
        debrid_job_id: Some("dj_1".into()),
        file_key: Some("a.mkv".into()),
        ..DlRecord::default()
    };
    let p = persisted(&rec);
    assert_eq!(p.url, "https://cdn.test/");
    assert!(p.needs_login && p.secret_link);
    assert_eq!(p.debrid_job_id.as_deref(), Some("dj_1"));
    let text = serde_json::to_string(&p).unwrap();
    assert!(!text.contains("id=1") && !text.contains("abc123"));
}

#[test]
fn a_plain_query_is_saved_as_it_is() {
    let rec = DlRecord {
        id: "dl_a".into(),
        url: "https://x.test/get?file=a.zip".into(),
        final_url: Some("https://x.test/get?file=a.zip".into()),
        ..DlRecord::default()
    };
    let p = persisted(&rec);
    assert_eq!(p.url, "https://x.test/get?file=a.zip");
    assert!(!p.needs_login);
    assert_eq!(p.final_url.as_deref(), Some("https://x.test/get"));
}

#[test]
fn a_clean_page_url_is_saved_as_it_is() {
    let rec = DlRecord {
        id: "dl_a".into(),
        page_url: Some("https://site.test/watch?v=42&t=10#c".into()),
        ..DlRecord::default()
    };
    assert_eq!(persisted(&rec).page_url.as_deref(), Some("https://site.test/watch?v=42&t=10#c"));
    assert_eq!(persisted(&DlRecord::default()).page_url, None);
}

#[test]
fn a_secret_looking_page_query_is_cut_off_before_saving() {
    for u in [
        "https://site.test/watch?v=42&token=abc",
        "https://site.test/watch?X-Amz-Signature=abc",
        "https://site.test/watch?session=abc#x",
        "https://user:pw@site.test/watch?v=42",
    ] {
        let rec = DlRecord { id: "dl_a".into(), page_url: Some(u.into()), ..DlRecord::default() };
        let p = persisted(&rec);
        let text = serde_json::to_string(&p).unwrap();
        assert_eq!(p.page_url.as_deref().map(|s| s.starts_with("https://site.test/watch")), Some(true), "{u}");
        assert!(!text.contains("abc") && !text.contains("pw@"), "{u}: {text}");
        // The copy in memory keeps the whole page address.
        assert_eq!(rec.page_url.as_deref(), Some(u));
    }
    assert_eq!(persisted_page_url(""), None);
    assert_eq!(persisted_page_url("   "), None);
    // Only the secret keys go: the key that names the video stays, so the saved page still tells videos apart.
    assert_eq!(persisted_page_url("https://site.test/watch?v=42&token=abc").as_deref(), Some("https://site.test/watch?v=42"));
    assert_eq!(persisted_page_url("https://user:pw@site.test/watch?v=42").as_deref(), Some("https://site.test/watch?v=42"));
    assert_eq!(persisted_page_url("https://site.test/watch?session=abc#x").as_deref(), Some("https://site.test/watch"));
}

#[test]
fn the_page_url_option_is_taken_when_it_is_a_web_page_and_ignored_otherwise() {
    let o = parse_options(r#"{"page_url":"https://site.test/p?x=1"}"#).unwrap();
    assert_eq!(clean_page_url(o.page_url.as_deref()).as_deref(), Some("https://site.test/p?x=1"));
    assert_eq!(clean_page_url(Some("  https://site.test/p  ")).as_deref(), Some("https://site.test/p"));
    assert_eq!(clean_page_url(Some("")), None);
    assert_eq!(clean_page_url(Some("file:///etc/passwd")), None);
    assert_eq!(clean_page_url(Some("javascript:alert(1)")), None);
    assert_eq!(clean_page_url(None), None);
    assert_eq!(parse_options("{}").unwrap().page_url, None);
}

#[test]
fn the_page_url_survives_the_store_and_shows_in_the_download_json() {
    let rec = DlRecord { id: "dl_a".into(), page_url: Some("https://site.test/p".into()), ..DlRecord::default() };
    let file = json!({ "version": 1, "downloads": [serde_json::to_value(persisted(&rec)).unwrap()] });
    let back = parse_store(file.to_string().as_bytes());
    assert_eq!(back.records[0].page_url.as_deref(), Some("https://site.test/p"));
    // A record saved before the field existed loads with none.
    let old = parse_store(json!({ "downloads": [ { "id": "dl_old" } ] }).to_string().as_bytes());
    assert_eq!(old.records[0].page_url, None);
}

#[test]
fn the_read_mark_survives_the_store_and_defaults_to_false() {
    let rec = DlRecord { id: "dl_a".into(), page_url: Some("https://site.test/p".into()), from_read: true, ..DlRecord::default() };
    let file = json!({ "version": 1, "downloads": [serde_json::to_value(persisted(&rec)).unwrap()] });
    assert!(parse_store(file.to_string().as_bytes()).records[0].from_read);
    // A record saved before the field existed loads as not marked.
    let old = parse_store(json!({ "downloads": [ { "id": "dl_old", "page_url": "https://site.test/p" } ] }).to_string().as_bytes());
    assert!(!old.records[0].from_read);
    // A newer record read by an older build: the field is simply unknown there (no deny_unknown_fields).
    assert!(!DlRecord::default().from_read);
    assert!(!parse_options("{}").unwrap().from_read);
    assert!(parse_options(r#"{"from_read":true}"#).unwrap().from_read);
    // The sound mark rides the same way: stored, listed, and false for old records and plain adds.
    // Unknown, not false: an old record has no mark, so the app must fall back to the extension instead of
    // trusting a false that nobody wrote.
    assert!(old.records[0].sound.is_none() && DlRecord::default().sound.is_none() && parse_options("{}").unwrap().sound.is_none());
    assert_eq!(parse_options(r#"{"sound":true}"#).unwrap().sound, Some(true));
    assert_eq!(parse_options(r#"{"sound":false}"#).unwrap().sound, Some(false));
    let rec = DlRecord { id: "dl_s".into(), sound: Some(true), ..DlRecord::default() };
    let file = json!({ "version": 1, "downloads": [serde_json::to_value(persisted(&rec)).unwrap()] });
    assert_eq!(parse_store(file.to_string().as_bytes()).records[0].sound, Some(true));
    // The listing carries null for an unmarked record, which the app reads as unknown.
    assert!(serde_json::to_value(&old.records[0].sound).unwrap().is_null());
}

#[tokio::test]
async fn the_mark_is_set_only_with_a_page_and_shows_in_the_download_json() {
    let dir = std::env::temp_dir().join(format!("maglev-dl-fromread-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let d = Downloads::build(tokio::runtime::Handle::current(), None, &dir, &dir, None, Vec::new());
    d.add("http://127.0.0.1:9/a.bin", r#"{"paused":true,"page_url":"https://site.test/p","from_read":true}"#).unwrap();
    d.add("http://127.0.0.1:9/b.bin", r#"{"paused":true,"from_read":true}"#).unwrap();
    d.add("http://127.0.0.1:9/c.bin", r#"{"paused":true,"page_url":"https://site.test/p"}"#).unwrap();
    let snap = d.snapshots();
    let by = |n: &str| snap.iter().find(|s| s["url_display"].as_str().is_some_and(|u| u.ends_with(n))).unwrap().clone();
    assert_eq!(by("a.bin")["from_read"], true);
    assert_eq!(by("b.bin")["from_read"], false);
    assert_eq!(by("c.bin")["from_read"], false);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn the_origin_mark_survives_the_store_and_shows_in_the_download_json() {
    let rec = DlRecord { id: "dl_a".into(), origin: Some("batch-1:e3".into()), ..DlRecord::default() };
    let file = json!({ "version": 1, "downloads": [serde_json::to_value(persisted(&rec)).unwrap()] });
    assert_eq!(parse_store(file.to_string().as_bytes()).records[0].origin.as_deref(), Some("batch-1:e3"));
    // A record saved before the field existed loads with none.
    let old = parse_store(json!({ "downloads": [ { "id": "dl_old" } ] }).to_string().as_bytes());
    assert_eq!(old.records[0].origin, None);
    assert_eq!(parse_options(r#"{"origin":"b:e1"}"#).unwrap().origin.as_deref(), Some("b:e1"));

    let dir = std::env::temp_dir().join(format!("maglev-dl-origin-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let d = Downloads::build(tokio::runtime::Handle::current(), None, &dir, &dir, None, Vec::new());
    d.add("http://127.0.0.1:9/a.bin", r#"{"paused":true,"origin":" batch-1:e3 "}"#).unwrap();
    d.add("http://127.0.0.1:9/b.bin", r#"{"paused":true,"origin":"  "}"#).unwrap();
    d.add("http://127.0.0.1:9/c.bin", r#"{"paused":true}"#).unwrap();
    let snap = d.snapshots();
    let by = |n: &str| snap.iter().find(|s| s["url_display"].as_str().is_some_and(|u| u.ends_with(n))).unwrap().clone();
    assert_eq!(by("a.bin")["origin"], "batch-1:e3");
    assert!(by("b.bin")["origin"].is_null());
    assert!(by("c.bin")["origin"].is_null());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn the_download_json_carries_the_page_url() {
    let dir = std::env::temp_dir().join(format!("maglev-dl-pageurl-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let d = Downloads::build(tokio::runtime::Handle::current(), None, &dir, &dir, None, Vec::new());
    // Paused, so nothing reaches the network.
    let tag = r#""stats":{"via":"video","format":"1080p","duration_sec":212,"batch":"0123456789ab","site":"site.test","no_site":true}"#;
    d.add("http://127.0.0.1:9/a.bin", &format!(r#"{{"paused":true,"page_url":"https://site.test/p?token=zz",{tag}}}"#)).unwrap();
    let snap = d.snapshots();
    assert_eq!(snap[0]["page_url"], "https://site.test/p?token=zz");
    // The Stats tag comes back as it went in, and survives a save and a reload.
    let want = json!({ "via": "video", "format": "1080p", "duration_sec": 212, "batch": "0123456789ab", "site": "site.test", "no_site": true });
    assert_eq!(snap[0]["stats"], want);
    let saved = std::fs::read_to_string(dir.join(STORE_FILE)).unwrap_or_default();
    assert_eq!(parse_store(saved.as_bytes()).records[0].stats.as_ref().map(|t| serde_json::to_value(t).unwrap()), Some(want));
    // A tag with a long value or a bad length keeps only the good fields; no tag shows null.
    d.add("http://127.0.0.1:9/b.bin", r#"{"paused":true,"stats":{"via":"a-very-long-source-name-here","duration_sec":999999,"format":"mp3"}}"#).unwrap();
    d.add("http://127.0.0.1:9/c.bin", r#"{"paused":true}"#).unwrap();
    let snap = d.snapshots();
    let by = |n: &str| snap.iter().find(|s| s["name"] == n).unwrap().clone();
    assert_eq!(by("b.bin")["stats"], json!({ "format": "mp3" }));
    // A fractional length is rounded, and a negative or non-numeric one is dropped; none of them fails the add.
    d.add("http://127.0.0.1:9/d.bin", r#"{"paused":true,"stats":{"via":"video","duration_sec":212.7}}"#).unwrap();
    d.add("http://127.0.0.1:9/e.bin", r#"{"paused":true,"stats":{"via":"video","duration_sec":-5}}"#).unwrap();
    d.add("http://127.0.0.1:9/f.bin", r#"{"paused":true,"stats":{"via":"video","duration_sec":"long"}}"#).unwrap();
    let snap = d.snapshots();
    let by = |n: &str| snap.iter().find(|s| s["name"] == n).unwrap().clone();
    assert_eq!(by("d.bin")["stats"], json!({ "via": "video", "duration_sec": 213 }));
    assert_eq!(by("e.bin")["stats"], json!({ "via": "video" }));
    assert_eq!(by("f.bin")["stats"], json!({ "via": "video" }));
    assert!(by("c.bin")["stats"].is_null());
    // The saved list never holds the secret query.
    let saved = std::fs::read_to_string(dir.join(STORE_FILE)).unwrap_or_default();
    assert!(!saved.contains("token=zz"), "{saved}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_lost_login_asks_to_sign_in_again() {
    let e = needs_link_info(None, true, false, false, false);
    assert_eq!(e.code, "AUTH_REQUIRED");
    assert_eq!(e.message, "Sign in again: paste the link again.");
    assert_eq!(needs_link_info(Some(401), false, false, false, false).code, "AUTH_REQUIRED");
    let gone = needs_link_info(Some(410), true, false, false, false);
    assert_eq!(gone.code, "LINK_EXPIRED");
    assert_eq!(gone.http_status, Some(410));
    assert_eq!(needs_link_info(None, false, false, false, false).code, "LINK_EXPIRED");
    // A resume that got a web page back: the link expired, even one that carried a cookie or a signed query.
    let page = needs_link_info(None, true, false, false, true);
    assert_eq!(page.code, "LINK_EXPIRED");
    assert_eq!(page.message, needs_link_info(Some(410), true, false, false, false).message);
}

#[test]
fn a_video_site_link_lost_on_restart_has_expired_not_asked_for_a_sign_in() {
    // Its signed query and the read's cookies were in memory only: the app reads the page again for a fresh link.
    let e = needs_link_info(None, true, false, true, false);
    assert_eq!(e.code, "LINK_EXPIRED");
    assert_eq!(e.message, "This link expired. It needs a fresh one to continue.");
    assert_eq!(needs_link_info(Some(410), true, false, true, false).message, "This link expired. It needs a fresh one to continue.");
    // A refusal stays a refusal, and a 401 still asks for a sign in.
    assert_eq!(needs_link_info(Some(403), true, false, true, false).code, "LINK_REFUSED");
    assert_eq!(needs_link_info(Some(401), true, false, true, false).code, "AUTH_REQUIRED");
}

#[test]
fn a_403_is_a_refused_link_unless_the_link_carried_a_login() {
    // No sign-in details: the site refused the link.
    let e = needs_link_info(Some(403), false, false, false, false);
    assert_eq!(e.code, "LINK_REFUSED");
    assert_eq!(e.message, "The site refused this link. Open its page again, then retry.");
    assert_eq!(e.http_status, Some(403));
    // Browser cookies set `needs_login` but never `link_login`: still a refused link.
    assert_eq!(needs_link_info(Some(403), true, false, false, false).code, "LINK_REFUSED");
    // A user name and password in the link: a sign in.
    assert_eq!(needs_link_info(Some(403), true, true, false, false).code, "AUTH_REQUIRED");
    assert_eq!(needs_link_info(Some(401), false, false, false, false).code, "AUTH_REQUIRED");
}

#[test]
fn the_stalled_error_has_plain_copy() {
    assert_eq!(error_message(DlError::Stalled, None), "The server stopped sending data. Try again later.");
}

#[tokio::test]
async fn a_lookup_that_leads_to_the_home_network_is_refused() {
    // An IP literal resolves to itself: stands in for a public name that answers a private address.
    let public = LanScope::Public;
    let e = guarded_lookup("127.0.0.1".to_string(), &public).await.unwrap_err();
    assert!(e.to_string().contains(LOCAL_REDIRECT_MSG));
    assert!(e.to_string().contains("(host: 127.0.0.1)"));
    let e = guarded_lookup("192.168.1.1".to_string(), &public).await.unwrap_err();
    assert!(e.to_string().contains(LOCAL_REDIRECT_MSG));
    assert!(!guarded_lookup("8.8.8.8".to_string(), &public).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_local_origin_may_resolve_locally_and_an_allowed_host_only_to_its_pinned_addresses() {
    let a = guarded_lookup("127.0.0.1".to_string(), &LanScope::LanOrigin).await.unwrap();
    assert_eq!(a.len(), 1);
    assert!(a[0].ip().is_loopback());
    let allow = LanScope::Allow { host: "127.0.0.1".into(), pinned: vec!["127.0.0.1".parse().unwrap()] };
    assert_eq!(guarded_lookup("127.0.0.1".to_string(), &allow).await.unwrap().len(), 1);
    let other = LanScope::Allow { host: "127.0.0.1".into(), pinned: vec!["10.0.0.1".parse().unwrap()] };
    assert!(guarded_lookup("127.0.0.1".to_string(), &other).await.is_err());
}

#[test]
fn the_typed_host_is_a_lan_address_and_a_redirect_is_a_redirect() {
    let typed = std::io::Error::new(io::ErrorKind::Other, format!("{LOCAL_REDIRECT_MSG} (host: Files.Example.com)"));
    assert_eq!(refusal(&typed, "files.example.com"), Some(Refusal::LanAddress));
    let other = std::io::Error::new(io::ErrorKind::Other, format!("{LOCAL_REDIRECT_MSG} (host: router.lan)"));
    assert_eq!(refusal(&other, "files.example.com"), Some(Refusal::Redirect));
    let policy = std::io::Error::new(io::ErrorKind::Other, LOCAL_REDIRECT_MSG);
    assert_eq!(refusal(&policy, "files.example.com"), Some(Refusal::Redirect));
    let unrelated = std::io::Error::new(io::ErrorKind::Other, "timed out");
    assert_eq!(refusal(&unrelated, "files.example.com"), None);
    assert_eq!(refusal_event(Refusal::LanAddress), Event::LanAddress);
    assert_eq!(refusal_event(Refusal::Redirect), Event::LocalRedirect);
}

#[test]
fn a_pasted_signed_link_matches_the_download_that_lost_its_query() {
    let rec = DlRecord {
        id: "dl_a".into(),
        url: "https://cdn.discordapp.com/attachments/1/2/f.zip".into(),
        folder: "/d".into(),
        state: State::NeedsLink,
        needs_login: true,
        ..DlRecord::default()
    };
    let typed = "https://cdn.discordapp.com/attachments/1/2/f.zip?ex=1&is=2&hm=3";
    assert!(same_link(&rec, typed, "/d"));
    assert!(!same_link(&rec, typed, "/other"));
    assert!(!same_link(&rec, "https://cdn.discordapp.com/attachments/9/9/g.zip?hm=3", "/d"));
    // Only while it waits for a link, and only when it was saved stripped.
    let queued = DlRecord { state: State::Queued, ..rec.clone() };
    assert!(!same_link(&queued, typed, "/d"));
    let plain = DlRecord { needs_login: false, ..rec.clone() };
    assert!(!same_link(&plain, typed, "/d"));
    // The exact same link is the same link in any live state.
    assert!(same_link(&queued, "https://cdn.discordapp.com/attachments/1/2/f.zip", "/d"));
    let done = DlRecord { state: State::Finished, ..rec };
    assert!(!same_link(&done, typed, "/d"));
}

#[test]
fn the_refusal_text_survives_an_error_chain() {
    let inner: Box<dyn std::error::Error + Send + Sync> = LOCAL_REDIRECT_MSG.into();
    #[derive(Debug)]
    struct Wrap(Box<dyn std::error::Error + Send + Sync>);
    impl std::fmt::Display for Wrap {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "dns error")
        }
    }
    impl std::error::Error for Wrap {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(&*self.0)
        }
    }
    assert!(chain_contains(&Wrap(inner), LOCAL_REDIRECT_MSG));
}

// ---- the manager itself (no session: `Downloads::build(.., None, ..)`) ----

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("maglev-dl-drv-{}-{name}", std::process::id()));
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
        ..DlRecord::default()
    };
    f(&mut rec);
    let mut inner = d.inner.lock();
    inner.live.insert(id.into(), Live::default());
    inner.records.insert(id.into(), rec);
}

/// The protocols a client offers in its TLS hello (ALPN). The listener never answers: the hello is all it reads.
async fn alpn_offered(client: reqwest::Client) -> Vec<String> {
    use tokio::io::AsyncReadExt;
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let req = tokio::spawn(async move {
        let _ = client.get(format!("https://127.0.0.1:{port}/seg-1.ts")).send().await;
    });
    let (mut sock, _) = l.accept().await.unwrap();
    let mut buf = Vec::new();
    // One TLS record: type, version (2), length (2), then the handshake message.
    while buf.len() < 5 || buf.len() < 5 + usize::from(u16::from_be_bytes([buf[3], buf[4]])) {
        let mut chunk = [0u8; 4096];
        let n = sock.read(&mut chunk).await.unwrap();
        assert!(n > 0, "the client hung up before its hello");
        buf.extend_from_slice(&chunk[..n]);
    }
    req.abort();
    let be16 = |b: &[u8], i: usize| usize::from(u16::from_be_bytes([b[i], b[i + 1]]));
    assert_eq!((buf[0], buf[5]), (22, 1), "a TLS ClientHello");
    let h = &buf[9..];
    // Version (2) and random (32), then the session id, the cipher suites and the compression methods.
    let mut i = 34;
    i += 1 + usize::from(h[i]);
    i += 2 + be16(h, i);
    i += 1 + usize::from(h[i]);
    let end = i + 2 + be16(h, i);
    i += 2;
    while i + 4 <= end {
        let (kind, len) = (be16(h, i), be16(h, i + 2));
        if kind == 16 {
            // ALPN: a two-byte list length, then each name with a one-byte length.
            let mut out = Vec::new();
            let mut j = i + 6;
            while j < i + 4 + len {
                let n = usize::from(h[j]);
                out.push(String::from_utf8_lossy(&h[j + 1..j + 1 + n]).into_owned());
                j += 1 + n;
            }
            return out;
        }
        i += 4 + len;
    }
    Vec::new()
}

#[test]
fn download_clients_start_on_http11_and_keep_an_http2_client_that_lets_the_server_pick() {
    // Requests start over HTTP/1.1 as before. The client asked after a refusal offers h2 and http/1.1 and lets the
    // server pick (some CDNs serve a stream only over HTTP/2). The same holds for a part's own client.
    let (rt, dir) = (rt(), tmp("alpn"));
    let d = manager(&rt, &dir, &[]);
    put(&d, "dl_s", State::Downloading, |r| r.url = "https://cdn.test/hls/uwu.m3u8".into());
    let h1 = vec!["http/1.1".to_string()];
    let both = vec!["h2".to_string(), "http/1.1".to_string()];
    for (what, c) in [
        ("the download's client", d.client_for_id("dl_s").unwrap()),
        ("a part's own client", d.own_client("dl_s", false).expect("a part's own client")),
    ] {
        assert_eq!(rt.block_on(alpn_offered(c.of(Proto::H1).unwrap().clone())), h1, "{what}, first try");
        assert_eq!(rt.block_on(alpn_offered(c.of(Proto::H2).unwrap().clone())), both, "{what}, after a refusal");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

fn tag_of(d: &Arc<Downloads>, id: &str) -> Option<String> {
    d.inner.lock().records.get(id).and_then(|r| r.paused_tag.clone())
}

#[test]
fn a_cleared_reason_with_another_still_blocking_ends_paused_not_queued() {
    let (rt, dir) = (rt(), tmp("stack"));
    let d = manager(&rt, &dir, &["offline", "wifi_only"]);
    put(&d, "dl_a", State::Paused(PauseReason::Offline), |r| r.paused_tag = Some("offline".into()));
    put(&d, "dl_q", State::Queued, |_| {});
    // Offline clears, Wi-Fi-only stays: the download must say so, not wait in the queue.
    d.set_blocked(&tags(&["wifi_only"]));
    assert_eq!(d.state_of("dl_a"), Some(State::Paused(PauseReason::Network)));
    assert_eq!(tag_of(&d, "dl_a").as_deref(), Some("wifi_only"));
    assert_eq!(d.state_of("dl_q"), Some(State::Paused(PauseReason::Network)));
    // Both at once: the Wi-Fi reason is the one the user can act on.
    d.set_blocked(&tags(&["offline", "wifi_only"]));
    assert_eq!(tag_of(&d, "dl_a").as_deref(), Some("wifi_only"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn network_changed_restarts_working_downloads_without_a_pause_or_an_attempt() {
    let (rt, dir) = (rt(), tmp("netchange"));
    let d = manager(&rt, &dir, &[]);
    put(&d, "dl_a", State::Downloading, |_| {});
    put(&d, "dl_p", State::Resolving, |_| {});
    put(&d, "dl_u", State::Paused(PauseReason::User), |r| r.paused_tag = Some("user".into()));
    d.inner.lock().live.get_mut("dl_a").unwrap().attempts = 2;
    // Keep the one worker busy so the restarted tasks cannot run (and fail) before the checks.
    rt.spawn(async { std::thread::sleep(Duration::from_millis(400)) });
    std::thread::sleep(Duration::from_millis(100));
    d.network_changed();
    assert_eq!(d.state_of("dl_a"), Some(State::Downloading));
    assert_eq!(d.state_of("dl_p"), Some(State::Resolving));
    assert_eq!(d.state_of("dl_u"), Some(State::Paused(PauseReason::User)));
    assert_eq!(tag_of(&d, "dl_a"), None);
    let inner = d.inner.lock();
    assert_eq!(inner.live["dl_a"].attempts, 2);
    assert!(inner.live["dl_a"].task.is_some());
    assert!(inner.live["dl_p"].task.is_some());
    assert!(inner.live["dl_u"].task.is_none());
    drop(inner);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn resume_while_blocked_pauses_again_for_the_block() {
    let (rt, dir) = (rt(), tmp("resume"));
    let d = manager(&rt, &dir, &["wifi_only"]);
    put(&d, "dl_a", State::Paused(PauseReason::User), |r| r.paused_tag = Some("user".into()));
    d.resume("dl_a").unwrap();
    assert_eq!(d.state_of("dl_a"), Some(State::Paused(PauseReason::Network)));
    assert_eq!(tag_of(&d, "dl_a").as_deref(), Some("wifi_only"));
    let _ = std::fs::remove_dir_all(&dir);
}

const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;

#[test]
fn a_resume_in_the_band_under_the_reserve_stays_paused_as_storage_full_and_writes_nothing() {
    let (rt, dir) = (rt(), tmp("resume_band"));
    let d = manager(&rt, &dir, &[]);
    // A 64 GiB volume keeps the 1 GiB cap as its reserve. 1.5 GiB free, 924 MiB still to write: 612 MiB would be left,
    // over the engine's 200 MB floor but under the reserve, where the guard would pause it again within 15 s.
    *d.space_test.lock() = Some(Space { free: 1536 * MIB, total: 64 * GIB });
    put(&d, "dl_a", State::Paused(PauseReason::User), |r| {
        r.paused_tag = Some("user".into());
        r.name = "a.bin".into();
        r.size = Some(GIB);
        r.held = 100 * MIB;
    });
    assert!(fits(Some(GIB), 100 * MIB, Some(1536 * MIB)), "the floor alone would let it write");
    d.resume("dl_a").unwrap();
    assert_eq!(d.state_of("dl_a"), Some(State::Paused(PauseReason::Storage)));
    assert_eq!(tag_of(&d, "dl_a").as_deref(), Some("storage_full"));
    // Nothing started: no task, no part file, the bytes held are the same.
    assert!(d.inner.lock().live.get("dl_a").map(|l| l.task.is_none()).unwrap_or(true));
    assert!(!part_path(&dir, "a.bin").exists());
    assert_eq!(d.update("dl_a", |r, _| r.held), Some(100 * MIB));
    // A governance pass leaves it while the room is short.
    d.set_blocked(&[]);
    assert_eq!(d.state_of("dl_a"), Some(State::Paused(PauseReason::Storage)));
    // With the reserve free after it, the storage pause clears (Wi-Fi only holds it here, so nothing downloads).
    *d.space_test.lock() = Some(Space { free: 3 * GIB, total: 64 * GIB });
    d.set_blocked(&tags(&["wifi_only"]));
    assert_eq!(d.state_of("dl_a"), Some(State::Paused(PauseReason::Network)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_resume_counts_a_download_that_is_writing_and_is_held_for_it() {
    let (rt, dir) = (rt(), tmp("resume_two"));
    let d = manager(&rt, &dir, &[]);
    // 64 GiB volume: reserve 1 GiB. 3 GiB free: one 1.5 GiB download leaves 1.5 GiB, two leave nothing.
    *d.space_test.lock() = Some(Space { free: 3 * GIB, total: 64 * GIB });
    put(&d, "dl_a", State::Downloading, |r| r.size = Some(3 * GIB / 2));
    put(&d, "dl_b", State::Paused(PauseReason::User), |r| {
        r.paused_tag = Some("user".into());
        r.size = Some(3 * GIB / 2);
    });
    let room = d.resume("dl_b").unwrap();
    assert!(room.held, "the writing download's room is taken");
    assert!(room.for_others, "alone it would fit: the notice says the other downloads are why");
    assert_eq!(d.state_of("dl_b"), Some(State::Paused(PauseReason::Storage)));
    assert_eq!(tag_of(&d, "dl_b").as_deref(), Some("storage_full"));
    // Pausing the writer gives its room back, and the governance pass lets the held one go (Wi-Fi only then keeps it
    // from downloading, so the state stays put for the assert).
    d.pause("dl_a").unwrap();
    d.set_blocked(&tags(&["wifi_only"]));
    assert_eq!(d.state_of("dl_b"), Some(State::Paused(PauseReason::Network)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_download_too_big_on_its_own_is_held_but_not_for_others() {
    let (rt, dir) = (rt(), tmp("resume_alone"));
    let d = manager(&rt, &dir, &[]);
    *d.space_test.lock() = Some(Space { free: 3 * GIB, total: 64 * GIB });
    put(&d, "dl_a", State::Downloading, |r| r.size = Some(GIB));
    put(&d, "dl_b", State::Paused(PauseReason::User), |r| r.size = Some(5 * GIB / 2));
    let room = d.resume_admission("dl_b");
    assert!(room.held);
    assert!(!room.for_others, "it doesn't fit even alone: only freeing space helps");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_queued_download_past_the_slots_and_a_rule_held_one_never_hold_a_resume_back() {
    let (rt, dir) = (rt(), tmp("resume_idle"));
    let d = manager(&rt, &dir, &[]);
    d.max_active.store(1, Ordering::Relaxed);
    // 64 GiB volume: reserve 1 GiB. 3 GiB free: the running 1 GiB and the resumed 1 GiB leave exactly the reserve.
    *d.space_test.lock() = Some(Space { free: 3 * GIB, total: 64 * GIB });
    put(&d, "dl_run", State::Downloading, |r| r.size = Some(GIB));
    // Waiting past the one slot, and waiting for Wi-Fi: neither writes now, and either may wait for ever.
    put(&d, "dl_queued", State::Queued, |r| {
        r.size = Some(50 * GIB);
        r.added_at = 1;
    });
    put(&d, "dl_wifi", State::Paused(PauseReason::Network), |r| {
        r.paused_tag = Some("wifi_only".into());
        r.size = Some(50 * GIB);
    });
    put(&d, "dl_x", State::Paused(PauseReason::User), |r| r.size = Some(GIB));
    assert!(!d.resume_admission("dl_x").held);
    // With a second slot the queued one starts next, so it counts.
    d.max_active.store(2, Ordering::Relaxed);
    let room = d.resume_admission("dl_x");
    assert!(room.held && room.for_others);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_error_counts_only_while_a_retry_is_scheduled() {
    let (rt, dir) = (rt(), tmp("resume_retry"));
    let d = manager(&rt, &dir, &[]);
    *d.space_test.lock() = Some(Space { free: 3 * GIB, total: 64 * GIB });
    put(&d, "dl_x", State::Paused(PauseReason::User), |r| r.size = Some(GIB));
    put(&d, "dl_e", State::Error(DlError::HttpStatus), |r| {
        r.size = Some(50 * GIB);
        r.status = Some(404);
    });
    d.set_retrying(["dl_e".to_string()]);
    assert!(!d.resume_admission("dl_x").held, "a 404 is never retried by itself");
    for status in super::dispatch::RETRY_STATUSES {
        d.update("dl_e", |r, _| r.status = Some(status));
        assert!(d.resume_admission("dl_x").held, "{status} with a retry scheduled counts");
    }
    // Auto-retry off, or its rounds used up: Kotlin names no retry, and nothing will start it until a tap.
    d.set_retrying(Vec::new());
    assert!(!d.resume_admission("dl_x").held, "no retry is coming, so it holds nothing back");
    d.update("dl_e", |r, _| {
        r.state = State::Error(DlError::Network);
        r.status = None;
    });
    assert!(!d.resume_admission("dl_x").held, "a network error with no retry scheduled holds nothing back");
    d.set_retrying(["dl_e".to_string()]);
    assert!(d.resume_admission("dl_x").held);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_rule_lift_is_admitted_like_a_resume() {
    let (rt, dir) = (rt(), tmp("rule_lift"));
    let d = manager(&rt, &dir, &["wifi_only"]);
    // 64 GiB volume: reserve 1 GiB. 3 GiB free and 1.5 GiB being written: 0.5 GiB of room is left.
    *d.space_test.lock() = Some(Space { free: 3 * GIB, total: 64 * GIB });
    put(&d, "dl_w", State::Resolving, |r| r.size = Some(3 * GIB / 2));
    put(&d, "dl_big", State::Paused(PauseReason::Network), |r| {
        r.paused_tag = Some("wifi_only".into());
        r.size = Some(GIB);
        r.added_at = 1;
    });
    put(&d, "dl_small", State::Paused(PauseReason::Network), |r| {
        r.paused_tag = Some("wifi_only".into());
        r.size = Some(GIB / 4);
        r.added_at = 2;
    });
    put(&d, "dl_small2", State::Paused(PauseReason::Network), |r| {
        r.paused_tag = Some("wifi_only".into());
        r.size = Some(GIB / 2);
        r.added_at = 3;
    });
    // A download paused by the engine's startup hold was running before: its lift is not an admission, but the checks
    // count it. 0.125 GiB of the room is its.
    put(&d, "dl_boot", State::Paused(PauseReason::Network), |r| {
        r.paused_tag = Some(crate::engine::STARTUP_HOLD.into());
        r.size = Some(GIB / 8);
        r.added_at = 4;
    });
    // Keep the one worker busy so the downloads let go cannot run (and fail) before the checks.
    rt.spawn(async { std::thread::sleep(Duration::from_millis(400)) });
    d.set_blocked(&[]);
    assert_eq!(d.state_of("dl_big"), Some(State::Paused(PauseReason::Storage)), "1 GiB doesn't fit next to the writer");
    assert_eq!(tag_of(&d, "dl_big").as_deref(), Some("storage_full"));
    // The small one fits and is let go; the next one would have fit alone, but the pass counts the one it just let go.
    assert!(!matches!(d.state_of("dl_small"), Some(State::Paused(_))));
    assert_eq!(d.state_of("dl_small2"), Some(State::Paused(PauseReason::Storage)));
    assert!(!matches!(d.state_of("dl_boot"), Some(State::Paused(_))));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_rule_held_download_keeps_its_tag_through_the_startup_hold() {
    let (rt, dir) = (rt(), tmp("rule_startup"));
    // A new engine: every restored download waits under the startup hold until Kotlin's first pass.
    let d = manager(&rt, &dir, &[crate::engine::STARTUP_HOLD, "wifi_only"]);
    // 64 GiB volume: reserve 1 GiB. 3 GiB free and 1.5 GiB being written: 0.5 GiB of room is left.
    *d.space_test.lock() = Some(Space { free: 3 * GIB, total: 64 * GIB });
    // The one that was writing when the app closed: the hold pauses it too, and its lift puts it back first.
    put(&d, "dl_w", State::Resolving, |r| r.size = Some(3 * GIB / 2));
    put(&d, "dl_big", State::Paused(PauseReason::Network), |r| {
        r.paused_tag = Some("wifi_only".into());
        r.size = Some(GIB);
        r.added_at = 1;
    });
    // Keep the one worker busy so the downloads let go cannot run (and fail) before the checks.
    rt.spawn(async { std::thread::sleep(Duration::from_millis(400)) });
    // Kotlin's first pass finds Wi-Fi: only the startup hold is left. The download keeps its own tag.
    d.set_blocked(&tags(&[crate::engine::STARTUP_HOLD]));
    assert_eq!(d.state_of("dl_big"), Some(State::Paused(PauseReason::Network)));
    assert_eq!(tag_of(&d, "dl_big").as_deref(), Some("wifi_only"));
    // The hold lifts: that is the Wi-Fi rule's lift, so it is checked, and 1 GiB doesn't fit next to the writer.
    d.set_blocked(&[]);
    assert_eq!(d.state_of("dl_big"), Some(State::Paused(PauseReason::Storage)));
    assert_eq!(tag_of(&d, "dl_big").as_deref(), Some("storage_full"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_startup_holds_lift_is_counted_before_an_older_checked_lift() {
    let (rt, dir) = (rt(), tmp("rule_lift_boot_first"));
    let d = manager(&rt, &dir, &[crate::engine::STARTUP_HOLD, "wifi_only"]);
    // 64 GiB volume: reserve 1 GiB. 3 GiB free: 2 GiB of room.
    *d.space_test.lock() = Some(Space { free: 3 * GIB, total: 64 * GIB });
    // Wi-Fi only held it when the app closed; it is older than the one the hold paused.
    put(&d, "dl_big", State::Paused(PauseReason::Network), |r| {
        r.paused_tag = Some("wifi_only".into());
        r.size = Some(GIB);
        r.added_at = 1;
    });
    // Running when the app closed: the hold's lift puts it back with no check.
    put(&d, "dl_boot", State::Paused(PauseReason::Network), |r| {
        r.paused_tag = Some(crate::engine::STARTUP_HOLD.into());
        r.size = Some(3 * GIB / 2);
        r.added_at = 2;
    });
    // Keep the one worker busy so the downloads let go cannot run (and fail) before the checks.
    rt.spawn(async { std::thread::sleep(Duration::from_millis(400)) });
    // Kotlin's first pass finds Wi-Fi and lifts the hold: both lift in one pass. 1 GiB fits alone, not next to 1.5.
    d.set_blocked(&[]);
    assert!(!matches!(d.state_of("dl_boot"), Some(State::Paused(_))));
    assert_eq!(d.state_of("dl_big"), Some(State::Paused(PauseReason::Storage)));
    assert_eq!(tag_of(&d, "dl_big").as_deref(), Some("storage_full"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_storage_held_download_keeps_its_hold_through_the_startup_hold() {
    let (rt, dir) = (rt(), tmp("storage_startup"));
    // A new engine: every restored download waits under the startup hold until Kotlin's first pass.
    let d = manager(&rt, &dir, &[crate::engine::STARTUP_HOLD]);
    // Room for it while the hold is on: 10 GiB free on a 64 GiB volume.
    *d.space_test.lock() = Some(Space { free: 10 * GIB, total: 64 * GIB });
    // The one that was writing when the app closed: the hold pauses it too, and its lift puts it back first.
    put(&d, "dl_w", State::Resolving, |r| r.size = Some(3 * GIB / 2));
    put(&d, "dl_s", State::Paused(PauseReason::Storage), |r| {
        r.paused_tag = Some("storage_full".into());
        r.size = Some(GIB);
        r.added_at = 1;
    });
    // Keep the one worker busy so the downloads let go cannot run (and fail) before the checks.
    rt.spawn(async { std::thread::sleep(Duration::from_millis(400)) });
    // Kotlin's first pass sends no rule: only the startup hold is left. The hold stays Storage full, not `startup`.
    d.set_blocked(&tags(&[crate::engine::STARTUP_HOLD]));
    assert_eq!(d.state_of("dl_s"), Some(State::Paused(PauseReason::Storage)));
    assert_eq!(tag_of(&d, "dl_s").as_deref(), Some("storage_full"));
    // Space went meanwhile: 3 GiB free, 0.5 GiB of room next to the writer. The hold lifts and the clear is checked.
    *d.space_test.lock() = Some(Space { free: 3 * GIB, total: 64 * GIB });
    d.set_blocked(&[]);
    assert_eq!(d.state_of("dl_s"), Some(State::Paused(PauseReason::Storage)));
    assert_eq!(tag_of(&d, "dl_s").as_deref(), Some("storage_full"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_download_under_the_startup_hold_counts_as_a_writer() {
    let (rt, dir) = (rt(), tmp("startup_writer"));
    let d = manager(&rt, &dir, &[crate::engine::STARTUP_HOLD]);
    put(&d, "dl_boot", State::Paused(PauseReason::Network), |r| {
        r.paused_tag = Some(crate::engine::STARTUP_HOLD.into());
        r.size = Some(GIB);
    });
    put(&d, "dl_wifi", State::Paused(PauseReason::Network), |r| {
        r.paused_tag = Some("wifi_only".into());
        r.size = Some(GIB);
    });
    let need: u64 = d.writer_rows(None).iter().map(|(_, n)| n).sum();
    assert_eq!(need, GIB, "the hold's lift starts it with no check; a rule's lift is checked itself");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_lift_that_another_rule_still_holds_is_not_checked() {
    let (rt, dir) = (rt(), tmp("rule_lift_held"));
    let d = manager(&rt, &dir, &["wifi_only", "schedule"]);
    *d.space_test.lock() = Some(Space { free: 3 * GIB, total: 64 * GIB });
    put(&d, "dl_w", State::Resolving, |r| r.size = Some(3 * GIB / 2));
    put(&d, "dl_big", State::Paused(PauseReason::Network), |r| {
        r.paused_tag = Some("wifi_only".into());
        r.size = Some(GIB);
    });
    // Wi-Fi is back but the schedule still holds it: it writes nothing, so it is not held as Storage full.
    d.set_blocked(&tags(&["schedule"]));
    assert_eq!(d.state_of("dl_big"), Some(State::Paused(PauseReason::Schedule)));
    assert_eq!(tag_of(&d, "dl_big").as_deref(), Some("schedule"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_lift_into_the_queue_past_the_slots_is_checked_but_not_counted() {
    let (rt, dir) = (rt(), tmp("rule_lift_queue"));
    let d = manager(&rt, &dir, &["wifi_only"]);
    d.max_active.store(1, Ordering::Relaxed);
    // 64 GiB volume: reserve 1 GiB. 3 GiB free and 1 GiB being written in the one slot: 1 GiB of room is left.
    *d.space_test.lock() = Some(Space { free: 3 * GIB, total: 64 * GIB });
    put(&d, "dl_w", State::Downloading, |r| r.size = Some(GIB));
    // A live task, so the pass doesn't take the writer for one that died.
    let task = rt.spawn(async { tokio::time::sleep(Duration::from_secs(60)).await });
    d.inner.lock().live.get_mut("dl_w").unwrap().task = Some(task);
    for (id, size, at) in [("dl_a", 3 * GIB / 4, 1), ("dl_b", 3 * GIB / 4, 2), ("dl_c", 3 * GIB / 2, 3)] {
        put(&d, id, State::Paused(PauseReason::Network), |r| {
            r.paused_tag = Some("wifi_only".into());
            r.size = Some(size);
            r.added_at = at;
        });
    }
    d.set_blocked(&[]);
    // a and b each fit next to the writer and wait past the slot limit, writing nothing, so b doesn't count a.
    assert_eq!(d.state_of("dl_a"), Some(State::Queued));
    assert_eq!(d.state_of("dl_b"), Some(State::Queued));
    // c is checked all the same: it doesn't fit, so it is held.
    assert_eq!(d.state_of("dl_c"), Some(State::Paused(PauseReason::Storage)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_retry_is_admitted_like_a_resume() {
    let (rt, dir) = (rt(), tmp("retry_room"));
    let d = manager(&rt, &dir, &[]);
    // 64 GiB volume: reserve 1 GiB. 3 GiB free and 1.5 GiB being written: 0.5 GiB of room is left.
    *d.space_test.lock() = Some(Space { free: 3 * GIB, total: 64 * GIB });
    put(&d, "dl_w", State::Downloading, |r| r.size = Some(3 * GIB / 2));
    put(&d, "dl_e", State::Error(DlError::Network), |r| r.size = Some(GIB));
    // The answer says so, and that the download alone would have fit: the app shows why it didn't start.
    assert_eq!(d.retry("dl_e").unwrap(), Admitted { held: true, for_others: true });
    assert_eq!(d.state_of("dl_e"), Some(State::Paused(PauseReason::Storage)));
    assert_eq!(tag_of(&d, "dl_e").as_deref(), Some("storage_full"));
    assert!(d.inner.lock().live.get("dl_e").map(|l| l.task.is_none()).unwrap_or(true), "nothing started");
    // With room it goes, as before.
    put(&d, "dl_f", State::Error(DlError::Network), |r| r.size = Some(GIB / 4));
    rt.spawn(async { std::thread::sleep(Duration::from_millis(400)) });
    d.retry("dl_f").unwrap();
    assert_eq!(d.state_of("dl_f"), Some(State::Resolving));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_staging_figure_not_known_yet_holds_a_resume_until_it_comes() {
    let (rt, dir) = (rt(), tmp("target_unknown"));
    let d = manager(&rt, &dir, &["wifi_only"]);
    *d.space_test.lock() = Some(Space { free: 30 * GIB, total: 64 * GIB });
    put(&d, "dl_a", State::Paused(PauseReason::User), |r| {
        r.paused_tag = Some("user".into());
        r.size = Some(GIB);
    });
    // A new engine doesn't know yet whether Maglev stages: the download folder's own free space may not be the room.
    d.set_target_free(super::TARGET_UNKNOWN);
    assert!(d.resume("dl_a").unwrap().held);
    assert_eq!(d.state_of("dl_a"), Some(State::Paused(PauseReason::Storage)));
    // Kotlin says it isn't staging: the pass that figure runs lets the held download go (Wi-Fi only then holds it).
    d.set_target_free(super::TARGET_NOT_STAGING);
    assert_eq!(d.state_of("dl_a"), Some(State::Paused(PauseReason::Network)));
    // A SAF target with too little room holds it again; one with room lets it go.
    d.pause("dl_a").unwrap();
    d.set_target_free((GIB / 2) as i64);
    assert!(d.resume("dl_a").unwrap().held);
    d.set_target_free((30 * GIB) as i64);
    assert_eq!(d.state_of("dl_a"), Some(State::Paused(PauseReason::Network)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_resume_with_the_reserve_left_over_goes_on() {
    let (rt, dir) = (rt(), tmp("resume_room"));
    let d = manager(&rt, &dir, &["wifi_only"]);
    *d.space_test.lock() = Some(Space { free: 3 * GIB, total: 64 * GIB });
    put(&d, "dl_a", State::Paused(PauseReason::User), |r| {
        r.paused_tag = Some("user".into());
        r.size = Some(GIB);
    });
    d.resume("dl_a").unwrap();
    // Past the space check: only the Wi-Fi rule holds it now.
    assert_eq!(d.state_of("dl_a"), Some(State::Paused(PauseReason::Network)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn while_the_guard_holds_a_resume_needs_the_guard_release_level() {
    let (rt, dir) = (rt(), tmp("resume_guard"));
    let d = manager(&rt, &dir, &["storage_full"]);
    // 16 GiB volume: reserve 500 MiB, the guard lets go at 700 MiB. 600 MiB would be left.
    *d.space_test.lock() = Some(Space { free: 1000 * MIB, total: 16 * GIB });
    put(&d, "dl_a", State::Paused(PauseReason::User), |r| {
        r.paused_tag = Some("user".into());
        r.size = Some(400 * MIB);
    });
    assert!(d.resume_admission("dl_a").held);
    d.set_blocked(&[]);
    assert!(!d.resume_admission("dl_a").held);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pause_all_holds_a_probing_download_and_a_governance_paused_one() {
    let (rt, dir) = (rt(), tmp("pauseall"));
    let d = manager(&rt, &dir, &["wifi_only"]);
    put(&d, "dl_probe", State::Resolving, |r| r.start_paused = true);
    put(&d, "dl_gov", State::Paused(PauseReason::Network), |r| r.paused_tag = Some("wifi_only".into()));
    d.pause("dl_probe").unwrap();
    d.pause("dl_gov").unwrap();
    for id in ["dl_probe", "dl_gov"] {
        assert_eq!(d.state_of(id), Some(State::Paused(PauseReason::User)), "{id}");
        assert_eq!(tag_of(&d, id).as_deref(), Some("user"));
    }
    // The block clears: the user pause stays.
    d.set_blocked(&[]);
    assert_eq!(d.state_of("dl_gov"), Some(State::Paused(PauseReason::User)));
    assert_eq!(d.state_of("dl_probe"), Some(State::Paused(PauseReason::User)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn resume_during_the_first_link_check_takes_the_start_paused_hold_away() {
    let (rt, dir) = (rt(), tmp("resume_probing"));
    let d = manager(&rt, &dir, &[]);
    put(&d, "dl_probe", State::Resolving, |r| r.start_paused = true);
    d.resume("dl_probe").unwrap();
    assert_eq!(d.update("dl_probe", |r, _| r.start_paused), Some(false));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn snapshot_carries_the_download_limit_and_it_survives_a_restart() {
    let (rt, dir) = (rt(), tmp("limit_snap"));
    let d = manager(&rt, &dir, &[]);
    put(&d, "dl_a", State::Paused(PauseReason::User), |r| r.paused_tag = Some("user".into()));
    put(&d, "dl_b", State::Paused(PauseReason::User), |r| {
        r.paused_tag = Some("user".into());
        r.added_at = 1;
    });
    // No limit is 0, never a made-up value.
    assert_eq!(d.snapshots()[0]["down_limit_bps"], 0);
    d.set_limits("dl_b", r#"{"down_limit_bps":250000}"#).unwrap();
    let snap = d.snapshots();
    let b = snap.iter().find(|s| s["id"] == "dl_b").unwrap();
    assert_eq!(b["down_limit_bps"], 250_000);
    let a = snap.iter().find(|s| s["id"] == "dl_a").unwrap();
    assert_eq!(a["down_limit_bps"], 0);
    // A new manager on the same folder reads the saved list.
    drop(d);
    let d2 = manager(&rt, &dir, &[]);
    let snap = d2.snapshots();
    let b = snap.iter().find(|s| s["id"] == "dl_b").unwrap();
    assert_eq!(b["down_limit_bps"], 250_000);
    let _ = std::fs::remove_dir_all(&dir);
}

// A secret link must reach no file, snapshot or saved list: only its host does.
#[test]
fn a_secret_link_never_reaches_the_sidecar_the_saved_list_or_the_snapshot() {
    let (rt, dir) = (rt(), tmp("secret_sinks"));
    let d = manager(&rt, &dir, &[]);
    put(&d, "dl_s", State::Paused(PauseReason::User), |r| {
        r.url = "https://cdn.test/dl/PATHSECRET/f.bin?k=QUERYSECRET".into();
        r.final_url = Some("https://edge.test/dl/PATHSECRET2/f.bin".into());
        r.secret_link = true;
        r.paused_tag = Some("user".into());
        r.name = "f.bin".into();
        r.resumable = true;
        r.validator = Some("\"v\"".into());
        r.size = Some(1000);
        r.held = 100;
        r.debrid_job_id = Some("dj_1".into());
        r.file_key = Some("f.bin".into());
    });
    let (rec, live) = {
        let inner = d.inner.lock();
        (inner.records["dl_s"].clone(), Live::default())
    };
    write_record_sidecar(&rec, &live);
    let side = std::fs::read_to_string(sidecar_path(&d.default_dir, "f.bin")).unwrap();
    d.save();
    let saved = std::fs::read_to_string(dir.join(STORE_FILE)).unwrap();
    let snap = d.snapshots()[0].to_string();
    for (what, text) in [("sidecar", &side), ("saved list", &saved), ("snapshot", &snap)] {
        assert!(!text.contains("PATHSECRET") && !text.contains("QUERYSECRET"), "{what}: {text}");
    }
    assert!(side.contains("https://cdn.test") || side.contains("https://edge.test"));
    assert_eq!(d.snapshots()[0]["url_display"], "https://cdn.test");
    let _ = std::fs::remove_dir_all(&dir);
}

// After a restart a secret download waits for a fresh link, and one the user had paused stays paused.
#[test]
fn a_paused_secret_download_asks_for_a_fresh_link_and_stays_paused_after_a_restart() {
    let (rt, dir) = (rt(), tmp("secret_pause"));
    let d = manager(&rt, &dir, &[]);
    put(&d, "dl_p", State::Paused(PauseReason::User), |r| {
        r.secret_link = true;
        r.paused_tag = Some("user".into());
        r.debrid_job_id = Some("dj_1".into());
    });
    put(&d, "dl_q", State::Queued, |r| {
        r.secret_link = true;
        r.debrid_job_id = Some("dj_1".into());
    });
    // A video-site read's link (signed, with the read's cookies) that Stop Maglev paused: the app reads its page again as
    // soon as it opens, and the fresh link must not start it.
    let video = |r: &mut DlRecord| {
        r.needs_login = true;
        r.from_read = true;
        r.page_url = Some("https://www.youtube.com/watch?v=a".into());
    };
    put(&d, "dl_v", State::Paused(PauseReason::User), |r| {
        video(r);
        r.paused_tag = Some("user".into());
    });
    put(&d, "dl_w", State::Downloading, video);
    put(&d, "dl_x", State::Paused(PauseReason::User), |r| {
        video(r);
        r.paused_tag = Some("user".into());
    });
    d.save();
    drop(d);
    let d1 = manager(&rt, &dir, &[]);
    let mark = |d: &Arc<Downloads>, id: &str| d.inner.lock().records.get(id).unwrap().resume_paused;
    assert!(mark(&d1, "dl_v") && !mark(&d1, "dl_w"));
    // The pause survives a second restart before the link comes.
    drop(d1);
    let d2 = manager(&rt, &dir, &[]);
    for id in ["dl_p", "dl_q", "dl_v", "dl_w", "dl_x"] {
        assert_eq!(d2.state_of(id), Some(State::NeedsLink), "{id}");
    }
    let code = |id: &str| d2.snapshots().into_iter().find(|s| s["id"] == id).unwrap()["error"]["code"].clone();
    assert_eq!(code("dl_v"), "LINK_EXPIRED");
    assert!(mark(&d2, "dl_v"), "the mark is saved");
    assert!(mark(&d2, "dl_p") && mark(&d2, "dl_x") && !mark(&d2, "dl_q"));
    // A pause while it waits (Stop Maglev's pause owed from a stop that couldn't pause) is that same saved mark.
    d2.pause("dl_w").unwrap();
    assert_eq!(d2.state_of("dl_w"), Some(State::NeedsLink));
    drop(d2);
    let d3 = manager(&rt, &dir, &[]);
    assert!(mark(&d3, "dl_w"), "a pause while it waits is saved");
    // Taking the link through `refresh_url`: relink_tests.rs, `a_download_paused_before_the_restart_*`.
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_child_is_found_by_its_debrid_job_id() {
    let (rt, dir) = (rt(), tmp("child_lookup"));
    let d = manager(&rt, &dir, &[]);
    put(&d, "dl_1", State::NeedsLink, |r| {
        r.debrid_job_id = Some("dj_1".into());
        r.file_key = Some("a.mkv".into());
    });
    put(&d, "dl_2", State::Queued, |r| r.debrid_job_id = Some("dj_2".into()));
    put(&d, "dl_3", State::Queued, |_| {});
    assert_eq!(d.children_of_job("dj_1"), vec![("dl_1".to_string(), "a.mkv".to_string())]);
    assert!(d.children_of_job("dj_9").is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_child_whose_job_is_gone_becomes_an_ordinary_download() {
    let (rt, dir) = (rt(), tmp("child_release"));
    let d = manager(&rt, &dir, &[]);
    put(&d, "dl_1", State::NeedsLink, |r| {
        r.debrid_job_id = Some("dj_1".into());
        r.file_key = Some("a.mkv".into());
        r.secret_link = true;
    });
    put(&d, "dl_2", State::Queued, |r| r.debrid_job_id = Some("dj_2".into()));
    assert_eq!(d.release_debrid_children(&|j| j == "dj_2"), 1);
    assert!(d.children_of_job("dj_1").is_empty());
    assert_eq!(d.children_of_job("dj_2").len(), 1);
    let rec = d.inner.lock().records.get("dl_1").cloned().unwrap();
    assert!(rec.debrid_job_id.is_none() && rec.file_key.is_none());
    assert!(rec.secret_link, "the link stays secret");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_missing_folder_pauses_with_the_storage_unavailable_tag() {
    let (rt, dir) = (rt(), tmp("storage"));
    let d = manager(&rt, &dir, &["storage_unavailable"]);
    put(&d, "dl_a", State::Queued, |_| {});
    d.govern();
    assert_eq!(d.state_of("dl_a"), Some(State::Paused(PauseReason::Storage)));
    assert_eq!(tag_of(&d, "dl_a").as_deref(), Some("storage_unavailable"));
    let snap = d.snapshots();
    assert_eq!(snap[0]["paused_by"], "storage_unavailable");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn restore_brings_back_a_start_paused_download_paused() {
    let (rt, dir) = (rt(), tmp("restore"));
    let mk = |id: &str, state: State, start_paused: bool| DlRecord {
        id: id.into(),
        url: format!("https://x.test/{id}.bin"),
        state,
        start_paused,
        folder: dir.to_string_lossy().into_owned(),
        ..DlRecord::default()
    };
    let file = StoreFile {
        version: 1,
        downloads: vec![
            mk("dl_sp", State::Resolving, true),
            mk("dl_q", State::Queued, false),
            mk("dl_dl", State::Downloading, false),
        ],
    };
    std::fs::write(dir.join(STORE_FILE), serde_json::to_vec(&file).unwrap()).unwrap();
    let d = manager(&rt, &dir, &["wifi_only"]);
    assert_eq!(d.state_of("dl_sp"), Some(State::Paused(PauseReason::User)));
    assert_eq!(tag_of(&d, "dl_sp").as_deref(), Some("user"));
    assert_eq!(d.state_of("dl_q"), Some(State::Queued));
    assert_eq!(d.state_of("dl_dl"), Some(State::Queued));
    // The flag is spent: the next save no longer carries it.
    let saved = std::fs::read_to_string(dir.join(STORE_FILE)).unwrap();
    assert!(saved.contains("\"start_paused\":false"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn restore_keeps_the_hold_of_an_item_whose_first_check_failed() {
    let (rt, dir) = (rt(), tmp("restore_failed_check"));
    let mk = |id: &str, state: State| DlRecord {
        id: id.into(),
        url: format!("https://x.test/{id}.bin"),
        state,
        start_paused: true,
        folder: dir.to_string_lossy().into_owned(),
        ..DlRecord::default()
    };
    let file = StoreFile {
        version: 1,
        downloads: vec![mk("dl_err", State::Error(DlError::Network)), mk("dl_chk", State::Resolving)],
    };
    std::fs::write(dir.join(STORE_FILE), serde_json::to_vec(&file).unwrap()).unwrap();
    let d = manager(&rt, &dir, &[]);
    // The check that failed must still end paused when it runs again.
    assert_eq!(d.state_of("dl_err"), Some(State::Error(DlError::Network)));
    assert_eq!(d.update("dl_err", |r, _| r.start_paused), Some(true));
    // One that was still being checked is paused by you, and its hold is spent.
    assert_eq!(d.state_of("dl_chk"), Some(State::Paused(PauseReason::User)));
    assert_eq!(d.update("dl_chk", |r, _| r.start_paused), Some(false));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_rule_during_the_first_check_pauses_by_you_and_drops_the_hold() {
    let (rt, dir) = (rt(), tmp("rule_first_check"));
    let d = manager(&rt, &dir, &["wifi_only"]);
    put(&d, "dl_probe", State::Resolving, |r| r.start_paused = true);
    put(&d, "dl_plain", State::Resolving, |_| {});
    d.govern();
    assert_eq!(d.state_of("dl_probe"), Some(State::Paused(PauseReason::User)));
    assert_eq!(tag_of(&d, "dl_probe").as_deref(), Some("user"));
    assert_eq!(d.update("dl_probe", |r, _| r.start_paused), Some(false));
    // An item nobody asked to wait is paused for the rule as before.
    assert_eq!(d.state_of("dl_plain"), Some(State::Paused(PauseReason::Network)));
    // The rule clears: only the plain one goes on.
    d.set_blocked(&[]);
    assert_eq!(d.state_of("dl_probe"), Some(State::Paused(PauseReason::User)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_retry_held_by_a_rule_or_by_room_pauses_by_you_and_drops_the_hold() {
    let (rt, dir) = (rt(), tmp("retry_held"));
    let d = manager(&rt, &dir, &["wifi_only"]);
    put(&d, "dl_rule", State::Error(DlError::Network), |r| r.start_paused = true);
    put(&d, "dl_plain", State::Error(DlError::Network), |_| {});
    d.retry("dl_rule").unwrap();
    d.retry("dl_plain").unwrap();
    assert_eq!(d.state_of("dl_rule"), Some(State::Paused(PauseReason::User)));
    assert_eq!(tag_of(&d, "dl_rule").as_deref(), Some("user"));
    assert_eq!(d.update("dl_rule", |r, _| r.start_paused), Some(false));
    assert_eq!(d.state_of("dl_plain"), Some(State::Paused(PauseReason::Network)));
    d.set_blocked(&[]);
    assert_eq!(d.state_of("dl_rule"), Some(State::Paused(PauseReason::User)));

    // No room: the same, for the storage hold.
    drop(d);
    let dir = tmp("retry_room_hold");
    let d = manager(&rt, &dir, &[]);
    *d.space_test.lock() = Some(Space { free: 3 * GIB, total: 64 * GIB });
    put(&d, "dl_room", State::Error(DlError::Network), |r| {
        r.start_paused = true;
        r.size = Some(3 * GIB);
    });
    put(&d, "dl_room_auto", State::Error(DlError::Network), |r| {
        r.start_paused = true;
        r.size = Some(3 * GIB);
    });
    // Maglev's own retry: nobody asked this one to start, so it stays paused by you.
    d.retry_auto("dl_room_auto").unwrap();
    assert_eq!(d.state_of("dl_room_auto"), Some(State::Paused(PauseReason::User)));
    assert_eq!(d.update("dl_room_auto", |r, _| r.start_paused), Some(false));
    // A tap on Try again is the person's own start: held as Storage full, so it starts once the room is back, and the
    // answer says held because Kotlin won't resume it a second time.
    assert!(d.retry("dl_room").unwrap().held);
    assert_eq!(d.state_of("dl_room"), Some(State::Paused(PauseReason::Storage)));
    assert_eq!(tag_of(&d, "dl_room").as_deref(), Some("storage_full"));
    assert_eq!(d.update("dl_room", |r, _| r.start_paused), Some(false));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_pause_drops_the_hold_in_the_same_step() {
    let (rt, dir) = (rt(), tmp("pause_hold"));
    let d = manager(&rt, &dir, &[]);
    put(&d, "dl_probe", State::Resolving, |r| r.start_paused = true);
    d.pause("dl_probe").unwrap();
    assert_eq!(d.state_of("dl_probe"), Some(State::Paused(PauseReason::User)));
    assert_eq!(d.update("dl_probe", |r, _| r.start_paused), Some(false));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn restore_keeps_good_entries_and_a_copy_of_a_damaged_file() {
    let (rt, dir) = (rt(), tmp("damaged"));
    let good = serde_json::to_value(DlRecord { id: "dl_ok".into(), state: State::Queued, ..DlRecord::default() }).unwrap();
    let file = json!({ "version": 1, "downloads": [ good, { "id": "dl_bad", "state": "Nope" } ] });
    std::fs::write(dir.join(STORE_FILE), file.to_string()).unwrap();
    let d = manager(&rt, &dir, &["wifi_only"]);
    assert_eq!(d.state_of("dl_ok"), Some(State::Queued));
    assert_eq!(d.state_of("dl_bad"), None);
    let copies: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with("maglev-downloads.corrupt-"))
        .collect();
    assert_eq!(copies.len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn restore_sends_a_download_that_needs_a_login_to_needs_link() {
    let (rt, dir) = (rt(), tmp("login"));
    let rec = DlRecord { id: "dl_a".into(), state: State::Downloading, needs_login: true, ..DlRecord::default() };
    // Already waiting because a resume got a web page back: it stays an expired link.
    let expired = DlRecord {
        id: "dl_b".into(),
        state: State::NeedsLink,
        needs_login: true,
        error: Some(needs_link_info(None, true, false, false, true)),
        ..DlRecord::default()
    };
    std::fs::write(
        dir.join(STORE_FILE),
        serde_json::to_vec(&StoreFile { version: 1, downloads: vec![rec, expired] }).unwrap(),
    )
    .unwrap();
    let d = manager(&rt, &dir, &[]);
    assert_eq!(d.state_of("dl_a"), Some(State::NeedsLink));
    assert_eq!(d.state_of("dl_b"), Some(State::NeedsLink));
    let snap = d.snapshots();
    let code = |id: &str| snap.iter().find(|s| s["id"] == id).unwrap()["error"]["code"].clone();
    assert_eq!(code("dl_a"), "AUTH_REQUIRED");
    assert_eq!(code("dl_b"), "LINK_EXPIRED");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn restore_gives_a_kept_link_back_and_waits_for_one_it_cannot_give() {
    // A TorBox direct link: the token is the only secret, so the phone's encrypted store keeps the whole link and Kotlin
    // hands it back before the start. The list on disk holds the path only.
    let (rt, dir) = (rt(), tmp("kept-links"));
    let rec = |id: &str, url: &str, state| DlRecord {
        id: id.into(),
        url: url.into(),
        state,
        needs_login: true,
        keep_link: true,
        ..DlRecord::default()
    };
    let downloads = vec![
        // Paused by you, link kept: it comes back paused on its whole link.
        rec("dl_k1", "https://cdn.test/a.bin", State::Paused(PauseReason::User)),
        // Running, no link in the store (Maglev closed before Kotlin wrote it, or the Keystore key is gone).
        rec("dl_k2", "https://cdn.test/b.bin", State::Downloading),
        // The store holds a link to another path (one this download had before): never taken.
        rec("dl_k3", "https://cdn.test/c.bin", State::Downloading),
        // A link with a cookie is never kept, whatever the store holds.
        DlRecord { keep_link: false, ..rec("dl_k4", "https://cdn.test/d.bin", State::Downloading) },
    ];
    std::fs::write(dir.join(STORE_FILE), serde_json::to_vec(&StoreFile { version: 1, downloads }).unwrap()).unwrap();
    let links: HashMap<String, String> = [
        ("dl_k1", "https://cdn.test/a.bin?token=SECRET1"),
        ("dl_k3", "https://cdn.test/other.bin?token=SECRET3"),
        ("dl_k4", "https://cdn.test/d.bin?token=SECRET4"),
        ("dl_gone", "https://cdn.test/e.bin?token=SECRET5"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    set_kept_links(&dir, links);
    let d = manager(&rt, &dir, &[]);
    assert_eq!(d.state_of("dl_k1"), Some(State::Paused(PauseReason::User)));
    let snap = d.snapshots();
    let row = |id: &str| snap.iter().find(|s| s["id"] == id).unwrap().clone();
    assert!(row("dl_k1")["error"].is_null());
    assert_eq!(row("dl_k1")["link_not_kept"], false);
    for id in ["dl_k2", "dl_k3"] {
        assert_eq!(d.state_of(id), Some(State::NeedsLink), "{id}");
        assert_eq!(row(id)["error"]["code"], "LINK_EXPIRED", "{id}");
        assert_eq!(row(id)["error"]["message"], "Paste the link again to continue.", "{id}");
        assert_eq!(row(id)["link_not_kept"], true, "{id}");
    }
    assert_eq!(row("dl_k4")["error"]["code"], "AUTH_REQUIRED");
    assert_eq!(row("dl_k4")["link_not_kept"], false);
    // Kotlin's next read: only the link that came back, for the store to keep; nothing left over for the others.
    let first = d.kept_links_since(-1);
    assert_eq!(first["links"], json!({ "dl_k1": "https://cdn.test/a.bin?token=SECRET1" }));
    assert!(d.kept_links_since(first["gen"].as_i64().unwrap()).get("links").is_none(), "unchanged: no links sent");
    // The two that wait: Kotlin keeps what it holds for them (a link the Keystore failed to open for a moment).
    assert_eq!(first["waiting"], json!(["dl_k2", "dl_k3"]));
    // Given back later, a kept link fits only its own wait and its own path; anything else changes nothing.
    let kept = r#"{"kept_link":true}"#;
    for (id, url) in [("dl_k3", "https://cdn.test/other.bin?token=SECRET3"), ("dl_k1", "https://cdn.test/a.bin?token=SECRET1")] {
        let e = rt.block_on(d.refresh_url(id, url, kept)).unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidState, "{id}");
    }
    assert_eq!(d.state_of("dl_k3"), Some(State::NeedsLink));
    // The list never holds a token; the restore took every handed link out of memory.
    let saved = std::fs::read_to_string(dir.join(STORE_FILE)).unwrap();
    assert!(!saved.contains("SECRET") && !saved.contains("token="), "{saved}");
    assert!(super::manager::take_kept_links(&dir).is_empty());
    // Removing it changes the set Kotlin reads next: the store then drops the link.
    d.remove("dl_k1", false).unwrap();
    let after = d.kept_links_since(first["gen"].as_i64().unwrap());
    assert_eq!(after["links"], json!({}));
    // Which links the phone may keep whole: the query is the only secret.
    let plain = |url: &str| DlRecord { url: url.into(), ..DlRecord::default() };
    assert!(keeps_whole_link(&plain("https://torbox.test/dl/1?token=abc"), false));
    assert!(!keeps_whole_link(&plain("https://torbox.test/dl/1?token=abc"), true), "a cookie or a sign-in");
    assert!(!keeps_whole_link(&plain("https://torbox.test/dl/1"), false), "no secret to keep");
    assert!(!keeps_whole_link(&DlRecord { secret_link: true, ..plain("https://torbox.test/dl/1?token=abc") }, false));
    assert!(!keeps_whole_link(&DlRecord { from_read: true, ..plain("https://v.test/x?sig=1") }, false));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn restore_sends_a_video_site_download_to_needs_link_as_an_expired_link() {
    // A TikTok link: signed, and fetched with the read's cookies, which a restart loses. Also a record an older build
    // saved as "Needs sign-in" while it waited: it loads as an expired link the app refreshes from its page.
    let (rt, dir) = (rt(), tmp("read-login"));
    // A joined pair (video and sound, `mux_needed`) still downloading lost the same secrets and waits the same way; one
    // whose parts are all on disk only waits for the join, which fetches nothing.
    let rec = |id: &str, state, mux_needed| DlRecord {
        id: id.into(),
        state,
        needs_login: true,
        from_read: true,
        mux_needed,
        page_url: Some("https://www.tiktok.com/@a/video/1".into()),
        ..DlRecord::default()
    };
    let downloads = vec![
        rec("dl_a", State::Downloading, false),
        rec("dl_b", State::NeedsLink, false),
        rec("dl_c", State::Downloading, true),
        rec("dl_d", State::Verifying, true),
    ];
    std::fs::write(dir.join(STORE_FILE), serde_json::to_vec(&StoreFile { version: 1, downloads }).unwrap()).unwrap();
    let d = manager(&rt, &dir, &[]);
    for id in ["dl_a", "dl_b", "dl_c"] {
        assert_eq!(d.state_of(id), Some(State::NeedsLink), "{id}");
        let snap = d.snapshots();
        let s = snap.iter().find(|s| s["id"] == id).unwrap();
        assert_eq!(s["error"]["code"], "LINK_EXPIRED", "{id}");
        assert_eq!(s["error"]["message"], "This link expired. It needs a fresh one to continue.", "{id}");
    }
    assert_eq!(d.state_of("dl_d"), Some(State::Verifying));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn a_late_flush_cannot_bring_back_a_removed_sidecar() {
    let dir = tmp("flush");
    let d = Downloads::build(tokio::runtime::Handle::current(), None, &dir, &dir, None, tags(&["wifi_only"]));
    put(&d, "dl_a", State::Paused(PauseReason::User), |r| r.name = "a.bin".into());
    let file = File::create(dir.join("a.bin.part")).unwrap();
    let side_path = sidecar_path(&dir, "a.bin");
    let mut sc = Sidecar::new("https://x.test/a.bin", "a.bin", Some(10), Some("\"e\"".into()));
    // Present: written.
    d.flush_side("dl_a", &mut sc, &side_path, &file, 5, true);
    assert!(side_path.exists());
    // Removed with the file kept: the record stays beside the part, so adding the link again can continue.
    d.remove("dl_a", false).unwrap();
    assert!(side_path.exists());
    // Removed with the file (the sidecar goes with it), then a late flush: nothing comes back.
    put(&d, "dl_a", State::Paused(PauseReason::User), |r| r.name = "a.bin".into());
    d.remove("dl_a", true).unwrap();
    assert!(!side_path.exists());
    d.flush_side("dl_a", &mut sc, &side_path, &file, 7, true);
    assert!(!side_path.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn cancel_from_a_notice_keeps_a_finished_file_and_removes_an_unfinished_one() {
    let dir = tmp("cancel");
    let d = Downloads::build(tokio::runtime::Handle::current(), None, &dir, &dir, None, tags(&[]));
    put(&d, "dl_done", State::Finished, |r| r.name = "done.bin".into());
    put(&d, "dl_part", State::Paused(PauseReason::User), |r| r.name = "part.bin".into());
    let err = d.cancel_unfinished("dl_done").unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidState);
    assert_eq!(d.state_of("dl_done"), Some(State::Finished));
    d.cancel_unfinished("dl_part").unwrap();
    assert_eq!(d.state_of("dl_part"), None);
    assert_eq!(d.cancel_unfinished("dl_gone").unwrap_err().code, ErrorCode::NotFound);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_new_download_pauses_for_the_top_tag_not_the_first() {
    let (rt, dir) = (rt(), tmp("addtop"));
    let d = manager(&rt, &dir, &["offline", "wifi_only"]);
    let added = d.add("https://x.test/a.bin", "").unwrap();
    assert_eq!(d.state_of(&added.id), Some(State::Paused(PauseReason::Network)));
    assert_eq!(tag_of(&d, &added.id).as_deref(), Some("wifi_only"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn retry_pauses_for_the_top_tag() {
    let (rt, dir) = (rt(), tmp("retrytop"));
    let d = manager(&rt, &dir, &["schedule", "battery"]);
    put(&d, "dl_a", State::Error(DlError::Network), |_| {});
    d.retry("dl_a").unwrap();
    assert_eq!(d.state_of("dl_a"), Some(State::Paused(PauseReason::Battery)));
    assert_eq!(tag_of(&d, "dl_a").as_deref(), Some("battery"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_unreadable_list_is_backed_up_once() {
    let (rt, dir) = (rt(), tmp("once"));
    std::fs::write(dir.join(STORE_FILE), b"{ not json").unwrap();
    let count = |dir: &Path| {
        std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with("maglev-downloads.corrupt-"))
            .count()
    };
    let _d = manager(&rt, &dir, &["wifi_only"]);
    assert_eq!(count(&dir), 1);
    // Moved, not copied: the damaged file is gone and the next start finds nothing to back up.
    assert!(!dir.join(STORE_FILE).exists());
    let _d2 = manager(&rt, &dir, &["wifi_only"]);
    assert_eq!(count(&dir), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn only_three_backups_are_kept() {
    let (rt, dir) = (rt(), tmp("prune"));
    for t in [100, 200, 300, 400, 500] {
        std::fs::write(dir.join(corrupt_backup_name(t)), b"x").unwrap();
    }
    std::fs::write(dir.join(STORE_FILE), b"nope").unwrap();
    let _d = manager(&rt, &dir, &["wifi_only"]);
    let left: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("maglev-downloads.corrupt-"))
        .collect();
    assert_eq!(left.len(), 3, "{left:?}");
    assert!(!left.contains(&corrupt_backup_name(100)));
    assert!(!left.contains(&corrupt_backup_name(200)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn allowing_a_lan_host_pins_its_addresses_and_needs_the_lan_error() {
    let dir = tmp("allow");
    let d = Downloads::build(tokio::runtime::Handle::current(), None, &dir, &dir, None, tags(&["wifi_only"]));
    put(&d, "dl_a", State::Error(DlError::LanAddress), |r| r.url = "https://localhost/a.bin".into());
    put(&d, "dl_b", State::Queued, |_| {});
    assert_eq!(d.allow_lan_host("dl_b").await.unwrap_err().code, ErrorCode::InvalidState);
    assert_eq!(d.allow_lan_host("dl_zz").await.unwrap_err().code, ErrorCode::NotFound);
    d.allow_lan_host("dl_a").await.unwrap();
    let (allow, pinned) = d.update("dl_a", |r, _| (r.allow_lan, r.lan_pinned.clone())).unwrap();
    assert!(allow);
    assert!(!pinned.is_empty());
    // Saved, and not a secret.
    let saved = std::fs::read_to_string(dir.join(STORE_FILE)).unwrap();
    assert!(saved.contains("\"allow_lan\":true"));
    let _ = std::fs::remove_dir_all(&dir);
}


// ---- one video, however its page is spelled --------------------------------------------------------------------

fn same(a: &str, b: &str) -> bool {
    PageKey::of(a).unwrap().same_page(&PageKey::of(b).unwrap())
}

#[test]
fn one_page_spelled_another_way_is_the_same_page() {
    // YouTube's short and share forms are its watch page.
    assert!(same("https://www.youtube.com/watch?v=abc&list=x", "https://youtu.be/abc?si=share"));
    assert!(same("https://m.youtube.com/shorts/abc", "https://www.youtube.com/watch?v=abc&feature=share&pp=1"));
    // A share or tracking query, a host with www. or m., a trailing slash.
    assert!(same("https://www.tiktok.com/@a/video/1", "https://tiktok.com/@a/video/1/?_r=1&is_from_webapp=1&utm_source=x"));
    assert!(same("https://m.facebook.com/watch?v=7", "https://www.facebook.com/watch/?v=7&mibextid=z"));
    // The saved page lost its query to the secret rule: the pasted one with its query is still that page.
    assert!(same("https://cdn.page.test/watch", "https://cdn.page.test/watch?id=2&token=t"));
}

#[test]
fn another_video_is_another_page() {
    assert!(!same("https://www.youtube.com/watch?v=abc", "https://youtu.be/def"));
    assert!(!same("https://www.tiktok.com/@a/video/1", "https://www.tiktok.com/@a/video/2"));
    assert!(!same("https://www.facebook.com/watch?v=7", "https://www.facebook.com/watch?v=8"));
    assert!(!same("https://page.test/video/1", "https://other.test/video/1"));
}

#[test]
fn the_read_ids_settle_which_video_a_link_is() {
    use crate::http_dl::existing::VideoMark;
    let mark = |o: &str| Some(VideoMark { origin: o.into(), ..VideoMark::default() });
    let rec = DlRecord { page_url: Some("https://www.tiktok.com/@a/video/1".into()), video: mark("TikTok:1"), ..DlRecord::default() };
    // The TikTok app's short link names no video in its spelling; the read's id does.
    let short = DownloadOptions { page_url: Some("https://vm.tiktok.com/ZMabc/".into()), video: mark("TikTok:1"), ..DownloadOptions::default() };
    assert!(!another_video(&rec, &short));
    let other = DownloadOptions { page_url: Some("https://www.tiktok.com/@a/video/1".into()), video: mark("TikTok:2"), ..DownloadOptions::default() };
    assert!(another_video(&rec, &other));
    // Without an id on one side the pages decide, and an unknown page is not another video.
    let page_only = DownloadOptions { page_url: Some("https://www.tiktok.com/@a/video/2".into()), ..DownloadOptions::default() };
    assert!(another_video(&rec, &page_only));
    assert!(!another_video(&rec, &DownloadOptions::default()));
    // A taken link's id becomes the download's.
    let mut r = rec.clone();
    take_video(&mut r, &other);
    assert_eq!(r.video.as_ref().map(|v| v.origin.as_str()), Some("TikTok:2"));
}

#[test]
fn a_record_with_no_id_takes_a_short_link_of_its_own_site_and_learns_the_id() {
    use crate::http_dl::existing::VideoMark;
    // A record from an older build names no video, and the TikTok app shares a vm. link whose path names none either.
    let mut rec = DlRecord { page_url: Some("https://www.tiktok.com/@a/video/1".into()), ..DlRecord::default() };
    let short = DownloadOptions {
        page_url: Some("https://vm.tiktok.com/x".into()),
        video: Some(VideoMark { origin: "TikTok:1".into(), ..VideoMark::default() }),
        ..DownloadOptions::default()
    };
    assert!(!another_video(&rec, &short));
    take_video(&mut rec, &short);
    assert_eq!(rec.video.as_ref().map(|v| v.origin.as_str()), Some("TikTok:1"));
    // Another site is still another video.
    let elsewhere = DownloadOptions { page_url: Some("https://vimeo.com/1".into()), ..DownloadOptions::default() };
    assert!(another_video(&DlRecord { video: None, ..rec.clone() }, &elsewhere));
    assert_eq!(site_of("vm.tiktok.com"), "tiktok.com");
    assert_eq!(site_of("www.bbc.co.uk"), "bbc.co.uk");
}

// A transfer's sidecar write is flushed to the disk with the list unlocked, and put in place only when nothing wrote or
// deleted the sidecar since it read its ticket: the sidecar a pause or the shutdown wrote meanwhile, or the one a
// removal deleted, is never undone by the older snapshot. No temp file is left behind either way.
#[test]
fn a_sidecar_write_from_before_a_pause_a_removal_or_the_shutdown_never_lands() {
    let (rt, dir) = (rt(), tmp("side_ticket"));
    let d = manager(&rt, &dir, &[]);
    put(&d, "dl_a", State::Downloading, |r| {
        r.name = "a.bin".into();
        r.resumable = true;
        r.validator = Some("\"v\"".into());
        r.size = Some(1000);
        r.held = 600;
    });
    let path = sidecar_path(&d.default_dir, "a.bin");
    let at = |pos| {
        let mut s = Sidecar::new("https://x.test/a.bin", "a.bin", Some(1000), Some("\"v\"".into()));
        s.set_single_pos(pos);
        s
    };
    // Nothing in between: the write lands.
    let (t, ()) = d.side_ticket("dl_a", |_| ()).unwrap();
    assert!(d.save_side("dl_a", t, &at(100), &path));
    assert_eq!(Sidecar::load(&path).unwrap().resume_offset(), 100);
    // The shutdown writes what the download holds (it stays downloading on disk); the older write is dropped.
    let (t, ()) = d.side_ticket("dl_a", |_| ()).unwrap();
    d.shutdown();
    assert!(!d.save_side("dl_a", t, &at(50), &path));
    assert_eq!(Sidecar::load(&path).unwrap().resume_offset(), 600);
    // A pause after the ticket writes what the download holds; the older write is dropped.
    d.update("dl_a", |r, _| r.held = 650);
    let (t, ()) = d.side_ticket("dl_a", |_| ()).unwrap();
    d.pause("dl_a").unwrap();
    assert!(!d.save_side("dl_a", t, &at(50), &path));
    assert_eq!(Sidecar::load(&path).unwrap().resume_offset(), 650);
    // A removal after the ticket deletes the sidecar, and the older write does not bring it back.
    let (t, ()) = d.side_ticket("dl_a", |_| ()).unwrap();
    d.remove("dl_a", false).unwrap();
    assert!(d.side_ticket("dl_a", |_| ()).is_none());
    assert!(!d.save_side("dl_a", t, &at(700), &path));
    assert!(!path.exists());
    assert_eq!(temp_files(&d.default_dir), Vec::<String>::new());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The `.tmp` files in `dir`.
pub(super) fn temp_files(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".tmp"))
        .collect()
}

/// The steps that write or delete a running download's sidecar under the list lock while a periodic write is between
/// its flush and its rename.
pub(super) const GAP_EVENTS: [&str; 3] = ["pause", "remove", "shutdown"];

/// The link the older, periodic write records, so the test can tell it from what the event wrote.
pub(super) const STALE_URL: &str = "https://stale.test/a.bin";

/// A manager on a one-worker runtime with `dl_a` (`a.bin`, 1000 bytes, 600 held) downloading, and its part file.
pub(super) fn gap_download(tag: &str) -> (tokio::runtime::Runtime, PathBuf, Arc<Downloads>, File) {
    let (rt, dir) = (rt(), tmp(tag));
    let d = manager(&rt, &dir, &[]);
    put(&d, "dl_a", State::Downloading, |r| {
        r.name = "a.bin".into();
        r.resumable = true;
        r.validator = Some("\"v\"".into());
        r.size = Some(1000);
        r.held = 600;
    });
    let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(part_path(&dir, "a.bin")).unwrap();
    file.set_len(1000).unwrap();
    (rt, dir, d, file)
}

/// Steps `event` on `dl_a` in the gap of the next periodic sidecar write, runs `flush` (a flusher that writes
/// `STALE_URL`) on a runtime worker, since the flushers use `block_in_place`, and checks that the older write never
/// landed: the sidecar is the one a pause or the shutdown wrote from the record, there is none after a removal, and no
/// temp file is left.
pub(super) fn flush_across_gap(rt: &tokio::runtime::Runtime, dir: &Path, d: &Arc<Downloads>, event: &'static str, flush: impl FnOnce() + Send + 'static) {
    let d2 = d.clone();
    d.in_side_gap(move || match event {
        "pause" => d2.pause("dl_a").unwrap(),
        "remove" => d2.remove("dl_a", true).unwrap(),
        _ => d2.shutdown(),
    });
    rt.block_on(rt.spawn(async move { flush() })).unwrap();
    assert!(d.side_gap_test.lock().is_none(), "{event}: the flush never reached its rename");
    let side = Sidecar::load(&sidecar_path(dir, "a.bin"));
    match event {
        "remove" => assert!(side.is_none(), "a removed download's sidecar came back"),
        _ => {
            let side = side.unwrap_or_else(|| panic!("{event}: no sidecar"));
            assert_eq!(side.url, "https://x.test/a.bin", "{event}: the older write landed over the event's");
            assert!(side.stream.is_none() && side.segments.len() == 1, "{event}: {side:?}");
        }
    }
    assert_eq!(temp_files(dir), Vec::<String>::new(), "{event}");
}

#[test]
fn a_single_connection_flush_never_lands_over_what_an_event_wrote_in_its_gap() {
    for event in GAP_EVENTS {
        let (rt, dir, d, file) = gap_download("gap_single");
        let path = sidecar_path(&dir, "a.bin");
        let d2 = d.clone();
        flush_across_gap(&rt, &dir, &d, event, move || {
            let mut side = Sidecar::new(STALE_URL, "a.bin", Some(1000), Some("\"v\"".into()));
            d2.flush_side("dl_a", &mut side, &path, &file, 50, true);
        });
        let _ = std::fs::remove_dir_all(&dir);
    }
}

// A kill between a sidecar's flush and its rename leaves its temp file in the user's download folder. The next start
// deletes the old ones there and in every folder a download uses, and nothing else.
#[test]
fn the_start_sweeps_stale_sidecar_temp_files_from_download_folders() {
    let (rt, dir) = (rt(), tmp("start_sweep"));
    let other = dir.join("Films");
    std::fs::create_dir_all(&other).unwrap();
    let rec = DlRecord {
        id: "dl_f".into(),
        url: "https://x.test/f.mkv".into(),
        name: "f.mkv".into(),
        folder: other.to_string_lossy().into_owned(),
        state: State::Paused(PauseReason::User),
        ..DlRecord::default()
    };
    let file = StoreFile { version: 1, downloads: vec![rec] };
    std::fs::write(dir.join(STORE_FILE), serde_json::to_vec(&file).unwrap()).unwrap();
    let ago = |p: &Path, secs: u64| {
        std::fs::write(p, b"{}").unwrap();
        let f = OpenOptions::new().write(true).open(p).unwrap();
        f.set_modified(SystemTime::now() - Duration::from_secs(secs)).unwrap();
    };
    let old_default = dir.join("a.bin.maglev-dl.json.77.1.tmp");
    let old_other = other.join("f.mkv.maglev-dl.json.77.2.tmp");
    let young = other.join("f.mkv.maglev-dl.json.77.3.tmp");
    let users = other.join("notes.txt.77.4.tmp");
    ago(&old_default, 3600);
    ago(&old_other, 3600);
    ago(&young, 10);
    ago(&users, 3600);
    let _d = manager(&rt, &dir, &[]);
    assert!(!old_default.exists() && !old_other.exists());
    assert!(young.exists(), "a young temp file may be a write still running");
    assert!(users.exists(), "only staged sidecars are Maglev's to delete");
    let _ = std::fs::remove_dir_all(&dir);
}
