# dx: download anything

One Rust binary for torrents, magnet links, file links (HTTP, FTP/FTPS, SFTP, mirrors, Metalink), HLS/DASH streams
and video sites. It covers the everyday jobs of yt-dlp and aria2c, takes most of their flags, and serves aria2's
JSON-RPC. Made for scripts and AI agents: every call prints exactly one JSON object.

```bash
dx 'https://www.youtube.com/watch?v=jNQXAC9IVRw'          # best video + audio, joined in Rust (no ffmpeg)
dx -f 'bv[height<=720]+ba/b' -o '%(title)s.%(ext)s' URL   # yt-dlp format selector and output template
dx -x 'https://soundcloud.com/...'                         # audio only, as it comes (m4a/opus/mp3)
dx -x --audio-format mp3 --embed-metadata --embed-thumbnail URL  # converted, tagged, with cover art
dx -F URL      dx -j URL      dx --print '%(title)s' URL   # formats, info JSON, templates
dx https://example.org/big.iso -s 16 --checksum sha-256=…  # 16 connections, verified
dx -i links.txt --jobs 4                                   # aria2 input file
dx file.meta4                                              # Metalink: mirrors + hash
dx ftp://ftp.gnu.org/gnu/hello/hello-2.12.1.tar.gz
dx sftp://me@nas.local/srv/backup.tar -s 4                 # SFTP: ~/.ssh keys or ssh-agent, known_hosts checked
dx 'magnet:?xt=urn:btih:…' --files 0,3                     # torrent, chosen files
dx serve --rpc-secret s3cret                               # aria2 RPC on :6800 (AriaNg etc. work)
```

`dx --help` lists every option.

## Install

Needs Rust (stable) and a C compiler (for aws-lc, the TLS crypto). Nothing else at run time: joining, rewrapping,
audio conversion and tagging are all done in Rust, and dx never looks for ffmpeg.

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
| `http(s)://….m3u8` / `….mpd` | HLS / DASH stream: picks a quality, decrypts AES-128 HLS, saves one MP4; a live HLS stream is recorded |
| `magnet:?…`, a 40-hex info hash, a `.torrent` path or URL | Torrent (librqbit): DHT, trackers, web seeds, `--files` |
| `….meta4` / `….metalink` (file or URL) | Metalink 3/4: every file, mirrors by priority, strongest hash checked |
| `ftp://[user[:pass]@]host/path` | FTP: passive, split over several connections, resumable |
| `ftps://…`, `ftpes://…` | FTPS: implicit TLS on port 990, `AUTH TLS` on any other port (`ftpes://` always); data connections under TLS too, resuming the control connection's session |
| `sftp://[user[:pass]@]host[:port]/path` | SFTP over pure-Rust SSH: several handles with pipelined reads, resumable (`/~/path` is relative to the login folder) |
| Any other `http(s)://` URL | File: parallel connections with work stealing, resumable, mirrors |

`--as torrent|file|stream|site|ftp|sftp|metalink` overrides the guess.

**Sites:** YouTube (videos, playlists, channels, search), Vimeo (videos, showcases, channels, users), Dailymotion,
Twitch (VODs, clips, live), Kick (VODs, clips, live), Streamable, X/Twitter, Reddit, Bluesky, TikTok, Instagram,
Facebook (public videos and reels), Tumblr, Pinterest, 9GAG, Telegram (public channel posts), SoundCloud, Bandcamp,
Mixcloud, archive.org, Bilibili, Niconico, Imgur, Coub, TED, Odysee/LBRY, BitChute, PeerTube (any instance),
Mastodon (any instance), Threads, LinkedIn (public posts), Patreon (public posts), Substack (video and podcast posts),
Medal.tv, GIPHY, Tenor, VK Video (vk.com, vkvideo.ru), OK.ru, Rutube, Dzen, Naver TV, SOOP (AfreecaTV) VODs,
Vidio, public broadcasters and news (ARD Mediathek, ZDF with zdfheute, Arte, France TV, RaiPlay/RaiNews, RTVE
Play, SVT Play, NRK TV, DR TV, Yle Areena, CBC player, PBS, NHK World, CNN, BBC News clips), and the player platforms
sites embed: JW Player, Brightcove, Wistia, Kaltura, Vidyard and Loom.

**Every other yt-dlp site (about 1,750 extractors):** a link no Rust extractor here takes goes to yt-dlp's own
extractor for it. yt-dlp's Python code (`vendor/yt-dlp`, unchanged) is packed into the binary and runs in an embedded
[RustPython](https://github.com/RustPython/RustPython) interpreter, so dx is still one Rust binary and needs no Python
on the machine. On first use it is unpacked to `~/.cache/dx/yt-dlp-<build>/` (about 0.5 s to start, once per run).
dx's own rules hold there too: no geo-bypass, no crawler User-Agent, DRM-protected formats are dropped; `--cookies`,
`--cookies-from-browser`, `--proxy`, `--user-agent`/`--add-header` and `--playlist-end`/`-I` (it pages only that far)
pass through. Downloading, format selection and post-processing are dx's own, as for any site. `dx extractors URL`
says whether a Rust extractor takes a link; `DX_NO_YTDLP=1` turns the yt-dlp ones off. When a Rust extractor fails
the way a broken extractor does (not sign-in, location, DRM or a bot check), yt-dlp's extractor for the link is asked
too. Site ids and pseudo-links yt-dlp takes (`wyborcza:video:26207634`, a bare playlist id) work as inputs. In a
random sample of 150 yt-dlp extractor test links, every one yt-dlp itself still extracts (45) extracts in dx too.
The generic extractor reads any other page: a player of any site above embedded in it is handed to that site's
extractor (several make a playlist), then JSON-LD `VideoObject`/`AudioObject`, `og:video`/`og:audio`,
`<video>`/`<audio>` tags, HLS/DASH links in its scripts, and its oEmbed document. `dx extractors` lists them. Reddit
and Instagram need `--cookies cookies.txt`; TikTok answers `GEO_BLOCKED` in some countries (use `--proxy`). A site
behind a bot check (Cloudflare and the like, e.g. Rumble from some networks) answers `BLOCKED`; DRM-protected media
answers `DRM_PROTECTED`. Many broadcasters' programmes play only in their own country: those answer `GEO_BLOCKED`
from elsewhere (dx doesn't fake a location; use `--proxy`).

**Podcasts and audio:** any RSS/Atom podcast feed (a playlist of its episodes with title, date, duration, description
and artwork; a podcast's own web page that names its feed works too, e.g. Podbean, Libsyn and Anchor-hosted shows),
Apple Podcasts (shows and episodes), Pocket Casts, Castbox, Spreaker, Buzzsprout, Libsyn's player, Audioboom,
iHeartRadio podcasts, TuneIn (stations and podcasts), Audius, hearthis.at, Jamendo and Freesound (previews).

**File hosts:** Google Drive (including files too large for Drive's virus scan), Dropbox, OneDrive/SharePoint,
MediaFire, Pixeldrain (files and lists), Catbox/Litterbox (files and collections), WeTransfer and Mega (files and
folders; stored end-to-end encrypted, decrypted in Rust with the key in the link). The file keeps the name the host
gives it unless `-o` names it, and `dx -j` shows that name, the size and the address before anything is downloaded.

**Player platforms and hosts:** Cloudflare Stream, Mux (`player.mux.com`, `stream.new`, `<mux-player>` elements),
Bunny Stream (`iframe.mediadelivery.net`; MediaCage-protected libraries answer `DRM_PROTECTED`), api.video, VideoPress
(WordPress/Jetpack video), Panopto (public sessions and playlists), Vimeo OTT/VHX (free videos), Dacast (videos and
playlists, iframe and script embeds), YuJa (public videos), Viloud (channels and their videos), SproutVideo (its
signed HLS streams, and the owner's downloads), Box (shared files: the original when the owner allows downloading,
else Box's DASH preview), iCloud shared albums, IBM Video/Ustream recordings and Google Photos (shared albums and items: the videos in them, original or transcoded).
Pages that embed any of these are handed to them by the generic extractor, with the page as Referer where the player
checks it. SharePoint/OneDrive-for-Business video links (`/:v:/`) download through the OneDrive file-host support.

**Live, social and education:** Picarto (live channels and recordings), Bilibili live rooms, AcFun, Huya videos,
Steam store trailers (a game page is a playlist of its trailers), Snapchat Spotlight, RedGifs, iFunny, Imgflip GIFs,
CapCut template previews, the NASA Image and Video Library and NASA+, Nebula (videos offered as free samples without
an account; the rest with `--cookies` from a signed-in browser, else `LOGIN_REQUIRED`) and Big Think. Picarto and
Bilibili live channels list their progressive MP4/FLV stream first; their HLS can be recorded too (`-f hls...`). MIT OpenCourseWare and Smithsonian Magazine pages go to YouTube
through the generic extractor. Huya live rooms answer `BLOCKED` (their stream links need a signature the web player
computes).

**News:** NBC News and TODAY (video pages and articles with a lead video), CBS News (national videos, and the local stations' videos
from Anvato/Lura), ABC News (video pages and stories), Fox News and Fox Business
(video pages and articles), Yahoo video pages (news, finance, entertainment...), The Washington Post and The New York
Times (video links; their articles answer `BLOCKED`), The Guardian (videos, which it hosts on YouTube; podcast
episodes and series), Al Jazeera, DW (Deutsche Welle), Bloomberg (video pages, also as MP3), the Daily Mail, The
Independent and CNBC (also as MP3). Vice's videos are YouTube embeds, which the generic extractor hands on.

## As a yt-dlp replacement

- **Format selection:** yt-dlp's selector language (`bv*+ba/b`, `[height<=720]`, `[ext=mp4]`, `best`/`worst`,
  `/` fallbacks, `+` merges), `--quality 720` as a shortcut, `-F` to list. `-S`/`--format-sort` takes yt-dlp's sort
  fields and limits (`res:720`, `+size`, `vcodec:h264`, `ext:mp4:m4a`) on top of its default order, with
  `--format-sort-force` and `--prefer-free-formats`. `--check-formats` tries each picked file with a one-byte request
  and picks again without a dead one. The audio half of a `+` join is always an audio-only format, and a video
  variant and an audio track of the same HLS/DASH manifest are joined in one stream download.
- **Live streams:** a live HLS stream (a YouTube, Twitch or Kick live, a `.m3u8` with no end) is recorded from a few
  segments behind the live edge, as ffmpeg starts, until the stream ends, `--timeout` (it stops a little before, to
  join the tracks in time) or Ctrl-C (a second Ctrl-C quits at once). The quality is picked like any stream's, a
  separate audio rendition is recorded alongside, AES-128 segments are decrypted, and the tracks are joined into one
  MP4/MKV that goes through the post-processors. The result has `live: {ended, stopped, seconds, segments,
  skipped_segments}`. Like yt-dlp without `--live-from-start`, nothing before the live edge is fetched.
- **Output templates:** `-o '%(title)s [%(id)s].%(ext)s'` with yt-dlp's field names, `%(field)05d`-style formats,
  `-P/--paths` (also `-P subtitle:`, `thumbnail:`, `description:`, `infojson:`, `link:`, `chapter:`),
  `-o chapter:TEMPLATE`, `--restrict-filenames`, `--windows-filenames` and `--trim-filenames`.
- **Info without downloading:** `-j`, `-J`, `-g`, `--print`, `--print-to-file`, `-s`, `--skip-download`,
  `--list-subs`; the info JSON uses yt-dlp's field names, and `--load-info-json` downloads from a saved one.
- **Playlists:** `-I 1,3-5`, `--playlist-start/end`, `--playlist-reverse`, `--playlist-random`, `--flat-playlist`,
  `--match-title`, `--yes-playlist`/`--no-playlist`. Entries are always read lazily (`--lazy-playlist` is accepted).
- **Filters and stopping:** `--match-filters` and `--break-match-filters` in yt-dlp's language,
  `--date`/`--datebefore`/`--dateafter`, `--min-filesize`/`--max-filesize`, `--age-limit`, `--download-archive` (the
  same `extractor id` lines, so an archive is shared with yt-dlp) with `--force-download-archive`,
  `--break-on-existing` and `--break-per-input`, `--max-downloads` (exit 101 as yt-dlp), `-i`/`--ignore-errors`,
  `--abort-on-error`, `--wait-for-video MIN[-MAX]`.
- **Extras:** `--write-info-json`, `--write-subs`, `--write-auto-subs`, `--sub-langs`, `--write-thumbnail`,
  `--write-description`, `--write-link` (and the url/webloc/desktop forms), `--convert-subs srt|vtt|ass|lrc` and
  `--convert-thumbnails jpg|png|webp` (in Rust).
- **Existing files:** `--no-overwrites`, `--force-overwrites`, `-c`/`--no-continue`, `--mtime` (off by default, as
  in current yt-dlp). `--no-part` is accepted and changes nothing: dx always downloads into `<name>.part`.
- **Network:** `--cookies`, `--proxy` (http/https/socks5), `-U`, `--referer`, `--header`, `--limit-rate`,
  `--retries`/`-m`, `--retry-wait`, `--socket-timeout`/`--connect-timeout`, `--sleep-interval`,
  `--max-sleep-interval`, `--sleep-requests`, `--sleep-subtitles`. `-u`/`-p` and `--netrc` give the login for plain
  file, FTP and SFTP links (dx has no site logins). A signed site link that expires mid-download (YouTube's) is read
  again from the page and the download carries on.
  `--cookies-from-browser BROWSER[+KEYRING][:PROFILE][::CONTAINER]` reads your signed-in cookies straight from a
  browser profile, as yt-dlp does: Firefox, LibreWolf and Zen (with Multi-Account Containers, `::none` for none),
  Chrome, Chromium, Brave, Edge, Opera, Vivaldi and Whale, and Safari (`Cookies.binarycookies`). Linux reads
  Chromium's v10 and v11 cookies, v11 with the password from the Secret Service (GNOME Keyring, KeePassXC, KDE) or
  KWallet (`+GNOMEKEYRING`, `+KWALLET6`, ... or picked from the desktop); macOS asks the Keychain through `security`;
  Windows uses DPAPI (Chrome's newer app-bound `v20` cookies can't be read). The databases are read by a small
  SQLite reader in Rust, `-wal` included, while the browser keeps them open. With `--cookies FILE` as well, the merged
  cookies are saved to FILE. dx prints only how many cookies it read, never their values.
- **Muxing in Rust, no ffmpeg:** a general stream-copy remuxer. It reads MP4 (progressive or fragmented, edit
  lists), Matroska/WebM (any lacing, CodecDelay, DiscardPadding) and MPEG-TS (H.264, HEVC, AAC, MP3, AC-3, E-AC-3).
  It writes MP4, MKV or WebM, picking the container the codecs allow, as yt-dlp does (a VP9 + AAC pair becomes MKV).
  Priming and padding carry over, so every output decodes frame-for-frame like its sources. This was checked on 11
  codec and container pairs, including H.264 with B-frames, HEVC, AV1, VP8/VP9, AAC, Opus, Vorbis, FLAC, MP3 and
  (E-)AC-3. A 30-minute 720p HLS stream downloads and rewraps with no ffmpeg on the machine. `dx mux` runs the muxer
  on its own.
- **Audio extraction and conversion, in Rust:** `-x` takes the audio out after the download (`-k` keeps the
  download). `--audio-format` takes yt-dlp's values: `best` (the default) copies the stream into its own file
  (`.m4a`, `.opus`, `.ogg`, `.mp3`, `.flac`), and `mp3`, `aac`/`m4a`, `opus`, `vorbis`, `flac`, `alac` or `wav`
  convert, as do rules like `webm>opus/mp3`. A source already in the wanted codec is copied, not re-encoded.
  - Decoding: AAC of every kind sites use (LC, HE-AAC v1/v2, by rusty_aac; matches ffmpeg's decode at 90 dB SNR),
    AC-3 and E-AC-3 (filmcraft-ac3), Opus (rusty-opus), MP3, Vorbis, FLAC and ALAC (symphonia).
  - Encoding: MP3 (sori-mp3, with a gapless LAME/Info tag), AAC (ferrite-aac), Opus (rusty-opus), Vorbis
    (vorbis-enc), FLAC (flacenc), ALAC (alac-encoder).
  - `--audio-quality` works as in yt-dlp: 0–10 VBR (default 5) or a bit rate like `128K`.
  - The source's priming and padding are cut, and the encoder's are signalled (edit list, Opus pre-skip and end
    granule, LAME tag). Every conversion is the source's length to the sample, with no time shift.
  - `dx audio FILE` converts a file on its own.
- **Metadata:** `--embed-metadata` writes the title, artist, date, description and link into MP4/M4A (also a
  fragmented MP4, rewritten plain first), Matroska/WebM (segment title and Tags), MP3 (ID3v2.4), Ogg Opus/Vorbis and
  FLAC files. `--embed-thumbnail` adds the thumbnail as cover art (JPEG or PNG; an attachment in MKV).
- **Subtitles and chapters:** `--embed-subs` puts the `--sub-langs` picks (automatic captions too with
  `--write-auto-subs`) into the video as soft tracks: tx3g in MP4, `S_TEXT/UTF8` in MKV, WebVTT in WebM.
  `--embed-chapters` (on with `--embed-metadata`, as in yt-dlp) writes the site's chapters, or the timestamps listed in
  the description, into MP4, Matroska/WebM or Ogg; `-j` shows them as `chapters`. `--split-chapters` writes each
  chapter to its own file and `--remove-chapters REGEX` cuts chapters out, both without re-encoding (cuts at
  keyframes). `--embed-info-json` attaches the info JSON to MKV/MKA files.
- **SponsorBlock:** `--sponsorblock-mark` adds the video's segments as chapters (`[SponsorBlock]: Sponsor`, splitting
  the chapter they fall in), `--sponsorblock-remove` cuts them out without re-encoding: each end moves to the nearest
  keyframe, and chapters and subtitles move with the cut. Categories as in yt-dlp (`all`, `default`, `-name`);
  `--sponsorblock-api` picks the server. The video id is sent only as a 4-character hash prefix.
- **Other post-processors:** `--remux-video mkv` (or rules like `webm>mkv/mp4`) copies the streams into another
  container; `--exec CMD` runs a command on each finished file (`{}` is the quoted path).

## As an aria2c replacement

- **aria2's flag names:** `-x`/`-s`/`--split`, `-k`/`--min-split-size`, `-i`, `-d`, `-M`/`--metalink-file`,
  `--max-concurrent-downloads`, `--max-download-limit`, `--lowest-speed-limit`, `--checksum`, `--select-file`,
  `--seed-ratio`, `--seed-time`, `--bt-tracker`, `--bt-max-peers`, `--dht-listen-port`, `--follow-torrent`,
  `--follow-metalink`, `--all-proxy`, `--ca-certificate`, `--check-certificate=false` (the last two for FTPS),
  `--http-user`/`--http-passwd`/`--ftp-user`/`--ftp-passwd`.
- **Files and sessions:** `--file-allocation none|trunc|prealloc|falloc`, `--allow-overwrite`,
  `--auto-file-renaming=false` (fails with `FILE_EXISTS`; with renaming on, dx names a different file
  `name (1).ext`, where aria2 writes `name.1.ext`), `--conditional-get`, `--remote-time`/`-R`, `-c`/`--continue`,
  `--save-session FILE` (failed and unfinished downloads in aria2's input format), and the event hooks
  `--on-download-complete`/`--on-download-error` (run directly, with aria2's three arguments: id, file count, path).
  `--uri-selector` and `--stream-piece-selector` are accepted and change nothing: mirrors are tried in order, and
  connections split the file evenly and take over the slowest part.
- **FTP, FTPS and SFTP:** split over several connections (SFTP: several open handles, each with 1 MiB of reads in
  flight) and resumable. FTPS checks certificates against the bundled Mozilla roots and resumes the control
  connection's TLS session on every data connection, which servers like vsftpd (`require_ssl_reuse`) insist on.
  SFTP logs in with the password in the link, else `~/.ssh/id_ed25519`, `id_ecdsa` or `id_rsa` (unencrypted), else
  `ssh-agent`. A host listed in `~/.ssh/known_hosts` must show a listed key (`HOST_KEY_MISMATCH` otherwise); an
  unlisted host is accepted and the result says `"host_key":"new"` with its fingerprint. dx never writes to
  `known_hosts`.
- **Input files** in aria2's format: tab-separated mirrors, then indented `dir=`, `out=`, `checksum=` and
  `select-file=` lines.
- **Mirrors:** a link that fails, or is refused at once, moves on to the next mirror and keeps the bytes it already has.
- **Work stealing:** a connection that finishes early takes the far half of the slowest connection's range, so one
  slow connection doesn't hold up the end of the download.
- **`dx serve`:** aria2's JSON-RPC on `/jsonrpc`, over POST, the GET form or WebSocket (`ws://host:6800/jsonrpc`),
  with CORS and `--rpc-secret` tokens. WebSocket clients get aria2's notifications as downloads change state:
  `aria2.onDownloadStart`, `onDownloadPause`, `onDownloadStop`, `onDownloadComplete`, `onDownloadError`,
  `onBtDownloadComplete`. Supported methods:
  - adding: `addUri`, `addTorrent`, `addMetalink`;
  - control: `pause`/`unpause` (and `…All`), `remove`, `shutdown`;
  - status: `tellStatus`, `tellActive`, `tellWaiting`, `tellStopped`, `getFiles`, `getUris`, `getGlobalStat`;
  - options: `getOption`/`getGlobalOption`, `changeGlobalOption`;
  - results: `purgeDownloadResult`, `removeDownloadResult`;
  - info: `getVersion`, `getSessionInfo`;
  - `system.multicall`, `system.listMethods`, `system.listNotifications`.

  `addUri` takes any link dx handles: a YouTube URL downloads the video, and a playlist adds one download per entry.
  Downloads left unfinished come back when the server restarts.

### Speed against aria2c

Measured in December 2026 on one machine, dx and aria2c alternating, `-x N -s N -k 1M` for aria2c and `-s N` for dx.
Both tools produced identical files every time (same SHA-256).

A local server sending 256 MiB at 8 MiB/s per connection, every third connection 5× slower:

| Connections | dx | aria2c |
| --- | --- | --- |
| 4 | 11.2 s | 24.6 s |
| 8 | 7.0 s | 13.6 s |
| 16 | 5.4 s | 5.7 s |

Real servers, 8 connections, median of 4 runs each (the internet link, not either tool, sets most of these):

| File | dx | aria2c |
| --- | --- | --- |
| cdn.kernel.org, linux-6.6.tar.xz (140 MB) | 6.0 s | 9.0 s |
| dl.google.com, go1.23.4 (74 MB) | 3.7 s | 3.4 s |
| download.blender.org, Blender 4.2 (352 MB) | 16.0 s | 15.9 s |
| GitHub release asset (12 MB) | 0.9 s | 31.4 s |

GitHub's asset host answers on four addresses, one of which is black-holed from this network. aria2c waited 61 s on it
in two of four runs; dx races a host's addresses once and keeps the one that answers. A tiny file costs dx about
0.15 s in all against aria2c's 0.08 s (dx starts its engine and probes the link first; from a local server, 50 ms
against 20 ms).

BitTorrent, the Debian 13.8 netinst ISO (795 MB, from `.torrent`), whole file to a verified SHA-256: dx 41 s, 48 s,
42 s and 57 s; aria2c 122 s, and in two other runs it got no data within 240–300 s (same machine, same hour).

YouTube's file servers answer parallel ranges of one link with 403 and then refuse the link, so YouTube files go over
one connection each, as yt-dlp fetches them: a 1080p video and its audio (146 MB) took 8.9 s.

## Output contract

- **stdout:** one JSON object.
  - Success: `{"ok":true,"kind","id","name","folder","files":[absolute paths],"bytes","secs",…}`. Site downloads add
    yt-dlp's info fields (`title`, `uploader`, `duration`, `format_id`, …), with `-x` an `audio` object
    (`codec`, `converted`), and after post-processing `chapters` (how many), `subtitles` (languages), `sponsorblock`
    (`marked`, `removed` ranges), `remuxed`, `warnings`; SFTP adds `host_key` (`known` or `new`) and `host_key_fingerprint`.
  - Several links: `{"ok","count","failed","results":[…]}`.
  - Failure: `{"ok":false,"code","message"}`. `code` is one of:
    - engine and transfer codes: `HTTP_STATUS`, `NETWORK`, `NOT_FOUND`, `NEEDS_LINK`, `CHECKSUM_MISMATCH`,
      `FTP_FAILED`, `SFTP_FAILED`, `TLS_CERTIFICATE`, `HOST_KEY_MISMATCH`, `LOGIN_REQUIRED` (FTP/SFTP login refused);
    - site codes: `LOGIN_REQUIRED`, `GEO_BLOCKED`, `VIDEO_UNAVAILABLE`, `FORMAT_UNAVAILABLE`;
    - after the download: `POSTPROCESS_FAILED` (audio extraction or tagging failed; the downloaded file stays and is
      listed), `EXEC_FAILED` (an `--exec` command failed), `AUDIO_FAILED` (`dx audio`);
    - call codes: `USAGE`, `TIMEOUT`.
- **stderr:** with `--progress N` (default 5, 0 = off), one JSON progress line every N seconds.
- **Exit codes:** 0 done, 1 failed, 2 bad usage, 3 timed out.

## Behaviour

- **Resumable.** Each call keeps its state under `$DX_STATE` (default `~/.local/state/dx`). Run the same command again
  after a timeout or a kill and it picks up where it stopped. After a success the state is removed (`--keep-state`
  keeps it). FTP and SFTP keep a small `.dx-ftp.json` sidecar next to the file until it is done.
- **No seeding by default.** A finished torrent stops; `--seed-ratio` / `--seed-time` keep it seeding.
- **Parallel-safe.** Every call listens on a random port, so several can run at once.
- **Torrent file picks:** BitTorrent writes whole pieces, so small files next to the ones you picked may be written
  too. `files` in the result lists only what you asked for.

## Not done yet

- **Video re-encoding:** `--recode-video` and `--sponsorblock-remove` with `--force-keyframes-at-cuts` would need
  H.264/VP9/AV1 decoders and encoders; Rust has no mature pure-Rust H.264 or VP9 ones, so dx only stream-copies video
  (`--remux-video`) and cuts at keyframes.
- **yt-dlp options left out:** `--video-password` (no extractor here reads one), `--live-from-start`, site logins
  with `-u`/`-p` (they apply to plain file, FTP and SFTP links only), `-P temp:` (the `.part` file always sits next
  to its final name), `--geo-bypass*`. `--no-playlist` is dx's default (yt-dlp's default is `--yes-playlist`), and
  `.netrc` is read only with `--netrc` (aria2 reads it unless `-n`; dx's `-n` is yt-dlp's `--netrc`).
  `--load-info-json` takes dx's own info JSON; one written by yt-dlp works when its formats' fields fit dx's.
- **Decoding limits:** multichannel sources are folded to stereo for MP3, AAC and Opus. E-AC-3 frames using the
  adaptive hybrid transform or enhanced coupling (rare) are skipped as silence; surround Opus decodes with
  rusty-opus's multistream decoder (front and surround channels match libopus; the centre channel less closely).
- **Sites:** only the ones above, plus the players they embed. yt-dlp has well over a thousand extractors; dx
  covers the popular sites and player platforms plus a generic page scan. Not done: Rumble and Newgrounds (bot
  checks), Audiomack (signed API), Gofile (its API wants a token made by an obfuscated page script), Radio Garden
  (its API is behind a Cloudflare block), Spotify (DRM; answers `DRM_PROTECTED`), Google Drive folders, C-SPAN and
  Euronews (bot checks in front of their media), ABC iview and SBS On Demand (Australia only, sign-in),
  Trovo and DLive (shut down), Triller (domain gone), Douyu, Kuaishou and Huya live (stream links signed by
  obfuscated page scripts), Truth Social media, Gab, Minds, Khan Academy, Library of Congress, si.edu and Udemy (bot
  checks), Snapchat public stories (profile pages answer 403), Likee (not reachable from India, so untested), Coursera
  lectures (login), Reuters, AP News, Axios and Politico (bot checks), Sky News, NPR and France 24
  (they answer 403 to dx), Vimeo videos streamed with FairPlay/Widevine (answer `DRM_PROTECTED`) or that ask this
  network's location to sign in (Vimeo error 5460: `LOGIN_REQUIRED`; cookies of a signed-in browser get past it), and
  anything
  that needs a login form or a JavaScript challenge. Flickr's REST API answers 502 from some networks; its videos
  then can't be read. Podcast audio served through Triton Digital's ad stitching (iHeartRadio and other
  Omny-hosted shows) extracts, but its download stops with `FILE_CHANGED`: every request gets a differently stitched
  file, and dx checks that each connection reads the same one. Player platforms not done: Echo360 (its stream API
  wants a token only its web app obtains), Spotlightr's own streams (AES key obfuscated in the player; answers
  `DRM_PROTECTED`, while its YouTube-hosted videos are handed to YouTube), Uplynk (no
  public asset left to test), and Streamff (clips expire; none to test).
- **FTP and SFTP extras:** `--limit-rate` doesn't apply to them, `dx info` doesn't read them, and `dx serve` can't
  pause them (remove and add again: they resume). SFTP keys with a passphrase work only through `ssh-agent`.

## Credits and licence

dx's download engine comes from [Maglev](https://github.com/Kaos599/Maglev), the Android app by Harsh Dayal
([@Kaos599](https://github.com/Kaos599)) and contributors, taken out of the app without its Android and JNI parts. The
command line, the extractors (`src/extract/`), the muxers (`src/mux/`), FTP/FTPS (`src/ftp.rs`), SFTP (`src/sftp.rs`,
on [russh](https://github.com/warp-tech/russh)) and the RPC server with its WebSocket were written for dx, with
yt-dlp's and aria2's behaviour as the reference. Audio goes through
[symphonia](https://github.com/pdeljanov/Symphonia), rusty_aac, filmcraft-ac3, rusty-opus, sori-mp3, ferrite-aac, vorbis-enc, flacenc and
alac-encoder, all pure Rust.

- Maglev: GPL-3.0
- [librqbit](https://github.com/ikatson/rqbit): Apache-2.0, vendored with Maglev's patches in `vendor/` (see `vendor/librqbit/MAGLEV_PATCH.md`)
- [adblock-rust](https://github.com/brave/adblock-rust): MPL-2.0
- LAME, through `mp3lame-sys`: LGPL-2.0-or-later

Because it is built from Maglev, dx is licensed under **GPL-3.0** ([LICENSE](LICENSE)).
