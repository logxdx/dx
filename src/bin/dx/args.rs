//! Command-line parsing. dx takes yt-dlp's and aria2's spellings of the same options where they don't clash, so a
//! command written for either mostly works unchanged.

use std::path::{Path, PathBuf};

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
    /// What the link is, when the command line said so for this link alone (`-M FILE`).
    pub kind: Option<Kind>,
    /// `link` is a saved info JSON (`--load-info-json`), not a link.
    pub info_json: bool,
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
    // yt-dlp: what to skip, and when to stop.
    pub download_archive: Option<PathBuf>,
    pub force_download_archive: bool,
    pub break_on_existing: bool,
    pub break_per_input: bool,
    pub max_downloads: Option<usize>,
    pub match_filters: Vec<String>,
    pub break_match_filters: Vec<String>,
    /// `--date`, `--datebefore`, `--dateafter` as checked YYYYMMDD bounds (inclusive).
    pub date_after: Option<String>,
    pub date_before: Option<String>,
    pub min_filesize: Option<u64>,
    pub max_filesize: Option<u64>,
    pub age_limit: Option<u32>,
    pub playlist_reverse: bool,
    pub playlist_random: bool,
    pub ignore_errors: bool,
    pub abort_on_error: bool,
    pub format_sort: Vec<String>,
    pub format_sort_force: bool,
    pub prefer_free_formats: bool,
    pub check_formats: bool,
    // File names and existing files.
    pub restrict_filenames: bool,
    pub windows_filenames: bool,
    pub trim_filenames: Option<usize>,
    /// yt-dlp's `--mtime`, aria2's `--remote-time`: the file's time from the server's Last-Modified.
    pub mtime: bool,
    pub force_overwrites: bool,
    pub no_continue: bool,
    /// aria2's `--allow-overwrite`.
    pub allow_overwrite: bool,
    /// aria2's `--auto-file-renaming` (default true).
    pub auto_file_renaming: Option<bool>,
    pub conditional_get: bool,
    /// `-P TYPE:PATH` for the extra files (subtitle, thumbnail, description, infojson, link, chapter).
    pub type_paths: Vec<(String, PathBuf)>,
    // Pauses.
    pub sleep_interval: Option<f64>,
    pub max_sleep_interval: Option<f64>,
    pub sleep_requests: Option<f64>,
    pub sleep_subtitles: Option<f64>,
    // Subtitles, thumbnails, chapters, info JSON.
    pub list_subs: bool,
    pub convert_subs: Option<String>,
    pub convert_thumbnails: Option<String>,
    pub split_chapters: bool,
    pub remove_chapters: Vec<String>,
    pub embed_info_json: bool,
    pub load_info_json: Option<PathBuf>,
    pub print_to_file: Vec<(String, String)>,
    /// Internet shortcuts to write: `url`, `webloc`, `desktop`.
    pub write_links: Vec<String>,
    // Credentials.
    pub username: Option<String>,
    pub password: Option<String>,
    pub netrc: bool,
    pub netrc_location: Option<PathBuf>,
    /// `--wait-for-video MIN[-MAX]` in seconds.
    pub wait_for_video: Option<(u64, Option<u64>)>,
    // aria2: transfers.
    pub min_split_size: Option<u64>,
    pub file_allocation: Option<String>,
    pub lowest_speed_limit: Option<u64>,
    pub on_download_complete: Option<String>,
    pub on_download_error: Option<String>,
    pub save_session: Option<PathBuf>,
    /// `true` (default), `mem` or `false`.
    pub follow_torrent: Option<String>,
    /// `true` (default) or `false`.
    pub follow_metalink: Option<String>,
    pub bt_max_peers: Option<u32>,
    pub dht_listen_port: Option<u16>,
    /// `-o chapter:TEMPLATE`, the names `--split-chapters` gives.
    pub output_chapter: Option<String>,
    // `dx serve`.
    pub rpc_port: Option<u16>,
    pub rpc_secret: Option<String>,
    pub rpc_listen_all: bool,
}

impl Opts {
    /// The folder `-P TYPE:PATH` gives the extra files of `kind`, if any.
    pub fn type_path(&self, kind: &str) -> Option<&PathBuf> {
        self.type_paths.iter().rev().find(|(t, _)| t == kind).map(|(_, p)| p)
    }

    /// The names `--split-chapters` gives (`-o chapter:TEMPLATE`, else yt-dlp's default).
    pub fn chapter_template(&self) -> String {
        self.output_chapter.clone().unwrap_or_else(|| "%(title)s - %(section_number)03d %(section_title)s [%(id)s].%(ext)s".into())
    }

    /// What to do with a file already at the target name (aria2's and yt-dlp's flags together).
    pub fn existing_policy(&self) -> Existing {
        if self.allow_overwrite || self.force_overwrites {
            Existing::Overwrite
        } else if self.no_overwrites {
            Existing::Keep
        } else if self.auto_file_renaming == Some(false) {
            Existing::Fail
        } else {
            Existing::Default
        }
    }
}

/// See [`Opts::existing_policy`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Existing {
    /// The same file is kept (reported as already downloaded); a different one gets a free name (`name (1).ext`).
    Default,
    /// `--allow-overwrite`, `--force-overwrites`: the file is replaced.
    Overwrite,
    /// `--no-overwrites`: the file is kept, whatever it holds.
    Keep,
    /// `--auto-file-renaming=false`: the download fails with `FILE_EXISTS`.
    Fail,
}

pub const USAGE: &str = "\
dx: download anything. Torrents, magnets, file links (HTTP, FTP/FTPS, SFTP, mirrors, Metalink), HLS/DASH streams
and video sites, in Rust. Prints plain text; with --json, one JSON object on stdout and JSON lines on stderr.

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
  -d, --dir, -P, --paths DIR   Folder (default: current); -P home:DIR too
  -P TYPE:DIR                  Extra files elsewhere: subtitle, thumbnail, description, infojson, link, chapter
                               (-P temp: is refused: dx keeps `<name>.part` beside the file it becomes)
  -o, --output TEMPLATE        File name; for sites a template such as '%(title)s [%(id)s].%(ext)s';
                               -o chapter:TEMPLATE names --split-chapters files
  -i, -a, --input-file FILE    Read links from FILE (- for stdin), aria2 format: tab-separated mirrors,
                               indented `dir=`, `out=`, `checksum=`, `select-file=` lines. `-i` with no
                               existing file after it is yt-dlp's --ignore-errors
  -M, --metalink-file FILE     A Metalink file (- for stdin); --follow-metalink=false saves a remote one as is
  --restrict-filenames         ASCII names, no spaces or `&`   --windows-filenames   --trim-filenames N
  --load-info-json FILE        Download from a saved info JSON (dx's --write-info-json, -j, -J) without
                               reading the page again (the links in it must still work)

FILES ALREADY THERE
  default                      A site video already there is skipped; a plain file that is the same
                               (size and validators) is kept, a different one is saved as `name (1).ext`
                               (aria2 would write `name.1.ext`)
  -w, --no-overwrites          Keep whatever is there (reported as already downloaded)
  --force-overwrites, --allow-overwrite[=true]   Replace it
  --auto-file-renaming=false   Fail with FILE_EXISTS instead of picking a free name
  -c, --continue               Continue a part file (the default)  --no-continue / --continue=false: start over
  --no-part                    Accepted, no effect: dx always writes `<name>.part` and renames it when done
                               (its resume record and connection splitting need that file)
  --conditional-get            Plain files: download only when the server's copy is newer than the local file
                               (If-Modified-Since; the name is -o's or the link's, as aria2)
  --mtime, -R, --remote-time   Give the file the server's Last-Modified time (off by default, as in current
                               yt-dlp; plain files and single-file site formats)   --no-mtime

WHAT
  -f, --format SPEC            yt-dlp format selector (default bv*+ba/b), e.g. 'bv[height<=720]+ba/b'
  --quality Q                  best | worst | 720 ... (shortcut for -f)
  -x, --extract-audio          Best audio only, then the audio file: copied into its own container
                               (m4a, opus, ogg, mp3, flac), or converted with --audio-format
  --audio-format F             best (default) | mp3 | aac | m4a | opus | vorbis | flac | alac | wav,
                               or rules such as webm>opus/mp3. Converted in Rust; no ffmpeg
  --audio-quality Q            0 (best) to 10 VBR, or a bit rate such as 128K (default 5)
  -k, --keep-video             Keep the downloaded file after -x (`-k SIZE` is aria2's --min-split-size)
  -S, --format-sort FIELDS     yt-dlp's sort order: res:720, +size, vcodec:h264, ext:mp4:m4a, fps, br, proto,
                               lang ... (yt-dlp's default order after them)   --format-sort-force
  --prefer-free-formats        webm/opus before mp4/m4a at equal quality
  --check-formats              Try each picked file with a one-byte request; a dead one is dropped and the
                               choice made again (HLS/DASH variants are checked when their playlist is read)
  --embed-metadata            Title, artist, date, description, link and chapters into the file (mp4/m4a,
                               mkv/webm, mp3, opus/ogg)
  --embed-thumbnail            The thumbnail as cover art (mp4/m4a, mkv, mp3, opus/ogg)
  --embed-subs                 Subtitles as soft tracks (mp4, mkv, webm); --sub-langs picks them
  --embed-chapters             Chapters (the site's, or timestamps in the description); --no-embed-chapters
  --sponsorblock-mark CATS     YouTube: SponsorBlock segments as chapters (sponsor,intro,outro,selfpromo,
                               preview,filler,interaction,music_offtopic,poi_highlight,chapter; all; -cat)
  --sponsorblock-remove CATS   YouTube: cut those segments out (no re-encode; ends at the nearest keyframes)
  --sponsorblock-api URL       Default https://sponsor.ajay.app    --no-sponsorblock
  --remux-video FMT            Copy the streams into mp4, mkv, webm, mov (or rules like webm>mkv/mp4); no re-encode
  --split-chapters             Each chapter into its own file too (no re-encode; cuts at keyframes)
  --remove-chapters REGEX      Cut out the chapters whose title matches (repeatable)
  --embed-info-json            The info JSON as an attachment (mkv and mka files)
  --exec CMD                   Run CMD on each finished file: {} is the path (quoted); repeatable
  --merge-output-format EXT    mp4 | mkv | webm for joined video+audio
  --files, --select-file 0,2   Torrent files to download (indexes from `dx info`)

PLAYLISTS AND FILTERS (yt-dlp)
  -I, --playlist-items 1,3-5   --playlist-start N  --playlist-end N  --flat-playlist
  --no-playlist (default), --yes-playlist   A YouTube watch link with &list= stays one video unless
                               --yes-playlist (yt-dlp's default is the playlist)
  --playlist-reverse  --playlist-random
  --lazy-playlist              Accepted, no effect: entries are always read one at a time as their turn comes
  --match-title REGEX          Only playlist entries whose title matches
  --match-filters FILTER       yt-dlp's language: 'duration > 60 & !is_live', 'title ~= (?i)live',
                               'like_count >=? 100' (repeatable: any one passing is enough)
  --break-match-filters FILTER Stop the run at the first video that fails it
  --date, --datebefore, --dateafter DATE   YYYYMMDD or now|today|yesterday[-N(day|week|month|year)s]
  --min-filesize, --max-filesize SIZE      e.g. 50k, 1.5G (the size the site gives or the bit rate implies)
  --age-limit YEARS            Skip videos rated above it
  --download-archive FILE      Record each finished video (`extractor id` lines) and skip those already in it
  --force-download-archive     Record videos even with -s/--skip-download/--print
  --break-on-existing          Stop at the first video already in the archive  --break-per-input: only that link
  --max-downloads N            Stop after N videos (exit 101)
  -i, --ignore-errors          A failed post-processing step leaves the download a success with a warning
                               (failed downloads never stop the others)
  --abort-on-error             Start no further download after one fails   --no-abort-on-error
  --wait-for-video MIN[-MAX]   A scheduled premiere or live stream not on yet: read the page again after a
                               wait (random in the range) until it is

INFO (no download)
  -j, --dump-json   one JSON per video     -J, --dump-single-json   one JSON for the whole link
  -F, --list-formats   --list-subs (tables; JSON with --json)   -g, --get-url   --print TEMPLATE
  -s, --simulate   --skip-download
  --print-to-file TEMPLATE FILE   Append the template's line to FILE (a template too); still downloads

EXTRAS
  --write-info-json  --write-subs  --write-auto-subs  --sub-langs en,de|all  --sub-format vtt|srv3|json3
  --write-thumbnail  --write-description
  --convert-subs srt|vtt|ass|lrc   Written subtitles converted (in Rust; styling is dropped)
  --convert-thumbnails jpg|png|webp   Written thumbnails converted (webp is written lossless)
  --write-link, --write-url-link, --write-webloc-link, --write-desktop-link   An internet shortcut to the page
  --sleep-subtitles SECS       Pause before each subtitle download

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
  -u, --username, --http-user, --ftp-user USER   -p, --password, --http-passwd, --ftp-passwd PASS
                               Login for plain file, FTP and SFTP links (HTTP basic auth; put in the link
                               unless it has its own). Site logins aren't supported; --video-password neither
  -n, --netrc                  The login from ~/.netrc (machine, else default)  --netrc-location PATH
                               (aria2's -n means --no-netrc; dx reads no .netrc unless asked)
  --sleep-interval, --min-sleep-interval SECS   Pause before each download (--max-sleep-interval: random
                               up to it)   --sleep-requests SECS: pause between a site's page/API requests

SPEED
  -x N, --max-connection-per-server N, -s, --split, --segments N   Connections per file link (default 8;
                                 FTP/SFTP default 4: connections, or SFTP handles on one SSH connection)
  -k, --min-split-size SIZE      1M-1024M: a file under 2 x SIZE takes one connection, no part is smaller
  -N, --concurrent-fragments N   Stream segments in flight
  --jobs, --max-concurrent-downloads N   Downloads at once (default 5)
  --file-allocation none|trunc|prealloc|falloc   How the part file gets its length: none grows it as bytes
                                 come (a split download still sets it), trunc (default) sets it, prealloc and
                                 falloc reserve the blocks (posix_fallocate)
  --lowest-speed-limit RATE      At or under RATE for 5 s (after 10 s): next mirror, else fail TOO_SLOW
  --uri-selector, --stream-piece-selector   Accepted, no effect: mirrors are used in order, next on failure,
                                 and connections split the file and take over the slowest part

TORRENTS
  --seed-ratio R  --seed-time MIN   Keep seeding (default: stop when done)
  --bt-tracker URL[,URL]   --listen-port N   --enable-upnp
  --bt-max-peers N               Peers per torrent (0 = no limit; default 200)
  --dht-listen-port PORT         DHT's UDP port (the first of a list or range)
  --follow-torrent=true|mem|false   A .torrent link: true saves the .torrent file and downloads its contents,
                                 mem (dx's default) only downloads the contents, false saves the .torrent only

CONTROL
  --checksum ALG=HEX           md5, sha-1, sha-256, sha-512 of the finished file
  --timeout SECS   --progress SECS (a progress line on stderr every SECS, default 5, 0 = off)
  --json           JSON output: one object on stdout, one JSON line per event on stderr
  --state DIR   --keep-state   --as KIND
  --on-download-complete CMD   Run CMD (no shell) with aria2's arguments: id, number of files, first file
  --on-download-error CMD      The same for a failed download
  --save-session FILE          Write failed and unfinished downloads to FILE in aria2's input format (-i FILE)

NOT SUPPORTED
  --video-password (no extractor here takes one), --live-from-start, --geo-bypass*, -P temp:

SERVER (dx serve)
  --rpc-listen-port N (default 6800)   --rpc-listen-all   --rpc-secret TOKEN
  http://host:N/jsonrpc and ws://host:N/jsonrpc; WebSocket clients also get aria2.onDownloadStart/Complete/...

EXIT CODES
  0 done   1 failed   2 bad usage   3 timed out
  101 stopped early by --max-downloads, --break-on-existing or --break-match-filters (as yt-dlp)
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

/// The `-P TYPE:PATH` types dx takes (yt-dlp's names).
pub const PATH_TYPES: &[&str] = &["home", "subtitle", "thumbnail", "description", "infojson", "link", "chapter"];

/// An aria2 boolean option: the bare flag is true, `--flag=true|false` says which.
fn bool_opt(inline: &Option<String>, flag: &str) -> Result<bool, String> {
    match inline.as_deref().map(str::to_ascii_lowercase).as_deref() {
        None | Some("true") => Ok(true),
        Some("false") => Ok(false),
        Some(v) => Err(format!("{flag} takes true or false, got `{v}`")),
    }
}

/// yt-dlp's `--min-filesize 50k`, `--max-filesize 1.5G`: a number with an optional k/M/G/T... suffix (1024s).
pub fn parse_bytes(s: &str, flag: &str) -> Result<u64, String> {
    let t = s.trim();
    let bad = || format!("{flag} takes a size such as 50k, 100M or 1.5G, got `{s}`");
    let (n, p) = match t.chars().last().map(|c| c.to_ascii_lowercase()) {
        Some(c) if "kmgtpezy".contains(c) => (&t[..t.len() - 1], "kmgtpezy".find(c).unwrap_or(0) as i32 + 1),
        Some('b') => (&t[..t.len() - 1], 0),
        _ => (t, 0),
    };
    let v: f64 = n.trim().parse().map_err(|_| bad())?;
    if v < 0.0 {
        return Err(bad());
    }
    Ok((v * 1024f64.powi(p)) as u64)
}

/// aria2's `-k`: 1M to 1024M (`K` and `M` suffixes, 1024s).
pub fn parse_min_split(s: &str) -> Result<u64, String> {
    let t = s.trim();
    if t.is_empty() || !t.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        return Err(format!("--min-split-size takes a size like 1M or 20M, got `{s}`"));
    }
    let v = parse_rate(t).map_err(|_| format!("--min-split-size takes a size like 1M or 20M, got `{s}`"))?;
    if !(1 << 20..=1 << 30).contains(&v) {
        return Err(format!("--min-split-size must be between 1M and 1024M, got `{s}`"));
    }
    Ok(v)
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
        "extractors" | "--list-extractors" => {
            // `dx extractors URL...` asks which links a dedicated extractor claims.
            let inputs = args.iter().skip(1).map(|s| Input { link: s.clone(), ..Default::default() }).collect();
            return Ok(Opts { cmd: "extractors".into(), inputs, ..Default::default() });
        }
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
    let mut metalinks: Vec<String> = Vec::new();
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
            "-d" | "--dir" => o.dir = Some(PathBuf::from(val(&mut it)?)),
            // yt-dlp's `-P [TYPE:]PATH`: `home:` (or no type) is the download folder; the extra files' types put
            // those files elsewhere.
            "-P" | "--paths" => {
                let v = val(&mut it)?;
                match v.split_once(':') {
                    Some((t, p)) if PATH_TYPES.contains(&t) => {
                        if t == "home" {
                            o.dir = Some(PathBuf::from(p));
                        } else {
                            o.type_paths.push((t.to_string(), PathBuf::from(p)));
                        }
                    }
                    Some(("temp", _)) => {
                        return Err("-P temp: is not supported: dx writes `<name>.part` next to the final file and renames it there".into())
                    }
                    _ => o.dir = Some(PathBuf::from(v)),
                }
            }
            "-o" | "--output" | "--out" | "--name" => {
                // yt-dlp's `-o [TYPE:]TEMPLATE`: `chapter:` names the `--split-chapters` files.
                let v = val(&mut it)?;
                match v.split_once(':') {
                    Some(("chapter", t)) => o.output_chapter = Some(t.to_string()),
                    Some(("default", t)) => o.output = Some(t.to_string()),
                    Some((t, _)) if matches!(t, "subtitle" | "thumbnail" | "description" | "infojson" | "link" | "pl_thumbnail" | "pl_description" | "pl_infojson" | "pl_video") => {
                        return Err(format!("-o {t}: is not supported: those files are named after the video (`-P {t}:DIR` puts them elsewhere)"))
                    }
                    _ => o.output = Some(v),
                }
            }
            "-a" | "--input-file" | "--batch-file" => input_files.push(val(&mut it)?),
            // aria2's `-i FILE` (an input file), or yt-dlp's `-i` (--ignore-errors) when no existing file follows.
            "-i" => {
                let file_follows = inline.is_some()
                    || it.peek().is_some_and(|n| n.as_str() == "-" || (!n.starts_with('-') && !n.contains("://") && Path::new(n.as_str()).is_file()));
                if file_follows {
                    input_files.push(val(&mut it)?);
                } else {
                    o.ignore_errors = true;
                }
            }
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
            // yt-dlp's `-k` (--keep-video), or aria2's `-k SIZE` (--min-split-size) when a size follows.
            "-k" => {
                if inline.is_some() || it.peek().is_some_and(|n| parse_min_split(n).is_ok()) {
                    o.min_split_size = Some(parse_min_split(&val(&mut it)?)?);
                } else {
                    o.keep_video = true;
                }
            }
            "--keep-video" => o.keep_video = true,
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
            // Read in `main` before parsing, so usage errors are printed the same way.
            "--json" => {}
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
            // ---- yt-dlp: archive, limits, filters ----
            "--download-archive" => o.download_archive = Some(PathBuf::from(val(&mut it)?)),
            "--no-download-archive" => o.download_archive = None,
            "--force-download-archive" => o.force_download_archive = true,
            "--break-on-existing" => o.break_on_existing = true,
            "--no-break-on-existing" => o.break_on_existing = false,
            "--break-per-input" => o.break_per_input = true,
            "--no-break-per-input" => o.break_per_input = false,
            "--max-downloads" => o.max_downloads = Some(num(&val(&mut it)?, &flag)?),
            "--match-filters" | "--match-filter" => {
                let f = val(&mut it)?;
                crate::filter::check(&f)?;
                o.match_filters.push(f);
            }
            "--no-match-filters" | "--no-match-filter" => o.match_filters.clear(),
            "--break-match-filters" => {
                let f = val(&mut it)?;
                crate::filter::check(&f)?;
                o.break_match_filters.push(f);
            }
            "--no-break-match-filters" => o.break_match_filters.clear(),
            "--date" => {
                let d = crate::filter::parse_date(&val(&mut it)?)?;
                o.date_after = Some(d.clone());
                o.date_before = Some(d);
            }
            "--datebefore" => o.date_before = Some(crate::filter::parse_date(&val(&mut it)?)?),
            "--dateafter" => o.date_after = Some(crate::filter::parse_date(&val(&mut it)?)?),
            "--min-filesize" => o.min_filesize = Some(parse_bytes(&val(&mut it)?, &flag)?),
            "--max-filesize" => o.max_filesize = Some(parse_bytes(&val(&mut it)?, &flag)?),
            "--age-limit" => o.age_limit = Some(num(&val(&mut it)?, &flag)?),
            "--playlist-reverse" => o.playlist_reverse = true,
            "--no-playlist-reverse" => o.playlist_reverse = false,
            "--playlist-random" => o.playlist_random = true,
            // dx reads a playlist's page once and extracts each entry only when its turn comes, which is what
            // --lazy-playlist asks for; there is nothing else to switch.
            "--lazy-playlist" | "--no-lazy-playlist" => {}
            "--ignore-errors" => o.ignore_errors = true,
            "--no-ignore-errors" => o.ignore_errors = false,
            "--abort-on-error" => o.abort_on_error = true,
            "--no-abort-on-error" => o.abort_on_error = false,
            "-S" | "--format-sort" => {
                let s = val(&mut it)?;
                dx_core::extract::select::FormatSort::new(&[s.clone()], false, false)?;
                o.format_sort.push(s);
            }
            "--format-sort-reset" => o.format_sort.clear(),
            "--format-sort-force" => o.format_sort_force = true,
            "--no-format-sort-force" => o.format_sort_force = false,
            "--prefer-free-formats" => o.prefer_free_formats = true,
            "--no-prefer-free-formats" => o.prefer_free_formats = false,
            "--check-formats" | "--check-all-formats" => o.check_formats = true,
            "--no-check-formats" => o.check_formats = false,
            // ---- file names and existing files ----
            "--restrict-filenames" => o.restrict_filenames = true,
            "--no-restrict-filenames" => o.restrict_filenames = false,
            "--windows-filenames" => o.windows_filenames = true,
            "--no-windows-filenames" => o.windows_filenames = false,
            "--trim-filenames" | "--trim-file-names" => o.trim_filenames = Some(num(&val(&mut it)?, &flag)?).filter(|n: &usize| *n > 0),
            "--mtime" => o.mtime = true,
            "--no-mtime" => o.mtime = false,
            "--remote-time" => o.mtime = bool_opt(&inline, &flag)?,
            // aria2's `-R` (remote time), or yt-dlp's `-R N` (retries) when a number follows.
            "-R" => {
                if it.peek().is_some_and(|n| n.parse::<u32>().is_ok() || n.as_str() == "infinite") {
                    let v = val(&mut it)?;
                    o.max_tries = Some(if v == "infinite" { 0 } else { num(&v, &flag)? });
                } else {
                    o.mtime = true;
                }
            }
            "--force-overwrites" | "--yes-overwrites" => o.force_overwrites = true,
            "--no-force-overwrites" => o.force_overwrites = false,
            "-c" | "--continue" => o.no_continue = !bool_opt(&inline, &flag)?,
            "--no-continue" => o.no_continue = true,
            // dx always writes into `<name>.part` (or `.video.part`/`.audio.part`) and renames it when done: its
            // resume record and the work-stealing connections depend on that file. --no-part changes nothing.
            "--no-part" | "--part" => {}
            "--allow-overwrite" => o.allow_overwrite = bool_opt(&inline, &flag)?,
            "--auto-file-renaming" => o.auto_file_renaming = Some(bool_opt(&inline, &flag)?),
            "--conditional-get" => o.conditional_get = bool_opt(&inline, &flag)?,
            // ---- pauses ----
            "--sleep-interval" | "--min-sleep-interval" => o.sleep_interval = Some(num(&val(&mut it)?, &flag)?),
            "--max-sleep-interval" => o.max_sleep_interval = Some(num(&val(&mut it)?, &flag)?),
            "--sleep-requests" => o.sleep_requests = Some(num(&val(&mut it)?, &flag)?),
            "--sleep-subtitles" => o.sleep_subtitles = Some(num(&val(&mut it)?, &flag)?),
            // ---- subtitles, thumbnails, chapters, info JSON ----
            "--list-subs" => o.list_subs = true,
            "--convert-subs" | "--convert-sub" | "--convert-subtitles" => {
                let f = val(&mut it)?.to_ascii_lowercase();
                if !matches!(f.as_str(), "srt" | "vtt" | "ass" | "lrc" | "none") {
                    return Err(format!("{flag} takes srt, vtt, ass or lrc, got `{f}`"));
                }
                o.convert_subs = (f != "none").then_some(f);
            }
            "--convert-thumbnails" => {
                let f = val(&mut it)?.to_ascii_lowercase();
                let f = if f == "jpeg" { "jpg".to_string() } else { f };
                if !matches!(f.as_str(), "jpg" | "png" | "webp" | "none") {
                    return Err(format!("{flag} takes jpg, png or webp, got `{f}`"));
                }
                o.convert_thumbnails = (f != "none").then_some(f);
            }
            "--split-chapters" | "--split-tracks" => o.split_chapters = true,
            "--no-split-chapters" | "--no-split-tracks" => o.split_chapters = false,
            "--remove-chapters" => {
                let r = val(&mut it)?;
                regex::Regex::new(&r).map_err(|e| format!("--remove-chapters: {e}"))?;
                o.remove_chapters.push(r);
            }
            "--no-remove-chapters" => o.remove_chapters.clear(),
            "--embed-info-json" => o.embed_info_json = true,
            "--no-embed-info-json" => o.embed_info_json = false,
            "--load-info-json" | "--load-info" => o.load_info_json = Some(PathBuf::from(val(&mut it)?)),
            "--print-to-file" => {
                let tpl = val(&mut it)?;
                let file = need(&mut it, &flag)?;
                // yt-dlp's `[WHEN:]TEMPLATE`: dx writes when the video is ready to download (`video:`, the default).
                let tpl = match tpl.split_once(':') {
                    Some((w, t)) if matches!(w, "video" | "pre_process" | "after_filter" | "before_dl") => t.to_string(),
                    _ => tpl,
                };
                o.print_to_file.push((tpl, file));
            }
            "--write-link" => {
                let k = if cfg!(windows) { "url" } else if cfg!(target_os = "macos") { "webloc" } else { "desktop" };
                o.write_links.push(k.into());
            }
            "--write-url-link" => o.write_links.push("url".into()),
            "--write-webloc-link" => o.write_links.push("webloc".into()),
            "--write-desktop-link" => o.write_links.push("desktop".into()),
            // ---- credentials ----
            "-u" | "--username" | "--http-user" | "--ftp-user" => o.username = Some(val(&mut it)?),
            "-p" | "--password" | "--http-passwd" | "--ftp-passwd" => o.password = Some(val(&mut it)?),
            "-n" | "--netrc" => o.netrc = true,
            "--no-netrc" => o.netrc = false,
            "--netrc-location" | "--netrc-path" => {
                o.netrc = true;
                o.netrc_location = Some(PathBuf::from(val(&mut it)?));
            }
            "--wait-for-video" => o.wait_for_video = Some(crate::filter::parse_wait(&val(&mut it)?)?),
            "--no-wait-for-video" => o.wait_for_video = None,
            // ---- aria2 ----
            "--min-split-size" => o.min_split_size = Some(parse_min_split(&val(&mut it)?)?),
            "--file-allocation" => {
                let v = val(&mut it)?.to_ascii_lowercase();
                if !matches!(v.as_str(), "none" | "prealloc" | "trunc" | "falloc") {
                    return Err(format!("--file-allocation takes none, prealloc, trunc or falloc, got `{v}`"));
                }
                o.file_allocation = Some(v);
            }
            "--lowest-speed-limit" => o.lowest_speed_limit = Some(parse_rate(&val(&mut it)?)?).filter(|r| *r > 0),
            "--on-download-complete" => o.on_download_complete = Some(val(&mut it)?),
            "--on-download-error" => o.on_download_error = Some(val(&mut it)?),
            "--save-session" => o.save_session = Some(PathBuf::from(val(&mut it)?)),
            "-M" | "--metalink-file" => {
                let f = val(&mut it)?;
                if f == "-" {
                    let mut s = String::new();
                    std::io::Read::read_to_string(&mut std::io::stdin(), &mut s).map_err(|e| format!("can't read stdin: {e}"))?;
                    let tmp = std::env::temp_dir().join(format!("dx-stdin-{}.meta4", std::process::id()));
                    std::fs::write(&tmp, s).map_err(|e| format!("{}: {e}", tmp.display()))?;
                    metalinks.push(tmp.to_string_lossy().into_owned());
                } else {
                    metalinks.push(f);
                }
            }
            "--follow-torrent" => {
                let v = inline.clone().unwrap_or_else(|| "true".into()).to_ascii_lowercase();
                if !matches!(v.as_str(), "true" | "false" | "mem") {
                    return Err(format!("--follow-torrent takes true, false or mem, got `{v}`"));
                }
                o.follow_torrent = Some(v);
            }
            "--follow-metalink" => {
                let v = inline.clone().unwrap_or_else(|| "true".into()).to_ascii_lowercase();
                if !matches!(v.as_str(), "true" | "false" | "mem") {
                    return Err(format!("--follow-metalink takes true, false or mem, got `{v}`"));
                }
                o.follow_metalink = Some(if v == "mem" { "true".into() } else { v });
            }
            "--bt-max-peers" => o.bt_max_peers = Some(num(&val(&mut it)?, &flag)?),
            "--dht-listen-port" => {
                // aria2 takes a list or a range (`6881-6999`); dx's DHT binds one port, the first.
                let v = val(&mut it)?;
                let first = v.split([',', '-']).next().unwrap_or("");
                o.dht_listen_port = Some(num(first, &flag)?);
            }
            // dx moves through a download's mirrors in the order given and on to the next one when a mirror fails
            // (aria2's `inorder`); there is no server speed profile to choose by, so `feedback` and `adaptive` act the
            // same. Accepted so aria2 command lines run unchanged.
            "--uri-selector" => {
                let v = val(&mut it)?;
                if !matches!(v.as_str(), "inorder" | "feedback" | "adaptive") {
                    return Err(format!("--uri-selector takes inorder, feedback or adaptive, got `{v}`"));
                }
            }
            // dx's connections split the file into equal ranges and steal the far half of the slowest one, which
            // no piece order changes. Accepted so aria2 command lines run unchanged.
            "--stream-piece-selector" => {
                let v = val(&mut it)?;
                if !matches!(v.as_str(), "default" | "inorder" | "random" | "geom") {
                    return Err(format!("--stream-piece-selector takes default, inorder, random or geom, got `{v}`"));
                }
            }
            s if s.starts_with('-') && s.len() > 1 => return Err(format!("unknown option `{s}`")),
            s => o.inputs.push(Input { link: s.to_string(), ..Default::default() }),
        }
    }
    for f in input_files {
        o.inputs.extend(read_input_file(&f)?);
    }
    for m in metalinks {
        o.inputs.push(Input { link: m, kind: Some(Kind::Metalink), ..Default::default() });
    }
    if let Some(p) = &o.load_info_json {
        // The saved info stands in for the link (`dx get --load-info-json FILE` needs no other).
        o.inputs.insert(0, Input { link: p.to_string_lossy().into_owned(), kind: Some(Kind::Site), info_json: true, ..Default::default() });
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
    // A site's own pseudo-link that carries a URL (`teachable:https://...`): an extractor that claims it takes it.
    if !l.starts_with("http://") && !l.starts_with("https://") && dx_core::extract::sites::claims(link) {
        return Kind::Site;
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
        // A path that names a downloadable file (zip, iso, mp4, ...) is a file; anything else (no extension, .html,
        // .php, a site's own suffix such as `.chn` or `.cfm`) is a page that may hold a video, for the site
        // extractors and the page scan. Feeds (.rss, .xml) may be a podcast.
        if is_file_ext(&ext.to_ascii_lowercase()) {
            return Kind::File;
        }
        return Kind::Site;
    }
    // A local .torrent file has its name; anything else that isn't a file here is a site's own id or pseudo-link
    // (`wyborcza:video:26207634`, a bare playlist id), for the site extractors.
    if !link.contains("://") && !std::path::Path::new(link.trim()).exists() {
        return Kind::Site;
    }
    Kind::Torrent
}

/// Extensions of files people download as they are (not web pages).
fn is_file_ext(ext: &str) -> bool {
    matches!(
        ext,
        // archives and disk images
        "zip" | "7z" | "rar" | "tar" | "gz" | "tgz" | "bz2" | "tbz" | "tbz2" | "xz" | "txz" | "zst" | "lz" | "lzma" | "z"
            | "cab" | "iso" | "img" | "dmg" | "vhd" | "vhdx" | "vmdk" | "qcow2" | "ova" | "wim" | "cpio" | "sit" | "lz4"
        // packages and programs
            | "exe" | "msi" | "msix" | "appx" | "apk" | "apks" | "xapk" | "aab" | "ipa" | "deb" | "rpm" | "pkg" | "snap"
            | "flatpak" | "appimage" | "jar" | "war" | "whl" | "gem" | "crate" | "nupkg" | "bin" | "run" | "sh" | "bat"
            | "ps1" | "efi" | "rom" | "elf" | "so" | "dll" | "sys" | "kext"
        // media
            | "mp4" | "m4v" | "mkv" | "webm" | "mov" | "avi" | "wmv" | "flv" | "mpg" | "mpeg" | "m2ts" | "mts" | "ts"
            | "3gp" | "ogv" | "vob" | "mp3" | "m4a" | "m4b" | "aac" | "flac" | "wav" | "ogg" | "oga" | "opus" | "wma"
            | "alac" | "aiff" | "aif" | "ape" | "mka" | "mid" | "midi" | "ac3" | "eac3" | "dts" | "amr"
        // images
            | "jpg" | "jpeg" | "png" | "gif" | "webp" | "avif" | "heic" | "heif" | "bmp" | "tif" | "tiff" | "svg" | "ico"
            | "psd" | "raw" | "cr2" | "nef" | "dng" | "jxl"
        // documents and data
            | "pdf" | "epub" | "mobi" | "azw3" | "djvu" | "cbz" | "cbr" | "doc" | "docx" | "xls" | "xlsx" | "ppt"
            | "pptx" | "odt" | "ods" | "odp" | "rtf" | "txt" | "csv" | "tsv" | "json" | "jsonl" | "ndjson" | "yaml"
            | "yml" | "toml" | "md" | "log" | "sql" | "db" | "sqlite" | "parquet" | "arrow" | "h5" | "hdf5" | "npz"
            | "npy" | "pt" | "pth" | "ckpt" | "safetensors" | "gguf" | "onnx" | "tflite" | "pb" | "mat" | "nc" | "srt"
            | "vtt" | "ass" | "ssa" | "sub" | "torrent" | "asc" | "sig" | "sha256" | "sha512" | "md5" | "sha1" | "pem"
            | "crt" | "key" | "pub" | "ttf" | "otf" | "woff" | "woff2" | "eot" | "css" | "js" | "mjs" | "wasm" | "map"
            | "stl" | "obj" | "fbx" | "glb" | "gltf" | "blend" | "3mf" | "step" | "stp" | "dwg" | "dxf" | "kmz" | "kml"
            | "gpx" | "pbf" | "osm" | "tif2" | "hex" | "uf2" | "dat" | "patch" | "diff"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn site_suffixes_are_pages_and_files_are_files() {
        assert_eq!(guess_kind("https://video.kenh14.vn/video/x-316173.chn"), Kind::Site);
        assert_eq!(guess_kind("https://a.test/watch.cfm?id=1"), Kind::Site);
        assert_eq!(guess_kind("https://a.test/pub/linux-6.1.tar.xz"), Kind::File);
        assert_eq!(guess_kind("https://a.test/movie.MP4"), Kind::File);
        assert_eq!(guess_kind("https://a.test/model.safetensors"), Kind::File);
        assert_eq!(guess_kind("wyborcza:video:26207634"), Kind::Site);
        assert_eq!(guess_kind("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567"), Kind::Torrent);
    }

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
    fn yt_dlp_selection_and_naming_flags() {
        let o = parse_args(&args(&[
            "https://x/v", "--download-archive", "a.txt", "--break-on-existing", "--break-per-input", "--max-downloads", "3",
            "--match-filters", "duration > 60 & !is_live", "--match-filter", "like_count >? 10", "--date", "20240105",
            "--min-filesize", "50k", "--max-filesize", "1.5G", "--age-limit", "18", "--playlist-reverse", "--playlist-random",
            "--lazy-playlist", "--abort-on-error", "-S", "res:720,+size", "--format-sort-force", "--prefer-free-formats",
            "--check-formats", "--restrict-filenames", "--windows-filenames", "--trim-filenames", "40", "--mtime",
            "--force-overwrites", "--no-continue", "--no-part", "--sleep-interval", "2", "--max-sleep-interval", "5",
            "--sleep-requests", "0.5", "--sleep-subtitles", "1", "--list-subs", "--convert-subs", "srt", "--convert-thumbnails",
            "jpeg", "--split-chapters", "--remove-chapters", "(?i)intro", "--embed-info-json", "--print-to-file",
            "video:%(title)s", "titles.txt", "--write-url-link", "-u", "me", "-p", "pw", "--netrc-location", "/tmp/n",
            "--wait-for-video", "60-600", "-P", "subtitle:subs", "-P", "home:/dl", "-o", "chapter:%(section_title)s.%(ext)s",
        ]))
        .unwrap();
        assert_eq!(o.download_archive, Some(PathBuf::from("a.txt")));
        assert!(o.break_on_existing && o.break_per_input && o.abort_on_error);
        assert_eq!(o.max_downloads, Some(3));
        assert_eq!(o.match_filters.len(), 2);
        assert_eq!((o.date_after.as_deref(), o.date_before.as_deref()), (Some("20240105"), Some("20240105")));
        assert_eq!((o.min_filesize, o.max_filesize), (Some(50 * 1024), Some((1.5 * 1024f64.powi(3)) as u64)));
        assert_eq!(o.age_limit, Some(18));
        assert!(o.playlist_reverse && o.playlist_random);
        assert_eq!(o.format_sort, vec!["res:720,+size".to_string()]);
        assert!(o.format_sort_force && o.prefer_free_formats && o.check_formats);
        assert!(o.restrict_filenames && o.windows_filenames && o.mtime && o.force_overwrites && o.no_continue);
        assert_eq!(o.trim_filenames, Some(40));
        assert_eq!((o.sleep_interval, o.max_sleep_interval, o.sleep_requests, o.sleep_subtitles), (Some(2.0), Some(5.0), Some(0.5), Some(1.0)));
        assert!(o.list_subs && o.split_chapters && o.embed_info_json);
        assert_eq!((o.convert_subs.as_deref(), o.convert_thumbnails.as_deref()), (Some("srt"), Some("jpg")));
        assert_eq!(o.remove_chapters, vec!["(?i)intro".to_string()]);
        assert_eq!(o.print_to_file, vec![("%(title)s".to_string(), "titles.txt".to_string())]);
        assert_eq!(o.write_links, vec!["url".to_string()]);
        assert_eq!((o.username.as_deref(), o.password.as_deref()), (Some("me"), Some("pw")));
        assert!(o.netrc);
        assert_eq!(o.wait_for_video, Some((60, Some(600))));
        assert_eq!(o.type_path("subtitle"), Some(&PathBuf::from("subs")));
        assert_eq!(o.dir, Some(PathBuf::from("/dl")));
        assert_eq!(o.chapter_template(), "%(section_title)s.%(ext)s");
        assert_eq!(o.existing_policy(), Existing::Overwrite);
        // Bad values are refused when parsed.
        for bad in [
            &["x", "--match-filters", "duration >"][..],
            &["x", "-S", "bogus"],
            &["x", "--convert-subs", "txt"],
            &["x", "--remove-chapters", "("],
            &["x", "-P", "temp:/tmp"],
            &["x", "--date", "2024-13-45"],
            &["x", "-o", "thumbnail:%(id)s"],
        ] {
            assert!(parse_args(&args(bad)).is_err(), "{bad:?}");
        }
        let o = parse_args(&args(&["--load-info-json", "/tmp/v.info.json"])).unwrap();
        assert!(o.inputs[0].info_json);
    }

    #[test]
    fn aria2_flags_and_shared_letters() {
        let o = parse_args(&args(&[
            "https://a/b.iso", "-k", "20M", "--file-allocation=falloc", "--allow-overwrite=true", "--auto-file-renaming=false",
            "--conditional-get=true", "--remote-time=true", "--lowest-speed-limit=10K", "--on-download-complete", "/bin/true",
            "--on-download-error", "/bin/false", "--save-session", "s.txt", "--follow-torrent=false", "--follow-metalink=mem",
            "--bt-max-peers", "0", "--dht-listen-port", "6881-6999", "--uri-selector=feedback", "--stream-piece-selector=geom",
            "-M", "/tmp/x.meta4",
        ]))
        .unwrap();
        assert_eq!(o.min_split_size, Some(20 << 20));
        assert_eq!(o.file_allocation.as_deref(), Some("falloc"));
        assert!(o.allow_overwrite && o.conditional_get && o.mtime);
        assert_eq!(o.auto_file_renaming, Some(false));
        assert_eq!(o.lowest_speed_limit, Some(10 * 1024));
        assert_eq!(o.on_download_complete.as_deref(), Some("/bin/true"));
        assert_eq!(o.save_session, Some(PathBuf::from("s.txt")));
        assert_eq!((o.follow_torrent.as_deref(), o.follow_metalink.as_deref()), (Some("false"), Some("true")));
        assert_eq!((o.bt_max_peers, o.dht_listen_port), (Some(0), Some(6881)));
        assert_eq!(o.inputs[1].kind, Some(Kind::Metalink));
        // --allow-overwrite wins over --auto-file-renaming=false; without it the download fails on an existing file.
        assert_eq!(o.existing_policy(), Existing::Overwrite);
        assert_eq!(parse_args(&args(&["a", "--auto-file-renaming=false"])).unwrap().existing_policy(), Existing::Fail);
        assert_eq!(parse_args(&args(&["a", "-w"])).unwrap().existing_policy(), Existing::Keep);
        assert_eq!(parse_args(&args(&["a"])).unwrap().existing_policy(), Existing::Default);
        // `-k`: aria2's size, else yt-dlp's keep-video.
        let o = parse_args(&args(&["a", "-k"])).unwrap();
        assert!(o.keep_video && o.min_split_size.is_none());
        let o = parse_args(&args(&["-k", "https://x/v"])).unwrap();
        assert!(o.keep_video);
        assert!(parse_args(&args(&["a", "--min-split-size", "512K"])).is_err());
        // `-R`: yt-dlp's retries with a number, else aria2's remote time.
        let o = parse_args(&args(&["a", "-R", "7"])).unwrap();
        assert_eq!((o.max_tries, o.mtime), (Some(7), false));
        assert!(parse_args(&args(&["a", "-R"])).unwrap().mtime);
        // `-i`: aria2's input file when one follows, else yt-dlp's --ignore-errors.
        let o = parse_args(&args(&["-i", "https://x/v"])).unwrap();
        assert!(o.ignore_errors);
        assert_eq!(o.inputs[0].link, "https://x/v");
        // `-c` is the default; `--continue=false` is aria2's way to say --no-continue.
        assert!(!parse_args(&args(&["a", "-c"])).unwrap().no_continue);
        assert!(parse_args(&args(&["a", "--continue=false"])).unwrap().no_continue);
        assert!(parse_args(&args(&["a", "--file-allocation", "sparse"])).is_err());
        assert!(parse_args(&args(&["a", "--follow-torrent=maybe"])).is_err());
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
        assert_eq!(guess_kind("teachable:https://learn.vrdev.school/p/gear-vr-developer-mini"), Kind::Site);
        assert_eq!(parse_rate("1.5M").unwrap(), 1_572_864);
    }
}
