//! Site extraction: turns a web page link (YouTube, Vimeo, X, Reddit, ...) into the media files behind it, the way
//! yt-dlp does, in Rust. The engine then downloads what this module finds.
//!
//! The JSON form of [`Media`] uses yt-dlp's info-dict field names (`id`, `title`, `formats`, `format_id`, `vcodec`,
//! `acodec`, `tbr`, `upload_date`, ...) so tools written against `yt-dlp -j` read it unchanged.

pub mod hls;
pub mod http;
pub mod select;
pub mod sites;
pub mod template;
pub mod util;
pub mod ytdlp;

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub use http::{Http, HttpOptions, Peek};

/// How a format's bytes are fetched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    /// One plain file over http(s).
    #[default]
    #[serde(alias = "http")]
    Https,
    /// An HLS playlist (`url` is the playlist).
    #[serde(alias = "m3u8_native")]
    M3u8,
    /// A DASH manifest (`url` is the MPD).
    #[serde(alias = "http_dash_segments")]
    Dash,
}

/// One downloadable rendition of a media item.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Format {
    /// Added to every playlist, segment and key link of an HLS/DASH format (a site that signs each request).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub segment_query: Option<String>,
    /// Added to every AES key link of an HLS format.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_query: Option<String>,
    /// Added to the media playlists of an HLS master (else `segment_query`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playlist_query: Option<String>,
    pub format_id: String,
    pub url: String,
    pub ext: String,
    pub protocol: Protocol,
    /// `"none"` for an audio-only format; `None` when unknown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vcodec: Option<String>,
    /// `"none"` for a video-only format; `None` when unknown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acodec: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fps: Option<f64>,
    /// Total bitrate in kbit/s.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tbr: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub abr: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asr: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filesize: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filesize_approx: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format_note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dynamic_range: Option<String>,
    /// Higher is better among otherwise equal formats (yt-dlp's `preference`). Below -100 hides it from `best`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preference: Option<i32>,
    /// For a variant inside an HLS or DASH manifest: the engine's variant id (`url` is then the manifest).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub variant_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_id: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty", default)]
    pub http_headers: BTreeMap<String, String>,
}

impl Format {
    /// An HLS master or media playlist (expanded into its variants before selection).
    pub fn hls(id: &str, url: &str) -> Self {
        Format { format_id: id.into(), url: url.into(), ext: "mp4".into(), protocol: Protocol::M3u8, ..Default::default() }
    }
    /// A DASH manifest (expanded into its variants before selection).
    pub fn dash(id: &str, url: &str) -> Self {
        Format { format_id: id.into(), url: url.into(), ext: "mp4".into(), protocol: Protocol::Dash, ..Default::default() }
    }
    /// A plain file over HTTP(S).
    pub fn http(id: &str, url: &str, ext: &str) -> Self {
        Format { format_id: id.into(), url: url.into(), ext: ext.into(), protocol: Protocol::Https, ..Default::default() }
    }
    /// The same format, audio only.
    pub fn audio_only(mut self, acodec: &str) -> Self {
        self.vcodec = Some("none".into());
        self.acodec = Some(acodec.into());
        self
    }
    /// A header every request for this format must carry (Referer, Cookie).
    pub fn header(mut self, k: &str, v: &str) -> Self {
        self.http_headers.insert(k.into(), v.into());
        self
    }
    pub fn has_video(&self) -> bool {
        self.vcodec.as_deref() != Some("none")
    }
    pub fn has_audio(&self) -> bool {
        self.acodec.as_deref() != Some("none")
    }
    pub fn is_audio_only(&self) -> bool {
        self.vcodec.as_deref() == Some("none") && self.has_audio()
    }
    pub fn is_video_only(&self) -> bool {
        self.acodec.as_deref() == Some("none") && self.has_video()
    }
    /// Size if known, else an estimate from bitrate and duration.
    pub fn size_hint(&self, duration: Option<f64>) -> Option<u64> {
        self.filesize
            .or(self.filesize_approx)
            .or_else(|| Some((self.tbr? * 1000.0 / 8.0 * duration?) as u64))
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Subtitle {
    pub url: String,
    pub ext: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Thumbnail {
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

/// One video or track.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Media {
    pub id: String,
    pub title: String,
    pub extractor: String,
    pub webpage_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uploader: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uploader_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<String>,
    /// `YYYYMMDD`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upload_date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub view_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub like_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thumbnail: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub thumbnails: Vec<Thumbnail>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_live: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub age_limit: Option<u32>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub tags: Vec<String>,
    pub formats: Vec<Format>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty", default)]
    pub subtitles: BTreeMap<String, Vec<Subtitle>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty", default)]
    pub automatic_captions: BTreeMap<String, Vec<Subtitle>>,
    /// The site's chapters, or else the timestamps listed in the description (yt-dlp's fallback).
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub chapters: Vec<Chapter>,
    /// Headers every request for this media's files must carry (Referer, User-Agent, cookies).
    #[serde(skip_serializing_if = "BTreeMap::is_empty", default)]
    pub http_headers: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub playlist: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub playlist_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub playlist_index: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub playlist_count: Option<usize>,
    /// The file's own name on a file host (`report.pdf`): saved under it when no `-o` is given.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    /// A file the host stores encrypted with a key the link carries (Mega): decrypted after the download.
    #[serde(skip)]
    pub cipher: Option<Cipher>,
}

/// How to decrypt a downloaded file: AES-128-CTR with this key and initial counter block.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cipher {
    pub key: [u8; 16],
    pub iv: [u8; 16],
}

impl Cipher {
    /// XORs `buf`, which starts at byte `offset` of the stream, with the AES-128-CTR key stream (big-endian 128-bit
    /// counter). Encrypting and decrypting are the same operation.
    pub fn apply(&self, offset: u64, buf: &mut [u8]) {
        use aes::cipher::{generic_array::GenericArray, BlockEncrypt, KeyInit};
        let aes = aes::Aes128::new(GenericArray::from_slice(&self.key));
        let start = u128::from_be_bytes(self.iv);
        let mut pos = 0usize;
        while pos < buf.len() {
            let abs = offset + pos as u64;
            let mut block = GenericArray::clone_from_slice(&start.wrapping_add((abs / 16) as u128).to_be_bytes());
            aes.encrypt_block(&mut block);
            let skip = (abs % 16) as usize;
            let n = (16 - skip).min(buf.len() - pos);
            for k in 0..n {
                buf[pos + k] ^= block[skip + k];
            }
            pos += n;
        }
    }

    /// Decrypts the file `src` into `dst`, in 4 MiB pieces.
    pub fn decrypt_file(&self, src: &std::path::Path, dst: &std::path::Path) -> std::io::Result<()> {
        use std::io::{Read, Write};
        let mut r = std::fs::File::open(src)?;
        let tmp = dst.with_file_name(format!(".{}.dx-part", dst.file_name().map(|n| n.to_string_lossy()).unwrap_or_default()));
        let mut w = std::io::BufWriter::new(std::fs::File::create(&tmp)?);
        let mut buf = vec![0u8; 4 << 20];
        let mut offset = 0u64;
        loop {
            let mut n = 0;
            while n < buf.len() {
                let got = r.read(&mut buf[n..])?;
                if got == 0 {
                    break;
                }
                n += got;
            }
            if n == 0 {
                break;
            }
            self.apply(offset, &mut buf[..n]);
            w.write_all(&buf[..n])?;
            offset += n as u64;
        }
        w.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        std::fs::rename(&tmp, dst)
    }
}

/// One chapter: from `start_time` to `end_time` (seconds).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Chapter {
    pub start_time: f64,
    pub end_time: f64,
    pub title: String,
}

/// A link inside a playlist, resolved later (lazily, so `--playlist-items` and `--flat-playlist` stay cheap).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Entry {
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uploader: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Playlist {
    pub id: String,
    pub title: String,
    pub extractor: String,
    pub webpage_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uploader: Option<String>,
    pub entries: Vec<Entry>,
}

/// What a page holds.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "_type", rename_all = "snake_case")]
pub enum Extracted {
    Video(Media),
    Playlist(Playlist),
    /// The page only points somewhere else (an embed): extract that link instead.
    Url { url: String },
}

/// Why extraction failed, with a stable code for scripts.
#[derive(Debug, Clone, Serialize)]
pub struct ExtractError {
    pub code: &'static str,
    pub message: String,
}

impl ExtractError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        ExtractError { code, message: message.into() }
    }
    pub fn unsupported(url: &str) -> Self {
        Self::new("UNSUPPORTED_URL", format!("no media found at {url}"))
    }
    pub fn parse(what: impl Into<String>) -> Self {
        Self::new("EXTRACT_FAILED", what)
    }
    pub fn unavailable(why: impl Into<String>) -> Self {
        Self::new("VIDEO_UNAVAILABLE", why)
    }
    pub fn login(why: impl Into<String>) -> Self {
        Self::new("LOGIN_REQUIRED", why)
    }
    /// The site answered with a bot check (Cloudflare, a WAF) that dx does not solve.
    pub fn blocked(site: &str) -> Self {
        Self::new(
            "BLOCKED",
            format!("{site} answered with a bot check, which dx doesn't solve; try --cookies from a browser session that opened the site, or --proxy"),
        )
    }
    /// The media is encrypted with DRM (Widevine, PlayReady, FairPlay).
    pub fn drm(site: &str) -> Self {
        Self::new("DRM_PROTECTED", format!("{site}: this media is DRM-protected, which dx doesn't download"))
    }
}

impl std::fmt::Display for ExtractError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for ExtractError {}

pub type Result<T> = std::result::Result<T, ExtractError>;

/// Extracts `url`, following embeds up to a few hops.
pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let mut url = url.trim().to_string();
    for _ in 0..4 {
        match sites::extract_once(http, &url).await? {
            Extracted::Url { url: next } if next != url => url = next,
            Extracted::Url { .. } => return Err(ExtractError::unsupported(&url)),
            Extracted::Video(mut m) => {
                if m.chapters.is_empty() {
                    m.chapters = util::chapters_from_description(m.description.as_deref().unwrap_or(""), m.duration);
                }
                return Ok(Extracted::Video(m));
            }
            other => return Ok(other),
        }
    }
    Err(ExtractError::parse("too many redirects between embeds"))
}

/// The container that video `v` and audio `a` join into without re-encoding.
pub fn merge_ext(v: &Format, a: &Format) -> &'static str {
    let mp4ish = |e: &str| matches!(e, "mp4" | "m4a" | "m4v" | "mov");
    if mp4ish(&v.ext) && mp4ish(&a.ext) {
        "mp4"
    } else if v.ext == "webm" && a.ext == "webm" {
        "webm"
    } else {
        "mkv"
    }
}

#[cfg(test)]
mod tests {
    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn aes_ctr_matches_nist_at_any_offset() {
        // NIST SP 800-38A, F.5.1 (CTR-AES128.Encrypt), first two blocks.
        let c = super::Cipher {
            key: unhex("2b7e151628aed2a6abf7158809cf4f3c").try_into().unwrap(),
            iv: unhex("f0f1f2f3f4f5f6f7f8f9fafbfcfdfeff").try_into().unwrap(),
        };
        let plain = unhex("6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e51");
        let want = unhex("874d6191b620e3261bef6864990db6ce9806f66b7970fdff8617187bb9fffdff");
        let mut buf = plain.clone();
        c.apply(0, &mut buf);
        assert_eq!(buf, want);
        // Pieces that start mid-block give the same bytes.
        let mut split = plain.clone();
        let (a, b) = split.split_at_mut(7);
        c.apply(0, a);
        c.apply(7, b);
        assert_eq!(split, want);
    }
}
