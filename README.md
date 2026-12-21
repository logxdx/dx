# dx: download anything

One command for torrents, magnet links, file links and HLS/DASH video streams. Made for scripts and AI agents:
every call prints exactly one JSON object.

```bash
dx info 'magnet:?xt=urn:btih:...'                 # list a torrent's files, no download
dx get  'magnet:?xt=urn:btih:...' -o ~/dl --files 0,3
dx get  https://example.org/big.iso -o ~/dl --segments 8
dx info https://cdn.example/master.m3u8           # list a stream's qualities
dx get  https://cdn.example/master.m3u8 --quality 720 --header 'Referer: https://example.org/'
```

`dx --help` lists every option.

## Install

Needs Rust (stable) and a C compiler. `ffmpeg` on `PATH` is optional; it joins stream parts into an MP4.

```bash
git clone https://github.com/logxdx/dx && cd dx
cargo build --release
cp target/release/dx ~/.local/bin/
```

## What it does

| Link | Handled as |
| --- | --- |
| `magnet:?…`, a 40-hex info hash, a `.torrent` path or URL | Torrent (librqbit): DHT, trackers, web seeds, pick files with `--files` |
| `http(s)://….m3u8` or `….mpd` | HLS or DASH stream: picks a quality, decrypts AES-128 HLS, saves one MP4 (or `.ts` without ffmpeg) |
| Any other `http(s)://` URL | File, downloaded in parallel parts, resumable, survives an expired link |

`--as torrent|file|stream` overrides the guess.

## Output contract

- **stdout:** one JSON object.
  - Success: `{"ok":true,"kind","id","name","folder","files":[absolute paths],"bytes","secs"}`
  - Failure: `{"ok":false,"code","message"}`, where `code` is an engine error code such as `HTTP_STATUS`, or one of `USAGE`, `TIMEOUT`, `NEEDS_LINK`, `NEEDS_CHOICE`.
- **stderr:** with `--progress N` (default 5, 0 = off), one JSON progress line every N seconds.
- **Exit codes:** 0 done, 1 failed, 2 bad usage, 3 timed out.

## Behaviour

- **Resumable.** Each link and output folder gets its own state folder under `$DX_STATE` (default
  `~/.local/state/dx`). Run the same command again after a timeout or a kill and it picks up where it stopped. A
  download that failed gets one fresh try. After a success the state is removed (`--keep-state` keeps it).
- **No seeding.** A finished torrent stops and leaves the session; its files stay.
- **Parallel-safe.** Every call listens on a random port, so several can run at once.
- **Torrent file picks:** BitTorrent writes whole pieces, so small files next to the ones you picked may be written
  too, and skipped files can show up as empty sparse placeholders. `files` in the result lists only what you asked for.

## What it doesn't do

- **Video sites** (YouTube, Instagram, X…): use yt-dlp to get the direct stream URL, then hand it to `dx`.
- **FTP, SFTP, Metalink, batch files or an RPC daemon:** one link per call.
- **Audio extraction or conversion.**

## Credits and licence

dx is the download engine of [Maglev](https://github.com/Kaos599/Maglev), the Android app by Harsh Dayal
([@Kaos599](https://github.com/Kaos599)) and contributors, taken out of the app without its Android and JNI parts and
given a command line. All of `src/` except `src/bin/dx.rs` is Maglev's code.

- Maglev: GPL-3.0
- [librqbit](https://github.com/ikatson/rqbit): Apache-2.0, vendored with Maglev's patches in `vendor/` (see `vendor/librqbit/MAGLEV_PATCH.md`)
- [adblock-rust](https://github.com/brave/adblock-rust): MPL-2.0
- LAME, through `mp3lame-sys`: LGPL-2.0-or-later

Because it is built from Maglev, dx is licensed under **GPL-3.0** ([LICENSE](LICENSE)).
