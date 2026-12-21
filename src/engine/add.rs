//! Adding a torrent: resolving the source, holding it for the file choice, and the adds that wait for metadata.

use super::*;

use crate::source::MagnetInfo;

/// The longest a magnet's `xs` links may take together before the DHT lookup is tried.
const EXACT_SOURCE_TIMEOUT: Duration = Duration::from_secs(15);
/// A real `.torrent` is far smaller; a bigger answer is not one.
const MAX_EXACT_SOURCE_BYTES: usize = 10 * 1024 * 1024;
const MAX_EXACT_SOURCE_REDIRECTS: usize = 3;

/// Resolves names for `xs` links and web seeds and refuses any answer on the local network or in a reserved range, so
/// a public name that points at a router or a device at home (DNS rebinding) is never connected to.
struct PublicOnlyResolver;

impl reqwest::dns::Resolve for PublicOnlyResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().trim_end_matches('.').to_ascii_lowercase();
        Box::pin(async move {
            let found: Vec<std::net::SocketAddr> = tokio::net::lookup_host((host.as_str(), 0u16)).await?.collect();
            let kept: Vec<std::net::SocketAddr> =
                found.into_iter().filter(|a| !crate::http_dl::rules::is_non_public_ip(a.ip())).collect();
            if kept.is_empty() {
                return Err("That address is on the local network".into());
            }
            Ok(Box::new(kept.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

/// A client for servers named by a torrent or magnet link: https only, at most `MAX_EXACT_SOURCE_REDIRECTS`
/// redirects (each https and not local), names resolved by `PublicOnlyResolver`. With a proxy set, requests go
/// through it like every other connection (the proxy resolves names itself). `total` is the whole-request timeout.
pub(super) fn public_https_client(proxy: Option<&str>, total: Option<Duration>) -> Result<reqwest::Client, String> {
    let policy = reqwest::redirect::Policy::custom(|attempt| {
        let ok = attempt.url().scheme() == "https"
            && attempt.url().host_str().is_some_and(|h| !crate::http_dl::rules::is_non_public_host(h));
        if attempt.previous().len() > MAX_EXACT_SOURCE_REDIRECTS {
            attempt.error("too many redirects")
        } else if !ok {
            attempt.error("redirect to an address that is not public https")
        } else {
            attempt.follow()
        }
    });
    // An IP literal in a URL never reaches the resolver, so plain http is refused outright here, and web seed URLs
    // are also checked before every worker starts (`SessionOptions::web_seed_url_ok`), which covers literals
    // restored from an earlier run.
    // HTTP/1.1 only, as before reqwest's `http2` feature was on for link downloads: this client has no way back to
    // HTTP/1.1 when a host refuses an HTTP/2 client that isn't a browser (see `http_dl::client`).
    let mut builder = reqwest::Client::builder()
        .http1_only()
        .redirect(policy)
        .https_only(true)
        .dns_resolver(Arc::new(PublicOnlyResolver))
        .connect_timeout(Duration::from_secs(10));
    if let Some(total) = total {
        builder = builder.timeout(total);
    }
    if let Some(p) = proxy {
        builder = builder.proxy(reqwest::Proxy::all(p).map_err(|e| e.to_string())?);
    }
    builder.build().map_err(|e| e.to_string())
}

/// The web seeds one torrent may use: its magnet's `ws` links plus the `url-list` of its .torrent bytes, kept only
/// when they are public https (the same rule as `xs` links). A .torrent can name any address, so without this a
/// file could make the phone send requests to the router or a service on the phone itself.
pub(super) fn web_seeds_for(magnet_seeds: &[String], torrent_bytes: &[u8]) -> Vec<String> {
    let from_file = librqbit::torrent_from_bytes(torrent_bytes).map(|t| t.url_list).unwrap_or_default();
    let mut out: Vec<String> = Vec::new();
    for url in magnet_seeds.iter().chain(from_file.iter()) {
        if crate::source::is_fetchable_https(url) && !out.contains(url) {
            out.push(url.clone());
        }
    }
    out
}

/// Downloads a magnet's `xs` link. https only, at most `MAX_EXACT_SOURCE_REDIRECTS` redirects (each https and
/// public), `MAX_EXACT_SOURCE_BYTES` of body. Never fetched with a proxy set. The caller checks the info hash.
pub(super) async fn fetch_exact_source(url: &str, proxy: Option<&str>) -> Result<Bytes, String> {
    if !crate::source::is_fetchable_https(url) {
        return Err("not a public https link".into());
    }
    // The proxy resolves the name itself, so the address it picks can't be checked here. Like web seeds, the link is
    // skipped behind a proxy and the magnet falls back to the DHT.
    if proxy.is_some() {
        return Err("not fetched through a proxy".into());
    }
    let client = public_https_client(proxy, Some(EXACT_SOURCE_TIMEOUT))?;
    let mut resp = client.get(url).send().await.map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status().as_u16()));
    }
    if resp.content_length().is_some_and(|n| n > MAX_EXACT_SOURCE_BYTES as u64) {
        return Err("too big".into());
    }
    let mut body: Vec<u8> = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| e.to_string())? {
        if body.len() + chunk.len() > MAX_EXACT_SOURCE_BYTES {
            return Err("too big".into());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(Bytes::from(body))
}

/// What an add answers while another transfer holds one of its files.
const FILES_BUSY: &str = "Another transfer is using these files.";
/// A magnet's or a debrid hand-over's add tries again after this, then twice as long each time up to the most.
const PENDING_BUSY_FIRST_WAIT: Duration = Duration::from_millis(250);
const PENDING_BUSY_MAX_WAIT: Duration = Duration::from_secs(5);

fn files_busy() -> EngineError {
    EngineError::new(ErrorCode::InvalidState, FILES_BUSY)
}

/// True for the refusal `files_busy` makes: the add waits for the other transfer instead of failing.
fn is_files_busy(e: &EngineError) -> bool {
    e.code == ErrorCode::InvalidState && e.message == FILES_BUSY
}

impl MaglevEngine {
    // ---- adding ---------------------------------------------------------------------------------

    pub(super) async fn resolve_source(
        &self,
        src: &Source,
        raw: &str,
        limit: Option<Duration>,
    ) -> Result<Resolved, EngineError> {
        check_supported(src)?;
        // A magnet that names its .torrent (`xs`) is read from there first; with no answer it goes on to the DHT
        // and trackers as any magnet does.
        let web_seeds = match src {
            Source::Magnet(m) => {
                if let Some(mut r) = self.resolve_from_exact_sources(m, limit).await {
                    r.web_seeds = m.web_seeds.clone();
                    return Ok(r);
                }
                m.web_seeds.clone()
            }
            _ => Vec::new(),
        };
        let add = match src {
            Source::Magnet(_) | Source::Url(_) => AddTorrent::from_url(raw.trim().to_string()),
            Source::File(path) => {
                let bytes = std::fs::read(path).map_err(|e| match e.kind() {
                    std::io::ErrorKind::PermissionDenied => EngineError::new(
                        ErrorCode::Permission,
                        "Maglev can't open that file. Check the file permission.",
                    ),
                    _ => EngineError::new(
                        ErrorCode::InvalidSource,
                        "Couldn't open that .torrent file",
                    ),
                })?;
                AddTorrent::from_bytes(bytes)
            }
        };
        let mut resolved = self.resolve_add(add, limit).await?;
        resolved.web_seeds = web_seeds;
        Ok(resolved)
    }

    /// Reads the `xs` links of a magnet in order and returns the first `.torrent` whose info hash is the
    /// magnet's. A link that fails, is too big, is not a torrent (a Cloudflare page) or has another hash is
    /// skipped; `None` means the caller falls back to the DHT.
    async fn resolve_from_exact_sources(&self, m: &MagnetInfo, limit: Option<Duration>) -> Option<Resolved> {
        if m.exact_sources.is_empty() {
            return None;
        }
        // A short caller limit leaves room for the DHT lookup that follows a miss.
        let budget = limit.map(|l| l / 2).unwrap_or(EXACT_SOURCE_TIMEOUT).min(EXACT_SOURCE_TIMEOUT);
        let started = Instant::now();
        let proxy = self.config.lock().proxy_url.clone();
        for url in &m.exact_sources {
            let left = budget.checked_sub(started.elapsed())?;
            let attempt = async {
                let bytes = fetch_exact_source(url, proxy.as_deref()).await.ok()?;
                let r = self.resolve_add(AddTorrent::from_bytes(bytes), Some(Duration::from_secs(10))).await.ok()?;
                r.info_hash.eq_ignore_ascii_case(&m.info_hash).then_some(r)
            };
            if let Ok(Some(r)) = tokio::time::timeout(left, attempt).await {
                return Some(r);
            }
        }
        None
    }

    /// Lists a torrent's files from whatever `add` carries, without adding it to the session.
    async fn resolve_add(&self, add: AddTorrent<'static>, limit: Option<Duration>) -> Result<Resolved, EngineError> {
        let opts = AddTorrentOptions {
            list_only: true,
            ..Default::default()
        };
        let fut = self.session.add_torrent(add, Some(opts));
        let res = match limit {
            Some(d) => tokio::time::timeout(d, fut).await.map_err(|_| {
                EngineError::new(
                    ErrorCode::MetadataTimeout,
                    "Couldn't find this torrent's info in time",
                )
            })?,
            None => fut.await,
        };
        match res {
            Ok(AddTorrentResponse::ListOnly(r)) => {
                let name = r
                    .info
                    .name()
                    .map(|n| n.into_owned())
                    .unwrap_or_else(|| "Unnamed torrent".to_string());
                let mut files = Vec::new();
                let mut count = 0usize;
                for (i, d) in r.info.iter_file_details().enumerate() {
                    count += 1;
                    if d.attrs().padding {
                        continue;
                    }
                    files.push(FileEntry {
                        index: i as u32,
                        path: d.filename.to_string(),
                        length: d.len,
                    });
                }
                Ok(Resolved {
                    info_hash: r.info_hash.as_string(),
                    name,
                    file_count: count,
                    total_bytes: r.info.lengths().total_length(),
                    files,
                    torrent_bytes: r.torrent_bytes,
                    web_seeds: Vec::new(),
                })
            }
            Ok(_) => Err(EngineError::internal("Unexpected answer while reading the torrent")),
            Err(e) => Err(classify_add_error(&format!("{e:#}"))),
        }
    }

    /// Registers a magnet resolve and starts the side task that counts unique DHT peer addresses.
    fn begin_resolve(&self, info_hash: &str) -> Result<ResolveGuard, EngineError> {
        let hash = Id20::from_str(info_hash)
            .map_err(|_| EngineError::new(ErrorCode::InvalidSource, "This magnet link has an info hash that isn't valid"))?;
        let dht_on = self.session.get_dht().is_some();
        let started = self.resolves.begin(info_hash, dht_on);
        let task = if dht_on {
            let registry = self.resolves.clone();
            let session = self.session.clone();
            let key = info_hash.to_string();
            let generation = started.generation;
            Some(self.handle.spawn(async move {
                // Same call librqbit makes for a magnet (session.rs make_peer_rx): a stream of SocketAddr.
                let stream = session
                    .get_dht()
                    .map(|dht| dht.get_peers(hash, None));
                if let Some(mut stream) = stream {
                    while let Some(addr) = stream.next().await {
                        registry.record_peer(&key, generation, addr);
                    }
                }
            }))
        } else {
            None
        };
        Ok(ResolveGuard {
            registry: self.resolves.clone(),
            key: info_hash.to_string(),
            generation: started.generation,
            cancel: started.cancel,
            task,
        })
    }

    pub fn resolve_metadata(&self, source: &str, timeout_ms: i64) -> Result<Metadata, EngineError> {
        let src = parse_source(source)?;
        let limit = Duration::from_millis(timeout_ms.clamp(1_000, 600_000) as u64);
        // Only magnets have activity to report and can be cancelled.
        let guard = match &src {
            Source::Magnet(m) => Some(self.begin_resolve(&m.info_hash)?),
            _ => None,
        };
        let cancel = guard.as_ref().map(|g| g.cancel.clone());
        let resolving = self.resolve_source(&src, source, Some(limit));
        // The inner timeout produces METADATA_TIMEOUT; the outer one is only a safety net.
        let r = self.run(limit + Duration::from_secs(5), async move {
            match cancel {
                Some(c) => tokio::select! {
                    r = resolving => r,
                    _ = c.notified() => Err(EngineError::new(
                        ErrorCode::Cancelled,
                        "Cancelled",
                    )),
                },
                None => resolving.await,
            }
        })??;
        drop(guard);
        Ok(Metadata {
            info_hash: r.info_hash,
            name: r.name,
            total_bytes: r.total_bytes,
            files: r.files,
        })
    }

    /// Peers found so far for a magnet that is resolving right now.
    pub fn resolve_activity(&self, info_hash: &str) -> Result<ActivitySnapshot, EngineError> {
        let (id, _) = Self::parse_id(info_hash)?;
        self.resolves.snapshot(&id).ok_or_else(EngineError::not_found)
    }

    /// Stops a running magnet resolve. `nativeResolveMetadata` then answers `CANCELLED`.
    pub fn cancel_resolve(&self, info_hash: &str) -> Result<(), EngineError> {
        let (id, _) = Self::parse_id(info_hash)?;
        if self.resolves.cancel(&id) {
            Ok(())
        } else {
            Err(EngineError::not_found())
        }
    }

    /// Adds a resolved torrent to the session, or holds it for the user's folder choice (see `hold_for_choice`).
    pub(super) async fn add_resolved(&self, r: &Resolved, opts: &AddOptions) -> Result<AddOutcome, EngineError> {
        // Per-file choices replace `only_files` when both are given.
        let planned: Option<PriorityPlan> = match &opts.file_priorities {
            Some(entries) => {
                let valid: Vec<usize> = r.files.iter().map(|f| f.index as usize).collect();
                Some(plan_priorities(entries, &valid, r.file_count)?)
            }
            None => None,
        };
        let only_files: Option<Vec<usize>> = match &planned {
            Some(p) => Some(p.included.iter().copied().collect()),
            None => opts
                .only_files
                .as_ref()
                .map(|v| v.iter().map(|i| *i as usize).collect()),
        };
        // Files a take-over left as another app's (nothing in them matched) are kept out: they are asked about, never
        // opened, so librqbit neither fails on them nor writes over them.
        let only_files: Option<Vec<usize>> = if opts.foreign_left.is_empty() {
            only_files
        } else {
            let left: HashSet<usize> = opts.foreign_left.iter().map(|i| *i as usize).collect();
            let base = only_files.unwrap_or_else(|| r.files.iter().map(|f| f.index as usize).collect());
            Some(base.into_iter().filter(|i| !left.contains(i)).collect())
        };
        let sort_cfg = self.config.lock().sort_by_type.clone();
        // A folder the user picked for a held torrent is used as it is: no type folder, no `<name>` subfolder.
        let should_sort = !opts.folder_exact && opts.sort.unwrap_or(sort_cfg.enabled);
        // Names frozen at Add win over the current config, so a rename in between changes nothing.
        let sort_folders = opts.sort_folders.clone().unwrap_or_else(|| sort_cfg.folders.clone());
        let explicit_root = opts.output_folder.as_deref().map(str::trim).filter(|f| !f.is_empty());
        let (base_dir, sorted_into, sort_fallback) = if should_sort {
            let root = explicit_root.map(PathBuf::from).unwrap_or_else(|| self.default_dir.clone());
            let included_files: Vec<crate::sort::PreviewFile> = r
                .files
                .iter()
                .filter(|f| {
                    only_files
                        .as_ref()
                        .map(|inc| inc.contains(&(f.index as usize)))
                        .unwrap_or(true)
                })
                .map(|f| crate::sort::PreviewFile {
                    name: f.path.clone(),
                    size: f.length,
                })
                .collect();
            let chosen_type = pick_type_folder(&sort_folders, opts.category.as_deref(), &included_files);
            match chosen_type {
                Some(ref folder_name) => {
                    let (dir, into, fb) = crate::relocate::resolve_type_subfolder(&root, folder_name)
                        .map_err(|e| {
                            let (code, msg) = classify_runtime_error(&format!("{e:#}"));
                            EngineError::new(code, msg)
                        })?;
                    (Some(dir), into, fb)
                }
                None => (explicit_root.map(PathBuf::from), None, false),
            }
        } else {
            (explicit_root.map(PathBuf::from), None, false)
        };
        // The folder librqbit will write in. With no folder given it uses its default folder, plus the torrent's
        // name for a torrent with several files, the way `subfolder_for` does.
        let explicit = base_dir.is_some();
        let dir = match subfolder_for(&r.name, r.file_count) {
            Some(s) if !opts.folder_exact => base_dir.unwrap_or_else(|| self.default_dir.clone()).join(s),
            _ => base_dir.unwrap_or_else(|| self.default_dir.clone()),
        };
        // Skipped files are never opened, so they don't count.
        let included: Vec<(String, u64)> = r
            .files
            .iter()
            .filter(|f| only_files.as_ref().is_none_or(|o| o.contains(&(f.index as usize))))
            .map(|f| (f.path.clone(), f.length))
            .collect();
        let rel: Vec<String> = included.iter().map(|(p, _)| p.clone()).collect();
        let indexed: Vec<(u32, String, u64)> = r
            .files
            .iter()
            .filter(|f| only_files.as_ref().is_none_or(|o| o.contains(&(f.index as usize))))
            .map(|f| (f.index as u32, f.path.clone(), f.length))
            .collect();
        // The included files are claimed from the first look at them until librqbit has opened them, the same claim a
        // take-over (of another torrent, or a file link) holds while it swaps a file. Whichever comes second waits, so
        // librqbit never opens a file in the middle of a swap and a swap never starts under an add that has looked.
        // Refused here, no file is opened, held or written; only the type folder the add sorts into may exist by now.
        // The add can be tried again once the other one ends (`run_pending` does that on its own).
        let keys: Vec<String> = rel.iter().map(|p| crate::takeover::claim_key(&dir.join(p))).collect();
        let Some(_claim) = crate::takeover::claim(keys) else {
            return Err(files_busy());
        };
        // Looked at by name and size before librqbit opens anything: the counts for the sheet, and which files are
        // Maglev's own (their check result decides below whether the torrent may start).
        let (existing, own) = existing_in(&dir, &indexed, &can_open_for_write);
        // Files left by an earlier install belong to another UID (Android 11+) and can't be opened for writing.
        // A file longer than the torrent's would be cut to the torrent's length by librqbit before any piece is
        // checked, losing whatever was at its end. Either way the torrent waits for the user's choice; it never
        // moves to another folder, starts over or touches the file on its own.
        let hold = if foreign_file_in(&dir, &rel, &can_open_for_write) {
            Some(None)
        } else if longer_file_in(&dir, &included) {
            Some(Some(HOLD_LONGER))
        } else {
            None
        };
        if let Some(reason) = hold {
            self.hold_for_choice(r, opts, &dir, sorted_into, sort_fallback, reason, existing)?;
            return Ok(AddOutcome::Held);
        }
        // Looked up before librqbit opens anything (it reuses files already there): a batch's Undo deletes the files
        // only when none was there, so it never removes files that were on disk before this add.
        let were_there = rel.iter().any(|p| dir.join(p).exists());
        // The files that were already Maglev's are judged once librqbit's check has ended: until then the planner
        // leaves the torrent alone (`gate`), so nothing is written over a file that matches nothing before the
        // user is asked.
        self.meta.lock().update(&r.info_hash.to_ascii_lowercase(), |m| {
            m.files_were_there = Some(were_there);
            // Another app's files a take-over left are known not to match: asked about with the gate's own verdict, or
            // at once when there is nothing of Maglev's to check.
            if own.is_empty() && !opts.foreign_left.is_empty() {
                m.health = Some(HEALTH_FILES_MISMATCH.to_string());
                m.queued = false;
            }
            m.gate = own;
            m.ready = None;
            m.mismatch = opts.foreign_left.clone();
        });
        // The checked folder is always passed. librqbit would pick its own for a torrent with spaces around its name
        // (it keeps them, `subfolder_for` trims them) or with no name at all (it uses the longest file's name), and
        // the files must be written in the folder that was checked.
        let output_folder = Some(dir.to_string_lossy().into_owned());
        let add_opts = AddTorrentOptions {
            // Always added paused; the planner starts it when a slot is free.
            paused: true,
            // Reuse files that are already on disk instead of failing.
            overwrite: true,
            only_files,
            output_folder,
            // The magnet's `ws` links and the file's own `url-list`, both filtered. `replace_web_seeds` makes this list
            // the only one, so an unfiltered `url-list` inside the bytes is never merged back in.
            web_seeds: Some(web_seeds_for(&r.web_seeds, &r.torrent_bytes)),
            replace_web_seeds: true,
            keep_missing_files: opts.keep_missing_files,
            ..Default::default()
        };
        match self
            .session
            .add_torrent(AddTorrent::from_bytes(r.torrent_bytes.clone()), Some(add_opts))
            .await
        {
            Ok(AddTorrentResponse::Added(_, handle)) => {
                if let Some(p) = planned {
                    handle.set_file_priority_order(p.order);
                    self.remember_first_files(&r.info_hash, p.first);
                }
                if opts.down_limit_bps.is_some() || opts.up_limit_bps.is_some() {
                    self.remember_limits(
                        &r.info_hash,
                        TorrentLimits::new(
                            opts.down_limit_bps.unwrap_or(0),
                            opts.up_limit_bps.unwrap_or(0),
                        ),
                    );
                }
                // Covers limits given with the add and limits stored while a magnet was still resolving.
                self.apply_saved_limits(&r.info_hash, &handle);
                self.apply_no_seed(&r.info_hash, &handle);
                Ok(AddOutcome::Added { sorted_into, sort_fallback })
            }
            Ok(AddTorrentResponse::AlreadyManaged(_, _)) => {
                Err(EngineError::duplicate(r.info_hash.clone()))
            }
            Ok(AddTorrentResponse::ListOnly(_)) => {
                Err(EngineError::internal("Unexpected answer while adding the torrent"))
            }
            Err(e) => Err(classify_add_error(&format!("{e:#}"))),
        }
    }

    /// Keeps a torrent out of the session until the user chooses a folder, because `dir` holds its files
    /// from an earlier install, or (`reason` `longer`) a file of the same name that is bigger than the torrent's. Its `.torrent` is saved under `<sessionDir>/held/` and its record becomes a
    /// pending entry tagged `files_foreign`, stopped. Nothing in `dir` is opened, created or moved.
    /// The type folder it was sorted into is recorded now, because the add that follows the user's choice
    /// uses the folder as it is and doesn't sort again; the copy to a picked storage folder still needs it.
    /// Lock order: the meta lock only, released before `save_meta` writes the file.
    fn hold_for_choice(
        &self,
        r: &Resolved,
        opts: &AddOptions,
        dir: &Path,
        sorted_into: Option<String>,
        sort_fallback: bool,
        reason: Option<&str>,
        existing: ExistingFiles,
    ) -> Result<(), EngineError> {
        let id = r.info_hash.to_ascii_lowercase();
        let path = held_torrent_path(&self.session_dir, &id);
        write_atomic(&path, &r.torrent_bytes)
            .map_err(|_| EngineError::internal("Maglev couldn't save this torrent. Try again."))?;
        let pending = PendingAdd {
            source: path.to_string_lossy().into_owned(),
            name: Some(r.name.clone()),
            only_files: opts.only_files.clone(),
            output_folder: Some(dir.to_string_lossy().into_owned()),
            sequential: opts.sequential,
            file_priorities: opts.file_priorities.clone(),
            error: None,
            // The folder is already decided (type folder included); sorting again would change it.
            sort: Some(false),
            category: None,
            sort_folders: None,
            folder_exact: true,
            foreign_left: Vec::new(),
            total_bytes: r.total_bytes,
        };
        {
            let mut meta = self.meta.lock();
            if !meta.contains(&id) {
                meta.insert(&id, TorrentMeta { added_at: now_secs(), timing: Timing::new(), ..Default::default() });
            }
            meta.update(&id, |m| {
                m.pending = Some(pending);
                m.health = Some(HEALTH_FILES_FOREIGN.to_string());
                m.hold_reason = reason.map(str::to_string);
                m.existing = Some(existing);
                m.paused_by = Some(HEALTH_FILES_FOREIGN.to_string());
                m.queued = false;
                m.resolving_since_ms = None;
                m.sorted_into = sorted_into;
                m.sort_fallback = sort_fallback;
            });
        }
        if opts.down_limit_bps.is_some() || opts.up_limit_bps.is_some() {
            self.remember_limits(
                &id,
                TorrentLimits::new(opts.down_limit_bps.unwrap_or(0), opts.up_limit_bps.unwrap_or(0)),
            );
        }
        self.save_meta();
        Ok(())
    }

    pub(crate) fn is_known(&self, id: &str, hash: Id20) -> bool {
        self.find(hash).is_some() || self.meta.lock().contains(id)
    }

    /// Add from the app. A torrent a debrid job already fetches is refused: two copies of the same download would
    /// fight for the same files.
    pub fn add_torrent(
        self: &Arc<Self>,
        source: &str,
        options_json: &str,
    ) -> Result<AddResult, EngineError> {
        crate::debrid::host::refuse_if_debrid_owns(&self.debrid, source)?;
        let r = self.add_torrent_with(source, options_json, true);
        // The tick pass starts queued torrents: run it now rather than at the next second.
        self.tick_wake.notify_one();
        r
    }

    /// The add itself, without the debrid check: "Download with Maglev instead" hands a job's own torrent over while
    /// that job still holds the hash.
    pub(crate) fn add_torrent_unchecked(
        self: &Arc<Self>,
        source: &str,
        options_json: &str,
    ) -> Result<AddResult, EngineError> {
        self.add_torrent_with(source, options_json, false)
    }

    /// `check_debrid`: a .torrent file or web address shows its hash only once read, so the debrid check for those
    /// runs here, after the metainfo is parsed (a magnet's hash was checked before).
    fn add_torrent_with(
        self: &Arc<Self>,
        source: &str,
        options_json: &str,
        check_debrid: bool,
    ) -> Result<AddResult, EngineError> {
        let mut opts: AddOptions = if options_json.trim().is_empty() || options_json.trim() == "null" {
            AddOptions::default()
        } else {
            serde_json::from_str(options_json)
                .map_err(|_| EngineError::internal("The download options couldn't be read"))?
        };
        if opts.sort.is_none() {
            opts.sort = Some(self.config.lock().sort_by_type.enabled);
        }
        opts.stats = opts.stats.take().and_then(|t| t.cleaned());
        let src = parse_source(source)?;
        let now = now_secs();

        let initial_meta = |pending: Option<PendingAdd>| TorrentMeta {
            // A magnet starts its metadata lookup now.
            resolving_since_ms: pending.as_ref().map(|_| now_ms()),
            added_at: now,
            paused_by: if opts.paused {
                Some(PAUSED_BY_USER.to_string())
            } else {
                None
            },
            queued: !opts.paused,
            sequential: opts.sequential,
            pending,
            timing: Timing::new(),
            stats: opts.stats.clone(),
            ..Default::default()
        };

        match &src {
            Source::Magnet(m) => {
                let (id, hash) = Self::parse_id(&m.info_hash)?;
                if self.is_known(&id, hash) {
                    let merged = self.merge_duplicate_trackers(&id, &m.trackers);
                    return Err(EngineError::duplicate_merged(id, merged));
                }
                let pending = PendingAdd {
                    source: source.trim().to_string(),
                    name: m.name.clone(),
                    only_files: opts.only_files.clone(),
                    output_folder: opts.output_folder.clone(),
                    sequential: opts.sequential,
                    file_priorities: opts.file_priorities.clone(),
                    error: None,
                    sort: opts.sort,
                    category: opts.category.clone(),
                    sort_folders: (opts.sort == Some(true))
                        .then(|| self.config.lock().sort_by_type.folders.clone()),
                    folder_exact: false,
                    foreign_left: Vec::new(),
                    total_bytes: 0,
                };
                self.meta.lock().insert(&id, initial_meta(Some(pending.clone())));
                self.save_meta();
                if opts.down_limit_bps.is_some() || opts.up_limit_bps.is_some() {
                    self.remember_limits(
                        &id,
                        TorrentLimits::new(
                            opts.down_limit_bps.unwrap_or(0),
                            opts.up_limit_bps.unwrap_or(0),
                        ),
                    );
                }
                self.spawn_pending(id.clone(), pending);
                Ok(AddResult {
                    info_hash: id.clone(),
                    id,
                    needs_choice: None,
                    hold_reason: None,
                    existing: None,
                })
            }
            Source::Url(_) | Source::File(_) => {
                let resolved = self.run(
                    Duration::from_secs(50),
                    self.resolve_source(&src, source, Some(Duration::from_secs(45))),
                )??;
                let (id, hash) = Self::parse_id(&resolved.info_hash)?;
                if check_debrid && self.debrid.has_hash(&id) {
                    return Err(EngineError::duplicate_in_debrid(id));
                }
                if self.is_known(&id, hash) {
                    let urls = announce_urls_from_torrent(&resolved.torrent_bytes);
                    let merged = self.merge_duplicate_trackers(&id, &urls);
                    return Err(EngineError::duplicate_merged(id, merged));
                }
                self.meta.lock().insert(&id, initial_meta(None));
                self.save_meta();
                let added = self
                    .run(Duration::from_secs(60), self.add_resolved(&resolved, &opts))
                    .and_then(|r| r);
                let held = match added {
                    Ok(AddOutcome::Added { sorted_into, sort_fallback }) => {
                        self.meta.lock().update(&id, |m| {
                            m.sorted_into = sorted_into;
                            m.sort_fallback = sort_fallback;
                        });
                        self.save_meta();
                        false
                    }
                    Ok(AddOutcome::Held) => true,
                    Err(e) => {
                        self.meta.lock().remove(&id);
                        self.save_meta();
                        return Err(e);
                    }
                };
                let _ = self.run(OP_TIMEOUT, self.tick_soon());
                let (hold_reason, existing) = if held {
                    let meta = self.meta.lock();
                    (meta.get(&id).and_then(hold_reason_of), meta.get(&id).and_then(existing_of))
                } else {
                    (None, None)
                };
                Ok(AddResult {
                    info_hash: id.clone(),
                    id,
                    needs_choice: held.then(|| HEALTH_FILES_FOREIGN.to_string()),
                    hold_reason,
                    existing,
                })
            }
        }
    }

    /// The task is spawned and registered under the `pending_tasks` lock, so `delete` either finds it and
    /// aborts it or ran before it and removed the record, which `run_pending` checks for. The task's own
    /// clean-up waits for the same lock, so it can't run before the registration it undoes.
    pub(super) fn spawn_pending(self: &Arc<Self>, id: String, pending: PendingAdd) {
        let me = self.clone();
        let task_id = id.clone();
        let mut tasks = self.pending_tasks.lock();
        let jh = self.handle.spawn(async move {
            me.run_pending(id, pending).await;
        });
        tasks.insert(task_id, jh);
    }

    /// True while the record still waits for this very add: removed (the user deleted it) or given another
    /// source or folder means this run is stale and must not add anything.
    fn pending_still_wanted(&self, id: &str, pending: &PendingAdd) -> bool {
        self.meta.lock().get(id).and_then(|m| m.pending.as_ref()).is_some_and(|p| {
            p.source == pending.source
                && p.output_folder == pending.output_folder
                && p.folder_exact == pending.folder_exact
        })
    }

    async fn run_pending(self: Arc<Self>, id: String, pending: PendingAdd) {
        let outcome: Result<AddOutcome, EngineError> = async {
            let src = parse_source(&pending.source)?;
            // Counts the peers the DHT returns, so the pending row can say how many it has found.
            // Dropped when the lookup ends or the task is aborted. Keyed by the pending id (the normalised hex
            // hash), which is what the pending row looks the count up by; a base32 magnet's own hash differs.
            let _lookup = match &src {
                Source::Magnet(_) => Some(self.begin_resolve(&id)?),
                _ => None,
            };
            // No time limit: DHT and trackers keep looking until the user deletes the entry.
            let resolved = self.resolve_source(&src, &pending.source, None).await?;
            let opts = AddOptions {
                only_files: pending.only_files.clone(),
                paused: false,
                output_folder: pending.output_folder.clone(),
                sequential: pending.sequential,
                file_priorities: pending.file_priorities.clone(),
                // Limits for a magnet were saved to the sidecar when it was added.
                down_limit_bps: None,
                up_limit_bps: None,
                sort: pending.sort,
                category: pending.category.clone(),
                stats: None,
                sort_folders: pending.sort_folders.clone(),
                folder_exact: pending.folder_exact,
                foreign_left: pending.foreign_left.clone(),
                // Only an add that Kotlin follows with a read of the folder's files asks for this, and a pending add
                // has no such read after it.
                keep_missing_files: false,
            };
            // Another transfer holding one of these files is a wait, not an error: tried again, a little later each
            // time, until it lets go. Removed, or answered differently, meanwhile: add nothing.
            let mut wait = PENDING_BUSY_FIRST_WAIT;
            loop {
                if !self.pending_still_wanted(&id, &pending) {
                    return Err(EngineError::not_found());
                }
                match self.add_resolved(&resolved, &opts).await {
                    Err(e) if is_files_busy(&e) => {
                        tokio::time::sleep(wait).await;
                        wait = (wait * 2).min(PENDING_BUSY_MAX_WAIT);
                    }
                    other => break other,
                }
            }
        }
        .await;
        let mut held_copy: Option<PathBuf> = None;
        {
            let mut meta = self.meta.lock();
            match outcome {
                // Held for the user's folder choice: `hold_for_choice` already wrote the record.
                Ok(AddOutcome::Held) => {}
                Ok(AddOutcome::Added { sorted_into, sort_fallback }) => {
                    meta.update(&id, |m| {
                        m.pending = None;
                        m.resolving_since_ms = None;
                        // `add_resolved` may just have asked about files a take-over found different (nothing of
                        // Maglev's left to check): that question must survive, or the torrent would count as done
                        // with nothing selected.
                        if m.health.as_deref() != Some(HEALTH_FILES_MISMATCH) {
                            m.health = None;
                        }
                        // A folder the user picked for a held torrent isn't sorted again; the type folder
                        // recorded when it was held stays, so the copy to a storage folder still uses it.
                        if !pending.folder_exact {
                            m.sorted_into = sorted_into;
                            m.sort_fallback = sort_fallback;
                        }
                    });
                    // A torrent that was held is in the session now; its saved copy is no longer needed.
                    let held = held_torrent_path(&self.session_dir, &id);
                    if Path::new(&pending.source) == held.as_path() {
                        held_copy = Some(held);
                    }
                }
                Err(e) if e.code == ErrorCode::Duplicate => {
                    meta.update(&id, |m| {
                        m.pending = None;
                        m.resolving_since_ms = None;
                    });
                }
                Err(e) => {
                    meta.update(&id, |m| {
                        // Only the add this run was for gets its error; a stale run leaves the record alone.
                        let same = |p: &PendingAdd| p.source == pending.source && p.output_folder == pending.output_folder;
                        if let Some(p) = m.pending.as_mut().filter(|p| same(p)) {
                            p.error = Some(ErrorInfo {
                                code: e.code,
                                message: e.message.clone(),
                            });
                        }
                    });
                }
            }
        }
        // File work only once the meta lock is released.
        if let Some(held) = held_copy {
            let _ = std::fs::remove_file(&held);
        }
        self.save_meta();
        // Only this task's own entry: a folder answer may already have started the next add under this id.
        let me = tokio::task::try_id();
        let mut tasks = self.pending_tasks.lock();
        if tasks.get(&id).is_some_and(|t| Some(t.id()) == me) {
            tasks.remove(&id);
        }
    }

    pub(super) fn resume_pending_adds(self: &Arc<Self>) {
        let todo: Vec<(String, PendingAdd)> = {
            let meta = self.meta.lock();
            meta.data
                .torrents
                .iter()
                .filter_map(|(id, m)| m.pending.clone().map(|p| (id.clone(), p)))
                .collect()
        };
        for (id, mut p) in todo {
            let in_session = Self::parse_id(&id)
                .ok()
                .and_then(|(_, h)| self.find(h))
                .is_some();
            if in_session {
                self.meta.lock().update(&id, |m| {
                    m.pending = None;
                    m.resolving_since_ms = None;
                });
                continue;
            }
            // Held for the user's folder choice: it waits, untouched, until the user answers.
            let held = self
                .meta
                .lock()
                .get(&id)
                .map(|m| m.health.as_deref() == Some(HEALTH_FILES_FOREIGN))
                .unwrap_or(false);
            if held {
                continue;
            }
            p.error = None;
            // The lookup starts over, so its clock does too. A magnet that had given up (`no_peers`)
            // stays quiet until the user or the hourly retry asks again.
            let given_up = self
                .meta
                .lock()
                .get(&id)
                .map(|m| m.health.as_deref() == Some(HEALTH_NO_PEERS))
                .unwrap_or(false);
            // A restart inside the ten minute window keeps the clock; otherwise a magnet on a phone whose
            // engine restarts every few minutes would never reach `no_peers`.
            let timeout_secs = self.config.lock().peer_timeout_secs;
            self.meta.lock().update(&id, |m| {
                m.pending = Some(p.clone());
                if !given_up {
                    m.resolving_since_ms = Some(carry_resolving_since(
                        m.resolving_since_ms,
                        now_ms(),
                        peer_timeout_ms(timeout_secs),
                    ));
                }
            });
            if !given_up {
                self.spawn_pending(id, p);
            }
        }
    }
}

impl MaglevEngine {
    /// Runs `op` on a torrent while it is paused. A live torrent is paused first and started again
    /// afterwards, under the tick lock, as `remove_files` does. A torrent that is checking or in error
    /// is `INVALID_STATE`.
    pub(super) async fn with_paused<T, E: std::fmt::Display>(
        &self,
        id: &str,
        h: &Handle20,
        op: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, EngineError> {
        let _tick = self.tick_lock.lock().await;
        self.reject_if_moving(id)?;
        let was_live = match h.stats().state {
            TorrentStatsState::Live => true,
            TorrentStatsState::Paused => false,
            _ => {
                return Err(EngineError::new(
                    ErrorCode::InvalidState,
                    "Wait until the torrent has been checked.",
                ))
            }
        };
        if was_live {
            // librqbit restarts its upload counter when a torrent goes live again.
            let uploaded_now = h.stats().uploaded_bytes;
            self.meta.lock().update(id, |m| {
                let (_, base, last) = uploaded_total(m.uploaded_base, m.last_uploaded_seen, uploaded_now);
                m.uploaded_base = base;
                m.last_uploaded_seen = last;
            });
            self.session.pause(h).await.map_err(|e| {
                let (code, message) = classify_runtime_error(&format!("{e:#}"));
                EngineError::new(code, message)
            })?;
        }
        let result = op();
        if was_live {
            if let Err(e) = self.session.unpause(h).await {
                warn!("could not restart the torrent: {e:#}");
                self.meta.lock().update(id, |m| {
                    if m.paused_by.is_none() {
                        m.queued = true;
                    }
                });
            } else {
                self.repause_if_held(id, h).await;
            }
        }
        result.map_err(|e| {
            let (code, message) = classify_runtime_error(&format!("{e:#}"));
            if code == ErrorCode::Internal {
                EngineError::internal("Couldn't change those files. Try again in a moment.")
            } else {
                EngineError::new(code, message)
            }
        })
    }

    /// `nativeResolveFiles`: what the user chose for files that went missing or changed, and the
    /// Needs your choice answers. `stop`, `again` (Use same folder), `folder` (Pick a folder),
    /// `recheck` (for changed files) and `skip_mismatch` / `replace_mismatch` (files that were there and don't match). A torrent held before it was added takes only `folder`.
    pub fn resolve_files(
        self: &Arc<Self>,
        id: &str,
        action: &str,
        indices_json: &str,
        dir: &str,
    ) -> Result<(), EngineError> {
        let (id, hash) = Self::parse_id(id)?;
        let Some(h) = self.find(hash) else {
            return self.resolve_held(&id, action, dir);
        };
        let busy = |why: &str| EngineError::new(ErrorCode::InvalidState, why);
        if self.moves.lock().contains_key(&id) {
            return Err(busy("This torrent is moving. Wait for the move to finish."));
        }
        if matches!(rq_state(&h.stats()), RqState::Initializing { .. }) {
            return Err(busy("Wait until the torrent has been checked."));
        }
        let bad_indices = || EngineError::new(ErrorCode::InvalidArgument, "The file choices couldn't be read");
        let parse_indices = || -> Result<Vec<u32>, EngineError> {
            let v: Vec<u32> = serde_json::from_str(indices_json).map_err(|_| bad_indices())?;
            if v.is_empty() {
                return Err(EngineError::new(ErrorCode::InvalidArgument, "Pick at least one file"));
            }
            Ok(v)
        };
        match action {
            "stop" => {
                // The remove-file path; a file that is already gone is not an error.
                let indices = parse_indices()?;
                let json = serde_json::to_string(&indices).map_err(|_| bad_indices())?;
                self.remove_files(&id, &json)?;
                let stats = h.stats();
                let judged = self.judge_files(&id, &h, &stats).map(|(_, states)| states);
                let found = judged.as_deref().and_then(rollup);
                self.set_meta_health(&id, found);
                // An answer: the count starts again from the files still gone, without the ones just removed.
                let still: Vec<u32> = judged
                    .iter()
                    .flatten()
                    .filter(|(_, s)| *s == FileState::Missing)
                    .map(|(i, _)| *i)
                    .collect();
                self.meta.lock().update(&id, |m| {
                    m.missing.clear();
                    grow_missing(m, &still);
                });
                self.save_meta();
            }
            "again" => {
                let indices = parse_indices()?;
                let set = self.valid_file_set(&h, &indices)?;
                self.run(DELETE_TIMEOUT, self.with_paused(&id, &h, || h.forget_files_data(&set)))??;
                // Progress went down on purpose; the snapshot of those files is stale.
                // A resume that found the files gone left a FILES_MISSING error behind; the planner
                // never restarts an errored torrent, so it would stay stopped after "Download again".
                // The tag, the count and the pause the tag left go in one update, so no tick sees the torrent let go
                // while still tagged. A seed-limit stop goes too (waived until finished again); a pause by the user
                // stays (`release_for_download`).
                self.meta.lock().update(&id, |m| {
                    m.max_progress_bytes = 0;
                    if m.last_error.as_ref().map(|e| e.code) == Some(ErrorCode::FilesMissing) {
                        m.last_error = None;
                    }
                    m.health = None;
                    m.lost_files.clear();
                    m.missing.clear();
                    release_for_download(m);
                });
                self.save_meta();
                self.forget_file_snapshot(&id);
            }
            "folder" => {
                self.refuse_folder_change_if_debrid_owns(&id)?;
                let picked = picked_dir(dir)?;
                let current = h.output_folder().to_path_buf();
                let (is_mismatch, mismatch) = {
                    let meta = self.meta.lock();
                    match meta.get(&id).filter(|m| m.health.as_deref() == Some(HEALTH_FILES_MISMATCH)) {
                        Some(m) => (true, m.mismatch.clone()),
                        None => (false, Vec::new()),
                    }
                };
                let mut only: Option<HashSet<usize>> = h.only_files().map(|o| o.into_iter().collect());
                let mut restored_only: Option<Vec<usize>> = None;
                if is_mismatch && !mismatch.is_empty() {
                    let set = self.valid_file_set(&h, &mismatch)?;
                    if let Some(ref mut o) = only {
                        if !set.is_subset(o) {
                            o.extend(set.iter().copied());
                            let mut sorted: Vec<usize> = o.iter().copied().collect();
                            sorted.sort_unstable();
                            restored_only = Some(sorted);
                        }
                    }
                }
                let (file_count, rel) = h
                    .with_metadata(|md| {
                        let rel: Vec<String> = md
                            .file_infos
                            .iter()
                            .enumerate()
                            .filter(|(i, fi)| !fi.attrs.padding && only.as_ref().is_none_or(|o| o.contains(i)))
                            .map(|(_, fi)| fi.relative_filename.to_string_lossy().into_owned())
                            .collect();
                        (md.file_infos.len(), rel)
                    })
                    .map_err(|_| busy("Wait until the torrent has been checked."))?;
                let name = h.name().unwrap_or_default();
                let target = choose_torrent_dir(&picked, &name, file_count, &rel, &|p| p.exists());
                if target == current {
                    if is_mismatch {
                        return Err(EngineError::new(
                            ErrorCode::Permission,
                            "That folder holds the old files. Pick a different folder.",
                        ));
                    }
                    // The same folder helps only once the files are back; otherwise the choice stays open.
                    let stats = h.stats();
                    let still_gone = self
                        .judge_files(&id, &h, &stats)
                        .map(|(_, states)| states.iter().any(|(_, s)| *s == FileState::Missing))
                        .unwrap_or(true);
                    if still_gone {
                        return Err(EngineError::new(
                            ErrorCode::FilesMissing,
                            "Those files still aren't in that folder.",
                        ));
                    }
                    self.run(DELETE_TIMEOUT, self.recheck_async(&id, hash, &h, None, None, false))??;
                } else {
                    // Checked like an add: never write into an earlier install's files or a folder Maglev
                    // can't write, so the torrent is never left without a folder.
                    if foreign_file_in(&target, &rel, &can_open_for_write) {
                        return Err(foreign_folder_error());
                    }
                    probe_writable(&target).map_err(|_| {
                        EngineError::new(ErrorCode::Permission, "Maglev can't write to that folder. Pick another one.")
                    })?;
                    // Same as Move without copying: add the torrent back at the new folder and check it, so
                    // pieces already there are kept. The old files stay where they are.
                    self.run(
                        DELETE_TIMEOUT,
                        self.recheck_async(
                            &id,
                            hash,
                            &h,
                            Some(target.to_string_lossy().into_owned()),
                            restored_only,
                            false,
                        ),
                    )??;
                    let old = current.to_string_lossy().into_owned();
                    self.meta.lock().update(&id, |m| {
                        m.old_folder = Some(old);
                        m.health = None;
                        m.mismatch.clear();
                        m.kept_aside.clear();
                        m.ready = None;
                        if m.paused_by.as_deref() == Some(HEALTH_FILES_MISMATCH) {
                            m.paused_by = None;
                            m.queued = true;
                        }
                    });
                }
                self.set_meta_health(&id, None);
            }
            "recheck" => {
                self.run(DELETE_TIMEOUT, self.recheck_async(&id, hash, &h, None, None, true))??;
                self.set_meta_health(&id, None);
            }
            // The answer to `files_mismatch`: files that were there and match nothing. Skip them leaves them exactly
            // as they are and downloads the rest; Replace deletes them and downloads them fresh.
            "skip_mismatch" | "replace_mismatch" => {
                let mismatch: Vec<u32> = {
                    let meta = self.meta.lock();
                    match meta.get(&id).filter(|m| m.health.as_deref() == Some(HEALTH_FILES_MISMATCH)) {
                        Some(m) => m.mismatch.clone(),
                        None => return Err(busy("Nothing here is waiting for a choice.")),
                    }
                };
                let set = self.valid_file_set(&h, &mismatch)?;
                if action == "skip_mismatch" {
                    let only: Option<HashSet<usize>> = h.only_files().map(|o| o.into_iter().collect());
                    let keep: HashSet<usize> = h
                        .with_metadata(|md| {
                            md.file_infos
                                .iter()
                                .enumerate()
                                .filter(|(i, fi)| !fi.attrs.padding && only.as_ref().is_none_or(|o| o.contains(i)) && !set.contains(i))
                                .map(|(i, _)| i)
                                .collect()
                        })
                        .map_err(|_| busy("Wait until the torrent has been checked."))?;
                    self.run(OP_TIMEOUT, async {
                        self.session.update_only_files(&h, &keep).await.map_err(|_| {
                            EngineError::internal("Couldn't skip those files right now. Try again in a moment.")
                        })
                    })??;
                } else {
                    // The torrent forgets what it held of them and lets go of the files; the old bytes are then deleted
                    // here, so nothing of the file that matched nothing is left to be mistaken for a download.
                    let folder = h.output_folder().to_path_buf();
                    let names: Vec<PathBuf> = h
                        .with_metadata(|md| {
                            set.iter().filter_map(|i| md.file_infos.get(*i)).map(|fi| fi.relative_filename.clone()).collect()
                        })
                        .map_err(|_| busy("Wait until the torrent has been checked."))?;
                    self.run(
                        DELETE_TIMEOUT,
                        self.with_paused(&id, &h, || -> Result<(), String> {
                            h.forget_files_data(&set).map_err(|e| format!("{e:#}"))?;
                            for rel in &names {
                                match std::fs::remove_file(folder.join(rel)) {
                                    Ok(()) => {}
                                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                                    Err(e) => return Err(e.to_string()),
                                }
                            }
                            Ok(())
                        }),
                    )??;
                    // Another app's file a take-over left was kept out of the torrent; now that it is gone it downloads.
                    let only: Option<HashSet<usize>> = h.only_files().map(|o| o.into_iter().collect());
                    if let Some(only) = only.filter(|o| !set.is_subset(o)) {
                        let all: HashSet<usize> = only.union(&set).copied().collect();
                        self.run(OP_TIMEOUT, async {
                            self.session.update_only_files(&h, &all).await.map_err(|_| {
                                EngineError::internal("Couldn't add those files back right now. Try again in a moment.")
                            })
                        })??;
                    }
                    self.forget_file_snapshot(&id);
                }
                self.meta.lock().update(&id, |m| {
                    m.health = None;
                    m.mismatch.clear();
                    m.kept_aside.clear();
                    // The planner paused it under this tag; clearing the tag lets it queue again.
                    if m.paused_by.as_deref() == Some(HEALTH_FILES_MISMATCH) {
                        m.paused_by = None;
                        m.queued = true;
                    }
                });
                self.save_meta();
            }
            _ => {
                return Err(EngineError::new(
                    ErrorCode::InvalidArgument,
                    "That isn't something Maglev can do with these files",
                ))
            }
        }
        let _ = self.run(OP_TIMEOUT, self.tick_soon());
        Ok(())
    }

    /// Pick a folder for a torrent held before it was added (`files_foreign`). The chosen folder is
    /// checked like an add: the same folder again, or an earlier install's files there, keep it held and
    /// answer `PERMISSION`, so the dialog can come back. Otherwise the torrent is added there and checked;
    /// the earlier install's files stay where they are.
    ///
    /// Lock order: the debrid store is asked first with no engine lock held; the meta lock is taken twice,
    /// briefly, and never across disk work. The second section re-checks that the torrent is still held with
    /// the same `.torrent` before it switches it, so two answers at once can't both add it.
    fn resolve_held(self: &Arc<Self>, id: &str, action: &str, dir: &str) -> Result<(), EngineError> {
        self.refuse_folder_change_if_debrid_owns(id)?;
        let (pending, longer) = {
            let meta = self.meta.lock();
            let m = meta.get(id).ok_or_else(EngineError::not_found)?;
            if m.health.as_deref() != Some(HEALTH_FILES_FOREIGN) {
                // Still known but no longer held: an earlier answer already gave it a folder and its add is
                // under way (it isn't in the session yet, so it came here).
                if m.pending.as_ref().is_some_and(|p| p.folder_exact) {
                    return Err(EngineError::new(ErrorCode::InvalidState, "This torrent already has a folder."));
                }
                return Err(EngineError::not_found());
            }
            (m.pending.clone().ok_or_else(EngineError::not_found)?, m.hold_reason.as_deref() == Some(HOLD_LONGER))
        };
        if action != "folder" {
            return Err(EngineError::new(ErrorCode::InvalidArgument, "Pick a folder for this torrent first."));
        }
        let picked = picked_dir(dir)?;
        let bytes = std::fs::read(&pending.source)
            .map_err(|_| EngineError::internal("This torrent's info is gone. Remove it and add it again."))?;
        let (name, file_count, files) = torrent_files(&bytes, &pending)?;
        let rel: Vec<String> = files.iter().map(|(p, _)| p.clone()).collect();
        let target = choose_torrent_dir(&picked, &name, file_count, &rel, &|p| p.exists());
        let old = pending.output_folder.clone().unwrap_or_default();
        // Picking the folder that holds the old files, or its parent (which lands in the same `<name>`
        // folder), would only meet the same files again.
        if target.as_path() == Path::new(&old) {
            let message = if longer {
                "That folder holds the bigger file. Pick a different folder."
            } else {
                "That folder holds the old files. Pick a different folder."
            };
            return Err(EngineError::new(ErrorCode::Permission, message));
        }
        if foreign_file_in(&target, &rel, &can_open_for_write) {
            return Err(foreign_folder_error());
        }
        if longer_file_in(&target, &files) {
            return Err(longer_folder_error());
        }
        probe_writable(&target)
            .map_err(|_| EngineError::new(ErrorCode::Permission, "Maglev can't write to that folder. Pick another one."))?;
        let source = pending.source.clone();
        let mut next = pending;
        next.output_folder = Some(target.to_string_lossy().into_owned());
        next.folder_exact = true;
        next.error = None;
        let mut switched = false;
        self.meta.lock().update(id, |m| {
            let still_held = m.health.as_deref() == Some(HEALTH_FILES_FOREIGN)
                && m.pending.as_ref().is_some_and(|p| p.source == source);
            if !still_held {
                return;
            }
            switched = true;
            m.pending = Some(next.clone());
            m.health = None;
            m.hold_reason = None;
            m.existing = None;
            if m.paused_by.as_deref() == Some(HEALTH_FILES_FOREIGN) {
                m.paused_by = None;
            }
            m.queued = true;
            m.old_folder = (!old.is_empty()).then(|| old.clone());
        });
        if !switched {
            return Err(EngineError::new(ErrorCode::InvalidState, "This torrent already has a folder."));
        }
        self.save_meta();
        self.spawn_pending(id.to_string(), next);
        Ok(())
    }

    /// A torrent a debrid job still fetches keeps its folder: the job's own downloads write there. A job that
    /// handed the torrent over ("Download directly") no longer counts, so a torrent held at that hand-over can
    /// still be given a folder. Asked with no engine lock held, because the debrid store takes its own lock and
    /// may call back into the engine.
    pub(super) fn refuse_folder_change_if_debrid_owns(&self, id: &str) -> Result<(), EngineError> {
        if self.debrid.owns_hash(id) {
            return Err(EngineError::new(
                ErrorCode::InvalidState,
                "A debrid service is downloading this torrent. Its folder can't change.",
            ));
        }
        Ok(())
    }

    /// The indices as a set, checked against the torrent's real (non-padding) files.
    fn valid_file_set(&self, h: &Handle20, indices: &[u32]) -> Result<HashSet<usize>, EngineError> {
        let valid: HashSet<usize> = h
            .with_metadata(|md| {
                md.file_infos
                    .iter()
                    .enumerate()
                    .filter(|(_, fi)| !fi.attrs.padding)
                    .map(|(i, _)| i)
                    .collect::<HashSet<usize>>()
            })
            .map_err(|_| EngineError::not_found())?;
        let mut set = HashSet::with_capacity(indices.len());
        for i in indices {
            let idx = *i as usize;
            if !valid.contains(&idx) {
                return Err(EngineError::new(
                    ErrorCode::InvalidArgument,
                    "One of those files isn't in the torrent",
                ));
            }
            set.insert(idx);
        }
        Ok(set)
    }
}
