//! From an extracted media item to an engine job: stream manifests expanded into variants, the format picked with
//! yt-dlp's selector, the file named from the output template, and the extra files (subtitles, thumbnail, info JSON).

use crate::args::{Kind, Opts};
use crate::run::{Extra, JobSpec};
use dx_core::extract::select::{self, Pick};
use dx_core::extract::util::{sanitize_filename, split_codecs};
use dx_core::extract::{Format, Http, Media, Protocol};
use dx_core::MaglevEngine;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Headers for one file of `media`: its own, the media's, cookies for that URL, and the command line's.
pub fn headers_for(http: &Http, o: &Opts, media: &Media, f: &Format) -> BTreeMap<String, String> {
    let mut h = media.http_headers.clone();
    h.extend(f.http_headers.clone());
    if let Some(c) = http.cookie_header(&f.url) {
        h.insert("Cookie".into(), c);
    }
    if let Some(r) = &o.referer {
        h.insert("Referer".into(), r.clone());
    }
    // The extractor's user agent (a browser's, or `--user-agent`), unless the site wants its own: many media CDNs
    // (Bilibili's, for one) refuse a request with no user agent, which is what the engine sends otherwise.
    h.entry("User-Agent".into()).or_insert_with(|| o.user_agent.clone().unwrap_or_else(|| http.user_agent.clone()));
    for (k, v) in &o.headers {
        h.insert(k.clone(), v.clone());
    }
    h
}

/// Replaces each HLS/DASH manifest format with one format per variant the engine finds in it.
/// Returns true when every format was a DRM-protected manifest (all dropped): the media can't be downloaded.
pub fn expand_streams(engine: &Arc<MaglevEngine>, http: &Http, o: &Opts, media: &mut Media) -> bool {
    let mut out = Vec::with_capacity(media.formats.len());
    let mut drm = 0usize;
    for f in std::mem::take(&mut media.formats) {
        if f.protocol == Protocol::Https || f.variant_id.is_some() {
            out.push(f);
            continue;
        }
        // The same header mapping the download gets (`Extra` for a site's own headers), so a CDN that wants one
        // doesn't refuse the probe and leave the manifest unexpanded.
        let h = crate::run::engine_headers(&headers_for(http, o, media, &f)).unwrap_or_else(|| json!({}));
        let pq = f.playlist_query.as_deref().or(f.segment_query.as_deref());
        let probe = engine.probe_stream(&f.url, &json!({ "headers": h, "playlist_query": pq }).to_string(), 30_000);
        let probe = match probe {
            Ok(p) => p,
            // FairPlay/Widevine/PlayReady (`SAMPLE-AES`, an `skd://` key): nothing here dx can save.
            Err(e) if e.code == dx_core::error::ErrorCode::StreamProtected => {
                drm += 1;
                continue;
            }
            Err(_) => {
                out.push(f);
                continue;
            }
        };
        let p = serde_json::to_value(&probe).unwrap_or(Value::Null);
        if media.duration.is_none() {
            media.duration = p["duration_sec"].as_f64().filter(|d| *d > 0.0);
        }
        // The track in the format's language when the extractor named one, else the best; on a tie the first
        // listed (a playlist lists its default track first).
        let tracks = p["audio_tracks"].as_array().cloned().unwrap_or_default();
        let lang2 = |l: &str| l.chars().take(2).collect::<String>().to_ascii_lowercase();
        let in_lang: Vec<&Value> = match f.language.as_deref() {
            Some(l) => tracks.iter().filter(|t| t["lang"].as_str().is_some_and(|tl| lang2(tl) == lang2(l))).collect(),
            None => Vec::new(),
        };
        let pool: Vec<&Value> = if in_lang.is_empty() { tracks.iter().collect() } else { in_lang };
        let best_audio = pool
            .into_iter()
            .rev()
            .max_by_key(|t| t["bandwidth"].as_u64().unwrap_or(0))
            .and_then(|t| t["id"].as_str().map(str::to_string));
        let prefix = if f.protocol == Protocol::M3u8 { "hls" } else { "dash" };
        let kind = p["kind"].as_str().unwrap_or(prefix).to_string();
        let variants = p["variants"].as_array().cloned().unwrap_or_default();
        // A manifest the extractor already described as one audio stream (SoundCloud's HLS MP3/AAC/Opus) keeps its
        // id, extension and codec: the playlist alone doesn't say it is audio.
        if f.is_audio_only() && variants.len() <= 1 {
            let mut a = f.clone();
            a.variant_id = Some(variants.first().and_then(|v| v["id"].as_str()).unwrap_or("v0").to_string());
            a.filesize_approx = variants.first().and_then(|v| v["est_bytes"].as_u64());
            out.push(a);
            continue;
        }
        let separate = variants.iter().any(|v| v["audio"].as_str() == Some("separate"));
        let start = out.len();
        for v in &variants {
            let id = v["id"].as_str().unwrap_or("v0").to_string();
            let (vcodec, mut acodec) = v["codecs"].as_str().map(split_codecs).unwrap_or((None, None));
            let audio = v["audio"].as_str().unwrap_or("muxed");
            if audio == "separate" && best_audio.is_some() {
                acodec = None; // joined from its own track: has sound, codec unknown here
            } else if audio == "none" {
                acodec = Some("none".into());
            }
            let height = v["height"].as_u64().map(|n| n as u32);
            let tbr = v["bandwidth"].as_u64().map(|b| b as f64 / 1000.0);
            let label = match height {
                Some(h) => format!("{prefix}-{h}p"),
                None => format!("{prefix}-{}", tbr.map(|t| t as u64).unwrap_or(0)),
            };
            let mut format_id = label.clone();
            let mut n = 2;
            while out.iter().any(|x: &Format| x.format_id == format_id) {
                format_id = format!("{label}-{n}");
                n += 1;
            }
            out.push(Format {
                format_id,
                url: f.url.clone(),
                ext: if vcodec.as_deref() == Some("none") { "m4a".into() } else { "mp4".into() },
                protocol: f.protocol,
                vcodec,
                acodec,
                width: v["width"].as_u64().map(|n| n as u32),
                height,
                tbr,
                filesize_approx: v["est_bytes"].as_u64(),
                preference: f.preference,
                variant_id: Some(id),
                audio_id: if audio == "separate" { best_audio.clone() } else { None },
                http_headers: f.http_headers.clone(),
                segment_query: f.segment_query.clone(),
                key_query: f.key_query.clone(),
                playlist_query: f.playlist_query.clone(),
                language: f.language.clone(),
                format_note: Some(kind.clone()),
                ..Default::default()
            });
        }
        // The manifest's own audio tracks, as audio-only formats, so `ba` and `bv*+ba` find sound (not a second
        // video) and a join of a video variant with one of them is one stream job (`job_for`).
        if separate {
            let extra = audio_track_formats(&f, &tracks, prefix, &out[start..], best_audio.as_deref());
            out.extend(extra);
        }
    }
    let drm_only = drm > 0 && out.is_empty();
    media.formats = out;
    drm_only
}

/// The prefix of `variant_id` that marks an audio track of a manifest (not a variant the engine can save alone).
pub const AUDIO_TRACK: &str = "audio:";

/// The engine's id of the audio track `f` stands for, when it is one.
pub fn audio_track(f: &Format) -> Option<&str> {
    f.variant_id.as_deref()?.strip_prefix(AUDIO_TRACK)
}

/// One audio-only format per audio track the engine found in the manifest `f` (`tracks`: `{id, lang, name,
/// bandwidth}`); `made` are the formats already made from it, for unique ids. `best` is the track the variants were
/// given (the format's language, else the best): the others rank one below it, so `ba` keeps that language.
pub fn audio_track_formats(f: &Format, tracks: &[Value], prefix: &str, made: &[Format], best: Option<&str>) -> Vec<Format> {
    let mut out: Vec<Format> = Vec::new();
    for t in tracks {
        let Some(id) = t["id"].as_str() else { continue };
        let lang = t["lang"].as_str().map(str::to_string);
        let label = format!("{prefix}-audio-{}", lang.as_deref().unwrap_or(id));
        let mut format_id = label.clone();
        let mut n = 2;
        while made.iter().chain(out.iter()).any(|x| x.format_id == format_id) {
            format_id = format!("{label}-{n}");
            n += 1;
        }
        let tbr = t["bandwidth"].as_u64().map(|b| b as f64 / 1000.0);
        out.push(Format {
            format_id,
            url: f.url.clone(),
            ext: "m4a".into(),
            protocol: f.protocol,
            vcodec: Some("none".into()),
            acodec: None,
            tbr,
            abr: tbr,
            preference: if best.is_none_or(|b| b == id) { f.preference } else { Some(f.preference.unwrap_or(0) - 1) },
            variant_id: Some(format!("{AUDIO_TRACK}{id}")),
            audio_id: Some(id.to_string()),
            http_headers: f.http_headers.clone(),
            segment_query: f.segment_query.clone(),
            key_query: f.key_query.clone(),
            playlist_query: f.playlist_query.clone(),
            language: lang.or_else(|| f.language.clone()),
            format_note: t["name"].as_str().map(str::to_string).or_else(|| Some("audio track".into())),
            ..Default::default()
        });
    }
    out
}

/// The selector for this call: `-f`, else `--quality`, else `-x`, else yt-dlp's default.
pub fn format_spec(o: &Opts) -> String {
    if let Some(f) = &o.format {
        return f.clone();
    }
    if o.extract_audio {
        return "ba/b".into();
    }
    match o.quality.as_deref().map(|q| q.trim().trim_end_matches('p').to_ascii_lowercase()) {
        Some(q) if q == "worst" => "wv*+wa/w".into(),
        Some(q) if q.parse::<u32>().is_ok() => format!("bv*[height<={q}]+ba/b[height<={q}]/bv*+ba/b"),
        _ => select::DEFAULT.into(),
    }
}

/// The pick for `media`, as yt-dlp makes it: the best video and the best audio whatever their containers (a mixed
/// pair is joined into an MKV, in Rust).
pub fn choose(o: &Opts, media: &Media) -> Result<Pick, String> {
    let sort = sort_for(o)?;
    let pick = choose_sorted(o, media, sort.as_ref())?;
    Ok(fit_tracks(media, pick))
}

/// The `-S` order, when the call changes the default ranking (`-S`, `--format-sort-force`, `--prefer-free-formats`).
pub fn sort_for(o: &Opts) -> Result<Option<select::FormatSort>, String> {
    if o.format_sort.is_empty() && !o.format_sort_force && !o.prefer_free_formats {
        return Ok(None);
    }
    select::FormatSort::new(&o.format_sort, o.format_sort_force, o.prefer_free_formats).map(Some)
}

/// A pick that names a manifest's audio track turned into one the engine can save: a track alone goes with the
/// smallest video variant of the same manifest that takes a separate audio track (the engine saves a variant and its
/// sound together; `-x` then keeps only the sound), and a join with a video from another manifest gives way to the
/// video alone when it has sound of its own.
fn fit_tracks(media: &Media, pick: Pick) -> Pick {
    let fs = &media.formats;
    match pick {
        Pick::One(a) if audio_track(&fs[a]).is_some() => {
            let host = (0..fs.len())
                .filter(|&i| fs[i].url == fs[a].url && fs[i].variant_id.is_some() && audio_track(&fs[i]).is_none() && fs[i].audio_id.is_some())
                .min_by(|&x, &y| fs[x].tbr.unwrap_or(0.0).partial_cmp(&fs[y].tbr.unwrap_or(0.0)).unwrap_or(std::cmp::Ordering::Equal));
            match host {
                Some(v) => Pick::Merge { video: v, audio: a },
                None => Pick::One(a),
            }
        }
        Pick::Merge { video, audio } if audio_track(&fs[audio]).is_some() && !same_manifest(&fs[video], &fs[audio]) => {
            if fs[video].has_audio() || fs[video].audio_id.is_some() {
                Pick::One(video)
            } else {
                Pick::Merge { video, audio }
            }
        }
        p => p,
    }
}

/// Two variants of one HLS or DASH manifest, which one stream job saves together.
pub fn same_manifest(v: &Format, a: &Format) -> bool {
    v.protocol != Protocol::Https && v.protocol == a.protocol && v.url == a.url && v.variant_id.is_some() && a.variant_id.is_some()
}

fn choose_sorted(o: &Opts, media: &Media, sort: Option<&select::FormatSort>) -> Result<Pick, String> {
    let spec = format_spec(o);
    let pick = select::select_sorted(&media.formats, &spec, true, sort)?;
    // The default `bv*+ba` may pick a video that already carries sound (an HLS variant with its audio muxed in, as
    // on Twitch); joining a second audio track to it only doubles the sound, so that video is taken alone.
    if o.format.is_none() {
        if let Pick::Merge { video, .. } = pick {
            let v = &media.formats[video];
            if v.acodec.as_deref().is_some_and(|a| a != "none") && v.audio_id.is_none() {
                return Ok(Pick::One(video));
            }
        }
    }
    // `ba` falls back to any format with sound when a manifest lists no audio-only one; when the video is a variant
    // that brings its own audio track (an HLS audio group, a DASH audio set), that "audio" is only another video
    // variant of the same manifest: the video's own track is the sound, so the video is taken alone.
    if let Pick::Merge { video, audio } = pick {
        let (v, a) = (&media.formats[video], &media.formats[audio]);
        if v.audio_id.is_some() && !a.is_audio_only() && a.url == v.url && a.protocol == v.protocol {
            return Ok(Pick::One(video));
        }
    }
    // A plain file and a manifest variant can't be joined (the engine joins two files, or two variants of one
    // manifest): join the file with a plain audio file instead, or take one format.
    if let Pick::Merge { video, audio } = pick {
        let plain = |i: usize| media.formats[i].protocol == Protocol::Https;
        if plain(video) != plain(audio) {
            if plain(video) {
                let mut alts: Vec<usize> = (0..media.formats.len())
                    .filter(|&i| plain(i) && media.formats[i].is_audio_only() && media.formats[i].preference.unwrap_or(0) > -100)
                    .collect();
                alts.sort_by(|&x, &y| match sort {
                    Some(s) => s.compare(&media.formats[x], &media.formats[y]),
                    None => select::compare(&media.formats[x], &media.formats[y], true),
                });
                if let Some(&a) = alts.last() {
                    return Ok(Pick::Merge { video, audio: a });
                }
            }
            if media.formats[video].acodec.as_deref() != Some("none") {
                return Ok(Pick::One(video));
            }
            if let Ok(p @ Pick::One(_)) = select::select_sorted(&media.formats, "b", false, sort) {
                return Ok(p);
            }
        }
        // Two manifest variants from different manifests: the engine saves one manifest per job. The video alone
        // when it has sound, else the best single format.
        if !plain(video) && !plain(audio) && !same_manifest(&media.formats[video], &media.formats[audio]) && audio_track(&media.formats[audio]).is_none() {
            let v = &media.formats[video];
            if v.has_audio() || v.audio_id.is_some() {
                return Ok(Pick::One(video));
            }
            if let Ok(p @ Pick::One(_)) = select::select_sorted(&media.formats, "b", false, sort) {
                return Ok(p);
            }
        }
    }
    Ok(pick)
}

/// The media's JSON with the chosen format's fields merged in, as templates and `--print` see it.
pub fn info_for(media: &Media, pick: Option<&Pick>, ext: &str) -> Value {
    let mut v = serde_json::to_value(media).unwrap_or(json!({}));
    let m = v.as_object_mut().unwrap();
    m.remove("formats");
    if let Some(p) = pick {
        let fmts: Vec<&Format> = match p {
            Pick::One(i) => vec![&media.formats[*i]],
            Pick::Merge { video, audio } => vec![&media.formats[*video], &media.formats[*audio]],
        };
        let ids: Vec<&str> = fmts.iter().map(|f| f.format_id.as_str()).collect();
        m.insert("format_id".into(), json!(ids.join("+")));
        let main = fmts[0];
        for (k, val) in [
            ("width", json!(main.width)),
            ("height", json!(main.height)),
            ("fps", json!(main.fps)),
            ("vcodec", json!(main.vcodec)),
            ("acodec", json!(fmts.last().unwrap().acodec)),
            ("tbr", json!(fmts.iter().filter_map(|f| f.tbr).sum::<f64>())),
            ("format_note", json!(main.format_note)),
            ("dynamic_range", json!(main.dynamic_range)),
            ("url", json!(main.url)),
        ] {
            if !val.is_null() {
                m.insert(k.into(), val);
            }
        }
        if fmts.len() == 2 {
            m.insert("requested_formats".into(), json!(fmts));
        }
        let size: Option<u64> = fmts.iter().map(|f| f.size_hint(media.duration)).sum();
        if let Some(s) = size {
            m.insert("filesize_approx".into(), json!(s));
        }
    }
    m.insert("ext".into(), json!(ext));
    if media.duration.is_some() {
        let d = media.duration.unwrap_or(0.0) as u64;
        m.insert("duration_string".into(), json!(if d >= 3600 { format!("{}:{:02}:{:02}", d / 3600, d / 60 % 60, d % 60) } else { format!("{}:{:02}", d / 60, d % 60) }));
    }
    v
}

/// The extension of the file a pick produces.
pub fn pick_ext(o: &Opts, media: &Media, pick: &Pick) -> String {
    match pick {
        Pick::One(i) => {
            let f = &media.formats[*i];
            if f.protocol != Protocol::Https {
                // A stream saved by the engine and rewrapped into MP4; a sound-only one is an M4A.
                if f.is_audio_only() { "m4a".into() } else { "mp4".into() }
            } else {
                f.ext.clone()
            }
        }
        // A variant and an audio track of one manifest: one stream job, rewrapped into MP4 like any stream.
        Pick::Merge { video, audio } if same_manifest(&media.formats[*video], &media.formats[*audio]) => "mp4".into(),
        Pick::Merge { video, audio } => o
            .merge_format
            .clone()
            .unwrap_or_else(|| dx_core::extract::merge_ext(&media.formats[*video], &media.formats[*audio]).to_string()),
    }
}

/// A template rendered into a relative path the way the call wants names: `--restrict-filenames` for the fields,
/// then `--windows-filenames` for the whole path and `--trim-filenames` for the file name.
pub fn name_for(o: &Opts, tpl: &str, info: &Value) -> String {
    let mut s = dx_core::extract::template::render_with(tpl, info, o.restrict_filenames);
    if o.windows_filenames {
        s = dx_core::extract::util::windows_path(&s);
    }
    if let Some(n) = o.trim_filenames {
        let (dir, file) = match s.rsplit_once('/') {
            Some((d, f)) => (Some(d.to_string()), f.to_string()),
            None => (None, s.clone()),
        };
        let file = dx_core::extract::util::trim_filename(&file, n);
        s = match dir {
            Some(d) => format!("{d}/{file}"),
            None => file,
        };
    }
    s
}

/// Splits a rendered template into (folder, file name) under `base`.
pub fn place(base: &Path, rendered: &str) -> (PathBuf, String) {
    let p = Path::new(rendered);
    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| sanitize_filename(rendered));
    let folder = match p.parent().filter(|d| !d.as_os_str().is_empty()) {
        Some(d) if d.is_absolute() => d.to_path_buf(),
        Some(d) => base.join(d),
        None => base.to_path_buf(),
    };
    (folder, name)
}

fn lang_wanted(langs: &Option<String>, lang: &str) -> bool {
    let spec = langs.as_deref().unwrap_or("en.*,en");
    spec.split(',').map(str::trim).any(|p| {
        if p == "all" {
            true
        } else if let Some(neg) = p.strip_prefix('-') {
            !regex::Regex::new(&format!("^{neg}$")).map(|r| r.is_match(lang)).unwrap_or(false)
        } else {
            regex::Regex::new(&format!("^{p}$")).map(|r| r.is_match(lang)).unwrap_or(p == lang)
        }
    })
}

/// Writes the files asked for next to the download (`<folder>/<stem>.<lang>.vtt`, `.jpg`, `.info.json`,
/// `.description`). Returns their paths and any failures.
pub fn write_extras(rt: &tokio::runtime::Runtime, http: &Http, o: &Opts, media: &Media, info: &Value, folder: &Path, stem: &str) -> (Vec<String>, Vec<String>) {
    let mut written = Vec::new();
    let mut errors = Vec::new();
    let _ = std::fs::create_dir_all(folder);
    if o.write_info_json {
        let p = o.type_path("infojson").map(|p| folder.join(p)).unwrap_or_else(|| folder.to_path_buf());
        let _ = std::fs::create_dir_all(&p);
        let p = p.join(format!("{stem}.info.json"));
        let mut full = info.clone();
        full["formats"] = json!(media.formats);
        match std::fs::write(&p, serde_json::to_vec_pretty(&full).unwrap_or_default()) {
            Ok(()) => written.push(p.to_string_lossy().into_owned()),
            Err(e) => errors.push(format!("info json: {e}")),
        }
    }
    if o.write_description {
        if let Some(d) = &media.description {
            let p = o.type_path("description").map(|p| folder.join(p)).unwrap_or_else(|| folder.to_path_buf());
            let _ = std::fs::create_dir_all(&p);
            let p = p.join(format!("{stem}.description"));
            match std::fs::write(&p, d) {
                Ok(()) => written.push(p.to_string_lossy().into_owned()),
                Err(e) => errors.push(format!("description: {e}")),
            }
        }
    }
    // `-P TYPE:PATH`: that kind of file goes to its own folder (relative to the video's).
    let place = |kind: &str| -> PathBuf {
        let d = o.type_path(kind).map(|p| folder.join(p)).unwrap_or_else(|| folder.to_path_buf());
        let _ = std::fs::create_dir_all(&d);
        d
    };
    for kind in &o.write_links {
        let url = media.webpage_url.as_str();
        let (ext, body) = match kind.as_str() {
            // yt-dlp's templates: `.url` with CRLF line ends, a property list for `.webloc`, a freedesktop entry.
            "url" => ("url", format!("[InternetShortcut]\r\nURL={url}\r\n")),
            "webloc" => (
                "webloc",
                format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n\t<key>URL</key>\n\t<string>{}</string>\n</dict>\n</plist>\n",
                    url.replace('&', "&amp;").replace('<', "&lt;")
                ),
            ),
            _ => ("desktop", format!("[Desktop Entry]\nEncoding=UTF-8\nName={stem}\nType=Link\nURL={url}\nIcon=text-html\n")),
        };
        let p = place("link").join(format!("{stem}.{ext}"));
        match std::fs::write(&p, body) {
            Ok(()) => written.push(p.to_string_lossy().into_owned()),
            Err(e) => errors.push(format!("link: {e}")),
        }
    }
    // (url, path, headers, kind)
    let mut fetches: Vec<(String, PathBuf, BTreeMap<String, String>, &str)> = Vec::new();
    if o.write_subs || o.write_auto_subs {
        let want_fmt = o.sub_format.clone().unwrap_or_else(|| "vtt".into());
        let mut pools: Vec<&BTreeMap<String, Vec<dx_core::extract::Subtitle>>> = Vec::new();
        if o.write_subs {
            pools.push(&media.subtitles);
        }
        if o.write_auto_subs {
            pools.push(&media.automatic_captions);
        }
        let mut done_langs = std::collections::HashSet::new();
        for pool in pools {
            for (lang, list) in pool {
                if !lang_wanted(&o.sub_langs, lang) || !done_langs.insert(lang.clone()) {
                    continue;
                }
                let sub = want_fmt
                    .split('/')
                    .find_map(|w| list.iter().find(|s| s.ext == w || w == "best"))
                    .or_else(|| list.first());
                if let Some(s) = sub {
                    fetches.push((s.url.clone(), place("subtitle").join(format!("{stem}.{lang}.{}", s.ext)), media.http_headers.clone(), "subtitle"));
                }
            }
        }
    }
    if o.write_thumbnail {
        if let Some(t) = media.thumbnails.last().map(|t| t.url.clone()).or_else(|| media.thumbnail.clone()) {
            let ext = dx_core::extract::util::url_ext(&t).filter(|e| matches!(e.as_str(), "jpg" | "jpeg" | "png" | "webp")).unwrap_or_else(|| "jpg".into());
            fetches.push((t, place("thumbnail").join(format!("{stem}.{ext}")), media.http_headers.clone(), "thumbnail"));
        }
    }
    for (url, path, headers, kind) in fetches {
        if kind == "subtitle" {
            if let Some(s) = o.sleep_subtitles.filter(|s| *s > 0.0) {
                std::thread::sleep(std::time::Duration::from_secs_f64(s));
            }
        }
        // A `data:` link carries its content (an extractor's decrypted subtitles): written as is, nothing requested.
        let inline = dx_core::extract::util::data_url(&url);
        let r: Result<(), String> = rt.block_on(async {
            if let Some(b) = &inline {
                return std::fs::write(&path, b).map_err(|e| e.to_string());
            }
            let mut req = http.client().get(&url);
            for (k, v) in &headers {
                req = req.header(k.as_str(), v.as_str());
            }
            if let Some(c) = http.cookie_header(&url) {
                req = req.header("Cookie", c);
            }
            let resp = req.header("User-Agent", http.user_agent.as_str()).send().await.map_err(|e| e.to_string())?;
            if !resp.status().is_success() {
                // A maxres thumbnail that doesn't exist: try the standard one.
                return Err(format!("{} answered {}", url, resp.status()));
            }
            let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
            std::fs::write(&path, &bytes).map_err(|e| e.to_string())
        });
        let got = match r {
            Ok(()) => Some(path),
            Err(e) if url.contains("maxresdefault") => {
                let alt = url.replace("maxresdefault", "hqdefault");
                let ok = rt.block_on(async {
                    let b = http.client().get(&alt).send().await.ok()?.error_for_status().ok()?.bytes().await.ok()?;
                    std::fs::write(&path, &b).ok()
                });
                if ok.is_some() {
                    Some(path)
                } else {
                    errors.push(format!("thumbnail: {e}"));
                    None
                }
            }
            Err(e) => {
                errors.push(e);
                None
            }
        };
        let Some(path) = got else { continue };
        let converted = match (kind, &o.convert_subs, &o.convert_thumbnails) {
            ("subtitle", Some(to), _) => convert_sub(&path, to),
            ("thumbnail", _, Some(to)) => convert_thumbnail(&path, to),
            _ => Ok(path.clone()),
        };
        match converted {
            Ok(p) => written.push(p.to_string_lossy().into_owned()),
            Err(e) => {
                errors.push(e);
                written.push(path.to_string_lossy().into_owned());
            }
        }
    }
    (written, errors)
}

/// `--convert-subs`: the subtitle file at `path` written again as `to` (`srt`, `vtt`, `ass`, `lrc`) beside it, and
/// the original removed, as yt-dlp does. Reads WebVTT and SRT (what sites serve as `vtt`/`srt`).
pub fn convert_sub(path: &Path, to: &str) -> Result<PathBuf, String> {
    let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    if ext == to {
        return Ok(path.to_path_buf());
    }
    let cues = dx_core::subtitle_cues::read_file(path);
    if cues.is_empty() {
        return Err(format!("--convert-subs: {} has no cues dx can read (WebVTT or SRT; pick --sub-format vtt)", path.display()));
    }
    let body = dx_core::subtitle_cues::write_as(&cues, to).ok_or_else(|| format!("--convert-subs: can't write {to}"))?;
    let out = path.with_extension(to);
    std::fs::write(&out, body).map_err(|e| format!("{}: {e}", out.display()))?;
    let _ = std::fs::remove_file(path);
    Ok(out)
}

/// Image bytes re-encoded as `to` (`jpg`, `png`, `webp`; WebP is written lossless). Pure Rust (`image`).
pub fn convert_image(bytes: &[u8], to: &str) -> Result<Vec<u8>, String> {
    let img = image::load_from_memory(bytes).map_err(|e| format!("can't read the image: {e}"))?;
    let mut out = std::io::Cursor::new(Vec::new());
    match to {
        // JPEG has no alpha channel.
        "jpg" | "jpeg" => image::DynamicImage::ImageRgb8(img.to_rgb8()).write_to(&mut out, image::ImageFormat::Jpeg),
        "png" => img.write_to(&mut out, image::ImageFormat::Png),
        "webp" => image::DynamicImage::ImageRgba8(img.to_rgba8()).write_to(&mut out, image::ImageFormat::WebP),
        other => return Err(format!("can't write .{other} images")),
    }
    .map_err(|e| format!("can't write {to}: {e}"))?;
    Ok(out.into_inner())
}

/// `--convert-thumbnails`: the thumbnail at `path` re-encoded as `to` beside it, the original removed.
pub fn convert_thumbnail(path: &Path, to: &str) -> Result<PathBuf, String> {
    let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    let same = ext == to || (to == "jpg" && ext == "jpeg");
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    // A file named .jpg may hold WebP (YouTube serves some that way): the bytes decide.
    let already = match to {
        "jpg" => bytes.starts_with(&[0xFF, 0xD8, 0xFF]),
        "png" => bytes.starts_with(b"\x89PNG"),
        _ => bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP",
    };
    if same && already {
        return Ok(path.to_path_buf());
    }
    let out_bytes = convert_image(&bytes, to).map_err(|e| format!("--convert-thumbnails: {e}"))?;
    let out = path.with_extension(to);
    std::fs::write(&out, out_bytes).map_err(|e| format!("{}: {e}", out.display()))?;
    if out != path {
        let _ = std::fs::remove_file(path);
    }
    Ok(out)
}

/// The engine job for one picked media item, with the fields its result reports.
/// The size of a file from a one-byte ranged request (`Content-Range: bytes 0-0/<total>`). Some CDNs refuse HEAD and
/// whole-file GETs alike, so this is the one question every server that serves ranges answers.
async fn ranged_size(http: &Http, url: &str, headers: &BTreeMap<String, String>) -> Option<u64> {
    let mut req = http.client().get(url).header("Range", "bytes=0-0").header("Accept-Encoding", "identity");
    for (k, v) in headers {
        req = req.header(k.as_str(), v.as_str());
    }
    let resp = req.send().await.ok()?;
    let cr = resp.headers().get("content-range")?.to_str().ok()?.to_string();
    cr.rsplit('/').next()?.trim().parse().ok()
}

/// Fills in the sizes of the two files of a joined pick. The engine fetches a part of unknown size in one open
/// request, which some CDNs (Bilibili's) refuse; with the size it asks for bounded chunks, as for YouTube.
pub fn fill_part_sizes(rt: &tokio::runtime::Runtime, http: &Http, o: &Opts, media: &mut Media, pick: &Pick) {
    let Pick::Merge { video, audio } = *pick else { return };
    for i in [video, audio] {
        let f = &media.formats[i];
        if f.filesize.is_some() || f.protocol != Protocol::Https {
            continue;
        }
        let headers = headers_for(http, o, media, f);
        let size = rt.block_on(ranged_size(http, &f.url, &headers));
        media.formats[i].filesize = size;
    }
}

/// A fresh job for a site download whose link expired: the page read again and the formats `format_id` names
/// (`243+251`) picked again. None when the page or the formats are gone.
pub fn relink(o: &Opts, page: &str, format_id: &str, folder: PathBuf, name: String) -> Option<JobSpec> {
    let http = crate::http_for(o).ok()?;
    let rt = crate::runtime();
    let media = match rt.block_on(dx_core::extract::extract(&http, page)).ok()? {
        dx_core::extract::Extracted::Video(m) => m,
        _ => return None,
    };
    let pick = select::select(&media.formats, format_id, true).ok()?;
    Some(job_for(&http, o, &media, &pick, folder, name))
}

/// The engine's stream spec for a variant of `f`'s manifest, with the queries a signing site adds to its requests.
fn stream_json(f: &Format, variant: &str, audio_id: Option<String>) -> Value {
    let mut s = json!({"kind": if f.protocol == Protocol::Dash { "dash" } else { "hls" }, "variant_id": variant, "audio_id": audio_id});
    for (k, q) in [("segment_query", &f.segment_query), ("key_query", &f.key_query), ("playlist_query", &f.playlist_query)] {
        if let Some(q) = q {
            s[k] = json!(q);
        }
    }
    s
}

pub fn job_for(http: &Http, o: &Opts, media: &Media, pick: &Pick, folder: PathBuf, name: String) -> JobSpec {
    let (url, headers, stream, parts) = match pick {
        Pick::One(i) => {
            let f = &media.formats[*i];
            let stream = f.variant_id.as_ref().map(|v| stream_json(f, v, f.audio_id.clone()));
            (f.url.clone(), headers_for(http, o, media, f), stream, None)
        }
        Pick::Merge { video, audio } if same_manifest(&media.formats[*video], &media.formats[*audio]) => {
            // One stream job: the engine saves the variant with the audio track asked for and joins them.
            let (v, a) = (&media.formats[*video], &media.formats[*audio]);
            let audio_id = audio_track(a).map(str::to_string).or_else(|| a.audio_id.clone());
            let variant = v.variant_id.clone().unwrap_or_default();
            let stream = stream_json(v, &variant, audio_id);
            (v.url.clone(), headers_for(http, o, media, v), Some(stream), None)
        }
        Pick::Merge { video, audio } => {
            let (v, a) = (&media.formats[*video], &media.formats[*audio]);
            let parts = json!({
                "video": {"url": v.url, "size": v.filesize},
                "audio": {"url": a.url, "size": a.filesize},
            });
            (v.url.clone(), headers_for(http, o, media, v), None, Some(parts))
        }
    };
    let kind = if stream.is_some() { Kind::Stream } else { Kind::Site };
    JobSpec::Link { url, folder, name: Some(name), headers, stream, parts, mirrors: Vec::new(), checksum: o.checksum.clone(), kind }
}

/// Bytes of the best JPEG or PNG thumbnail (cover art wants one of those; YouTube's maxres may be missing).
fn fetch_cover(rt: &tokio::runtime::Runtime, http: &Http, media: &Media) -> Option<Vec<u8>> {
    let mut urls: Vec<String> = media
        .thumbnails
        .iter()
        .rev()
        .map(|t| t.url.clone())
        // WebP thumbnails last: they are converted to JPEG (cover art wants JPEG or PNG).
        .filter(|u| !matches!(dx_core::extract::util::url_ext(u).as_deref(), Some("webp")))
        .chain(media.thumbnails.iter().rev().map(|t| t.url.clone()).filter(|u| matches!(dx_core::extract::util::url_ext(u).as_deref(), Some("webp"))))
        .collect();
    urls.extend(media.thumbnail.clone());
    for url in urls.into_iter().take(4) {
        let got = rt.block_on(async {
            let mut req = http.client().get(&url);
            for (k, v) in &media.http_headers {
                req = req.header(k.as_str(), v.as_str());
            }
            let resp = req.header("User-Agent", http.user_agent.as_str()).send().await.ok()?.error_for_status().ok()?;
            resp.bytes().await.ok().map(|b| b.to_vec())
        });
        let Some(b) = got else { continue };
        if b.starts_with(&[0xFF, 0xD8, 0xFF]) || b.starts_with(b"\x89PNG") {
            return Some(b);
        }
        if let Ok(j) = convert_image(&b, "jpg") {
            return Some(j);
        }
    }
    None
}

/// What runs after the download (`post::run`): the audio taken out, tags, cover art. None when nothing does.
pub fn post_plan(rt: &tokio::runtime::Runtime, http: &Http, o: &Opts, media: &Media, info: &Value, folder: &Path, stem: &str) -> Option<Value> {
    let want_chapters = o.embed_chapters.unwrap_or(o.embed_metadata) || o.sponsorblock_mark.is_some();
    let sponsor = media.extractor == "youtube" && (o.sponsorblock_mark.is_some() || o.sponsorblock_remove.is_some());
    let removing = !o.remove_chapters.is_empty() && !media.chapters.is_empty();
    let splitting = o.split_chapters && !media.chapters.is_empty();
    if !(o.extract_audio
        || o.embed_metadata
        || o.embed_thumbnail
        || o.embed_subs
        || want_chapters
        || sponsor
        || o.remux_video.is_some()
        || removing
        || splitting
        || o.embed_info_json)
    {
        return None;
    }
    let mut plan = json!({"keep": o.keep_video, "duration": media.duration});
    if removing {
        // yt-dlp's `--remove-chapters REGEX`: the chapters whose title matches any of the patterns are cut out.
        let res: Vec<regex::Regex> = o.remove_chapters.iter().filter_map(|r| regex::Regex::new(r).ok()).collect();
        let cuts: Vec<Value> =
            media.chapters.iter().filter(|c| res.iter().any(|r| r.is_match(&c.title))).map(|c| json!([c.start_time, c.end_time])).collect();
        if !cuts.is_empty() {
            plan["remove"] = json!(cuts);
        }
    }
    if splitting {
        // yt-dlp's chapter template: `%(title)s - %(section_number)03d %(section_title)s [%(id)s].%(ext)s`.
        let tpl = o.chapter_template();
        let names: Vec<String> = media
            .chapters
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let mut v = info.clone();
                v["section_number"] = json!(i + 1);
                v["section_title"] = json!(c.title);
                v["section_start"] = json!(c.start_time);
                v["section_end"] = json!(c.end_time);
                v["ext"] = json!(crate::post::EXT_MARK);
                let rendered = name_for(o, &tpl, &v);
                Path::new(&rendered).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or(rendered)
            })
            .collect();
        let folder = o.type_path("chapter").map(|p| folder.join(p)).unwrap_or_else(|| folder.to_path_buf());
        plan["split"] = json!({
            "chapters": media.chapters.iter().map(|c| json!([c.start_time, c.end_time, c.title])).collect::<Vec<_>>(),
            "names": names,
            "folder": folder.to_string_lossy(),
        });
    }
    if o.embed_info_json {
        let _ = std::fs::create_dir_all(folder);
        let p = folder.join(format!(".{stem}.dx-info.json"));
        let mut full = info.clone();
        full["formats"] = json!(media.formats);
        if std::fs::write(&p, serde_json::to_vec(&full).unwrap_or_default()).is_ok() {
            plan["info_json"] = json!(p.to_string_lossy());
        }
    }
    if let Some(r) = &o.remux_video {
        plan["remux"] = json!(r);
    }
    if want_chapters && !media.chapters.is_empty() {
        plan["chapters"] = json!(media.chapters.iter().map(|c| json!([c.start_time, c.end_time, c.title])).collect::<Vec<_>>());
    }
    if o.embed_subs && !o.extract_audio {
        let subs = embed_subs(rt, http, o, media, folder, stem);
        if !subs.is_empty() {
            plan["subs"] = json!(subs);
        }
    }
    if sponsor {
        match sponsor_plan(rt, http, o, &media.id) {
            Ok(p) => plan["sponsor"] = p,
            Err(e) => plan["warnings"] = json!([format!("SponsorBlock: {e}")]),
        }
    }
    if o.extract_audio {
        plan["audio"] = json!({"format": o.audio_format.as_deref().unwrap_or("best"), "quality": o.audio_quality});
    }
    if o.embed_metadata {
        plan["tags"] = json!({
            "title": media.title,
            "artist": media.uploader.clone().or_else(|| media.channel.clone()),
            "album": media.playlist,
            "date": media.upload_date,
            "description": media.description,
            "url": media.webpage_url,
            "track": media.playlist_index,
        });
    }
    if o.embed_thumbnail {
        if let Some(b) = fetch_cover(rt, http, media) {
            let _ = std::fs::create_dir_all(folder);
            let p = folder.join(format!(".{stem}.dx-cover"));
            if std::fs::write(&p, b).is_ok() {
                plan["cover"] = json!(p.to_string_lossy());
            }
        }
    }
    Some(plan)
}

/// The subtitles `--embed-subs` puts in the video (`--sub-langs` picks them; `--write-auto-subs` adds automatic
/// captions), each saved beside it as a hidden file that `post::run` reads and removes: `[{path, lang, name}]`.
fn embed_subs(rt: &tokio::runtime::Runtime, http: &Http, o: &Opts, media: &Media, folder: &Path, stem: &str) -> Vec<Value> {
    let mut pools = vec![&media.subtitles];
    if o.write_auto_subs {
        pools.push(&media.automatic_captions);
    }
    let mut out = Vec::new();
    let mut done = std::collections::HashSet::new();
    let _ = std::fs::create_dir_all(folder);
    for pool in pools {
        for (lang, list) in pool {
            if !lang_wanted(&o.sub_langs, lang) || !done.insert(lang.clone()) {
                continue;
            }
            // Text the cue reader takes: WebVTT or SRT.
            let Some(sub) = ["vtt", "srt"].iter().find_map(|e| list.iter().find(|s| s.ext == *e)) else { continue };
            // `--write-subs` saved it already (`write_extras` runs first): no second request, which caption servers
            // often refuse.
            let saved = folder.join(format!("{stem}.{lang}.{}", sub.ext));
            let fetch = || {
                if let Some(b) = dx_core::extract::util::data_url(&sub.url) {
                    return Some(b);
                }
                rt.block_on(async {
                    let mut req = http.client().get(&sub.url).header("User-Agent", http.user_agent.as_str());
                    for (k, v) in &media.http_headers {
                        req = req.header(k.as_str(), v.as_str());
                    }
                    let r = req.send().await.ok()?.error_for_status().ok()?;
                    r.bytes().await.ok().map(|b| b.to_vec())
                })
            };
            let body: Option<Vec<u8>> = std::fs::read(&saved).ok().or_else(fetch).or_else(|| {
                std::thread::sleep(std::time::Duration::from_secs(2));
                fetch()
            });
            let Some(body) = body else { continue };
            let path = folder.join(format!(".{stem}.{lang}.dx-sub.{}", sub.ext));
            if std::fs::write(&path, body).is_ok() {
                out.push(json!({"path": path.to_string_lossy(), "lang": lang, "name": sub.name.clone().unwrap_or_else(|| lang.clone())}));
            }
        }
    }
    out
}

/// yt-dlp's names for SponsorBlock's categories (chapter titles are `[SponsorBlock]: <name>`).
fn sponsor_name(cat: &str) -> &'static str {
    match cat {
        "sponsor" => "Sponsor",
        "intro" => "Intermission/Intro Animation",
        "outro" => "Endcards/Credits",
        "selfpromo" => "Unpaid/Self Promotion",
        "preview" => "Preview/Recap",
        "filler" => "Filler Tangent",
        "interaction" => "Interaction Reminder",
        "music_offtopic" => "Non-Music Section",
        "poi_highlight" => "Highlight",
        _ => "Chapter",
    }
}

/// The video's SponsorBlock segments, asked by the first four hex digits of the id's SHA-256 (the API's private
/// lookup, as yt-dlp does): `{"mark": [[start, end, title]], "remove": [[start, end]]}`.
fn sponsor_plan(rt: &tokio::runtime::Runtime, http: &Http, o: &Opts, id: &str) -> Result<Value, String> {
    use sha2::Digest;
    let mark = o.sponsorblock_mark.as_deref().map(|s| crate::args::sponsor_list(s, false)).unwrap_or_default();
    let remove = o.sponsorblock_remove.as_deref().map(|s| crate::args::sponsor_list(s, true)).unwrap_or_default();
    let mut cats: Vec<&str> = mark.clone();
    for c in &remove {
        if !cats.contains(c) {
            cats.push(c);
        }
    }
    if cats.is_empty() {
        return Ok(json!({}));
    }
    let hash: String = sha2::Sha256::digest(id.as_bytes()).iter().take(2).map(|b| format!("{b:02x}")).collect();
    let api = o.sponsorblock_api.as_deref().unwrap_or("https://sponsor.ajay.app").trim_end_matches('/');
    let url = format!(
        "{api}/api/skipSegments/{hash}?service=YouTube&categories={}&actionTypes={}",
        dx_core::extract::util::enc(&serde_json::to_string(&cats).unwrap_or_default()),
        dx_core::extract::util::enc(r#"["skip","poi","chapter"]"#)
    );
    let (status, body) = rt.block_on(async {
        let r = http.client().get(&url).header("User-Agent", http.user_agent.as_str()).send().await.map_err(|e| e.to_string())?;
        let st = r.status().as_u16();
        Ok::<_, String>((st, r.text().await.unwrap_or_default()))
    })?;
    if status == 404 {
        return Ok(json!({"mark": [], "remove": []}));
    }
    if status != 200 {
        return Err(format!("{api} answered {status}"));
    }
    let all: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    let mut marks = Vec::new();
    let mut cuts = Vec::new();
    for v in all.as_array().into_iter().flatten().filter(|v| v["videoID"].as_str() == Some(id)) {
        for seg in v["segments"].as_array().into_iter().flatten() {
            let cat = seg["category"].as_str().unwrap_or("");
            let (Some(a), Some(b)) = (seg["segment"][0].as_f64(), seg["segment"][1].as_f64()) else { continue };
            if remove.contains(&cat) && b > a {
                cuts.push(json!([a, b]));
            } else if mark.contains(&cat) {
                let title = match seg["description"].as_str().filter(|d| cat == "chapter" && !d.is_empty()) {
                    Some(d) => d.to_string(),
                    None => format!("[SponsorBlock]: {}", sponsor_name(cat)),
                };
                marks.push(json!([a, b, title]));
            }
        }
    }
    Ok(json!({"mark": marks, "remove": cuts}))
}

/// What a site job's result carries besides files.
pub fn extra_for(media: &Media, info: &Value) -> Extra {
    let mut e = Extra::new();
    for k in ["title", "extractor", "webpage_url", "format_id", "duration", "uploader", "playlist", "playlist_index"] {
        if let Some(v) = info.get(k).filter(|v| !v.is_null()) {
            e.insert(k.into(), v.clone());
        }
    }
    e.insert("media_id".into(), json!(media.id));
    e
}

/// Parses `--playlist-items 1,3-5,-2` against a playlist of `n` entries into 1-based indexes.
pub fn playlist_indexes(o: &Opts, n: usize) -> Vec<usize> {
    let start = o.playlist_start.unwrap_or(1).max(1);
    let end = o.playlist_end.unwrap_or(n).min(n);
    let mut idx: Vec<usize> = match &o.playlist_items {
        None => (start..=end).collect(),
        Some(spec) => {
            let mut v = Vec::new();
            for part in spec.split(',').map(str::trim).filter(|p| !p.is_empty()) {
                let resolve = |s: &str| -> Option<usize> {
                    let i: i64 = s.trim().parse().ok()?;
                    let i = if i < 0 { n as i64 + i + 1 } else { i };
                    (i >= 1 && i as usize <= n).then_some(i as usize)
                };
                match part.split_once('-').filter(|(a, _)| !a.is_empty()) {
                    Some((a, b)) => {
                        if let (Some(a), Some(b)) = (resolve(a), resolve(if b.is_empty() { "-1" } else { b })) {
                            v.extend(a..=b);
                        }
                    }
                    None => v.extend(resolve(part)),
                }
            }
            v
        }
    };
    idx.dedup();
    idx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playlist_items() {
        let mut o = Opts::default();
        assert_eq!(playlist_indexes(&o, 3), vec![1, 2, 3]);
        o.playlist_items = Some("1,3-4,-1".into());
        assert_eq!(playlist_indexes(&o, 5), vec![1, 3, 4, 5]);
        o.playlist_items = None;
        o.playlist_start = Some(2);
        o.playlist_end = Some(3);
        assert_eq!(playlist_indexes(&o, 5), vec![2, 3]);
    }

    #[test]
    fn places_templates() {
        let (f, n) = place(Path::new("/dl"), "Chan/Title [x].mp4");
        assert_eq!((f, n.as_str()), (PathBuf::from("/dl/Chan"), "Title [x].mp4"));
        let (f, n) = place(Path::new("/dl"), "a.mp4");
        assert_eq!((f, n.as_str()), (PathBuf::from("/dl"), "a.mp4"));
    }

    /// A master playlist as `expand_streams` turns it into formats: two video variants whose sound is a separate
    /// rendition, plus that manifest's two audio tracks.
    fn hls_media() -> Media {
        let master = Format { format_id: "hls".into(), url: "https://cdn/master.m3u8".into(), protocol: Protocol::M3u8, ..Default::default() };
        let variant = |id: &str, h: u32, tbr: f64| Format {
            format_id: format!("hls-{h}p"),
            url: master.url.clone(),
            ext: "mp4".into(),
            protocol: Protocol::M3u8,
            vcodec: Some("avc1.4d401f".into()),
            acodec: None,
            height: Some(h),
            tbr: Some(tbr),
            variant_id: Some(id.into()),
            audio_id: Some("a0".into()),
            ..Default::default()
        };
        let mut formats = vec![variant("v0", 360, 800.0), variant("v1", 720, 2500.0)];
        let tracks = vec![json!({"id": "a0", "lang": "en", "name": "English", "bandwidth": 128000}), json!({"id": "a1", "lang": "de", "name": "Deutsch", "bandwidth": 96000})];
        let extra = audio_track_formats(&master, &tracks, "hls", &formats, Some("a0"));
        formats.extend(extra);
        Media { id: "x".into(), title: "T".into(), formats, ..Default::default() }
    }

    #[test]
    fn manifest_audio_tracks_become_audio_formats() {
        let m = hls_media();
        let ids: Vec<&str> = m.formats.iter().map(|f| f.format_id.as_str()).collect();
        assert_eq!(ids, ["hls-360p", "hls-720p", "hls-audio-en", "hls-audio-de"]);
        assert_eq!(audio_track(&m.formats[2]), Some("a0"));
        assert!(m.formats[2].is_audio_only());
        // The track that isn't the chosen language ranks below it.
        assert!(m.formats[3].preference.unwrap_or(0) < m.formats[2].preference.unwrap_or(0));
        assert!(same_manifest(&m.formats[1], &m.formats[3]));
    }

    #[test]
    fn join_of_two_variants_of_one_manifest_is_one_stream_job() {
        let m = hls_media();
        let http = Http::new(&Default::default()).unwrap();
        let o = Opts { format: Some("bv*+ba".into()), ..Default::default() };
        let pick = choose(&o, &m).unwrap();
        assert_eq!(pick, Pick::Merge { video: 1, audio: 2 });
        assert_eq!(pick_ext(&o, &m, &pick), "mp4");
        let JobSpec::Link { url, stream, parts, kind, .. } = job_for(&http, &o, &m, &pick, PathBuf::from("/dl"), "T.mp4".into()) else { panic!("not a link job") };
        assert_eq!(url, "https://cdn/master.m3u8");
        assert_eq!(stream, Some(json!({"kind": "hls", "variant_id": "v1", "audio_id": "a0"})));
        assert!(parts.is_none());
        assert_eq!(kind, Kind::Stream);
        // Another language's track: the same video variant with that track.
        let o = Opts { format: Some("bv*[height<=360]+ba[language=de]".into()), ..Default::default() };
        let pick = choose(&o, &m).unwrap();
        let JobSpec::Link { stream, .. } = job_for(&http, &o, &m, &pick, PathBuf::from("/dl"), "T.mp4".into()) else { panic!() };
        assert_eq!(stream, Some(json!({"kind": "hls", "variant_id": "v0", "audio_id": "a1"})));
        // An audio track alone rides on the smallest variant (the engine saves a variant with its sound).
        let o = Opts { format: Some("ba".into()), ..Default::default() };
        assert_eq!(choose(&o, &m).unwrap(), Pick::Merge { video: 0, audio: 2 });
    }

    #[test]
    fn sub_langs() {
        assert!(lang_wanted(&None, "en"));
        assert!(lang_wanted(&None, "en-US"));
        assert!(!lang_wanted(&None, "de"));
        assert!(lang_wanted(&Some("all,-live_chat".into()), "de"));
        assert!(lang_wanted(&Some("de,fr".into()), "fr"));
    }

    #[test]
    fn variant_with_its_own_audio_track_is_taken_alone() {
        // An HLS master whose variants share an audio group: no audio-only format, each variant joins the group's track.
        let v = |id: &str, h: u32, tbr: f64| Format {
            format_id: id.into(),
            url: "https://x/master.m3u8".into(),
            ext: "mp4".into(),
            protocol: Protocol::M3u8,
            vcodec: Some("avc1.64001f".into()),
            height: Some(h),
            tbr: Some(tbr),
            variant_id: Some(format!("v{h}")),
            audio_id: Some("a0".into()),
            ..Default::default()
        };
        let media = Media { formats: vec![v("hls-360p", 360, 1000.0), v("hls-1080p", 1080, 6000.0)], ..Default::default() };
        assert_eq!(choose(&Opts::default(), &media).unwrap(), Pick::One(1));
        let o = Opts { quality: Some("360".into()), ..Default::default() };
        assert_eq!(choose(&o, &media).unwrap(), Pick::One(0));
    }

    #[test]
    fn quality_shortcut() {
        let o = Opts { quality: Some("720p".into()), ..Default::default() };
        assert!(format_spec(&o).starts_with("bv*[height<=720]+ba"));
        let o = Opts { extract_audio: true, ..Default::default() };
        assert_eq!(format_spec(&o), "ba/b");
    }
}
