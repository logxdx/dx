//! Command-line parsing. dx takes yt-dlp's and aria2's spellings of the same options where they don't clash, so a
//! command written for either mostly works unchanged.

use std::path::PathBuf;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Torrent,
    File,
    Stream,
    Site,
    Ftp,
    Sftp,
    Metalink,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Torrent => "torrent",
            Kind::File => "file",
            Kind::Stream => "stream",
            Kind::Site => "site",
            Kind::Ftp => "ftp",
            Kind::Sftp => "sftp",
            Kind::Metalink => "metalink",
        }
    }
}

/// One link with the per-link options an aria2 input file can give it.
#[derive(Clone, Debug, Default)]
pub struct Input {
    pub link: String,
    /// Mirrors of the same file (aria2: several URIs on one line, tab-separated).
    pub mirrors: Vec<String>,
    pub dir: Option<PathBuf>,
    pub out: Option<String>,
    pub checksum: Option<String>,
    pub files: Option<Vec<u32>>,
}

#[derive(Debug, Default, Clone)]
pub struct Opts {
    pub cmd: String,
    pub inputs: Vec<Input>,
    pub dir: Option<PathBuf>,
    /// yt-dlp output template, or the file name for a plain link.
    pub output: Option<String>,
    pub kind: Option<Kind>,
    pub files: Option<Vec<u32>>,
    pub format: Option<String>,
    pub quality: Option<String>,
    pub extract_audio: bool,
    pub audio_format: Option<String>,
    pub audio_quality: Option<String>,
    /// `-k`: keep the downloaded file after the audio was taken out of it.
    pub keep_video: bool,
    pub embed_metadata: bool,
    pub embed_thumbnail: bool,
    pub embed_subs: bool,
    /// None: with --embed-metadata (yt-dlp's default).
    pub embed_chapters: Option<bool>,
    pub sponsorblock_mark: Option<String>,
    pub sponsorblock_remove: Option<String>,
    pub sponsorblock_api: Option<String>,
    pub remux_video: Option<String>,
    pub exec: Vec<String>,
    pub max_tries: Option<u32>,
    pub retry_wait: Option<u32>,
    pub connect_timeout: Option<u32>,
    pub merge_format: Option<String>,
    pub segments: Option<u32>,
    pub stream_chunks: Option<u32>,
    pub headers: Vec<(String, String)>,
    pub user_agent: Option<String>,
    pub referer: Option<String>,
    pub cookies: Option<String>,
    pub cookies_from_browser: Option<String>,
    pub proxy: Option<String>,
    pub limit_bps: Option<u64>,
    pub timeout: Option<u64>,
    pub progress: Option<u64>,
    pub state: Option<PathBuf>,
    pub keep_state: bool,
    pub jobs: Option<u32>,
    pub checksum: Option<String>,
    pub seed_ratio: Option<f64>,
    pub seed_time_mins: Option<u32>,
    pub trackers: Vec<String>,
    pub listen_port: Option<u16>,
    pub upnp: bool,
    /// FTPS: extra trusted CAs (PEM), or no certificate check at all.
    pub ca_certificate: Option<PathBuf>,
    pub insecure: bool,
    // Site extraction.
    pub playlist_items: Option<String>,
    pub playlist_start: Option<usize>,
    pub playlist_end: Option<usize>,
    pub flat_playlist: bool,
    pub yes_playlist: bool,
    pub dump_json: bool,
    pub dump_single_json: bool,
    pub get_url: bool,
    pub list_formats: bool,
    pub print: Vec<String>,
    pub simulate: bool,
    pub write_info_json: bool,
    pub write_subs: bool,
    pub write_auto_subs: bool,
    pub sub_langs: Option<String>,
    pub sub_format: Option<String>,
    pub write_thumbnail: bool,
    pub write_description: bool,
    pub skip_download: bool,
    pub no_overwrites: bool,
    pub match_title: Option<String>,
    // `dx serve`.
    pub rpc_port: Option<u16>,
    pub rpc_secret: Option<String>,
    pub rpc_listen_all: bool,
}

pub const USAGE: &str = "\
dx: download anything. Torrents, magnets, file links (HTTP, FTP/FTPS, SFTP, mirrors, Metalink), HLS/DASH streams
and video sites, in Rust. Every call prints one JSON object on stdout.

USAGE
  dx [get] <link>... [options]    Download and wait until done
  dx info  <link> [options]       What a link holds: torrent files, stream qualities, a site's formats
  dx serve [--rpc-listen-port N]  aria2-compatible JSON-RPC server, HTTP and WebSocket (aria2.addUri, ...)
  dx mux <video> <audio> <out>    Join a video and an audio file without re-encoding (mp4 or webm)
  dx mux <in> <out>               Rewrap without re-encoding (TS, MP4, MKV/WebM in; mp4, mkv or webm out)
  dx audio <file> [--audio-format F] [--audio-quality Q] [--embed-metadata]
                                  Take the audio out of a media file: copied, or converted in Rust
  dx extractors | version

LINKS
  magnet:, 40-hex hash, .torrent path or URL -> torrent   .meta4/.metalink -> metalink
  ftp:// -> FTP   ftps:// -> FTPS (implicit TLS on 990, AUTH TLS on any other port)   ftpes:// -> explicit FTPS
  sftp://[user[:pass]@]host[:port]/path -> SFTP (password, ~/.ssh/id_* keys or ssh-agent; checks known_hosts)
  .m3u8/.mpd -> stream   a page on a video site (YouTube, ...) or any page with a video -> site
  (players embedded in a page go to their site's extractor; `dx extractors` lists the sites)
  ytsearchN:query -> the first N YouTube results       any other URL -> file
  --as torrent|file|stream|site|ftp|sftp|metalink overrides the guess.

WHERE
  -d, --dir, -P, --paths DIR   Folder (default: current)
  -o, --output TEMPLATE        File name; for sites a template such as '%(title)s [%(id)s].%(ext)s'
  -i, -a, --input-file FILE    Read links from FILE (- for stdin), aria2 format: tab-separated mirrors,
                               indented `dir=`, `out=`, `checksum=`, `select-file=` lines
  --no-overwrites              Skip a site download whose file is already there

WHAT
  -f, --format SPEC            yt-dlp format selector (default bv*+ba/b), e.g. 'bv[height<=720]+ba/b'
  --quality Q                  best | worst | 720 ... (shortcut for -f)
  -x, --extract-audio          Best audio only, then the audio file: copied into its own container
                               (m4a, opus, ogg, mp3, flac), or converted with --audio-format
  --audio-format F             best (default) | mp3 | aac | m4a | opus | vorbis | flac | alac | wav,
                               or rules such as webm>opus/mp3. Converted in Rust; no ffmpeg
  --audio-quality Q            0 (best) to 10 VBR, or a bit rate such as 128K (default 5)
  -k, --keep-video             Keep the downloaded file after -x
  --embed-metadata             Title, artist, date, description, link and chapters into the file (mp4/m4a,
                               mkv/webm, mp3, opus/ogg)
  --embed-thumbnail            The thumbnail as cover art (mp4/m4a, mkv, mp3, opus/ogg)
  --embed-subs                 Subtitles as soft tracks (mp4, mkv, webm); --sub-langs picks them
  --embed-chapters             Chapters (the site's, or timestamps in the description); --no-embed-chapters
  --sponsorblock-mark CATS     YouTube: SponsorBlock segments as chapters (sponsor,intro,outro,selfpromo,
                               preview,filler,interaction,music_offtopic,poi_highlight,chapter; all; -cat)
  --sponsorblock-remove CATS   YouTube: cut those segments out (no re-encode; ends at the nearest keyframes)
  --sponsorblock-api URL       Default https://sponsor.ajay.app    --no-sponsorblock
  --remux-video FMT            Copy the streams into mp4, mkv, webm, mov (or rules like webm>mkv/mp4); no re-encode
  --exec CMD                   Run CMD on each finished file: {} is the path (quoted); repeatable
  --merge-output-format EXT    mp4 | mkv | webm for joined video+audio
  --files, --select-file 0,2   Torrent files to download (indexes from `dx info`)
  -I, --playlist-items 1,3-5   --playlist-start N  --playlist-end N  --yes-playlist  --flat-playlist
  --match-title REGEX          Only playlist entries whose title matches

INFO (no download)
  -j, --dump-json   one JSON per video     -J, --dump-single-json   one JSON for the whole link
  -F, --list-formats   -g, --get-url   --print TEMPLATE   -s, --simulate   --skip-download

EXTRAS
  --write-info-json  --write-subs  --write-auto-subs  --sub-langs en,de|all  --sub-format vtt|srv3|json3
  --write-thumbnail  --write-description

NETWORK
  --proxy, --all-proxy URL     http://, https://, socks5://
  --cookies FILE               Netscape cookies.txt
  --cookies-from-browser BROWSER[+KEYRING][:PROFILE][::CONTAINER]   firefox, librewolf, zen, chrome, chromium,
                               brave, edge, opera, vivaldi, whale, safari (with --cookies FILE, saved there too)
  -U, --user-agent UA          --referer URL     --header 'Name: value' (repeatable)
  -r, --limit-rate, --max-download-limit RATE   e.g. 500K, 4M (bytes/s)
  -m, --max-tries N            Tries per connection before giving up (default 10, 0 = no limit; --retries too)
  --retry-wait SECS            Fixed wait between tries (default: backoff 1 s, 2 s, 4 s ... 60 s)
  --connect-timeout SECS       Per connection attempt (default 15)
  --ca-certificate FILE        FTPS: also trust the CA certificates in FILE (PEM)
  --check-certificate=false    FTPS: don't check the server's certificate (also --no-check-certificate)

SPEED
  -x N, --max-connection-per-server N, -s, --split, --segments N   Connections per file link (default 8;
                                 FTP/SFTP default 4: connections, or SFTP handles on one SSH connection)
  -N, --concurrent-fragments N   Stream segments in flight
  --jobs, --max-concurrent-downloads N   Downloads at once (default 5)

TORRENTS
  --seed-ratio R  --seed-time MIN   Keep seeding (default: stop when done)
  --bt-tracker URL[,URL]   --listen-port N   --enable-upnp

CONTROL
  --checksum ALG=HEX           md5, sha-1, sha-256, sha-512 of the finished file
  --timeout SECS   --progress SECS (stderr NDJSON, default 5, 0 = off)
  --state DIR   --keep-state   --as KIND

SERVER (dx serve)
  --rpc-listen-port N (default 6800)   --rpc-listen-all   --rpc-secret TOKEN
  http://host:N/jsonrpc and ws://host:N/jsonrpc; WebSocket clients also get aria2.onDownloadStart/Complete/...

EXIT CODES
  0 done   1 failed   2 bad usage   3 timed out
";

/// SponsorBlock's categories.
pub const SPONSOR_CATS: &[&str] = &["sponsor", "intro", "outro", "selfpromo", "preview", "filler", "interaction", "music_offtopic", "poi_highlight", "chapter"];

/// Checks a `--sponsorblock-*` list (`all`, `default`, names, `-name` to leave one out).
fn sponsor_cats(s: &str, flag: &str) -> Result<String, String> {
    for c in s.split(',').map(str::trim).filter(|c| !c.is_empty()) {
        let name = c.strip_prefix('-').unwrap_or(c);
        if !(name == "all" || name == "default" || SPONSOR_CATS.contains(&name)) {
            return Err(format!("{flag}: unknown category `{name}` (all, default, {})", SPONSOR_CATS.join(", ")));
        }
    }
    Ok(s.to_string())
}

/// The categories a `--sponsorblock-*` list names. `default` is yt-dlp's: everything for marking; for removing,
/// everything but `filler`, and never `poi_highlight` or `chapter`, which are points and titles, not parts to cut.
pub fn sponsor_list(spec: &str, remove: bool) -> Vec<&'static str> {
    let mut out: Vec<&'static str> = Vec::new();
    for c in spec.split(',').map(str::trim).filter(|c| !c.is_empty()) {
        let (neg, name) = match c.strip_prefix('-') {
            Some(n) => (true, n),
            None => (false, c),
        };
        let names: Vec<&'static str> = match name {
            "all" => SPONSOR_CATS.to_vec(),
            "default" if remove => SPONSOR_CATS.iter().copied().filter(|c| *c != "filler").collect(),
            "default" => SPONSOR_CATS.to_vec(),
            n => SPONSOR_CATS.iter().copied().filter(|c| *c == n).collect(),
        };
        for n in names {
            if neg {
                out.retain(|x| *x != n);
            } else if !out.contains(&n) {
                out.push(n);
            }
        }
    }
    if remove {
        out.retain(|c| *c != "poi_highlight" && *c != "chapter");
    }
    out
}

fn num<T: std::str::FromStr>(s: &str, flag: &str) -> Result<T, String> {
    s.trim().parse::<T>().map_err(|_| format!("{flag} needs a number, got `{s}`"))
}

/// `500K`, `4M`, `1.5M`, `2000` as bytes per second.
pub fn parse_rate(s: &str) -> Result<u64, String> {
    let t = s.trim();
    let (n, mult) = match t.chars().last() {
        Some('k' | 'K') => (&t[..t.len() - 1], 1024.0),
        Some('m' | 'M') => (&t[..t.len() - 1], 1024.0 * 1024.0),
        Some('g' | 'G') => (&t[..t.len() - 1], 1024.0 * 1024.0 * 1024.0),
        _ => (t, 1.0),
    };
    n.parse::<f64>().map(|v| (v * mult) as u64).map_err(|_| format!("bad rate `{s}`"))
}

pub fn parse_index_list(v: &str, flag: &str) -> Result<Vec<u32>, String> {
    let mut list = Vec::new();
    for p in v.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        if let Some((a, b)) = p.split_once('-') {
            let (a, b): (u32, u32) = (num(a, flag)?, num(b, flag)?);
            list.extend(a..=b);
        } else {
            list.push(num(p, flag)?);
        }
    }
    Ok(list)
}

pub fn parse_args(args: &[String]) -> Result<Opts, String> {
    let mut o = Opts::default();
    let mut it = args.iter().peekable();
    let first = it.peek().map(|s| s.as_str()).unwrap_or("");
    o.cmd = match first {
        "" | "-h" | "--help" | "help" => return Err(String::new()),
        "version" | "--version" | "-V" => return Ok(Opts { cmd: "version".into(), ..Default::default() }),
        "extractors" | "--list-extractors" => return Ok(Opts { cmd: "extractors".into(), ..Default::default() }),
        "get" | "info" | "serve" | "mux" | "audio" => {
            let c = first.to_string();
            it.next();
            c
        }
        _ => "get".into(),
    };
    let need = |it: &mut std::iter::Peekable<std::slice::Iter<String>>, flag: &str| -> Result<String, String> {
        it.next().cloned().ok_or_else(|| format!("{flag} needs a value"))
    };
    let mut input_files = Vec::new();
    while let Some(a) = it.next() {
        // `--flag=value` form.
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_string(), Some(v.to_string())),
            _ => (a.clone(), None),
        };
        let val = |it: &mut std::iter::Peekable<std::slice::Iter<String>>| -> Result<String, String> {
            match &inline {
                Some(v) => Ok(v.clone()),
                None => need(it, &flag),
            }
        };
        match flag.as_str() {
            "-h" | "--help" => return Err(String::new()),
            "-d" | "--dir" | "-P" | "--paths" => o.dir = Some(PathBuf::from(val(&mut it)?)),
            "-o" | "--output" | "--out" | "--name" => o.output = Some(val(&mut it)?),
            "-i" | "-a" | "--input-file" | "--batch-file" => input_files.push(val(&mut it)?),
            "--as" => {
                o.kind = Some(match val(&mut it)?.as_str() {
                    "torrent" | "magnet" => Kind::Torrent,
                    "file" | "link" | "http" => Kind::File,
                    "stream" | "hls" | "dash" => Kind::Stream,
                    "site" | "page" | "video" => Kind::Site,
                    "ftp" | "ftps" => Kind::Ftp,
                    "sftp" => Kind::Sftp,
                    "metalink" => Kind::Metalink,
                    k => return Err(format!("--as takes torrent, file, stream, site, ftp, sftp or metalink, got `{k}`")),
                })
            }
            "--files" | "--select-file" => o.files = Some(parse_index_list(&val(&mut it)?, &flag)?),
            "-f" | "--format" => o.format = Some(val(&mut it)?),
            "--quality" => o.quality = Some(val(&mut it)?),
            "-x" | "--extract-audio" | "--max-connection-per-server" | "-s" | "--split" | "--segments" => {
                // `-x` is yt-dlp's --extract-audio, or aria2's connection count when a number follows.
                // Likewise `-s`: aria2's --split N, or yt-dlp's --simulate.
                let next_is_num = inline.is_some() || it.peek().is_some_and(|n| n.parse::<u32>().is_ok());
                if flag == "--extract-audio" || (flag == "-x" && !next_is_num) {
                    o.extract_audio = true;
                } else if flag == "-s" && !next_is_num {
                    o.simulate = true;
                } else {
                    o.segments = Some(num(&val(&mut it)?, &flag)?);
                }
            }
            "--audio-format" => {
                let f = val(&mut it)?;
                dx_core::mux::audio::check_format(&f)?;
                o.audio_format = Some(f);
            }
            "--audio-quality" => {
                let q = val(&mut it)?;
                dx_core::mux::audio::parse_quality(&q)?;
                o.audio_quality = Some(q);
            }
            "-k" | "--keep-video" => o.keep_video = true,
            "-m" | "--max-tries" | "--retries" => {
                let v = val(&mut it)?;
                // yt-dlp's --retries takes "infinite" too.
                o.max_tries = Some(if v == "infinite" { 0 } else { num(&v, &flag)? });
            }
            "--retry-wait" => o.retry_wait = Some(num(&val(&mut it)?, &flag)?),
            "--connect-timeout" | "--socket-timeout" => o.connect_timeout = Some(num(&val(&mut it)?, &flag)?),
            "--no-keep-video" => o.keep_video = false,
            "--embed-metadata" | "--add-metadata" => o.embed_metadata = true,
            "--no-embed-metadata" | "--no-add-metadata" => o.embed_metadata = false,
            "--embed-thumbnail" => o.embed_thumbnail = true,
            "--no-embed-thumbnail" => o.embed_thumbnail = false,
            "--embed-subs" => o.embed_subs = true,
            "--no-embed-subs" => o.embed_subs = false,
            "--embed-chapters" | "--add-chapters" => o.embed_chapters = Some(true),
            "--no-embed-chapters" | "--no-add-chapters" => o.embed_chapters = Some(false),
            "--sponsorblock-mark" => o.sponsorblock_mark = Some(sponsor_cats(&val(&mut it)?, &flag)?),
            "--sponsorblock-remove" => o.sponsorblock_remove = Some(sponsor_cats(&val(&mut it)?, &flag)?),
            "--sponsorblock-api" => o.sponsorblock_api = Some(val(&mut it)?),
            "--remux-video" => {
                let v = val(&mut it)?;
                dx_core::mux::audio::check_remux(&v)?;
                o.remux_video = Some(v);
            }
            "--exec" => o.exec.push(val(&mut it)?),
            "--no-exec" => o.exec.clear(),
            "--no-sponsorblock" => {
                o.sponsorblock_mark = None;
                o.sponsorblock_remove = None;
            }
            "--merge-output-format" | "--remux-video" => o.merge_format = Some(val(&mut it)?),
            "-N" | "--concurrent-fragments" => o.stream_chunks = Some(num(&val(&mut it)?, &flag)?),
            "--header" | "--add-header" => {
                let h = val(&mut it)?;
                let (k, v) = h.split_once(':').ok_or_else(|| format!("--header takes 'Name: value', got `{h}`"))?;
                o.headers.push((k.trim().to_string(), v.trim().to_string()));
            }
            "-U" | "--user-agent" => o.user_agent = Some(val(&mut it)?),
            "--referer" | "--referrer" => o.referer = Some(val(&mut it)?),
            "--cookies" | "--load-cookies" => o.cookies = Some(val(&mut it)?),
            "--cookies-from-browser" => {
                let v = val(&mut it)?;
                dx_core::cookies_browser::BrowserSpec::parse(&v)?;
                o.cookies_from_browser = Some(v);
            }
            "--proxy" | "--all-proxy" | "--http-proxy" | "--https-proxy" => o.proxy = Some(val(&mut it)?),
            "-r" | "--limit-rate" | "--max-download-limit" | "--max-overall-download-limit" => {
                o.limit_bps = Some(parse_rate(&val(&mut it)?)?)
            }
            "--limit" => o.limit_bps = Some(num::<u64>(&val(&mut it)?, &flag)? * 1024),
            "--timeout" => o.timeout = Some(num(&val(&mut it)?, &flag)?),
            "--progress" => o.progress = Some(num(&val(&mut it)?, &flag)?),
            "--state" => o.state = Some(PathBuf::from(val(&mut it)?)),
            "--keep-state" => o.keep_state = true,
            "--jobs" | "--max-concurrent-downloads" => o.jobs = Some(num(&val(&mut it)?, &flag)?),
            "--checksum" => o.checksum = Some(val(&mut it)?),
            "--seed-ratio" => o.seed_ratio = Some(num(&val(&mut it)?, &flag)?),
            "--seed-time" => o.seed_time_mins = Some(num(&val(&mut it)?, &flag)?),
            "--bt-tracker" => o.trackers.extend(val(&mut it)?.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty())),
            "--listen-port" => o.listen_port = Some(num(&val(&mut it)?, &flag)?),
            "--enable-upnp" => o.upnp = true,
            "--ca-certificate" => o.ca_certificate = Some(PathBuf::from(val(&mut it)?)),
            // aria2's `--check-certificate[=true|false]` (the bare flag means true), and wget/yt-dlp's negative form.
            "--check-certificate" => {
                o.insecure = match inline.as_deref().map(str::to_ascii_lowercase).as_deref() {
                    None | Some("true") => false,
                    Some("false") => true,
                    Some(v) => return Err(format!("--check-certificate takes true or false, got `{v}`")),
                }
            }
            "--no-check-certificate" | "--no-check-certificates" => o.insecure = true,
            "-I" | "--playlist-items" => o.playlist_items = Some(val(&mut it)?),
            "--playlist-start" => o.playlist_start = Some(num(&val(&mut it)?, &flag)?),
            "--playlist-end" => o.playlist_end = Some(num(&val(&mut it)?, &flag)?),
            "--flat-playlist" => o.flat_playlist = true,
            "--yes-playlist" => o.yes_playlist = true,
            "--no-playlist" => o.yes_playlist = false,
            "--match-title" => o.match_title = Some(val(&mut it)?),
            "-j" | "--dump-json" => o.dump_json = true,
            "-J" | "--dump-single-json" => o.dump_single_json = true,
            "-g" | "--get-url" => o.get_url = true,
            "-F" | "--list-formats" => o.list_formats = true,
            "--print" | "-O" => o.print.push(val(&mut it)?),
            "--simulate" | "--dry-run" => o.simulate = true,
            "--skip-download" => o.skip_download = true,
            "--write-info-json" => o.write_info_json = true,
            "--write-subs" | "--write-sub" => o.write_subs = true,
            "--write-auto-subs" | "--write-auto-sub" => o.write_auto_subs = true,
            "--sub-langs" | "--sub-lang" => o.sub_langs = Some(val(&mut it)?),
            "--sub-format" => o.sub_format = Some(val(&mut it)?),
            "--write-thumbnail" => o.write_thumbnail = true,
            "--write-description" => o.write_description = true,
            "-w" | "--no-overwrites" => o.no_overwrites = true,
            "--rpc-listen-port" | "--port" => o.rpc_port = Some(num(&val(&mut it)?, &flag)?),
            "--rpc-secret" => o.rpc_secret = Some(val(&mut it)?),
            "--rpc-listen-all" => o.rpc_listen_all = true,
            "--enable-rpc" => {}
            s if s.starts_with('-') && s.len() > 1 => return Err(format!("unknown option `{s}`")),
            s => o.inputs.push(Input { link: s.to_string(), ..Default::default() }),
        }
    }
    for f in input_files {
        o.inputs.extend(read_input_file(&f)?);
    }
    if o.inputs.is_empty() && o.cmd != "serve" {
        return Err(format!("`dx {}` needs a link", o.cmd));
    }
    if o.cmd == "info" && o.inputs.len() > 1 {
        return Err("`dx info` takes one link".into());
    }
    if o.cmd == "audio" && o.inputs.len() != 1 {
        return Err("dx audio takes one media file".into());
    }
    if o.cmd == "mux" && !(2..=3).contains(&o.inputs.len()) {
        return Err("`dx mux` takes a video file, an audio file and the output file (or one .ts file and the output)".into());
    }
    Ok(o)
}

/// Reads an aria2 input file: one download per line (tab-separated URIs are mirrors of the same file), option lines
/// indented below it, `#` comments. Plain yt-dlp batch files (one URL per line) are the simple case of the same.
pub fn read_input_file(path: &str) -> Result<Vec<Input>, String> {
    let text = if path == "-" {
        let mut s = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut s).map_err(|e| format!("can't read stdin: {e}"))?;
        s
    } else {
        std::fs::read_to_string(path).map_err(|e| format!("can't read {path}: {e}"))?
    };
    parse_input_text(&text)
}

pub fn parse_input_text(text: &str) -> Result<Vec<Input>, String> {
    let mut out: Vec<Input> = Vec::new();
    for raw in text.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if raw.starts_with(' ') || raw.starts_with('\t') {
            let cur = out.last_mut().ok_or_else(|| format!("option line before any link: `{trimmed}`"))?;
            let (k, v) = trimmed.split_once('=').ok_or_else(|| format!("bad option line `{trimmed}`"))?;
            match k.trim() {
                "dir" => cur.dir = Some(PathBuf::from(v.trim())),
                "out" => cur.out = Some(v.trim().to_string()),
                "checksum" => cur.checksum = Some(v.trim().to_string()),
                "select-file" => cur.files = Some(parse_index_list(v, "select-file")?),
                _ => {} // aria2 has many more; unknown ones are ignored like aria2 ignores unsupported ones.
            }
            continue;
        }
        let mut uris = trimmed.split('\t').map(str::trim).filter(|s| !s.is_empty());
        let link = uris.next().unwrap_or_default().to_string();
        out.push(Input { link, mirrors: uris.map(str::to_string).collect(), ..Default::default() });
    }
    Ok(out)
}

/// Guesses what a link is from its text alone.
pub fn guess_kind(link: &str) -> Kind {
    let l = link.trim().to_ascii_lowercase();
    let path = l.split(['?', '#']).next().unwrap_or("");
    if l.starts_with("magnet:") || (l.len() == 40 && l.chars().all(|c| c.is_ascii_hexdigit())) {
        return Kind::Torrent;
    }
    if l.starts_with("ytsearch") || l.starts_with("lbry://") {
        return Kind::Site;
    }
    if path.ends_with(".torrent") {
        return Kind::Torrent;
    }
    if path.ends_with(".meta4") || path.ends_with(".metalink") {
        return Kind::Metalink;
    }
    if l.starts_with("ftp://") || l.starts_with("ftps://") || l.starts_with("ftpes://") {
        return Kind::Ftp;
    }
    if l.starts_with("sftp://") {
        return Kind::Sftp;
    }
    if l.starts_with("http://") || l.starts_with("https://") {
        if path.ends_with(".m3u8") || path.ends_with(".mpd") {
            return Kind::Stream;
        }
        if dx_core::extract::sites::claims(link) {
            return Kind::Site;
        }
        // The last segment of the path, not of the host (`https://example.com` is a page, not a `.com` file).
        let after_host = path.split_once("://").map(|(_, r)| r).unwrap_or(path);
        let last = after_host.split_once('/').map(|(_, p)| p).unwrap_or("").rsplit('/').next().unwrap_or("");
        let ext = last.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
        // A path that names a file (zip, iso, mp4, ...) is a file; a page (no extension, .html, .php) may hold a video.
        // Feeds (.rss, .xml) may be a podcast; one that isn't is downloaded as a file after all.
        if !ext.is_empty() && !matches!(ext, "html" | "htm" | "php" | "asp" | "aspx" | "jsp" | "shtml" | "rss" | "xml" | "atom") {
            return Kind::File;
        }
        return Kind::Site;
    }
    Kind::Torrent
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_yt_dlp_and_aria2_spellings() {
        let o = parse_args(&args(&["https://youtu.be/dQw4w9WgXcQ", "-f", "bv+ba", "-o", "%(title)s.%(ext)s", "-x"])).unwrap();
        assert_eq!(o.cmd, "get");
        assert!(o.extract_audio);
        assert_eq!(o.format.as_deref(), Some("bv+ba"));
        let o = parse_args(&args(&["get", "https://a/b.iso", "-x", "16", "-d", "/tmp", "--max-download-limit=2M"])).unwrap();
        assert_eq!(o.segments, Some(16));
        assert!(!o.extract_audio);
        assert_eq!(o.limit_bps, Some(2 * 1024 * 1024));
        assert_eq!(o.dir, Some(PathBuf::from("/tmp")));
        assert!(parse_args(&args(&["get"])).is_err());
        assert!(parse_args(&args(&["get", "a", "--bogus"])).is_err());
        let o = parse_args(&args(&["a", "--files", "0,2-4"])).unwrap();
        assert_eq!(o.files, Some(vec![0, 2, 3, 4]));
        let o = parse_args(&args(&["ftps://h/a", "--check-certificate=false", "--ca-certificate", "/tmp/ca.pem"])).unwrap();
        assert!(o.insecure);
        assert_eq!(o.ca_certificate, Some(PathBuf::from("/tmp/ca.pem")));
        assert!(!parse_args(&args(&["ftps://h/a", "--check-certificate", "x"])).unwrap().insecure);
        assert!(parse_args(&args(&["ftps://h/a", "--no-check-certificate"])).unwrap().insecure);
    }

    #[test]
    fn reads_aria2_input_files() {
        let t = "# list\nhttps://a/x.iso\thttps://b/x.iso\n  dir=/tmp/a\n  out=x2.iso\n  checksum=sha-256=ab\nmagnet:?xt=urn:btih:abc\n select-file=1,3\n";
        let v = parse_input_text(t).unwrap();
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].mirrors, vec!["https://b/x.iso".to_string()]);
        assert_eq!(v[0].out.as_deref(), Some("x2.iso"));
        assert_eq!(v[0].checksum.as_deref(), Some("sha-256=ab"));
        assert_eq!(v[1].files, Some(vec![1, 3]));
    }

    #[test]
    fn guesses_kinds() {
        assert_eq!(guess_kind("magnet:?xt=urn:btih:abc"), Kind::Torrent);
        assert_eq!(guess_kind("https://x.org/a.torrent?dl=1"), Kind::Torrent);
        assert_eq!(guess_kind("https://cdn.x/v/master.m3u8?t=1"), Kind::Stream);
        assert_eq!(guess_kind("https://x.org/file.zip"), Kind::File);
        assert_eq!(guess_kind("https://www.youtube.com/watch?v=dQw4w9WgXcQ"), Kind::Site);
        assert_eq!(guess_kind("lbry://@BrodieRobertson#5/apple-is-tracking-everything-you-do-on#e"), Kind::Site);
        assert_eq!(guess_kind("https://cdn.jwplayer.com/v2/media/nPripu9l"), Kind::Site);
        assert_eq!(guess_kind("https://blog.example/post/12"), Kind::Site);
        assert_eq!(guess_kind("https://show.podbean.com"), Kind::Site);
        assert_eq!(guess_kind("https://feeds.example/show.rss"), Kind::Site);
        assert_eq!(guess_kind("https://feeds.example/podcast.xml?x=1"), Kind::Site);
        assert_eq!(guess_kind("ftp://ftp.example/a.iso"), Kind::Ftp);
        assert_eq!(guess_kind("ftps://ftp.example/a.iso"), Kind::Ftp);
        assert_eq!(guess_kind("FTPES://ftp.example/a.iso"), Kind::Ftp);
        assert_eq!(guess_kind("sftp://me@host:2222/srv/a.iso"), Kind::Sftp);
        assert_eq!(guess_kind("https://x.org/a.meta4"), Kind::Metalink);
        assert_eq!(guess_kind("ytsearch3:rust lang"), Kind::Site);
        assert_eq!(parse_rate("1.5M").unwrap(), 1_572_864);
    }
}
