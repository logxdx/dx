<p align="center"><img src="docs/poster.png" alt="dx: download anything. One Rust binary for video sites, streams, torrents and files." width="720"></p>

# dx: download anything

dx is one Rust binary that downloads from video sites, HLS/DASH streams, torrents, magnet links, HTTP, FTP/FTPS,
SFTP and Metalink. It does the everyday jobs of **yt-dlp** and **aria2c**, takes most of their flags, and serves
aria2's JSON-RPC. It prints plain text that people and agents read alike, and one JSON object when you add `--json`.
dx is an internal tool, meant for internal use.

- **1,018 site extractors**, native Rust ports of every working yt-dlp extractor (Shahid is the one left out), plus a
  generic scan that finds the video in any other page.
- **No Python, no ffmpeg.** Joining video and audio, rewrapping, audio conversion, subtitles, chapters, tags and
  SponsorBlock cuts are all done in Rust.
- **One file:** a 35.8 MB stripped release binary (15.6 MB gzipped) that needs only the system C library.

```bash
dx 'https://www.youtube.com/watch?v=jNQXAC9IVRw'          # best video + audio, joined in Rust
dx -f 'bv[height<=720]+ba/b' -o '%(title)s.%(ext)s' URL   # yt-dlp format selector and output template
dx -x --audio-format mp3 --embed-metadata --embed-thumbnail URL  # audio, converted, tagged, with cover art
dx -F URL      dx -j URL      dx --print '%(title)s' URL   # formats, info JSON, templates
dx https://example.org/big.iso -s 16 --checksum sha-256=…  # 16 connections, verified
dx -i links.txt --jobs 4                                   # aria2 input file
dx 'magnet:?xt=urn:btih:…' --files 0,3                     # torrent, chosen files
dx sftp://me@nas.local/srv/backup.tar -s 4                 # SFTP with ~/.ssh keys or ssh-agent
dx serve --rpc-secret s3cret                               # aria2 RPC on :6800 (AriaNg and others work)
```

## Contents

- [Install](#install)
- [Commands](#commands)
- [What it downloads](#what-it-downloads)
- [Flags](#flags)
- [Output](#output)
- [Speed against aria2c](#speed-against-aria2c)
- [How it behaves](#how-it-behaves)
- [Limits](#limits)

## Install

You need stable Rust and a C compiler (for aws-lc, the TLS crypto). Nothing else is needed at run time.

```bash
git clone https://github.com/logxdx/dx && cd dx
cargo build --release
cp target/release/dx ~/.local/bin/
```

## Commands

| Command | What it does |
| --- | --- |
| `dx [get] <link>... [flags]` | Download every link and wait until all are done. `get` is optional. |
| `dx info <link> [flags]` | Show what a link holds without downloading: a torrent's files, a stream's qualities, a site's formats. |
| `dx serve [--rpc-listen-port N]` | Run an aria2-compatible JSON-RPC server over HTTP and WebSocket. |
| `dx mux <video> <audio> <out>` | Join a video and an audio file without re-encoding (mp4 or webm out). |
| `dx mux <in> <out>` | Rewrap a file without re-encoding: TS, MP4, MKV or WebM in; mp4, mkv or webm out. |
| `dx audio <file>` | Take the audio out of a media file, copied or converted (`--audio-format`, `--audio-quality`, `--embed-metadata`). |
| `dx extractors [url...]` | List the site extractors, or say which of the given links one claims. |
| `dx version` | Print dx's version and its torrent engine's. |

## What it downloads

dx guesses what a link is from its text. `--as torrent|file|stream|site|ftp|sftp|metalink` overrides the guess.

| Link | Handled as |
| --- | --- |
| A page on a supported site, or any page with a video in it | Site extraction, then the chosen format(s) |
| `ytsearchN:query` | The first N YouTube results |
| `….m3u8`, `….mpd` | HLS or DASH stream: picks a quality, decrypts AES-128 HLS, saves one file; a live stream is recorded |
| `magnet:?…`, a 40-hex info hash, a `.torrent` path or URL | Torrent: DHT, trackers, web seeds, chosen files |
| `….meta4`, `….metalink` | Metalink 3/4: every file, mirrors by priority, the strongest hash checked |
| `ftp://`, `ftps://`, `ftpes://` | FTP and FTPS: split over several connections, resumable |
| `sftp://[user[:pass]@]host[:port]/path` | SFTP over pure-Rust SSH: several handles with pipelined reads, resumable |
| Any other `http(s)://` link | A file: parallel connections with work stealing, resumable, mirrors |

### Sites

`dx extractors` lists all 1,018. They cover:

- **Video platforms:** YouTube (videos, playlists, channels, search, live), Vimeo, Dailymotion, Twitch, Kick,
  Bilibili, Niconico, Odysee, PeerTube and Mastodon (any instance), VK, OK.ru, Rutube and hundreds more.
- **Social:** X/Twitter, Reddit, Bluesky, TikTok, Instagram, Facebook, Threads, Tumblr, Pinterest, Snapchat
  Spotlight, Telegram public posts.
- **Broadcasters and news:** ARD, ZDF, Arte, France TV, RaiPlay, RTVE, SVT, NRK, DR, Yle, CBC, PBS, NHK, BBC clips,
  CNN, NBC, CBS, ABC, Fox and many national and regional channels.
- **Audio and podcasts:** SoundCloud, Bandcamp, Mixcloud, Audius, Apple Podcasts, any RSS/Atom feed, radio stations
  and their live streams.
- **File hosts:** Google Drive, Dropbox, OneDrive/SharePoint, MediaFire, Pixeldrain, WeTransfer, Mega (decrypted in
  Rust).
- **Player platforms sites embed:** JW Player, Brightcove, Kaltura, Wistia, Vidyard, ThePlatform, Mux, Bunny Stream,
  Cloudflare Stream, VideoPress and others. A page that embeds one of these is handed to it, with the page as Referer.

Some sites need more than a link. They answer with a clear error code instead of a half-finished file:

- `LOGIN_REQUIRED`: pass a signed-in browser's cookies with `--cookies` or `--cookies-from-browser`.
- `GEO_BLOCKED`: the site plays only in some countries; dx doesn't fake a location, so use `--proxy`.
- `BLOCKED`: a bot check answered; dx doesn't solve them.
- `DRM_PROTECTED`: the media is encrypted with DRM; dx doesn't remove it.

## Flags

dx takes yt-dlp's and aria2c's flag names. Where the two disagree, the table says which meaning dx uses. Sizes take
`K`, `M` and `G` (`500K`, `1.5G`); rates are bytes per second.

### Where files go

| Flag | What it does |
| --- | --- |
| `-d`, `--dir`, `-P`, `--paths DIR` | Folder to save into. Default: the current folder. `-P home:DIR` works too. |
| `-P TYPE:DIR` | Put extra files elsewhere. `TYPE` is `subtitle`, `thumbnail`, `description`, `infojson`, `link` or `chapter`. `-P temp:` is refused: dx keeps `<name>.part` beside the file it becomes. |
| `-o`, `--output TEMPLATE` | File name. For sites, a yt-dlp template such as `'%(title)s [%(id)s].%(ext)s'`, with `%(field)05d`-style formats. |
| `-o chapter:TEMPLATE` | Names the files `--split-chapters` writes. |
| `-i`, `-a`, `--input-file FILE` | Read links from `FILE` (`-` for stdin) in aria2's format: tab-separated mirrors, then indented `dir=`, `out=`, `checksum=` and `select-file=` lines. `-i` with no existing file after it means yt-dlp's `--ignore-errors`. |
| `-M`, `--metalink-file FILE` | Read a Metalink file (`-` for stdin). |
| `--follow-metalink=false` | Save a remote Metalink file as it is instead of downloading what it lists. |
| `--restrict-filenames` | ASCII names only, with no spaces or `&`. |
| `--windows-filenames` | Names that are valid on Windows. |
| `--trim-filenames N` | Cut file names to `N` characters. |
| `--load-info-json FILE` | Download from a saved info JSON (from `--write-info-json`, `-j` or `-J`) without reading the page again. Its links must still work. |

### Files already there

| Flag | What it does |
| --- | --- |
| *(default)* | A site video already downloaded is skipped. A plain file that matches (size and validators) is kept; a different one is saved as `name (1).ext` (aria2 would write `name.1.ext`). |
| `-w`, `--no-overwrites` | Keep whatever is there; it is reported as already downloaded. |
| `--force-overwrites`, `--allow-overwrite[=true]` | Replace it. |
| `--auto-file-renaming=false` | Fail with `FILE_EXISTS` instead of picking a free name. |
| `-c`, `--continue` | Continue a part file. This is the default. |
| `--no-continue`, `--continue=false` | Start over. |
| `--no-part` | Accepted, no effect: dx always writes `<name>.part` and renames it when done, because resume and connection splitting need that file. |
| `--conditional-get` | Plain files: download only when the server's copy is newer than the local file (If-Modified-Since). |
| `--mtime`, `-R`, `--remote-time` | Give the file the server's Last-Modified time. Off by default, as in current yt-dlp. |
| `--no-mtime` | Leave the file's time as the download time. |

### Format and quality (sites and streams)

| Flag | What it does |
| --- | --- |
| `-f`, `--format SPEC` | yt-dlp's format selector. Default `bv*+ba/b`. Examples: `'bv[height<=720]+ba/b'`, `'b[ext=mp4]'`, `worst`. |
| `--quality Q` | Shortcut for `-f`: `best`, `worst`, or a height such as `720`. |
| `-S`, `--format-sort FIELDS` | yt-dlp's sort fields and limits, ahead of its default order: `res:720`, `+size`, `vcodec:h264`, `ext:mp4:m4a`, `fps`, `br`, `proto`, `lang`. |
| `--format-sort-force` | Use only your `-S` order, ignoring the site's preferred formats. |
| `--prefer-free-formats` | At equal quality, prefer WebM/Opus over MP4/M4A. |
| `--check-formats` | Try each picked file with a one-byte request; drop a dead one and choose again. HLS/DASH variants are checked when their playlist is read. |
| `--merge-output-format EXT` | Container for joined video and audio: `mp4`, `mkv` or `webm`. |

### Audio

| Flag | What it does |
| --- | --- |
| `-x`, `--extract-audio` | Download the best audio only and save it as an audio file: copied into its own container (m4a, opus, ogg, mp3, flac), or converted with `--audio-format`. |
| `--audio-format F` | `best` (default: copy as it comes), `mp3`, `aac`, `m4a`, `opus`, `vorbis`, `flac`, `alac` or `wav`, or rules such as `webm>opus/mp3`. Converted in Rust. A source already in that codec is copied, not re-encoded. |
| `--audio-quality Q` | `0` (best) to `10` VBR, or a bit rate such as `128K`. Default `5`. |
| `-k`, `--keep-video` | Keep the downloaded video after `-x`. (`-k SIZE` with a size is aria2's `--min-split-size`.) |

### Post-processing (all in Rust, no re-encoding of video)

| Flag | What it does |
| --- | --- |
| `--embed-metadata` | Write title, artist, date, description, link and chapters into the file (MP4/M4A, MKV/WebM, MP3, Opus/Ogg, FLAC). |
| `--embed-thumbnail` | Add the thumbnail as cover art (MP4/M4A, MKV, MP3, Opus/Ogg). |
| `--embed-subs` | Add subtitles as soft tracks (MP4, MKV, WebM). `--sub-langs` picks the languages. |
| `--embed-chapters` | Write chapters: the site's, or timestamps found in the description. On with `--embed-metadata`, as in yt-dlp. |
| `--no-embed-chapters` | Leave chapters out. |
| `--embed-info-json` | Attach the info JSON to MKV and MKA files. |
| `--remux-video FMT` | Copy the streams into `mp4`, `mkv`, `webm` or `mov`, or rules such as `webm>mkv/mp4`. |
| `--split-chapters` | Also write each chapter to its own file. Cuts land on keyframes. |
| `--remove-chapters REGEX` | Cut out the chapters whose title matches. Repeatable. |
| `--sponsorblock-mark CATS` | YouTube: add SponsorBlock segments as chapters. Categories: `sponsor`, `intro`, `outro`, `selfpromo`, `preview`, `filler`, `interaction`, `music_offtopic`, `poi_highlight`, `chapter`, `all`, or `-name` to exclude one. |
| `--sponsorblock-remove CATS` | YouTube: cut those segments out. Each cut moves to the nearest keyframe; chapters and subtitles move with it. |
| `--sponsorblock-api URL` | SponsorBlock server. Default `https://sponsor.ajay.app`. Only a 4-character hash prefix of the video id is sent. |
| `--no-sponsorblock` | Turn SponsorBlock off. |
| `--exec CMD` | Run `CMD` on each finished file; `{}` is the quoted path. Repeatable. |

### Playlists and filters

| Flag | What it does |
| --- | --- |
| `-I`, `--playlist-items 1,3-5` | Only these entries. |
| `--playlist-start N`, `--playlist-end N` | First and last entry to take. |
| `--yes-playlist` | A YouTube watch link with `&list=` downloads the whole playlist. |
| `--no-playlist` | Only the video. This is dx's default (yt-dlp's default is the playlist). |
| `--playlist-reverse`, `--playlist-random` | Take the entries in reverse or random order. |
| `--flat-playlist` | List the entries without reading each one. |
| `--lazy-playlist` | Accepted, no effect: entries are always read one at a time as their turn comes. |
| `--match-title REGEX` | Only entries whose title matches. |
| `--match-filters FILTER` | yt-dlp's filter language, e.g. `'duration > 60 & !is_live'`, `'like_count >=? 100'`. Repeatable; passing any one is enough. |
| `--break-match-filters FILTER` | Stop the whole run at the first video that fails it. |
| `--date`, `--datebefore`, `--dateafter DATE` | `YYYYMMDD`, or `now`, `today`, `yesterday`, with `-N(day\|week\|month\|year)s`. |
| `--min-filesize`, `--max-filesize SIZE` | The size the site gives, or the size the bit rate implies. |
| `--age-limit YEARS` | Skip videos rated above it. |
| `--download-archive FILE` | Record each finished video as `extractor id` and skip those already listed. The format is yt-dlp's, so an archive can be shared. |
| `--force-download-archive` | Record videos even with `-s`, `--skip-download` or `--print`. |
| `--break-on-existing` | Stop at the first video already in the archive. |
| `--break-per-input` | Make `--break-on-existing` stop only the current link. |
| `--max-downloads N` | Stop after `N` videos (exit code 101). |
| `-i`, `--ignore-errors` | A failed post-processing step leaves the download a success with a warning. Failed downloads never stop the others. |
| `--abort-on-error` | Start no further download after one fails. `--no-abort-on-error` turns it off. |
| `--wait-for-video MIN[-MAX]` | A premiere or live stream that hasn't started: read the page again after a wait (random within the range) until it does. |

### Information only (nothing downloaded)

| Flag | What it does |
| --- | --- |
| `-j`, `--dump-json` | One info JSON per video, with yt-dlp's field names. |
| `-J`, `--dump-single-json` | One JSON for the whole link, playlists included. |
| `-F`, `--list-formats` | Format table (with `--json`: the formats as JSON on stdout, the table on stderr). |
| `--list-subs` | Subtitle table (with `--json`: JSON on stdout, the table on stderr). |
| `-g`, `--get-url` | The media links. |
| `--print TEMPLATE` | Print a yt-dlp template per video. |
| `--print-to-file TEMPLATE FILE` | Append the template's line to `FILE` (itself a template), and still download. |
| `-s`, `--simulate`, `--skip-download` | Do everything except the download. |

### Extra files

| Flag | What it does |
| --- | --- |
| `--write-info-json` | Save the info JSON beside the file. |
| `--write-subs`, `--write-auto-subs` | Save subtitles, and automatic captions too. |
| `--sub-langs LANGS` | Languages to take, e.g. `en,de`, or `all`. |
| `--sub-format FMT` | Preferred subtitle format: `vtt`, `srv3` or `json3`. |
| `--convert-subs FMT` | Convert saved subtitles to `srt`, `vtt`, `ass` or `lrc` (styling is dropped). |
| `--write-thumbnail` | Save the thumbnail. |
| `--convert-thumbnails FMT` | Convert it to `jpg`, `png` or `webp` (webp is written lossless). |
| `--write-description` | Save the description as a `.description` file. |
| `--write-link`, `--write-url-link`, `--write-webloc-link`, `--write-desktop-link` | Save an internet shortcut to the page. |
| `--sleep-subtitles SECS` | Pause before each subtitle download. |

### Network

| Flag | What it does |
| --- | --- |
| `--proxy`, `--all-proxy URL` | `http://`, `https://` or `socks5://` proxy for every request. |
| `--cookies FILE` | A Netscape `cookies.txt` file. |
| `--cookies-from-browser BROWSER[+KEYRING][:PROFILE][::CONTAINER]` | Read cookies straight from a browser profile: Firefox, LibreWolf, Zen, Chrome, Chromium, Brave, Edge, Opera, Vivaldi, Whale or Safari. With `--cookies FILE` as well, the merged cookies are saved there. dx prints how many cookies it read, never their values. |
| `-U`, `--user-agent UA` | User-Agent for every request. |
| `--referer URL` | Referer for every request. |
| `--header 'Name: value'` | Extra request header. Repeatable. It is also sent with every segment of a stream. |
| `-r`, `--limit-rate`, `--max-download-limit RATE` | Speed cap, e.g. `500K`, `4M`. |
| `-m`, `--max-tries`, `--retries N` | Tries per connection before giving up. Default 10; `0` means no limit. |
| `--retry-wait SECS` | Fixed wait between tries. Default: backoff of 1 s, 2 s, 4 s … up to 60 s. |
| `--connect-timeout`, `--socket-timeout SECS` | Time allowed per connection attempt. Default 15. |
| `--ca-certificate FILE` | FTPS: also trust the CA certificates in this PEM file. |
| `--check-certificate=false`, `--no-check-certificate` | FTPS: don't check the server's certificate. |
| `-u`, `--username`, `--http-user`, `--ftp-user USER` | Login for plain file, FTP and SFTP links (HTTP basic auth). Not used for site logins. |
| `-p`, `--password`, `--http-passwd`, `--ftp-passwd PASS` | The password that goes with it. |
| `-n`, `--netrc` | Take the login from `~/.netrc`. (aria2's `-n` means the opposite; dx reads `.netrc` only when asked.) |
| `--netrc-location PATH` | Read this `.netrc` instead. |
| `--sleep-interval`, `--min-sleep-interval SECS` | Pause before each download. |
| `--max-sleep-interval SECS` | With `--sleep-interval`, pause a random time up to this. |
| `--sleep-requests SECS` | Pause between a site's page and API requests. |

### Speed

| Flag | What it does |
| --- | --- |
| `-x`, `--max-connection-per-server`, `-s`, `--split`, `--segments N` | Connections per file link. Default 8; FTP and SFTP default 4 (SFTP: handles on one SSH connection). |
| `-k`, `--min-split-size SIZE` | 1M to 1024M. A file under twice this size takes one connection, and no part is smaller. |
| `-N`, `--concurrent-fragments N` | Stream segments downloaded at once. Default 6. If the server refuses that many (YouTube's does above about 4), dx halves the number and carries on. |
| `--jobs`, `--max-concurrent-downloads N` | Downloads at once. Default 5. |
| `--file-allocation MODE` | How the part file gets its length: `none` grows it as bytes arrive, `trunc` (default) sets it, `prealloc` and `falloc` reserve the blocks. |
| `--lowest-speed-limit RATE` | At or under this speed for 5 s (after the first 10 s): move to the next mirror, else fail with `TOO_SLOW`. |
| `--uri-selector`, `--stream-piece-selector` | Accepted, no effect. Mirrors are tried in order, the next on failure, and a free connection takes over the slowest one's remaining range. |

### Torrents

| Flag | What it does |
| --- | --- |
| `--files`, `--select-file 0,2` | Download only these files (indexes from `dx info`). |
| `--seed-ratio R`, `--seed-time MIN` | Keep seeding until this ratio or time. Default: stop when done. |
| `--bt-tracker URL[,URL]` | Add trackers. |
| `--listen-port N` | Port for incoming peers. |
| `--enable-upnp` | Open that port on the router with UPnP. |
| `--bt-max-peers N` | Peers per torrent. Default 200; `0` means no limit. |
| `--dht-listen-port PORT` | DHT's UDP port (the first of a list or range). |
| `--follow-torrent=true\|mem\|false` | For a `.torrent` link: `true` saves the `.torrent` and downloads its contents, `mem` (default) only downloads the contents, `false` only saves the `.torrent`. |

### Control

| Flag | What it does |
| --- | --- |
| `--checksum ALG=HEX` | Check the finished file: `md5`, `sha-1`, `sha-256` or `sha-512`. |
| `--timeout SECS` | Stop after this long (exit code 3). A live recording ends a little before, to join its tracks in time. |
| `--progress SECS` | A progress line on stderr every `SECS`. Default 5; `0` turns it off. |
| `--json` | JSON output: one object on stdout, one JSON line per event on stderr. |
| `--state DIR` | Where resume state is kept. Default `$DX_STATE`, else `~/.local/state/dx`. |
| `--keep-state` | Keep the state after a success. |
| `--as KIND` | Treat the links as `torrent`, `file`, `stream`, `site`, `ftp`, `sftp` or `metalink`. |
| `--on-download-complete CMD` | Run `CMD` (no shell) with aria2's three arguments: id, number of files, first file. |
| `--on-download-error CMD` | The same, for a failed download. |
| `--save-session FILE` | Write failed and unfinished downloads to `FILE` in aria2's input format, ready for `-i FILE`. |

### Server (`dx serve`)

| Flag | What it does |
| --- | --- |
| `--rpc-listen-port N` | Port to listen on. Default 6800. |
| `--rpc-listen-all` | Listen on every interface, not just localhost. |
| `--rpc-secret TOKEN` | Require aria2's `token:` secret on every call. |

The server answers on `http://host:N/jsonrpc` (POST and the GET form) and `ws://host:N/jsonrpc`, with CORS.
WebSocket clients get aria2's notifications: `onDownloadStart`, `onDownloadPause`, `onDownloadStop`,
`onDownloadComplete`, `onDownloadError` and `onBtDownloadComplete`. Supported methods:

- adding: `addUri`, `addTorrent`, `addMetalink`;
- control: `pause`, `unpause` (and their `…All` forms), `remove`, `shutdown`;
- status: `tellStatus`, `tellActive`, `tellWaiting`, `tellStopped`, `getFiles`, `getUris`, `getGlobalStat`;
- options: `getOption`, `getGlobalOption`, `changeGlobalOption`;
- results: `purgeDownloadResult`, `removeDownloadResult`;
- info: `getVersion`, `getSessionInfo`;
- `system.multicall`, `system.listMethods`, `system.listNotifications`.

`addUri` takes any link dx handles: a YouTube URL downloads the video, and a playlist adds one download per entry.
Downloads left unfinished come back when the server restarts.

### Exit codes

| Code | Meaning |
| --- | --- |
| 0 | Done |
| 1 | Failed |
| 2 | Bad usage |
| 3 | Timed out (`--timeout`) |
| 101 | Stopped early by `--max-downloads`, `--break-on-existing` or `--break-match-filters`, as in yt-dlp |

## Output

By default dx prints plain text:

```
$ dx 'https://www.youtube.com/watch?v=2j84O33hnts'
Downloaded: Haikyu!! Most Iconic Volleyball Moments Compilation (67.2 MiB, format 399+251, in 5s)
  /home/me/Haikyu!! Most Iconic Volleyball Moments Compilation [2j84O33hnts].mkv
```

A failure reads `Failed: <link or title>` with the reason and its code (below) on the next line, and the exit code
says the same. Progress goes to stderr as `name  45%  31.7 MiB of 70.5 MiB  12.3 MiB/s  3s left`.

With `--json`:

- **stdout:** exactly one JSON object.
  - Success: `{"ok":true,"kind","id","name","folder","files":[absolute paths],"bytes","secs",…}`. Site downloads add
    yt-dlp's info fields (`title`, `uploader`, `duration`, `format_id`, …). With `-x` there is an `audio` object; after
    post-processing, `chapters`, `subtitles`, `sponsorblock`, `remuxed` and `warnings`.
  - Several links: `{"ok","count","failed","results":[…]}`.
  - Failure: `{"ok":false,"code","message"}`. Codes:
    - transfer: `HTTP_STATUS`, `NETWORK`, `NOT_FOUND`, `NEEDS_LINK`, `CHECKSUM_MISMATCH`, `FTP_FAILED`,
      `SFTP_FAILED`, `TLS_CERTIFICATE`, `HOST_KEY_MISMATCH`, `TOO_SLOW`, `FILE_EXISTS`;
    - site: `LOGIN_REQUIRED`, `GEO_BLOCKED`, `BLOCKED`, `DRM_PROTECTED`, `VIDEO_UNAVAILABLE`, `FORMAT_UNAVAILABLE`,
      `NOT_LIVE`, `EXTRACTOR_FAILED`, `UNSUPPORTED_URL`;
    - after the download: `POSTPROCESS_FAILED` (the downloaded file stays and is listed), `EXEC_FAILED`, `AUDIO_FAILED`;
    - the call itself: `USAGE`, `TIMEOUT`.
- **stderr:** one JSON line per event: progress every `--progress` seconds, waits and notices.

## Speed against aria2c

All on one machine, dx and aria2c alternating: `-x N -s N -k 1M --file-allocation=none` for aria2c (1.37.0) and
`-s N` for dx. Both tools produced identical files every time (same SHA-256).

**Local server, 24 December 2026.** 256 MiB at 8 MiB/s per TCP connection, every third connection 5× slower, a fresh
server for every run, median of 3 runs:

| Connections | dx | aria2c |
| --- | --- | --- |
| 4 | 9.99 s | 10.24 s |
| 8 | 5.31 s | 5.65 s |
| 16 | 3.14 s | 3.14 s |

**cdn.kernel.org, linux-6.6.tar.xz (140 MB), 8 connections, 24 December 2026, 5 alternating runs each:** dx 6.5–7.8 s
(median 7.7, mean 7.4), aria2c 7.3–8.1 s (median 7.5, mean 7.6). The internet link is the limit here (one curl
connection takes 8.0 s), so the two are level within its swings.

A free connection takes over the far end of the slowest one's range until the last fraction of a second, so no
connection holds the end of the file alone, and the probe's connection carries the first part. A tiny file costs dx about 0.1 s against aria2c's 0.02 s: dx first asks
its 1,018 extractors whether one of them takes the link.

**Real servers, earlier in December 2026**, 8 connections, median of 4 runs each:

| File | dx | aria2c |
| --- | --- | --- |
| cdn.kernel.org, linux-6.6.tar.xz (140 MB) | 6.0 s | 9.0 s |
| dl.google.com, go1.23.4 (74 MB) | 3.7 s | 3.4 s |
| download.blender.org, Blender 4.2 (352 MB) | 16.0 s | 15.9 s |
| GitHub release asset (12 MB) | 0.9 s | 31.4 s |

GitHub's asset host answers on four addresses, one of which was unreachable from this network. aria2c waited 61 s on
it in two of four runs; dx races a host's addresses once and keeps the one that answers.

**BitTorrent, earlier in December 2026:** the Debian 13.8 netinst ISO (795 MB, from `.torrent`), whole file to a
verified SHA-256. dx took 41 s, 48 s, 42 s and 57 s; aria2c took 122 s, and in two other runs got no data within
240–300 s.

## How it behaves

- **Resumable.** Each call keeps its state under `$DX_STATE` (default `~/.local/state/dx`). Run the same command
  again after a timeout or a kill and it picks up where it stopped. A download that failed is given a fresh try. After
  a success the state is removed (`--keep-state` keeps it).
- **Links that expire.** A signed site link that expires mid-download (YouTube's) is read again from the page, and the
  download carries on.
- **Work stealing.** A connection that finishes early takes the far half of the slowest connection's range, so one
  slow connection doesn't hold up the end.
- **Mirrors.** A link that fails moves on to the next mirror and keeps the bytes it already has.
- **No seeding by default.** A finished torrent stops; `--seed-ratio` or `--seed-time` keep it seeding.
- **Parallel-safe.** Every call listens on its own random port, so several can run at once.
- **Muxing in Rust.** A stream-copy remuxer reads MP4 (progressive or fragmented), Matroska/WebM and MPEG-TS, and
  writes MP4, MKV or WebM, picking the container the codecs allow. Priming and padding carry over, so the output
  decodes frame for frame like its sources.
- **Audio in Rust.** Decoders for AAC (LC, HE-AAC v1/v2), AC-3, E-AC-3, Opus, MP3, Vorbis, FLAC and ALAC; encoders
  for MP3, AAC, Opus, Vorbis, FLAC and ALAC. Every conversion keeps the source's length to the sample.

## Limits

- **No site logins with a password.** Sign-in works through cookies only. `-u`/`-p` apply to plain file, FTP and SFTP
  links.
- **No video re-encoding.** `--recode-video` and frame-accurate cuts would need H.264/VP9/AV1 encoders, which Rust
  doesn't have in pure-Rust form yet. Video is stream-copied and cut at keyframes.
- **Left out on purpose:** solving bot checks or captchas, faking browser fingerprints or locations
  (`--geo-bypass*`), and removing DRM.
- **yt-dlp options not supported:** `--video-password`, `--live-from-start`, `-P temp:`.
- **Sites:** many of yt-dlp's sites have closed, changed or block automated clients since their extractors were
  written. dx's ports answer those with a clear error code. Shahid is not ported.
- **FTP and SFTP:** `--limit-rate` doesn't apply to them, `dx info` doesn't read them, and `dx serve` can't pause
  them (remove and add again: they resume). SFTP keys with a passphrase work only through `ssh-agent`.
