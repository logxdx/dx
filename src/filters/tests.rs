use super::*;
use std::path::Path;

const EASYLIST_LIKE: &str = "\
[Adblock Plus 2.0]
! Title: test list
||pagead2.googlesyndication.com^$third-party
/ads/banner*.js
||tracker.example^
@@||tracker.example/allowed.js
||important.example^$important
@@||important.example^
||redirected.example/script.js$script,redirect=noop.js
||ruled.example/x.js$redirect-rule=noop.js
||firstparty.example/ads/$script,1p
||scam.example^$document
||thirdonly.example^$third-party
example.com##.ad-box
example.com##+js(set-constant, x, 1)
###sidebar-ad
";

fn engine() -> Engine {
    compile_texts(&[("easylist", EASYLIST_LIKE, "standard")])
}

fn blocks(e: &Engine, url: &str, source: &str, kind: &str) -> bool {
    check_with(e, url, source, kind, "GET") == BLOCK
}

#[test]
fn network_rules_block_with_paths_types_and_party() {
    let e = engine();
    assert!(blocks(
        &e,
        "https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js",
        "https://news.example/",
        "script"
    ));
    assert!(blocks(
        &e,
        "https://cdn.news.example/ads/banner-300.js",
        "https://news.example/",
        "script"
    ));
    assert!(!blocks(
        &e,
        "https://cdn.news.example/app.js",
        "https://news.example/",
        "script"
    ));
    // A third-party rule leaves the site's own requests alone.
    assert!(!blocks(
        &e,
        "https://thirdonly.example/x.png",
        "https://thirdonly.example/",
        "image"
    ));
    assert!(blocks(
        &e,
        "https://thirdonly.example/x.png",
        "https://news.example/",
        "image"
    ));
}

#[test]
fn first_party_rules_apply_on_the_site_itself() {
    let e = engine();
    // The old domain list skipped every request to the page's own host; the engine doesn't.
    assert!(blocks(
        &e,
        "https://firstparty.example/ads/loader.js",
        "https://firstparty.example/page",
        "script"
    ));
}

#[test]
fn exceptions_and_important() {
    let e = engine();
    assert!(blocks(
        &e,
        "https://tracker.example/t.js",
        "https://news.example/",
        "script"
    ));
    assert!(!blocks(
        &e,
        "https://tracker.example/allowed.js",
        "https://news.example/",
        "script"
    ));
    // $important wins over an exception.
    assert!(blocks(
        &e,
        "https://important.example/a.js",
        "https://news.example/",
        "script"
    ));
}

#[test]
fn redirect_rules_are_plain_blocks() {
    let e = engine();
    assert!(blocks(
        &e,
        "https://redirected.example/script.js",
        "https://news.example/",
        "script"
    ));
    // $redirect-rule alone never blocks: it only changes what a block from another rule serves.
    assert!(!blocks(
        &e,
        "https://ruled.example/x.js",
        "https://news.example/",
        "script"
    ));
}

#[test]
fn document_rules_and_plain_hostname_rules_block_pages() {
    let e = engine();
    assert!(blocks(
        &e,
        "https://scam.example/win",
        "https://scam.example/win",
        "document"
    ));
    // `||host^` with no options blocks the page too, as uBO's strict blocking does.
    assert!(blocks(
        &e,
        "https://tracker.example/",
        "https://tracker.example/",
        "document"
    ));
    assert!(!blocks(
        &e,
        "https://news.example/",
        "https://news.example/",
        "document"
    ));
}

#[test]
fn badfilter_cancels_a_rule() {
    let e = compile_texts(&[(
        "a",
        "||bad.example^\n||bad.example^$badfilter\n||kept.example^\n",
        "standard",
    )]);
    assert!(!blocks(
        &e,
        "https://bad.example/x.js",
        "https://news.example/",
        "script"
    ));
    assert!(blocks(
        &e,
        "https://kept.example/x.js",
        "https://news.example/",
        "script"
    ));
}

#[test]
fn hosts_lists_block_by_name() {
    let hosts = "# StevenBlack style\n0.0.0.0 ads.hosts.example\n127.0.0.1 more.hosts.example # note\n0.0.0.0 localhost\nplain.hosts.example\n";
    let e = compile_texts(&[("custom-1", hosts, "hosts")]);
    assert!(blocks(
        &e,
        "https://ads.hosts.example/a.js",
        "https://news.example/",
        "script"
    ));
    assert!(blocks(
        &e,
        "https://more.hosts.example/a.png",
        "https://news.example/",
        "image"
    ));
    assert!(blocks(
        &e,
        "https://plain.hosts.example/",
        "https://news.example/",
        "other"
    ));
    assert!(!blocks(
        &e,
        "https://news.example/a.js",
        "https://news.example/",
        "script"
    ));
}

#[test]
fn if_blocks_are_evaluated_before_parsing() {
    let text = "!#if env_firefox\n||firefox-only.example^\n!#endif\n!#if env_mobile\n||mobile.example^\n!#endif\n";
    let e = compile_texts(&[("ubo-filters", text, "standard")]);
    assert!(!blocks(
        &e,
        "https://firefox-only.example/a.js",
        "https://news.example/",
        "script"
    ));
    assert!(blocks(
        &e,
        "https://mobile.example/a.js",
        "https://news.example/",
        "script"
    ));
}

#[test]
fn file_round_trip_keeps_rules_and_refuses_other_files() {
    let bytes = encode(&engine());
    let back = decode(&bytes).expect("decodes");
    assert!(blocks(
        &back,
        "https://scam.example/win",
        "https://scam.example/win",
        "document"
    ));

    // Another adblock version in the header: never loaded.
    let mut other = bytes.clone();
    let at = MAGIC.len();
    other[at] = b'9';
    assert_eq!(decode(&other).err().map(|e| e.code), Some("FILTERS_FORMAT"));
    // Same adblock version from a build with other features (an engine compiled before css-validation): never loaded.
    let old_build = [MAGIC.as_slice(), ADBLOCK_VERSION.as_bytes(), b"\n", &bytes[MAGIC.len() + header_line().len() + 1..]].concat();
    assert_eq!(decode(&old_build).err().map(|e| e.code), Some("FILTERS_FORMAT"));
    let mut bumped = bytes.clone();
    let tag = MAGIC.len() + ADBLOCK_VERSION.len() + 2;
    bumped[tag] = b'0';
    assert_eq!(decode(&bumped).err().map(|e| e.code), Some("FILTERS_FORMAT"));
    // Cut short or damaged: adblock-rust's checksum refuses it.
    assert!(decode(&bytes[..bytes.len() / 2]).is_err());
    let mut flipped = bytes.clone();
    let last = flipped.len() - 10;
    flipped[last] ^= 0xff;
    assert!(decode(&flipped).is_err());
    assert!(decode(b"not an engine").is_err());
}

#[test]
fn version_constant_matches_the_pinned_crate() {
    let manifest = include_str!("../../Cargo.toml");
    assert!(
        manifest.contains(&format!("adblock = {{ version = \"={ADBLOCK_VERSION}\"")),
        "ADBLOCK_VERSION must equal the adblock version pinned in Cargo.toml"
    );
}

#[test]
fn canaries_follow_the_lists_in_the_engine() {
    let ads = "||pagead2.googlesyndication.com^\n";
    let e = compile_texts(&[("easylist", ads, "standard")]);
    assert!(canary::run(&e, &["easylist"]).is_ok());
    // A list that stopped blocking the known ad fails.
    let dud = compile_texts(&[("easylist", "||something-else.example^\n", "standard")]);
    assert!(canary::run(&dud, &["easylist"]).is_err());
    // The same engine is fine when EasyList is switched off: its canary isn't tried.
    assert!(canary::run(&dud, &["ubo-filters"]).is_ok());
    // A list that blocks a plain page always fails.
    let greedy = compile_texts(&[("custom-1", "||wikipedia.org^\n", "standard")]);
    assert!(canary::run(&greedy, &["custom-1"]).is_err());
}

#[test]
fn inspect_counts_rules_bad_lines_and_changes() {
    let old = "! header\n||a.example^\n||b.example^\n||c.example^\nexample.com##.ad\n";
    let new = "! header\n||a.example^\n||b.example^\n||d.example^\n||e.example^\nexample.com##.ad\n||bad.example^$unknownoption\n";
    let i = inspect_texts(new, "standard", Some(old));
    assert_eq!(i.rules, 5);
    assert_eq!(i.bad_lines, 1);
    assert_eq!(i.added, 2);
    assert_eq!(i.removed, 1);
    let hosts = inspect_texts("# c\n0.0.0.0 a.example\n0.0.0.0 b.example\n", "hosts", None);
    assert_eq!(hosts.rules, 2);
}

/// Everything that touches the one engine in use runs in this single test, so parallel tests never race it.
#[test]
fn compile_keeps_then_load_swaps_and_drop_frees() {
    let dir = std::env::temp_dir().join(format!("maglev-filters-test-{}", std::process::id()));
    let _ = fs::create_dir_all(&dir);
    let list = dir.join("easylist.txt");
    fs::write(&list, "||pagead2.googlesyndication.com^\n||swap.example^\n").unwrap();
    let out = dir.join("engine.bin");
    let specs = vec![ListSpec {
        id: "easylist".into(),
        path: list.to_string_lossy().into(),
        format: "standard".into(),
        trusted: false,
    }];

    assert_eq!(
        check(
            "https://swap.example/a.js",
            "https://news.example/",
            "script",
            "GET"
        ),
        NO_ENGINE
    );
    let c = compile_to_file(7, &specs, &out.to_string_lossy()).expect("compiles");
    assert_eq!(c.epoch, 7);
    assert!(c.bytes > 0);
    // Compiled but not live yet: pages still have no engine.
    assert_eq!(
        check(
            "https://swap.example/a.js",
            "https://news.example/",
            "script",
            "GET"
        ),
        NO_ENGINE
    );
    load(&out.to_string_lossy(), 7).expect("loads");
    assert_eq!(
        check(
            "https://swap.example/a.js",
            "https://news.example/",
            "script",
            "GET"
        ),
        BLOCK
    );
    assert_eq!(
        check("not a url", "https://news.example/", "script", "GET"),
        UNREADABLE
    );

    // A job given up: its engine is dropped, and the one in use stays.
    fs::write(&list, "||pagead2.googlesyndication.com^\n").unwrap();
    let out2 = dir.join("engine2.bin");
    compile_to_file(8, &specs, &out2.to_string_lossy()).expect("compiles");
    drop_pending(8);
    assert!(PENDING.lock().is_empty());
    assert_eq!(
        check(
            "https://swap.example/a.js",
            "https://news.example/",
            "script",
            "GET"
        ),
        BLOCK
    );

    // Load from the file alone (a cold start), with an epoch nothing kept.
    load(&out2.to_string_lossy(), -1).expect("loads from file");
    assert_eq!(
        check(
            "https://swap.example/a.js",
            "https://news.example/",
            "script",
            "GET"
        ),
        ALLOW
    );

    // A compile whose canary fails keeps nothing and leaves the engine in use alone.
    fs::write(&list, "||unrelated.example^\n").unwrap();
    let err = compile_to_file(9, &specs, &dir.join("engine3.bin").to_string_lossy()).unwrap_err();
    assert_eq!(err.code, "FILTERS_CANARY");
    assert!(PENDING.lock().is_empty());
    assert_eq!(
        check(
            "https://pagead2.googlesyndication.com/a.js",
            "https://news.example/",
            "script",
            "GET"
        ),
        BLOCK
    );

    // A missing list text.
    let missing = vec![ListSpec {
        id: "x".into(),
        path: dir.join("nope.txt").to_string_lossy().into(),
        format: String::new(),
        trusted: false,
    }];
    assert_eq!(
        compile_to_file(10, &missing, &dir.join("e4.bin").to_string_lossy())
            .unwrap_err()
            .code,
        "FILTERS_UNREADABLE"
    );
    // A damaged engine file is refused and the engine in use stays.
    fs::write(dir.join("broken.bin"), b"MGLVFLT20.13.6\ngarbage").unwrap();
    assert_eq!(
        load(&dir.join("broken.bin").to_string_lossy(), -1)
            .unwrap_err()
            .code,
        "FILTERS_FORMAT"
    );
    assert_eq!(
        check(
            "https://pagead2.googlesyndication.com/a.js",
            "https://news.example/",
            "script",
            "GET"
        ),
        BLOCK
    );

    let _ = fs::remove_dir_all(&dir);
}

/// The lists as the APK carries them (`node scripts/build-filter-lists.js` writes them) compile with
/// this adblock-rust and pass the canaries. CI sets `MAGLEV_FILTER_LISTS` to that folder; without it the test
/// has nothing to read, says so and passes.
#[test]
fn bundled_lists_compile_and_pass_the_canaries() {
    let Ok(dir) = std::env::var("MAGLEV_FILTER_LISTS") else {
        eprintln!("skipped: MAGLEV_FILTER_LISTS is not set, so there are no bundled lists to compile");
        return;
    };
    let ids = [
        "easylist",
        "easyprivacy",
        "ubo-filters",
        "ubo-privacy",
        "ubo-badware",
        "ubo-unbreak",
        "ubo-quick-fixes",
        "anti-adblock",
        "hagezi-pro",
    ];
    let texts: Vec<String> = ids
        .iter()
        .map(|id| {
            fs::read_to_string(Path::new(&dir).join(format!("{id}.txt")))
                .unwrap_or_else(|_| panic!("{id}.txt is missing"))
        })
        .collect();
    for (id, t) in ids.iter().zip(&texts) {
        let i = inspect_texts(t, "standard", None);
        let share = i.bad_lines as f64 / (i.rules + i.bad_lines).max(1) as f64;
        println!(
            "{id}: {} rules, {} bad lines ({:.2}%)",
            i.rules,
            i.bad_lines,
            share * 100.0
        );
        // uBO's lists use options only uBO knows (`$urlskip`, `$replace`, HTML filters): about 15% of uBO privacy
        // today. The phone compares an update with the copy in use; this only catches a list that went to pieces.
        assert!(
            share < 0.25,
            "{id} has {:.2}% lines adblock-rust can't read",
            share * 100.0
        );
    }
    let started = Instant::now();
    let lists: Vec<(&str, &str, &str)> = ids
        .iter()
        .zip(&texts)
        .map(|(id, t)| (*id, t.as_str(), "standard"))
        .collect();
    let engine = compile_texts(&lists);
    let compiled = started.elapsed();
    let bytes = encode(&engine);
    let back = decode(&bytes).expect("the bundled engine reads back");
    println!(
        "compiled in {} ms, engine file {} bytes",
        compiled.as_millis(),
        bytes.len()
    );
    canary::run(&back, &ids).expect("the bundled lists pass the canaries");
    // What a script tag, an image and a fetch() to the usual ad hosts ask: all must be blocked from an ordinary page.
    let page = "https://adblockertest.pages.dev/";
    for (url, kind) in [
        ("https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js?sabt=1", "script"),
        ("https://c.amazon-adsystem.com/aax2/apstag.js?sabt=1", "script"),
        ("https://widgets.outbrain.com/outbrain.js?sabt=1", "script"),
        ("https://adblockertest.pages.dev/assets/bait/ads.js", "script"),
        ("https://adblockertest.pages.dev/assets/bait/pagead.js", "script"),
        ("https://adblockertest.pages.dev/assets/bait/advertisement.js", "script"),
    ] {
        let verdict = check_with(&back, url, page, kind, "GET");
        println!("{url} as {kind}: {verdict}");
        // The three ad networks the test page loads must be blocked; its own bait files are only reported.
        if !url.starts_with("https://adblockertest.pages.dev/") {
            assert_eq!(verdict, BLOCK, "{url} as {kind} must be blocked from {page}");
        }
    }
    let classes: Vec<String> = "ad adsbox ad-banner advertisement banner-ads adsbygoogle ad-slot sponsor sponsored-links native-ad promoted-content ad-container textads banner_ads adbox ADBox AdBox adbox-wrapper adSocial dynamic-ad-host ads"
        .split(' ')
        .map(String::from)
        .collect();
    let ids: Vec<String> = ["ads", "taboola-ad", "static-ad-bait"].iter().map(|s| s.to_string()).collect();
    let hidden = hidden_selectors_with(&back, &classes, &ids, &[]);
    println!("generic selectors with ads/adsbox/adsbygoogle: {:?}", hidden.iter().filter(|s| s.contains("adsbox") || s.contains("adsbygoogle") || s.contains("#ads") || s.starts_with(".ads")).collect::<Vec<_>>());
    println!("generic hide for the test page's names: {} selectors, e.g. {:?}", hidden.len(), &hidden[..hidden.len().min(12)]);
}

const COSMETIC_LIST: &str = "\
example.com##.ad-box
example.com##+js(set-constant, x, 1)
###sidebar-ad
.promo-box##.promo-inner
proc.example##.card:has-text(Sponsored)
rm.example##.nag:remove()
shown.example#@#.ad-box
@@||nogeneric.example^$generichide
";

fn cosmetic_engine() -> Engine {
    compile_texts(&[("cosmetic", COSMETIC_LIST, "standard")])
}

#[test]
fn cosmetic_rules_reach_the_engine_per_address() {
    let e = cosmetic_engine();
    let r = cosmetic_with(&e, "https://example.com/page");
    assert!(r.ready);
    assert!(r.hide.iter().any(|s| s == ".ad-box"));
    assert!(!r.generichide);
    // Another site doesn't get example.com's selector.
    let other = cosmetic_with(&e, "https://other.example/");
    assert!(!other.hide.iter().any(|s| s == ".ad-box"));
    // A scriptlet rule with no resources loaded doesn't break the answer.
    assert!(r.ready);
}

#[test]
fn procedural_and_action_filters_come_back_as_json() {
    let e = cosmetic_engine();
    let r = cosmetic_with(&e, "https://proc.example/");
    assert_eq!(r.procedural.len(), 1);
    let v: serde_json::Value = serde_json::from_str(&r.procedural[0]).expect("json");
    assert_eq!(v["selector"][0]["type"], "css-selector");
    assert_eq!(v["selector"][1]["type"], "has-text");
    let rm = cosmetic_with(&e, "https://rm.example/");
    let v: serde_json::Value = serde_json::from_str(&rm.procedural[0]).expect("json");
    assert_eq!(v["action"]["type"], "remove");
}

#[test]
fn generic_selectors_come_from_class_and_id_names_minus_exceptions() {
    let e = cosmetic_engine();
    let got = hidden_selectors_with(&e, &[], &["sidebar-ad".to_string()], &[]);
    assert!(got.iter().any(|s| s == "#sidebar-ad"), "got {got:?}");
    let none = hidden_selectors_with(&e, &[], &["nothing-here".to_string()], &[]);
    assert!(none.is_empty());
    let excepted = hidden_selectors_with(
        &e,
        &[],
        &["sidebar-ad".to_string()],
        &["#sidebar-ad".to_string()],
    );
    assert!(excepted.is_empty(), "got {excepted:?}");
}

#[test]
fn generichide_and_unhide_exceptions_are_reported() {
    let e = cosmetic_engine();
    assert!(cosmetic_with(&e, "https://nogeneric.example/x").generichide);
    assert!(!cosmetic_with(&e, "https://example.com/x").generichide);
    let shown = cosmetic_with(&e, "https://shown.example/");
    assert!(shown.exceptions.iter().any(|s| s == ".ad-box"));
    assert!(!shown.hide.iter().any(|s| s == ".ad-box"));
}

#[test]
fn an_engine_file_without_cosmetic_rules_is_refused() {
    // Version 1 files held network rules only; they are compiled again, never loaded.
    let mut bytes = encode(&cosmetic_engine());
    bytes[MAGIC.len() - 1] = b'1';
    assert_eq!(decode(&bytes).err().map(|e| e.code), Some("FILTERS_FORMAT"));
}

#[test]
fn cosmetic_answers_survive_the_engine_file() {
    let back = decode(&encode(&cosmetic_engine())).expect("decodes");
    assert!(cosmetic_with(&back, "https://example.com/")
        .hide
        .iter()
        .any(|s| s == ".ad-box"));
}

fn b64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in bytes.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                out.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn js(name: &str, body: &str) -> Resource {
    Resource {
        name: name.to_string(),
        aliases: vec![],
        kind: adblock::resources::ResourceType::Mime(adblock::resources::MimeType::ApplicationJavascript),
        content: b64(body.as_bytes()),
        dependencies: vec![],
        permission: PermissionMask::default(),
    }
}

#[test]
fn a_trusted_scriptlet_runs_only_from_a_trusted_list() {
    let text = "example.com##+js(trusted-thing)\n";
    let mut privileged = js("trusted-thing.js", "window.__t = 1;");
    privileged.permission = TRUSTED;
    let lists = [("ubo-filters", text, "standard")];

    let mut yours = compile_texts_trusted(&lists, &[]);
    yours.use_resources([privileged.clone()]);
    assert!(cosmetic_with(&yours, "https://example.com/").script.is_empty());

    let mut ours = compile_texts_trusted(&lists, &["ubo-filters"]);
    ours.use_resources([privileged]);
    assert!(cosmetic_with(&ours, "https://example.com/").script.contains("__t"));
}

#[test]
fn a_catalog_list_is_never_trusted_even_when_marked() {
    let spec = |id: &str, trusted: bool| ListSpec {
        id: id.into(),
        path: String::new(),
        format: "standard".into(),
        trusted,
    };
    let specs = [
        spec("ubo-filters", true),
        spec("ubo:ublock-experimental", true),
        spec("ubo:urlhaus-1", false),
        spec("custom-1234abcd", false),
    ];
    assert_eq!(trusted_ids(&specs), vec!["ubo-filters"]);

    // And the scriptlet itself: a catalog list that claimed trust still doesn't get the privileged one.
    let text = "example.com##+js(trusted-thing)\n";
    let mut privileged = js("trusted-thing.js", "window.__t = 1;");
    privileged.permission = TRUSTED;
    let ids = trusted_ids(&specs[1..2]);
    let mut e = compile_texts_trusted(&[("ubo:ublock-experimental", text, "standard")], &ids);
    e.use_resources([privileged]);
    assert!(cosmetic_with(&e, "https://example.com/").script.is_empty());
}

#[test]
fn an_unprivileged_scriptlet_runs_from_any_list() {
    let mut e = compile_texts(&[("mine", "example.com##+js(plain)\n", "standard")]);
    e.use_resources([js("plain.js", "window.__p = 1;")]);
    assert!(cosmetic_with(&e, "https://example.com/").script.contains("__p"));
    // Not loaded: no script, and no failure.
    let none = compile_texts(&[("mine", "example.com##+js(plain)\n", "standard")]);
    assert!(cosmetic_with(&none, "https://example.com/").script.is_empty());
}

/// A uBO `.js` redirect file as scripts/build-filter-resources.js writes it: a mime type adblock-rust doesn't know.
fn redirect_js(name: &str, body: &str) -> Resource {
    Resource {
        kind: adblock::resources::ResourceType::Mime("application/x-maglev-redirect-javascript".into()),
        ..js(name, body)
    }
}

#[test]
fn a_redirect_file_answers_redirects_as_javascript_but_never_runs_as_a_scriptlet() {
    let text = "||r.example/x.js$script,redirect=noop.js\nexample.com##+js(noop.js)\nexample.com##+js(noop)\n";
    let mut e = compile_texts_trusted(&[("ubo-filters", text, "standard")], &["ubo-filters"]);
    e.use_resources([redirect_js("noop.js", "window.__noop = 1;")]);
    let got = redirect_with(&e, "https://r.example/x.js", "https://news.example/", "script", "GET").expect("a redirect");
    assert!(got.starts_with("data:application/javascript;base64,"), "{got}");
    assert!(cosmetic_with(&e, "https://example.com/").script.is_empty(), "a redirect file is not a scriptlet");
}

#[test]
fn redirect_rules_answer_with_the_resource_as_a_data_url() {
    let mut e = compile_texts(&[("l", "||r.example/x.js$script,redirect=noop.js\n", "standard")]);
    e.use_resources([js("noop.js", "(function(){})()")]);
    let got = redirect_with(&e, "https://r.example/x.js", "https://news.example/", "script", "GET");
    assert!(got.expect("a redirect").starts_with("data:application/javascript;base64,"));
    // Still a plain block when no resource is loaded, and nothing for a request no rule matches.
    let bare = compile_texts(&[("l", "||r.example/x.js$script,redirect=noop.js\n", "standard")]);
    assert_eq!(redirect_with(&bare, "https://r.example/x.js", "https://news.example/", "script", "GET"), None);
    assert!(blocks(&bare, "https://r.example/x.js", "https://news.example/", "script"));
    assert_eq!(redirect_with(&e, "https://r.example/other.js", "https://news.example/", "script", "GET"), None);
}

#[test]
fn removeparam_rewrites_a_navigation() {
    let e = compile_texts(&[("l", "||p.example^$removeparam=utm_source\n", "standard")]);
    assert_eq!(
        rewrite_with(&e, "https://p.example/page?utm_source=x&a=2", "https://p.example/page?utm_source=x&a=2"),
        Some("https://p.example/page?a=2".to_string())
    );
    assert_eq!(rewrite_with(&e, "https://p.example/page?a=2", "https://p.example/page?a=2"), None);
    assert_eq!(rewrite_with(&e, "https://other.example/?utm_source=x", "https://other.example/?utm_source=x"), None);
}

/// The shapes a phone sends for an ad-test page's script probes: a cache-buster query, no Referer (the source is the
/// page's own address), and a type that may be guessed as `script`, `other` or `image`. Every one must reach the same
/// answer through the real check path; a host rule can't depend on how the request type was guessed.
#[test]
fn network_rules_block_third_party_scripts_in_every_phone_request_shape() {
    let e = compile_texts(&[(
        "easylist",
        "||pagead2.googlesyndication.com^$third-party\n||amazon-adsystem.com^$third-party\n||outbrain.com^$third-party\n/pagead.js\n",
        "standard",
    )]);
    let page = "https://adblockertest.pages.dev/";
    for url in [
        "https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js?sabt=1780000000000-ab12cd",
        "https://c.amazon-adsystem.com/aax2/apstag.js?sabt=1780000000000-ab12cd",
        "https://widgets.outbrain.com/outbrain.js?sabt=1780000000000-ab12cd",
    ] {
        for kind in ["script", "other", "image", "xhr"] {
            assert!(blocks(&e, url, page, kind), "{url} as {kind}");
        }
    }
    // A site's own file of the same name is not a third-party ad host: a host rule leaves it alone.
    assert!(!blocks(&e, "https://adblockertest.pages.dev/assets/bait/ads.js", page, "script"));
}

/// A news site's video player loads Google's ad SDK, which runs in its own frame; the player waits for that SDK to
/// answer (an ad, or "no ad" when the ad request is blocked) before it plays the video. EasyList blocks the SDK's host
/// and allows the script for named sites and the frame for everyone, but the frame only as `$subdocument`. Taken for
/// `other` (WebView rarely passes Sec-Fetch-Dest, so it must be told by its navigation headers), the frame fails, the
/// SDK never answers and the video spins forever. These are the requests such a player makes, as the phone judges them.
#[test]
fn an_ad_sdk_frame_allowed_as_a_subdocument_loads_and_the_video_plays() {
    let e = compile_texts(&[(
        "easylist",
        "||imasdk.googleapis.com^\n\
         ||g.doubleclick.net^\n\
         ||2mdn.net^$~media,third-party\n\
         @@||imasdk.googleapis.com/js/sdkloader/ima3.js$domain=news.example\n\
         @@||imasdk.googleapis.com/js/core/bridge*.html$subdocument,domain=~blocked.example\n",
        "standard",
    )]);
    let page = "https://www.news.example/news/videos/c0000000000o";
    // The SDK script and its frame load; the frame only when it is judged as a frame.
    assert!(!blocks(&e, "https://imasdk.googleapis.com/js/sdkloader/ima3.js", page, "script"));
    let frame = "https://imasdk.googleapis.com/js/core/bridge3.801.1_en.html";
    assert!(!blocks(&e, frame, page, "subdocument"));
    assert!(blocks(&e, frame, page, "other"), "as `other` the frame is refused: the bug this guards");
    // The ad request and the ad's own script stay blocked, so no ad plays.
    let vast = "https://pubads.g.doubleclick.net/gampad/ads?sz=640x360&iu=%2F1234%2Fnews%2Fvideo&env=vp&gdfp_req=1&output=xml_vmap1";
    assert!(blocks(&e, vast, page, "other"));
    assert!(blocks(&e, "https://s0.2mdn.net/instream/video/client.js", page, "script"));
    // The video itself: its media selection, manifest and segments.
    for (url, kind) in [
        ("https://open.live.news-cdn.example/mediaselector/6/select/version/3.0/mediaset/mobile-phone-main/cvid/urn:pid:p0000000/format/json/cors/1", "other"),
        ("https://vod-dash-ww-live.akamaized.net/usp/auth/vod/piff_abr_full_hd/p0000000/vf_p0000000.ism/mobile_wifi_main_hd_abr_v2_dash_master.mpd", "other"),
        ("https://vod-dash-ww.live.cf.news-cdn.example/usp/auth/vod/piff_abr_full_hd/p0000000/vf_p0000000.ism/dash/vf_p0000000-video=5070000-1.m4s", "media"),
    ] {
        assert!(!blocks(&e, url, page, kind), "{url}");
    }
}

/// Blocked the way the phone checks a request whose type it can only guess (`RequestType.candidates`): a playlist or
/// segment is `media` or `xmlhttprequest`, an unknown request `other` or `xmlhttprequest`. Some candidate must block
/// and none may have an exception that overrides it; a candidate no rule matches says nothing.
fn blocks_as_all(e: &Engine, url: &str, source: &str, kinds: &[&str]) -> bool {
    let answers: Vec<i32> = kinds.iter().map(|k| check_with(e, url, source, k, "GET")).collect();
    answers.contains(&BLOCK) && !answers.contains(&EXCEPTED)
}

/// A free streaming site plays its video in a jwplayer / video.js frame embedded from another host. A domain list
/// (HaGeZi-style, untyped) carries the video CDN, and uBO's unbreak list fixes that with typed exceptions, one for any
/// site and one only inside the embed host. Checked as `other` against the top page, every exception misses and the
/// player says "HTML5 video file not found"; checked as the player's types against the frame that asks, it plays. Ads
/// in the same player stay blocked.
#[test]
fn a_player_in_an_embedded_frame_loads_its_video_and_its_ads_stay_blocked() {
    let e = compile_texts(&[
        (
            "hagezi-pro",
            "||vidcache.example^\n||hls-edge.example^\n||doubleclick.net^\n||jwpltx.com^\n||streamplay.to^\n||wewon.to^\n",
            "standard",
        ),
        (
            "easylist",
            "||adserve.example^$third-party\n/vast/*$xmlhttprequest\n/preroll/*$media\n||cdn.embedplayer.example^$third-party\n",
            "standard",
        ),
        (
            "ubo-unbreak",
            // The first four are uBO unbreak's own lines (its `wewon.to` fix names `soap2day.*`, a form this engine
            // doesn't match against soap2day.rs, so it names that one site here); the rest are written the same way.
            "@@||streamplay.to^*/manifest.mpd$xhr\n\
             @@||streamplay.to^*.mp4$xhr\n\
             @@||streamplay.to^*.m4s$xhr\n\
             @@||wewon.to^$xhr,media,domain=soap2day.rs\n\
             @@||vidcache.example^$media,xmlhttprequest\n\
             @@||hls-edge.example^$xmlhttprequest,domain=embedplayer.example\n",
            "standard",
        ),
    ]);
    let top = "https://watch.streamsite.example/movie/1234";
    let frame = "https://embedplayer.example/";
    const PLAYER: &[&str] = &["media", "xmlhttprequest"];
    const UNKNOWN: &[&str] = &["other", "xmlhttprequest"];

    // Cause 1: the type. An HLS playlist and segment, and a byte-range read of an extensionless video.
    let master = "https://vidcache.example/hls/abc123/master.m3u8?e=1780000000&s=sig";
    let segment = "https://vidcache.example/hls/abc123/seg-1-v1-a1.ts";
    let progressive = "https://vidcache.example/video?id=123";
    for url in [master, segment, progressive] {
        assert!(blocks(&e, url, top, "other"), "{url} as `other` is refused: the bug this guards");
        assert!(!blocks_as_all(&e, url, top, PLAYER), "{url} loads as a player's request");
    }
    // A DASH player's manifest and segments, fixed for XHR only: a segment taken for `media` alone was refused.
    for url in ["https://s1.streamplay.to/v/abc/manifest.mpd", "https://s1.streamplay.to/v/abc/seg-video-1.m4s"] {
        assert!(blocks(&e, url, top, "other") && blocks(&e, url, top, "media"), "{url}: the bug this guards");
        assert!(!blocks_as_all(&e, url, top, PLAYER), "{url} loads as a player's request");
    }
    let wewon = "https://c1.wewon.to/hls/abc/index-v1-a1.m3u8";
    assert!(blocks(&e, wewon, "https://soap2day.rs/", "other"));
    assert!(!blocks_as_all(&e, wewon, "https://soap2day.rs/", PLAYER));

    // Cause 2: the source. The embed's own CDN is first-party to the embed and has a fix for that embed only.
    let embed_seg = "https://cdn.embedplayer.example/v/abc/seg-3.ts";
    assert!(blocks_as_all(&e, embed_seg, top, PLAYER), "judged against the top page it is third-party: the bug");
    assert!(!blocks_as_all(&e, embed_seg, frame, PLAYER), "judged against the frame it is the embed's own");
    let edge = "https://hls-edge.example/playlist/abc/index.m3u8";
    assert!(blocks_as_all(&e, edge, top, PLAYER), "the embed host's fix misses against the top page: the bug");
    assert!(!blocks_as_all(&e, edge, frame, PLAYER), "the embed host's fix applies in its frame");

    // Ads keep being blocked, whatever the guess and whatever the source.
    for source in [top, frame] {
        let vast = "https://pubads.g.doubleclick.net/gampad/ads?iu=%2F1%2Fvideo&output=vast";
        assert!(blocks_as_all(&e, vast, source, UNKNOWN));
        assert!(blocks_as_all(&e, vast, source, PLAYER));
        assert!(blocks_as_all(&e, "https://adserve.example/vast/tag.xml?cb=1", source, UNKNOWN));
        assert!(blocks_as_all(&e, "https://adserve.example/creative/30s.mp4", source, PLAYER));
        assert!(blocks_as_all(&e, "https://ssl.p.jwpltx.com/v1/jwplayer6/ping.gif?e=s", source, UNKNOWN));
        // A typed generic rule still blocks when the type is known for sure.
        assert!(blocks(&e, "https://cdn.othersite.example/preroll/ad.mp4", source, "media"));
        // The same file asked for with no telling headers is guessed as media or XHR: the media rule still blocks it.
        assert!(blocks_as_all(&e, "https://cdn.othersite.example/preroll/ad.mp4", source, PLAYER));
    }
    // The ad-test pages' generic third-party host rules don't depend on the guess either.
    assert!(blocks_as_all(&e, "https://adserve.example/pagead.js", "https://adblockertest.pages.dev/", UNKNOWN));
}

/// uBO's URL tracking list writes its generic rules as `$to=~a|~b,removeparam=name`; a navigation to any other site
/// loses the parameter.
#[test]
fn removeparam_generic_rules_with_to_exclusions_strip_tracking_parameters() {
    let e = compile_texts(&[(
        "ubo:adguard-spyware-url",
        "$to=~skip.example|~other.example,removeparam=utm_source\n$removeparam=fbclid\n",
        "standard",
    )]);
    let url = "https://www.news.example/a?utm_source=x&fbclid=y&keep=1";
    assert_eq!(rewrite_with(&e, url, url), Some("https://www.news.example/a?keep=1".to_string()));
    let skipped = "https://skip.example/a?utm_source=x&keep=1";
    assert_eq!(rewrite_with(&e, skipped, skipped), None);
    // An address typed into the address bar is judged the same way: the view cleans it before it loads.
    let typed = "https://example.com/?utm_source=x&fbclid=y&keep=1";
    assert_eq!(rewrite_with(&e, typed, typed), Some("https://example.com/?keep=1".to_string()));
    let http = "http://example.com/?fbclid=y";
    assert_eq!(rewrite_with(&e, http, http), Some("http://example.com/".to_string()));
}

/// A list whose lines the engine can't all read still compiles and counts them: uBO's URL tracking list has 6.7%
/// (`$removeparam` with no value, regex values). The Kotlin check lets a catalog list's first download have up to a
/// quarter, so what matters is that these lines are counted as unreadable and the rest still work.
#[test]
fn unreadable_lines_are_counted_and_the_rest_of_the_list_works() {
    let text = "||a.example^$removeparam=utm_source\n||b.example^$xhr,removeparam\n||c.example^$doc,removeparam=/web_only=/\n||d.example^$removeparam=gclid\n";
    let i = inspect_texts(text, "standard", None);
    assert!(i.rules >= 2, "{i:?}");
    assert!(i.bad_lines >= 1, "{i:?}");
    let e = compile_texts(&[("l", text, "standard")]);
    assert_eq!(
        rewrite_with(&e, "https://d.example/?gclid=1&a=2", "https://d.example/?gclid=1&a=2"),
        Some("https://d.example/?a=2".to_string())
    );
}

/// `:style()` rules (a consent wall that locks scrolling, an overlay hidden with a style) reach the page's procedural
/// runner as actions, with the selector and the style text.
#[test]
fn style_rules_come_through_as_procedural_actions() {
    let e = compile_texts(&[("l", "news.example##body:style(overflow: visible !important;)\nnews.example##.popup-modal:style(display: none !important;)\nnews.example##div[class^=\"OpenAppCTA_\"]\n", "standard")]);
    let c = cosmetic_with(&e, "https://www.news.example/");
    assert!(c.procedural.iter().any(|p| p.contains("\"style\"") && p.contains("overflow: visible !important;")), "{:?}", c.procedural);
    assert!(c.procedural.iter().any(|p| p.contains(".popup-modal")), "{:?}", c.procedural);
    assert!(c.hide.iter().any(|h| h.starts_with("div[class^=")), "{:?}", c.hide);
}

#[test]
fn websocket_rules_block_websocket_requests() {
    let e = compile_texts(&[("l", "||ads.example^$websocket\n", "standard")]);
    assert!(blocks(&e, "wss://ads.example/feed", "https://news.example/", "websocket"));
    assert!(!blocks(&e, "https://ads.example/x.js", "https://news.example/", "script"));
}

#[test]
fn resources_json_loads_and_is_used_by_new_engines() {
    let dir = std::env::temp_dir().join(format!("maglev-res-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("res.json");
    // adblock-rust's own shape; the content is base64 of `window.__r = 1;`.
    fs::write(
        &path,
        r#"[{"name":"loaded.js","aliases":[],"kind":{"mime":"application/javascript"},"content":"d2luZG93Ll9fciA9IDE7"}]"#,
    )
    .unwrap();
    assert_eq!(load_resources(&path.to_string_lossy()).unwrap(), 1);
    let e = compile_texts(&[("l", "example.com##+js(loaded)\n", "standard")]);
    assert!(cosmetic_with(&e, "https://example.com/").script.contains("__r"));
    // Another file: refused, and the loaded ones stay.
    fs::write(dir.join("bad.json"), "not json").unwrap();
    assert!(load_resources(&dir.join("bad.json").to_string_lossy()).is_err());
    assert!(cosmetic_with(&compile_texts(&[("l", "example.com##+js(loaded)\n", "standard")]), "https://example.com/").script.contains("__r"));
    *RESOURCES.lock() = None;
    let _ = fs::remove_dir_all(&dir);
}

/// A resource shaped as scripts/build-filter-resources.js writes uBO's scriptlets: the function's source in a
/// `template`, which adblock-rust calls by name with the rule's arguments.
fn ubo_scriptlet(name: &str, aliases: &[&str], body: &str, deps: &[&str]) -> Resource {
    Resource {
        name: name.to_string(),
        aliases: aliases.iter().map(|a| a.to_string()).collect(),
        kind: adblock::resources::ResourceType::Template,
        content: b64(body.as_bytes()),
        dependencies: deps.iter().map(|d| d.to_string()).collect(),
        permission: PermissionMask::default(),
    }
}

/// A uBO helper (`name.fn`): put in once before the calls that list it, never callable from a rule.
fn ubo_helper(name: &str, body: &str) -> Resource {
    Resource {
        kind: adblock::resources::ResourceType::Mime(adblock::resources::MimeType::FnJavascript),
        ..ubo_scriptlet(name, &[], body, &[])
    }
}

fn ubo_like() -> Vec<Resource> {
    let mut trusted = ubo_scriptlet(
        "trusted-set-constant.js",
        &["trusted-set.js"],
        "function trustedSetConstant(chain = '', value = '') { safeSelf(); window.__tsc = [chain, value]; }",
        &["safe-self.fn"],
    );
    trusted.permission = TRUSTED;
    vec![
        ubo_helper("safe-self.fn", "function safeSelf() { return safeSelf.safe || (safeSelf.safe = {}); }"),
        ubo_scriptlet(
            "set-constant.js",
            &["set.js"],
            "function setConstant(chain = '', value = '') { safeSelf(); window.__sc = [chain, value]; }",
            &["safe-self.fn"],
        ),
        ubo_scriptlet(
            "abort-on-property-read.js",
            &["aopr.js"],
            "function abortOnPropertyRead(chain = '') { window.__aopr = chain; }",
            &[],
        ),
        trusted,
    ]
}

#[test]
fn a_ubo_scriptlet_is_called_with_its_arguments_after_its_helpers() {
    let text = "example.com##+js(set-constant, foo, true)\nalias.example##+js(set, bar.baz, false)\nquote.example##+js(set-constant, x, a\"b)\n";
    let mut e = compile_texts(&[("easylist", text, "standard")]);
    e.use_resources(ubo_like());

    let s = cosmetic_with(&e, "https://example.com/").script;
    assert!(s.contains(r#"setConstant("foo", "true")"#), "{s}");
    assert!(s.contains("function setConstant(") && s.contains("function safeSelf("), "{s}");
    // The helper is declared before the call, and both sit inside one function with `scriptletGlobals` declared.
    assert!(s.find("function safeSelf(").unwrap() < s.find(r#"setConstant("foo""#).unwrap());
    assert!(s.starts_with(SCRIPTLET_NOTICE), "the GPL notice comes first: {s}");
    assert!(s[SCRIPTLET_NOTICE.len()..].starts_with("(function(){\n'use strict';\nconst scriptletGlobals = {};\n"), "{s}");
    assert!(s.trim_end().ends_with("})();"), "{s}");
    assert!(s.contains("try {"), "each call in its own try: {s}");

    // An alias reaches the same scriptlet.
    let a = cosmetic_with(&e, "https://alias.example/").script;
    assert!(a.contains(r#"setConstant("bar.baz", "false")"#), "{a}");

    // Arguments are JSON strings: a quote in a rule can't end the string and add code.
    let q = cosmetic_with(&e, "https://quote.example/").script;
    assert!(q.contains(r#"setConstant("x", "a\"b")"#), "{q}");

    // No rule for the address: no script at all, not an empty wrapper.
    assert!(cosmetic_with(&e, "https://other.example/").script.is_empty());
}

#[test]
fn a_trusted_ubo_scriptlet_from_an_untrusted_list_is_refused() {
    let text = "example.com##+js(trusted-set-constant, foo, 1)\nexample.com##+js(trusted-set, bar, 2)\nexample.com##+js(set-constant, ok, 1)\n";

    let mut yours = compile_texts_trusted(&[("my-list", text, "standard")], &[]);
    yours.use_resources(ubo_like());
    let s = cosmetic_with(&yours, "https://example.com/").script;
    assert!(!s.contains("trustedSetConstant"), "{s}");
    assert!(s.contains(r#"setConstant("ok", "1")"#), "the untrusted scriptlet still runs: {s}");

    let mut ours = compile_texts_trusted(&[("ubo-filters", text, "standard")], &["ubo-filters"]);
    ours.use_resources(ubo_like());
    let t = cosmetic_with(&ours, "https://example.com/").script;
    assert!(t.contains(r#"trustedSetConstant("foo", "1")"#), "{t}");
    assert!(t.contains(r#"trustedSetConstant("bar", "2")"#), "{t}");
}

#[test]
fn an_unknown_scriptlet_is_left_out_and_the_others_still_run() {
    let text = "example.com##+js(no-such-scriptlet, x)\nexample.com##+js(aopr, adsbygoogle)\nexample.com##+js(safe-self.fn)\n";
    let mut e = compile_texts(&[("easylist", text, "standard")]);
    e.use_resources(ubo_like());
    let s = cosmetic_with(&e, "https://example.com/").script;
    assert!(s.contains(r#"abortOnPropertyRead("adsbygoogle")"#), "{s}");
    assert!(!s.contains("no-such-scriptlet"), "{s}");
    // A helper can't be called from a rule.
    assert!(!s.contains("safeSelf("), "{s}");
}

#[test]
fn a_scriptlet_never_answers_a_redirect() {
    let mut e = compile_texts(&[("l", "||r.example/x.js$script,redirect=set-constant.js\n", "standard")]);
    e.use_resources(ubo_like());
    assert_eq!(redirect_with(&e, "https://r.example/x.js", "https://news.example/", "script", "GET"), None);
    assert!(blocks(&e, "https://r.example/x.js", "https://news.example/", "script"));
}

/// The resources the APK carries (`node scripts/build-filter-resources.js <file>`): every one loads, and uBO's real
/// scriptlets come out as calls. CI sets `MAGLEV_FILTER_RESOURCES` to the built file and the test fails there without
/// it; on a machine without CI set and without the file it passes.
#[test]
fn bundled_resources_load_and_run_ubo_scriptlets() {
    let Ok(path) = std::env::var("MAGLEV_FILTER_RESOURCES") else {
        assert!(std::env::var_os("CI").is_none(), "CI must set MAGLEV_FILTER_RESOURCES to the built resources");
        return;
    };
    let list: Vec<Resource> =
        serde_json::from_slice(&fs::read(&path).expect("the built resources")).expect("adblock-rust's shape");
    let mut storage = adblock::resources::InMemoryResourceStorage::default();
    for r in list.iter().cloned() {
        let name = r.name.clone();
        storage.add_resource(r).unwrap_or_else(|e| panic!("{name} doesn't load: {e:?}"));
    }
    let text = "example.com##+js(set-constant, foo, true)\nexample.com##+js(aopr, adsbygoogle)\nexample.com##+js(json-prune, ads)\nexample.com##+js(trusted-set-constant, bar, 1)\n";
    let mut yours = compile_texts_trusted(&[("my-list", text, "standard")], &[]);
    yours.use_resources(list.iter().cloned());
    let s = cosmetic_with(&yours, "https://example.com/").script;
    println!("scriptlet script for 3 rules: {} bytes", s.len());
    assert!(s.contains(r#"setConstant("foo", "true")"#), "set-constant");
    assert!(s.contains(r#"abortOnPropertyRead("adsbygoogle")"#), "aopr");
    assert!(s.contains(r#"jsonPrune("ads")"#), "json-prune");
    assert!(s.contains("function safeSelf("), "its helper");
    assert!(!s.contains(r#"trustedSetConstant("bar""#), "a trusted scriptlet from an untrusted list");
    let mut ours = compile_texts_trusted(&[("ubo-filters", text, "standard")], &["ubo-filters"]);
    ours.use_resources(list.iter().cloned());
    assert!(cosmetic_with(&ours, "https://example.com/").script.contains(r#"trustedSetConstant("bar", "1")"#));

    // Privileged scriptlets off the reviewed allowlist are not in the build, so even uBO's own trusted lists inject
    // nothing for them: markup, response rewriting, attribute setting, the clipboard notice.
    for (rule, absent) in [
        ("+js(trusted-create-html, body, <img src=x onerror=alert(1)>)", "trustedCreateHTML"),
        ("+js(trusted-replace-xhr-response, /ads/, '', /api/)", "trustedReplaceXhrResponse"),
        ("+js(trusted-replace-fetch-response, /ads/, '', /api/)", "replaceFetchResponseFn"),
        ("+js(trusted-rpnt, script, /a/, b)", "replaceNodeText"),
        ("+js(trusted-json-edit, x)", "jsonEdit"),
        ("+js(trusted-prune-inbound-object, a, b)", "trustedPruneInboundObject"),
        ("+js(trusted-set-attr, iframe, srcdoc, <script>1</script>)", "trustedSetAttr"),
        ("+js(prevent-clipboard-write, x, domAlert, <b>hi</b>)", "preventClipboardWrite"),
    ] {
        let text = format!("dropped.example##{rule}\n");
        let mut e = compile_texts_trusted(&[("ubo-filters", &text, "standard")], &["ubo-filters"]);
        e.use_resources(list.iter().cloned());
        let s = cosmetic_with(&e, "https://dropped.example/").script;
        assert!(s.is_empty(), "{rule} injected {} bytes: {absent}", s.len());
    }

    // A redirect file is still a redirect body, and is not a scriptlet.
    let text = "||r.example/x.js$script,redirect=googlesyndication_adsbygoogle.js\nexample.com##+js(noop.js)\n";
    let mut e = compile_texts_trusted(&[("ubo-filters", text, "standard")], &["ubo-filters"]);
    e.use_resources(list);
    let got = redirect_with(&e, "https://r.example/x.js", "https://news.example/", "script", "GET").expect("a redirect");
    assert!(got.starts_with("data:application/javascript;base64,"), "{got}");
    assert!(cosmetic_with(&e, "https://example.com/").script.is_empty());
}

/// Maglev's own list, read from the file the APK carries: the One Tap prompt is blocked on other sites and nowhere else,
/// the regular sign-in button keeps working, and every line is one adblock-rust can read.
#[test]
fn maglev_fixes_block_the_one_tap_prompt_and_nothing_else() {
    let text = include_str!("../../fixtures/maglev-fixes.txt");
    let i = inspect_texts(text, "standard", None);
    assert_eq!(i.bad_lines, 0, "every line of maglev-fixes.txt must parse");
    let e = compile_texts(&[("maglev-fixes", text, "standard")]);
    let one_tap = "https://accounts.google.com/gsi/iframe/select?client_id=1.apps.googleusercontent.com&ux_mode=popup";
    assert!(blocks(&e, one_tap, "https://news.example/story", "subdocument"));
    // Google's own pages, the button's iframe and the script behind the button are untouched.
    assert!(!blocks(&e, one_tap, "https://accounts.google.com/", "subdocument"));
    assert!(!blocks(&e, "https://accounts.google.com/gsi/button?client_id=1", "https://news.example/story", "subdocument"));
    assert!(!blocks(&e, "https://accounts.google.com/gsi/client", "https://news.example/story", "script"));
    assert!(!blocks(&e, "https://accounts.google.com/o/oauth2/v2/auth?client_id=1", "https://news.example/story", "subdocument"));
}

#[test]
fn maglev_fixes_hide_the_app_and_sign_in_prompts_on_their_sites_only() {
    let text = include_str!("../../fixtures/maglev-fixes.txt");
    let e = compile_texts(&[("maglev-fixes", text, "standard")]);
    let all = |url: &str| {
        let c = cosmetic_with(&e, url);
        let mut v = c.hide;
        v.extend(c.procedural);
        v
    };
    let has = |v: &[String], needle: &str| v.iter().any(|s| s.contains(needle));
    let ie = all("https://indianexpress.com/section/india/");
    assert!(has(&ie, ".ie-read-in-app"), "{ie:?}");
    let ht = all("https://www.hindustantimes.com/india-news");
    for sel in ["#loginIntervention", "#GOTpopupEcho", ".openAppButtonEcho"] {
        assert!(has(&ht, sel), "{sel} missing: {ht:?}");
    }
    let n18 = all("https://www.news18.com/india/");
    assert!(has(&n18, ".nwspovrl"), "{n18:?}");
    assert!(has(&n18, "overflow: auto !important"), "{n18:?}");
    // The site rules reach no other site.
    let other = all("https://example.org/");
    for site_only in [".ie-read-in-app", "#loginIntervention", ".nwspovrl", "overflow: auto"] {
        assert!(!has(&other, site_only), "{site_only} leaked: {other:?}");
    }
    assert!(!has(&ie, ".nwspovrl") && !has(&ht, ".ie-read-in-app"));
}
