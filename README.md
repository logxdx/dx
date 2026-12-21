# dx: download anything

One Rust binary for torrents, magnet links, file links (HTTP, FTP, mirrors, Metalink), HLS/DASH streams and video
sites. It covers the everyday jobs of yt-dlp and aria2c, takes most of their flags, and serves aria2's JSON-RPC. Made for
scripts and AI agents: every call prints exactly one JSON object.

```bash
dx 'https://www.youtube.com/watch?v=jNQXAC9IVRw'          # best video + audio, joined in Rust (no ffmpeg)
dx -f 'bv[height<=720]+ba/b' -o '%(title)s.%(ext)s' URL   # yt-dlp format selector and output template
dx -x 'https://soundcloud.com/...'                         # audio only
dx -F URL      dx -j URL      dx --print '%(title)s' URL   # formats, info JSON, templates
dx https://example.org/big.iso -s 16 --checksum sha-256=…  # 16 connections, verified
dx -i links.txt --jobs 4                                   # aria2 input file
dx file.meta4                                              # Metalink: mirrors + hash
dx ftp://ftp.gnu.org/gnu/hello/hello-2.12.1.tar.gz
dx 'magnet:?xt=urn:btih:…' --files 0,3                     # torrent, chosen files
dx serve --rpc-secret s3cret                               # aria2 RPC on :6800 (AriaNg etc. work)
```

`dx --help` lists every option.

## Install

Needs Rust (stable) and a C compiler. Nothing else at run time; `ffmpeg` on `PATH` is used only as a fallback for
codecs the Rust muxer doesn't rewrap (see below).

```bash
git clone https://github.com/logxdx/dx && cd dx
cargo build --release
cp target/release/dx ~/.local/bin/
```

## What it handles

| Link | Handled as |
| --- | --- |
| A page on a supported site, or any page with a `<video>`/player/manifest in it | Site extraction, then the chosen format(s) |
| `ytsearchN:query` | The first N YouTube results |
| `http(s)://….m3u8` / `….mpd` | HLS / DASH stream: picks a quality, decrypts AES-128 HLS, saves one MP4 |
| `magnet:?…`, a 40-hex info hash, a `.torrent` path or URL | Torrent (librqbit): DHT, trackers, web seeds, `--files` |
| `….meta4` / `….metalink` (file or URL) | Metalink 3/4: every file, mirrors by priority, strongest hash checked |
| `ftp://[user[:pass]@]host/path` | FTP: passive, split over several connections, resumable |
| Any other `http(s)://` URL | File: parallel connections with work stealing, resumable, mirrors |

`--as torrent|file|stream|site` overrides the guess.

**Sites:** YouTube (videos, playlists, channels, search), Vimeo, Dailymotion, Twitch (VODs, clips, live), Streamable,
X/Twitter, Reddit, Bluesky, TikTok, Instagram, SoundCloud, Bandcamp, archive.org, Bilibili, Imgur, plus a generic
extractor for pages that embed a video or a manifest. `dx extractors` lists them. Reddit and Instagram need
`--cookies cookies.txt`; TikTok answers `GEO_BLOCKED` in some countries (use `--proxy`).

## As a yt-dlp replacement

- **Format selection:** yt-dlp's selector language (`bv*+ba/b`, `[height<=720]`, `[ext=mp4]`, `best`/`worst`,
  `/` fallbacks, `+` merges), `--quality 720` as a shortcut, `-F` to list.
- **Output templates:** `-o '%(title)s [%(id)s].%(ext)s'` with yt-dlp's field names, `%(field)05d`-style formats,
  and `-P/--paths`.
- **Info without downloading:** `-j`, `-J`, `-g`, `--print`, `-s`, `--skip-download`; the info JSON uses yt-dlp's
  field names.
- **Playlists:** `-I 1,3-5`, `--playlist-start/end`, `--flat-playlist`, `--match-title`.
- **Extras:** `--write-info-json`, `--write-subs`, `--write-auto-subs`, `--sub-langs`, `--write-thumbnail`,
  `--write-description`, `--no-overwrites`.
- **Network:** `--cookies`, `--proxy` (http/https/socks5), `-U`, `--referer`, `--header`, `--limit-rate`.
- **Muxing in Rust, no ffmpeg:**
  - fragmented MP4 video + audio → MP4;
  - WebM/Matroska video + audio → WebM/MKV;
  - MPEG-TS (H.264 + AAC) → MP4.

  The TS rewrap decodes bit-identically to the source. A 30-minute 720p HLS stream downloads and rewraps with no
  ffmpeg on the machine. `dx mux` runs these on their own.

## As an aria2c replacement

- **aria2's flag names:** `-x`/`-s`/`--split`, `-i`, `-d`, `--max-concurrent-downloads`, `--max-download-limit`,
  `--checksum`, `--select-file`, `--seed-ratio`, `--seed-time`, `--bt-tracker`, `--all-proxy`.
- **Input files** in aria2's format: tab-separated mirrors, then indented `dir=`, `out=`, `checksum=` and
  `select-file=` lines.
- **Mirrors:** a link that fails, or is refused at once, moves on to the next mirror and keeps the bytes it already has.
- **Work stealing:** a connection that finishes early takes the far half of the slowest connection's range, so one
  slow connection doesn't hold up the end of the download.
- **`dx serve`:** aria2's JSON-RPC on `/jsonrpc`, over POST or the GET form, with CORS and `--rpc-secret` tokens.
  Supported methods:
  - adding: `addUri`, `addTorrent`, `addMetalink`;
  - control: `pause`/`unpause` (and `…All`), `remove`, `shutdown`;
  - status: `tellStatus`, `tellActive`, `tellWaiting`, `tellStopped`, `getFiles`, `getUris`, `getGlobalStat`;
  - options: `getOption`/`getGlobalOption`, `changeGlobalOption`;
  - results: `purgeDownloadResult`, `removeDownloadResult`;
  - info: `getVersion`, `getSessionInfo`;
  - `system.multicall`, `system.listMethods`.

  `addUri` takes any link dx handles: a YouTube URL downloads the video, and a playlist adds one download per entry.
  Downloads left unfinished come back when the server restarts.

### Speed against aria2c

These numbers come from a local server serving 256 MiB at 8 MiB/s per connection, with every third connection 5× slower.
Both tools produced identical files.

| Connections | dx | aria2c |
| --- | --- | --- |
| 4 | 11.5 s | 15.9 s |
| 8 | 6.8 s | 7.2 s |
| 16 | 4.3 s | 4.1 s |

## Output contract

- **stdout:** one JSON object.
  - Success: `{"ok":true,"kind","id","name","folder","files":[absolute paths],"bytes","secs",…}`. Site downloads add
    yt-dlp's info fields (`title`, `uploader`, `duration`, `format_id`, …).
  - Several links: `{"ok","count","failed","results":[…]}`.
  - Failure: `{"ok":false,"code","message"}`. `code` is one of:
    - engine and transfer codes: `HTTP_STATUS`, `NETWORK`, `NEEDS_LINK`, `CHECKSUM_MISMATCH`, `FTP_FAILED`;
    - site codes: `LOGIN_REQUIRED`, `GEO_BLOCKED`, `VIDEO_UNAVAILABLE`, `FORMAT_UNAVAILABLE`;
    - call codes: `USAGE`, `TIMEOUT`.
- **stderr:** with `--progress N` (default 5, 0 = off), one JSON progress line every N seconds.
- **Exit codes:** 0 done, 1 failed, 2 bad usage, 3 timed out.

## Behaviour

- **Resumable.** Each call keeps its state under `$DX_STATE` (default `~/.local/state/dx`). Run the same command again
  after a timeout or a kill and it picks up where it stopped. After a success the state is removed (`--keep-state`
  keeps it). FTP keeps a small `.dx-ftp.json` sidecar next to the file until it is done.
- **No seeding by default.** A finished torrent stops; `--seed-ratio` / `--seed-time` keep it seeding.
- **Parallel-safe.** Every call listens on a random port, so several can run at once.
- **Torrent file picks:** BitTorrent writes whole pieces, so small files next to the ones you picked may be written
  too. `files` in the result lists only what you asked for.

## Not done yet

- **Formats and protocols:** SFTP, FTPS, and WebSocket for the RPC server (HTTP only).
- **Re-encoding:** audio conversion (`--audio-format mp3`) and the rest of yt-dlp's post-processors that re-encode.
  `-x` keeps the original audio stream.
- **Sites:** only the ones above. yt-dlp has well over a thousand extractors; dx covers the popular ones plus a
  generic page scan.
- **Rewrapping other codecs:** HEVC, AC-3 or MP3 inside MPEG-TS still go through ffmpeg when it's installed, and
  otherwise stay a `.ts` file.

## Credits and licence

dx's download engine comes from [Maglev](https://github.com/Kaos599/Maglev), the Android app by Harsh Dayal
([@Kaos599](https://github.com/Kaos599)) and contributors, taken out of the app without its Android and JNI parts. The
command line, the extractors (`src/extract/`), the muxers (`src/mux/`), FTP (`src/ftp.rs`) and the RPC server were
written for dx, with yt-dlp's and aria2's behaviour as the reference.

- Maglev: GPL-3.0
- [librqbit](https://github.com/ikatson/rqbit): Apache-2.0, vendored with Maglev's patches in `vendor/` (see `vendor/librqbit/MAGLEV_PATCH.md`)
- [adblock-rust](https://github.com/brave/adblock-rust): MPL-2.0
- LAME, through `mp3lame-sys`: LGPL-2.0-or-later

Because it is built from Maglev, dx is licensed under **GPL-3.0** ([LICENSE](LICENSE)).
