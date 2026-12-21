//! The browser's ad blocker: Brave's adblock-rust, network and cosmetic rules.
//!
//! Kotlin (`FilterStore`) owns the lists, the generations on disk, the epoch and the swap lock. This module
//! compiles list texts into an engine, writes and reads the engine file, runs the canaries, and holds the
//! engine pages read. That engine sits behind one `ArcSwapOption`: a swap is one pointer store, a check in
//! flight finishes on the engine it started with, and the next check sees the new engine whole.
//!
//! Network and cosmetic rules are parsed (`RuleTypes::All`), so the engine can answer `cosmetic` (the CSS selectors,
//! procedural filters and `$generichide` state for one address) and `hidden_selectors` (the generic selectors for
//! the classes and ids a page has). Scriptlet rules come back as one script built from the resources Kotlin loads
//! (`load_resources`: uBO's scriptlets and redirect files, Brave's scriptlets). A `$redirect` or `$redirect-rule` match
//! answers with the named resource; without resources loaded it is a plain block.
//!
//! Pure apart from file I/O: no JVM, so it is unit tested on any host.

pub mod canary;
pub mod preprocess;


use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::sync::{Arc, LazyLock};
use std::time::Instant;

use adblock::lists::{
    parse_filter, FilterFormat, FilterParseError, FilterSet, ParseOptions, RuleTypes,
};
use adblock::request::Request;
use adblock::resources::{PermissionMask, Resource};
use adblock::Engine;
use arc_swap::ArcSwapOption;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::json;

/// The adblock crate version pinned in Cargo.toml. Written into every engine file: adblock-rust promises no
/// file format across versions, so a file from another version is never loaded, only compiled again.
pub const ADBLOCK_VERSION: &str = "0.13.6";

/// What else shapes an engine file besides the adblock version: the crate features that change how rules parse
/// (`css-validation` turns procedural cosmetic rules into ones the engine keeps). Written next to the version, so a file
/// compiled by a build with other features is compiled again rather than loaded. Bump the number whenever such a
/// feature or parse option changes.
pub const ENGINE_BUILD: &str = "b1 css-validation";

/// The first bytes of Maglev's engine file, before the version line and adblock-rust's own bytes.
/// Version 2: the engine holds cosmetic rules. A version 1 file (network rules only) is refused and the engine
/// is compiled again from the stored texts.
const MAGIC: &[u8; 8] = b"MGLVFLT2";

/// WebView calls `shouldInterceptRequest` on several threads at once, so the engine must be shareable.
/// adblock's `single-thread` feature would make it neither `Send` nor `Sync`; this fails the build if a
/// change of features ever brings it back.
#[allow(dead_code)]
fn assert_engine_is_shareable() {
    fn shareable<T: Send + Sync>() {}
    shareable::<Engine>();
}

/// A filter failure, with one of the codes on `handbook/engine-boundary.md`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterError {
    pub code: &'static str,
    pub message: String,
}

impl FilterError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn to_json(&self) -> String {
        json!({ "ok": false, "code": self.code, "message": self.message }).to_string()
    }
}

/// One list to compile: Kotlin's id for it, where its text is, and how to read it.
#[derive(Debug, Clone, Deserialize)]
pub struct ListSpec {
    pub id: String,
    pub path: String,
    #[serde(default)]
    pub format: String,
    /// A list Maglev ships itself (uBO's own lists). Only these may use scriptlets that need the "trusted" permission.
    #[serde(default)]
    pub trusted: bool,
}

/// The one permission bit Maglev uses: a scriptlet marked `requiresTrust` in uBO's resources carries it, and only a
/// list parsed with it may inject that scriptlet. A custom list the user added is never given it.
pub const TRUSTED: PermissionMask = PermissionMask::from_bits(1);

fn format_of(name: &str) -> FilterFormat {
    if name.eq_ignore_ascii_case("hosts") {
        FilterFormat::Hosts
    } else {
        FilterFormat::Standard
    }
}

fn parse_options(format: FilterFormat, trusted: bool) -> ParseOptions {
    ParseOptions {
        format,
        rule_types: RuleTypes::All,
        permissions: if trusted {
            TRUSTED
        } else {
            PermissionMask::default()
        },
    }
}

fn read_text(path: &str) -> Result<String, FilterError> {
    let bytes = fs::read(path).map_err(|_| {
        FilterError::new(
            "FILTERS_UNREADABLE",
            "A filter list on the phone couldn't be read.",
        )
    })?;
    // A list with a stray invalid byte is still a list: replace it rather than refuse the whole text.
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Builds an engine from list texts that are already in memory: `(id, text, format)`.
pub fn compile_texts(lists: &[(&str, &str, &str)]) -> Engine {
    compile_texts_trusted(lists, &[])
}

/// Same, with the lists named in `trusted` parsed with the trusted permission.
pub fn compile_texts_trusted(lists: &[(&str, &str, &str)], trusted: &[&str]) -> Engine {
    let mut set = FilterSet::new(false);
    for (id, text, format) in lists {
        let f = format_of(format);
        set.add_filter_list(preprocess::preprocess(text), parse_options(f, trusted.contains(id)));
    }
    let mut engine = Engine::new_with_filter_set(set);
    use_loaded_resources(&mut engine);
    engine
}

/// The scriptlet and redirect resources Kotlin loaded from the APK (`load_resources`). An engine doesn't keep them in
/// its file, so each engine, compiled or read back, gets them again.
static RESOURCES: Mutex<Option<Arc<Vec<Resource>>>> = Mutex::new(None);

fn use_loaded_resources(engine: &mut Engine) {
    let loaded = RESOURCES.lock().clone();
    if let Some(r) = loaded {
        engine.use_resources(r.iter().cloned());
    }
}

/// Reads `[Resource]` JSON (adblock-rust's own shape: `name`, `aliases`, `kind`, base64 `content`, `dependencies`,
/// `permission`) and keeps it for every engine built or loaded from now on. Returns how many it holds.
pub fn load_resources(path: &str) -> Result<usize, FilterError> {
    let bytes = fs::read(path).map_err(|_| {
        FilterError::new("FILTERS_UNREADABLE", "The filter resources couldn't be read.")
    })?;
    let list: Vec<Resource> = serde_json::from_slice(&bytes).map_err(|_| {
        FilterError::new("FILTERS_UNREADABLE", "The filter resources couldn't be read.")
    })?;
    let n = list.len();
    *RESOURCES.lock() = Some(Arc::new(list));
    Ok(n)
}

/// The line after the magic: the adblock version and [ENGINE_BUILD].
fn header_line() -> String {
    format!("{ADBLOCK_VERSION} {ENGINE_BUILD}")
}

/// Maglev's engine file: magic, the version line ([header_line]), then adblock-rust's own bytes (which carry their
/// own format version and checksum).
pub fn encode(engine: &Engine) -> Vec<u8> {
    let body = engine.serialize();
    let mut out = Vec::with_capacity(MAGIC.len() + 16 + body.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(header_line().as_bytes());
    out.push(b'\n');
    out.extend_from_slice(&body);
    out
}

/// Reads an engine file back. Refuses another file, another adblock version or build, or a damaged body.
pub fn decode(bytes: &[u8]) -> Result<Engine, FilterError> {
    let format = || {
        FilterError::new(
            "FILTERS_FORMAT",
            "The saved filter engine is from another version or damaged.",
        )
    };
    let rest = bytes.strip_prefix(MAGIC.as_slice()).ok_or_else(format)?;
    let nl = rest.iter().position(|&b| b == b'\n').ok_or_else(format)?;
    if rest[..nl] != *header_line().as_bytes() {
        return Err(format());
    }
    let mut engine = Engine::default();
    engine.deserialize(&rest[nl + 1..]).map_err(|_| format())?;
    use_loaded_resources(&mut engine);
    Ok(engine)
}

/// Writes `bytes` to `path` through a temp file in the same folder, synced, then renamed over it.
fn write_atomic(path: &str, bytes: &[u8]) -> Result<(), FilterError> {
    let err = || {
        FilterError::new(
            "FILTERS_WRITE",
            "The filter engine couldn't be saved. The phone may be out of space.",
        )
    };
    let tmp = format!("{path}.tmp");
    let res = (|| -> std::io::Result<()> {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        fs::rename(&tmp, path)
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
        return Err(err());
    }
    Ok(())
}

/// The lists parsed with the trusted permission: the ones Kotlin marked, except any list from uBlock Origin's catalog
/// (`ubo:` ids), which a user turns on and Maglev downloads onto that phone. Kotlin never marks one; this holds even if
/// a bug there did, because such a list's rules come from third parties Maglev has not reviewed.
pub(crate) fn trusted_ids(specs: &[ListSpec]) -> Vec<&str> {
    specs
        .iter()
        .filter(|s| s.trusted && !s.id.starts_with("ubo:"))
        .map(|s| s.id.as_str())
        .collect()
}

/// What a compile reports back.
#[derive(Debug, Serialize)]
pub struct Compiled {
    pub epoch: i64,
    pub bytes: usize,
    pub ms: u64,
}

/// The engine pages read. `None` until the first engine goes live.
static ACTIVE: LazyLock<ArcSwapOption<Engine>> = LazyLock::new(ArcSwapOption::empty);

/// The engines compiles built and verified, one per epoch of their job. Each waits here until Kotlin swaps it in
/// (`load` with the same epoch) or drops it because the job was given up. A given-up compile that ends late can't
/// replace the engine of the job that is live now: they have different epochs.
static PENDING: Mutex<Vec<(i64, Arc<Engine>)>> = Mutex::new(Vec::new());

/// Compiles the lists into `out_path`, then proves the file: read back, deserialized, canaries run on the
/// engine that came from the file. Only then is it kept for `load`. Nothing here touches the engine in use.
pub fn compile_to_file(
    epoch: i64,
    specs: &[ListSpec],
    out_path: &str,
) -> Result<Compiled, FilterError> {
    let started = Instant::now();
    let mut texts = Vec::with_capacity(specs.len());
    for s in specs {
        texts.push(read_text(&s.path)?);
    }
    let built = {
        let lists: Vec<(&str, &str, &str)> = specs
            .iter()
            .zip(texts.iter())
            .map(|(s, t)| (s.id.as_str(), t.as_str(), s.format.as_str()))
            .collect();
        let trusted = trusted_ids(specs);
        compile_texts_trusted(&lists, &trusted)
    };
    // The texts can be large; free them before the engine is written and read back.
    drop(texts);
    let bytes = encode(&built);
    drop(built);
    write_atomic(out_path, &bytes)?;
    drop(bytes);
    let written = fs::read(out_path).map_err(|_| {
        FilterError::new("FILTERS_WRITE", "The filter engine couldn't be read back.")
    })?;
    let engine = decode(&written)?;
    let ids: Vec<&str> = specs.iter().map(|s| s.id.as_str()).collect();
    canary::run(&engine, &ids).map_err(|m| FilterError::new("FILTERS_CANARY", m))?;
    {
        let mut p = PENDING.lock();
        p.retain(|(e, _)| *e != epoch);
        p.push((epoch, Arc::new(engine)));
    }
    Ok(Compiled {
        epoch,
        bytes: written.len(),
        ms: started.elapsed().as_millis() as u64,
    })
}

/// Puts an engine in use: the one the compile of `epoch` kept, or else the file at `path`. One pointer swap.
pub fn load(path: &str, epoch: i64) -> Result<usize, FilterError> {
    let kept = {
        let mut p = PENDING.lock();
        match p.iter().position(|(e, _)| *e == epoch && epoch >= 0) {
            Some(i) => Some(p.remove(i).1),
            None => None,
        }
    };
    let size = fs::metadata(path).map(|m| m.len() as usize).unwrap_or(0);
    let engine = match kept {
        Some(e) => e,
        None => {
            let bytes = fs::read(path).map_err(|_| {
                FilterError::new("FILTERS_FORMAT", "The saved filter engine is missing.")
            })?;
            Arc::new(decode(&bytes)?)
        }
    };
    ACTIVE.store(Some(engine));
    Ok(size)
}

/// Frees the engine a given-up job kept, if it is still waiting.
pub fn drop_pending(epoch: i64) {
    PENDING.lock().retain(|(e, _)| *e != epoch);
}

/// `nativeFiltersCheck`'s answers.
pub const BLOCK: i32 = 1;
pub const ALLOW: i32 = 0;
/// A blocking rule matched and an exception rule overrode it. Callers that try several request types need this
/// apart from ALLOW: an exception for one type wins, but a type no rule matched must not undo another type's block.
pub const EXCEPTED: i32 = 2;
pub const NO_ENGINE: i32 = -1;
pub const UNREADABLE: i32 = -2;

/// One request against an engine. `should_block` already folds in exceptions, `$important` and
/// `$badfilter`; a `$redirect` match without a resource is a block.
pub fn check_with(engine: &Engine, url: &str, source: &str, kind: &str, method: &str) -> i32 {
    match Request::new(
        url,
        source,
        kind,
        if method.is_empty() { "GET" } else { method },
    ) {
        Ok(req) => {
            let result = engine.check_network_request(&req);
            if result.should_block() {
                BLOCK
            } else if result.exception.is_some() {
                EXCEPTED
            } else {
                ALLOW
            }
        }
        Err(_) => UNREADABLE,
    }
}

/// One request against the engine in use.
pub fn check(url: &str, source: &str, kind: &str, method: &str) -> i32 {
    match ACTIVE.load_full() {
        Some(engine) => check_with(&engine, url, source, kind, method),
        None => NO_ENGINE,
    }
}

/// The body to serve in place of a blocked request, as a `data:` URL, when the matching rule is a `$redirect` or
/// `$redirect-rule` whose resource is loaded. `None` for a plain block, an allowed request, or a missing resource.
pub fn redirect_with(engine: &Engine, url: &str, source: &str, kind: &str, method: &str) -> Option<String> {
    let req = Request::new(url, source, kind, if method.is_empty() { "GET" } else { method }).ok()?;
    let r = engine.check_network_request(&req);
    if r.should_block() {
        r.redirect.map(|u| as_javascript(&u))
    } else {
        None
    }
}

/// uBO's `.js` redirect files are built with a mime type adblock-rust doesn't know, so a `+js(...)` rule can't run one
/// as a scriptlet (scripts/build-filter-resources.js, `REDIRECT_JS_MIME`). adblock-rust hands such a body back as
/// `application/octet-stream`; nothing else in the resources has that type, so it is served as the script it is.
fn as_javascript(data_url: &str) -> String {
    match data_url.strip_prefix("data:application/octet-stream;") {
        Some(rest) => format!("data:application/javascript;{rest}"),
        None => data_url.to_string(),
    }
}

pub fn redirect(url: &str, source: &str, kind: &str, method: &str) -> Option<String> {
    ACTIVE
        .load_full()
        .and_then(|e| redirect_with(&e, url, source, kind, method))
}

/// The address a main-frame navigation should go to instead, when a `$removeparam` rule strips something. `None` when
/// the address stays as it is (or the request is blocked, which is judged elsewhere).
pub fn rewrite_with(engine: &Engine, url: &str, source: &str) -> Option<String> {
    let req = Request::new(url, source, "document", "GET").ok()?;
    let r = engine.check_network_request(&req);
    if r.should_block() {
        return None;
    }
    r.rewritten_url.filter(|u| u != url)
}

pub fn rewrite(url: &str, source: &str) -> Option<String> {
    ACTIVE.load_full().and_then(|e| rewrite_with(&e, url, source))
}

/// What a frame needs to hide things: the answer to `nativeFiltersCosmetic`.
#[derive(Debug, Default, Serialize, PartialEq, Eq)]
pub struct Cosmetic {
    /// False when no engine is in use yet. The caller must not remember such an answer.
    pub ready: bool,
    /// CSS selectors to hide with `display:none!important`.
    pub hide: Vec<String>,
    /// JSON strings, each `{"selector":[{"type","arg"}],"action":{"type","arg"}?}`, for the procedural runner.
    pub procedural: Vec<String>,
    /// Class and id selectors the generic hider must hand back to `hidden_selectors`.
    pub exceptions: Vec<String>,
    /// A `$generichide` exception matches: the page asks for no generic selectors.
    pub generichide: bool,
    /// The scriptlets to run in the page's world before its own scripts, as one piece of JavaScript. Empty when none
    /// match or when the resources they need aren't loaded.
    pub script: String,
}

fn sorted(set: HashSet<String>) -> Vec<String> {
    let mut v: Vec<String> = set.into_iter().collect();
    v.sort();
    v
}

/// The cosmetic resources of one address against an engine.
pub fn cosmetic_with(engine: &Engine, url: &str) -> Cosmetic {
    let r = engine.url_cosmetic_resources(url);
    Cosmetic {
        ready: true,
        hide: sorted(r.hide_selectors),
        procedural: sorted(r.procedural_actions),
        exceptions: sorted(r.exceptions),
        generichide: r.generichide,
        script: wrap_scriptlets(&r.injected_script),
    }
}

/// The notice every injected script starts with. uBO's scriptlets are GPL-3.0 and their files carry this header; the
/// script a page gets is built from them, so it carries the header too, once per script rather than once per
/// scriptlet (a page can get dozens). Brave's resources, the other source, are MPL-2.0.
pub const SCRIPTLET_NOTICE: &str = "/*******************************************************************************

    uBlock Origin - a comprehensive, efficient content blocker
    Copyright (C) 2019-present Raymond Hill

    This program is free software: you can redistribute it and/or modify
    it under the terms of the GNU General Public License as published by
    the Free Software Foundation, either version 3 of the License, or
    (at your option) any later version.

    This program is distributed in the hope that it will be useful,
    but WITHOUT ANY WARRANTY; without even the implied warranty of
    MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
    GNU General Public License for more details.

    You should have received a copy of the GNU General Public License
    along with this program.  If not, see {http://www.gnu.org/licenses/}.

    Home: https://github.com/gorhill/uBlock

    Also contains resources from https://github.com/brave/adblock-resources
    under the Mozilla Public License 2.0.

*/
";

/// adblock-rust's script is the scriptlets' helper functions, then each `+js(...)` call in its own try/catch, so one
/// that throws doesn't stop the rest. It goes in one function: the helpers' names (`safeSelf`, `setConstant`, ...)
/// stay off the page's `window`, where the page could find or replace them. Strict mode, as uBO's scriptlets are
/// ES module code there: an assignment to an undeclared name throws instead of making a page global. uBO's
/// scriptlets read a `scriptletGlobals` object that uBO's extension normally declares around them (logging and its own
/// file origin); an empty one means "no logger, no extension files", which every scriptlet handles.
fn wrap_scriptlets(script: &str) -> String {
    if script.trim().is_empty() {
        return String::new();
    }
    format!("{SCRIPTLET_NOTICE}(function(){{\n'use strict';\nconst scriptletGlobals = {{}};\n{script}\n}})();\n")
}

/// The cosmetic resources of one address against the engine in use.
pub fn cosmetic(url: &str) -> Cosmetic {
    match ACTIVE.load_full() {
        Some(engine) => cosmetic_with(&engine, url),
        None => Cosmetic::default(),
    }
}

/// The generic selectors for the classes and ids a page has, minus the page's exceptions.
pub fn hidden_selectors_with(
    engine: &Engine,
    classes: &[String],
    ids: &[String],
    exceptions: &[String],
) -> Vec<String> {
    let ex: HashSet<String> = exceptions.iter().cloned().collect();
    engine.hidden_class_id_selectors(classes, ids, &ex)
}

/// Same, against the engine in use. No engine: nothing to hide.
pub fn hidden_selectors(classes: &[String], ids: &[String], exceptions: &[String]) -> Vec<String> {
    match ACTIVE.load_full() {
        Some(engine) => hidden_selectors_with(&engine, classes, ids, exceptions),
        None => Vec::new(),
    }
}

/// The counts the update checks need for one list text.
#[derive(Debug, Default, Serialize, PartialEq, Eq)]
pub struct Inspect {
    /// Lines adblock-rust reads as a rule of any kind (network or cosmetic).
    pub rules: usize,
    /// Lines that look like rules but don't parse.
    pub bad_lines: usize,
    /// Rules in this text and not in the old one, and the other way round.
    pub added: usize,
    pub removed: usize,
}

fn rule_lines(text: &str, format: FilterFormat) -> (HashSet<&str>, usize) {
    let opts = ParseOptions {
        format,
        ..ParseOptions::default()
    };
    let mut rules = HashSet::new();
    let mut bad = 0;
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        match parse_filter(t, false, opts) {
            Ok(_) => {
                rules.insert(t);
            }
            Err(FilterParseError::Network(_)) | Err(FilterParseError::Cosmetic(_)) => bad += 1,
            // Comments, headers and syntax adblock-rust deliberately leaves out (HTML filters).
            Err(_) => {}
        }
    }
    (rules, bad)
}

/// Counts one list text after `!#if`, and how its rules differ from `old`'s.
pub fn inspect_texts(text: &str, format: &str, old: Option<&str>) -> Inspect {
    let f = format_of(format);
    let now = preprocess::preprocess(text);
    let (rules, bad) = rule_lines(&now, f);
    let mut out = Inspect {
        rules: rules.len(),
        bad_lines: bad,
        ..Inspect::default()
    };
    if let Some(old) = old {
        let before_text = preprocess::preprocess(old);
        let (before, _) = rule_lines(&before_text, f);
        out.added = rules.iter().filter(|r| !before.contains(*r)).count();
        out.removed = before.iter().filter(|r| !rules.contains(*r)).count();
    }
    out
}

pub fn inspect(path: &str, format: &str, old_path: &str) -> Result<Inspect, FilterError> {
    let text = read_text(path)?;
    let old = if old_path.is_empty() {
        None
    } else {
        Some(read_text(old_path)?)
    };
    Ok(inspect_texts(&text, format, old.as_deref()))
}

#[cfg(test)]
mod tests;
