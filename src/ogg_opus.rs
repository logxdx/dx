//! Ogg Opus writer for "save sound as Opus".
//!
//! A video site's Opus sound sits in a WebM (or Ogg) file. Kotlin reads the Opus packets out of it with Media3 and hands
//! them over one at a time; this module wraps them in Ogg pages (RFC 3533) with the Opus headers (RFC 7845), so the
//! sound is never decoded or encoded again. It is pure: no engine state, no JNI. A writer is a handle (see `jni.rs`).
//!
//! Layout of the file (RFC 7845 section 3): `OpusHead` alone on the first page (end of stream marker aside), `OpusTags`
//! (vendor, title, artist, cover) starting on the next page, then the audio packets on fresh pages. The granule position
//! of a page is the number of 48 kHz samples of every packet that ends on it and before, counted from the start of the
//! stream, so the pre-skip is part of that count and the decoder subtracts it (RFC 7845 section 4). Samples per packet
//! come from the packet's TOC byte (RFC 6716 section 3.1).
//!
//! The last page is held back until `finish`, so the end-of-stream flag always lands on a page that holds sound.
//!
//! Specs: <https://www.rfc-editor.org/rfc/rfc3533>, <https://www.rfc-editor.org/rfc/rfc7845>,
//! <https://www.rfc-editor.org/rfc/rfc6716#section-3.1>, picture block
//! <https://xiph.org/flac/format.html#metadata_block_picture>, cover tag
//! <https://wiki.xiph.org/VorbisComment#Cover_art>.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

/// The longest cover put into the tags. Kotlin shrinks a bigger picture first; one over this is dropped here so the
/// tags never fail the whole conversion.
pub const MAX_COVER_BYTES: usize = 128 * 1024;
/// Longer lyrics are left out: a song's words are a few KB, so more is not lyrics.
pub const MAX_LYRICS_BYTES: usize = 64 * 1024;

/// A page ends after a packet once its body reaches this many bytes.
const PAGE_BODY_TARGET: usize = 4096;

/// A page ends after a packet once it holds about this much sound (one second at 48 kHz).
const PAGE_SAMPLES_TARGET: u64 = 48_000;

/// The most 48 kHz samples one packet may hold: 120 ms (RFC 6716 section 3.2.5).
const MAX_PACKET_SAMPLES: u64 = 5760;

const VENDOR: &str = "Maglev";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpusError {
    /// The OpusHead is not one this writer accepts.
    Head,
    /// A packet is empty or its header is invalid.
    Packet,
    /// The file could not be written.
    Io,
    /// The file could not be written because the storage is full.
    NoSpace,
}

/// Splits a write error into "the storage is full" and everything else. Kotlin shows a different message for each.
fn io_error(e: &std::io::Error) -> OpusError {
    let full = e.kind() == std::io::ErrorKind::StorageFull
        || matches!(e.raw_os_error(), Some(code) if code == libc::ENOSPC || code == libc::EDQUOT);
    if full {
        OpusError::NoSpace
    } else {
        OpusError::Io
    }
}

/// CRC of an Ogg page: polynomial 0x04C11DB7, start value 0, not reflected, no final xor (RFC 3533 section 6).
fn crc_table() -> &'static [u32; 256] {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, slot) in t.iter_mut().enumerate() {
            let mut c = (i as u32) << 24;
            for _ in 0..8 {
                c = if c & 0x8000_0000 != 0 { (c << 1) ^ 0x04C1_1DB7 } else { c << 1 };
            }
            *slot = c;
        }
        t
    })
}

pub fn ogg_crc(data: &[u8]) -> u32 {
    let t = crc_table();
    let mut c = 0u32;
    for &b in data {
        c = (c << 8) ^ t[((c >> 24) as u8 ^ b) as usize];
    }
    c
}

/// Standard base64 with padding (RFC 4648), for the picture tag.
pub fn base64(data: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let n = (chunk[0] as u32) << 16 | (*chunk.get(1).unwrap_or(&0) as u32) << 8 | *chunk.get(2).unwrap_or(&0) as u32;
        out.push(A[(n >> 18) as usize & 63] as char);
        out.push(A[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { A[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { A[n as usize & 63] as char } else { '=' });
    }
    out
}

/// How many 48 kHz samples one frame of this TOC config holds (RFC 6716 table 2).
fn frame_samples(config: u8) -> u64 {
    match config {
        // SILK only: 10, 20, 40, 60 ms.
        0..=11 => [480, 960, 1920, 2880][(config % 4) as usize],
        // Hybrid: 10, 20 ms.
        12..=15 => [480, 960][(config % 2) as usize],
        // CELT only: 2.5, 5, 10, 20 ms.
        _ => [120, 240, 480, 960][(config % 4) as usize],
    }
}

/// The number of 48 kHz samples an Opus packet decodes to, from its TOC byte and (for code 3) its frame count byte.
/// An empty packet or an invalid frame count is an error.
pub fn packet_samples(packet: &[u8]) -> Result<u64, OpusError> {
    let toc = *packet.first().ok_or(OpusError::Packet)?;
    let size = frame_samples(toc >> 3);
    let frames = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => {
            let n = (*packet.get(1).ok_or(OpusError::Packet)? & 0x3f) as u64;
            if n == 0 {
                return Err(OpusError::Packet);
            }
            n
        }
    };
    let total = size * frames;
    if total > MAX_PACKET_SAMPLES {
        return Err(OpusError::Packet);
    }
    Ok(total)
}

/// The words an OpusTags packet carries. Empty text and a track of 0 are left out.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SongTags<'a> {
    pub title: &'a str,
    pub artist: &'a str,
    pub album: &'a str,
    /// The song's place on its album or in its playlist, 0 for none.
    pub track: u32,
    /// How many songs the album or playlist holds, 0 for unknown. Only written with a track.
    pub track_total: u32,
    /// The song's words as plain text (Kotlin strips LRC timestamps), empty for none.
    pub lyrics: &'a str,
}

/// The vendor, title, artist, album, track number, lyrics and cover as an OpusTags packet (RFC 7845 section 5.2), with
/// the Vorbis comment names players read (`ALBUM`, `TRACKNUMBER`, `TRACKTOTAL`). Empty fields are left out; a cover
/// over [`MAX_COVER_BYTES`] or lyrics over [`MAX_LYRICS_BYTES`] are dropped. The lyrics go in a `LYRICS` comment, the
/// field music players read for an Ogg file.
pub fn opus_tags(tags: &SongTags, cover: &[u8], cover_mime: &str) -> Vec<u8> {
    let SongTags { title, artist, album, track, track_total, lyrics } = *tags;
    let mut comments: Vec<String> = Vec::new();
    if !title.is_empty() {
        comments.push(format!("TITLE={title}"));
    }
    if !artist.is_empty() {
        comments.push(format!("ARTIST={artist}"));
    }
    if !album.is_empty() {
        comments.push(format!("ALBUM={album}"));
    }
    if track > 0 {
        comments.push(format!("TRACKNUMBER={track}"));
        if track_total > 0 {
            comments.push(format!("TRACKTOTAL={track_total}"));
        }
    }
    if !lyrics.is_empty() && lyrics.len() <= MAX_LYRICS_BYTES {
        comments.push(format!("LYRICS={lyrics}"));
    }
    if !cover.is_empty() && cover.len() <= MAX_COVER_BYTES {
        comments.push(format!("METADATA_BLOCK_PICTURE={}", base64(&picture_block(cover, cover_mime))));
    }
    let mut out = Vec::new();
    out.extend_from_slice(b"OpusTags");
    out.extend_from_slice(&(VENDOR.len() as u32).to_le_bytes());
    out.extend_from_slice(VENDOR.as_bytes());
    out.extend_from_slice(&(comments.len() as u32).to_le_bytes());
    for c in &comments {
        out.extend_from_slice(&(c.len() as u32).to_le_bytes());
        out.extend_from_slice(c.as_bytes());
    }
    out
}

/// A FLAC picture block for a front cover (type 3). The dimensions are left 0 ("unknown"), which readers accept.
fn picture_block(data: &[u8], mime: &str) -> Vec<u8> {
    let mut b = Vec::with_capacity(data.len() + 64);
    b.extend_from_slice(&3u32.to_be_bytes());
    b.extend_from_slice(&(mime.len() as u32).to_be_bytes());
    b.extend_from_slice(mime.as_bytes());
    b.extend_from_slice(&0u32.to_be_bytes()); // description length
    b.extend_from_slice(&[0u8; 16]); // width, height, depth, colours
    b.extend_from_slice(&(data.len() as u32).to_be_bytes());
    b.extend_from_slice(data);
    b
}

/// A page being filled, with the packets whose last byte it carries.
struct Pending {
    segments: Vec<u8>,
    body: Vec<u8>,
    /// Granule of the last packet that ends on this page, `None` while none does (the page then carries -1).
    granule: Option<u64>,
    /// 48 kHz samples of the packets that end on this page, for the one-second rule.
    samples: u64,
}

impl Pending {
    fn new() -> Self {
        Pending { segments: Vec::new(), body: Vec::new(), granule: None, samples: 0 }
    }
}

/// Writes Ogg pages with Opus packets into any `Write`.
pub struct OggOpusWriter<W: Write> {
    out: W,
    serial: u32,
    sequence: u32,
    /// Total 48 kHz samples of every packet written so far (the next granule position).
    granule: u64,
    pending: Pending,
    /// The next page continues a packet that began on the previous one.
    continued: bool,
    /// The last finished page, written out only when another follows or at `finish` (which marks it end of stream).
    held: Option<Vec<u8>>,
}

impl<W: Write> OggOpusWriter<W> {
    /// Checks `head` and writes the OpusHead page and the OpusTags page(s).
    pub fn new(
        out: W,
        serial: u32,
        head: &[u8],
        tags: &SongTags,
        cover: &[u8],
        cover_mime: &str,
    ) -> Result<Self, OpusError> {
        // OpusHead (RFC 7845 section 5.1): magic, version (major nibble must be 0, so 1 for now), channels, pre-skip.
        let ok = head.len() >= 19 && &head[..8] == b"OpusHead" && head[8] != 0 && head[8] >> 4 == 0 && head[9] >= 1;
        if !ok {
            return Err(OpusError::Head);
        }
        let mut w = OggOpusWriter { out, serial, sequence: 0, granule: 0, pending: Pending::new(), continued: false, held: None };
        w.add_packet(head, 0, 0)?;
        w.flush_page()?;
        let packet = opus_tags(tags, cover, cover_mime);
        w.add_packet(&packet, 0, 0)?;
        // Audio starts on a fresh page.
        w.flush_page()?;
        Ok(w)
    }

    /// Adds one Opus packet. The pre-skip is not needed here: the granule counts it by starting at 0.
    pub fn write_packet(&mut self, packet: &[u8]) -> Result<(), OpusError> {
        let samples = packet_samples(packet)?;
        self.granule += samples;
        let granule = self.granule;
        self.add_packet(packet, granule, samples)?;
        if self.pending.body.len() >= PAGE_BODY_TARGET || self.pending.samples >= PAGE_SAMPLES_TARGET {
            self.flush_page()?;
        }
        Ok(())
    }

    /// Writes what is pending as the last page, marks it end of stream and returns the output. A stream with no audio ends
    /// on its tags page.
    pub fn finish(mut self) -> Result<W, OpusError> {
        if !self.pending.segments.is_empty() {
            self.flush_page()?;
        }
        if let Some(mut page) = self.held.take() {
            page[5] |= 0x04;
            Self::seal(&mut page);
            self.out.write_all(&page).map_err(|e| io_error(&e))?;
        }
        self.out.flush().map_err(|e| io_error(&e))?;
        Ok(self.out)
    }

    /// Lays `data` out as lacing segments, starting a new page whenever the 255-segment limit is reached.
    fn add_packet(&mut self, data: &[u8], granule: u64, samples: u64) -> Result<(), OpusError> {
        let mut off = 0;
        loop {
            if self.pending.segments.len() == 255 {
                // The page is full. Only a packet that is cut here (some of it already written, `off > 0`) makes the next
                // page a continuation; a packet that has not started yet begins it fresh. Marking that one as continued
                // would make a reader (libogg) drop the first packet of the page as the tail of one it never saw.
                self.flush_page()?;
                self.continued = off > 0;
            }
            let n = (data.len() - off).min(255);
            self.pending.segments.push(n as u8);
            self.pending.body.extend_from_slice(&data[off..off + n]);
            off += n;
            // A segment under 255 ends the packet. A packet that is a multiple of 255 ends with a 0 segment.
            if n < 255 {
                break;
            }
        }
        self.pending.granule = Some(granule);
        self.pending.samples += samples;
        Ok(())
    }

    /// Turns the pending segments into a page and queues it, writing the one queued before.
    fn flush_page(&mut self) -> Result<(), OpusError> {
        if self.pending.segments.is_empty() {
            return Ok(());
        }
        let p = std::mem::replace(&mut self.pending, Pending::new());
        let mut flags = 0u8;
        if self.continued {
            flags |= 0x01;
        }
        if self.sequence == 0 {
            flags |= 0x02;
        }
        // The packet in progress when a page fills up is continued on the next; `add_packet` sets the flag after this
        // call, so it is reset here and set again only then.
        self.continued = false;
        let granule = p.granule.unwrap_or(u64::MAX);
        let mut page = Vec::with_capacity(27 + p.segments.len() + p.body.len());
        page.extend_from_slice(b"OggS");
        page.push(0);
        page.push(flags);
        page.extend_from_slice(&granule.to_le_bytes());
        page.extend_from_slice(&self.serial.to_le_bytes());
        page.extend_from_slice(&self.sequence.to_le_bytes());
        page.extend_from_slice(&[0; 4]);
        page.push(p.segments.len() as u8);
        page.extend_from_slice(&p.segments);
        page.extend_from_slice(&p.body);
        self.sequence += 1;
        if let Some(mut prev) = self.held.replace(page) {
            Self::seal(&mut prev);
            self.out.write_all(&prev).map_err(|e| io_error(&e))?;
        }
        Ok(())
    }

    /// Writes the page's CRC over the page with its CRC field zeroed.
    fn seal(page: &mut [u8]) {
        page[22..26].fill(0);
        let crc = ogg_crc(page);
        page[22..26].copy_from_slice(&crc.to_le_bytes());
    }
}

/// A fresh stream serial. Ogg only needs it to differ between streams chained in one file, so the clock and a counter
/// are enough; no random-number crate is pulled in for it.
pub fn new_serial() -> u32 {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let t = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.subsec_nanos() ^ d.as_secs() as u32).unwrap_or(0x4d41_474c);
    t.wrapping_mul(2_654_435_761).wrapping_add(COUNTER.fetch_add(1, Ordering::Relaxed))
}

/// One Ogg Opus file being written. Not shared between threads while in use (the JNI layer holds a lock per handle).
pub struct OpusFile {
    inner: OggOpusWriter<BufWriter<File>>,
}

impl OpusFile {
    /// Creates `path` (which must not exist) and writes the header pages.
    pub fn create(path: &Path, head: &[u8], tags: &SongTags, cover: &[u8], cover_mime: &str) -> Result<Self, OpusError> {
        let file = std::fs::OpenOptions::new().write(true).create_new(true).open(path).map_err(|e| io_error(&e))?;
        let out = BufWriter::with_capacity(64 * 1024, file);
        let inner = OggOpusWriter::new(out, new_serial(), head, tags, cover, cover_mime)?;
        Ok(OpusFile { inner })
    }

    pub fn write(&mut self, packet: &[u8]) -> Result<(), OpusError> {
        self.inner.write_packet(packet)
    }

    /// Writes the last page and closes the file.
    pub fn finish(self) -> Result<(), OpusError> {
        let out = self.inner.finish()?;
        let file = out.into_inner().map_err(|e| io_error(e.error()))?;
        drop(file);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn head(channels: u8, pre_skip: u16) -> Vec<u8> {
        let mut h = b"OpusHead".to_vec();
        h.push(1);
        h.push(channels);
        h.extend_from_slice(&pre_skip.to_le_bytes());
        h.extend_from_slice(&48_000u32.to_le_bytes());
        h.extend_from_slice(&0u16.to_le_bytes());
        h.push(0);
        h
    }

    /// A packet of `len` bytes: config 31 (CELT fullband, 20 ms), code 0.
    fn packet(len: usize, fill: u8) -> Vec<u8> {
        let mut p = vec![fill; len];
        p[0] = 0xF8;
        p
    }

    struct Page {
        flags: u8,
        granule: u64,
        serial: u32,
        sequence: u32,
        segments: Vec<u8>,
        body: Vec<u8>,
    }

    /// A small Ogg reader for the tests: checks the capture pattern and the CRC of every page.
    fn parse_pages(mut d: &[u8]) -> Vec<Page> {
        let mut pages = Vec::new();
        while !d.is_empty() {
            assert_eq!(&d[..4], b"OggS");
            assert_eq!(d[4], 0);
            let n = d[26] as usize;
            let segments = d[27..27 + n].to_vec();
            let body_len: usize = segments.iter().map(|&s| s as usize).sum();
            let total = 27 + n + body_len;
            let mut copy = d[..total].to_vec();
            let stored = u32::from_le_bytes(copy[22..26].try_into().unwrap());
            copy[22..26].fill(0);
            assert_eq!(ogg_crc(&copy), stored, "page CRC");
            pages.push(Page {
                flags: d[5],
                granule: u64::from_le_bytes(d[6..14].try_into().unwrap()),
                serial: u32::from_le_bytes(d[14..18].try_into().unwrap()),
                sequence: u32::from_le_bytes(d[18..22].try_into().unwrap()),
                segments,
                body: d[27 + n..total].to_vec(),
            });
            d = &d[total..];
        }
        pages
    }

    /// Puts the packets back together from the pages, with the index of the page each one ends on.
    fn packets(pages: &[Page]) -> Vec<(Vec<u8>, usize)> {
        let mut out = Vec::new();
        let mut cur = Vec::new();
        for (pi, p) in pages.iter().enumerate() {
            let mut off = 0;
            for &s in &p.segments {
                cur.extend_from_slice(&p.body[off..off + s as usize]);
                off += s as usize;
                if s < 255 {
                    out.push((std::mem::take(&mut cur), pi));
                }
            }
        }
        assert!(cur.is_empty(), "a packet is left unfinished");
        out
    }

    fn text<'a>(title: &'a str, artist: &'a str, lyrics: &'a str) -> SongTags<'a> {
        SongTags { title, artist, lyrics, ..Default::default() }
    }

    fn write_all(h: &[u8], title: &str, artist: &str, cover: &[u8], pkts: &[Vec<u8>]) -> Vec<u8> {
        let mut w = OggOpusWriter::new(Vec::new(), 0x1234_5678, h, &text(title, artist, ""), cover, "image/jpeg").unwrap();
        for p in pkts {
            w.write_packet(p).unwrap();
        }
        w.finish().unwrap()
    }

    #[test]
    fn crc_matches_a_real_page() {
        // The first page of a file made by ffmpeg with libopus (OpusHead alone, begin of stream, serial 0x421ae25d); its CRC
        // field is the one libogg wrote.
        let hex = "4f676753000200000000000000005de21a4200000000cd3ee68001134f707573486561640101380180bb0000000000";
        let mut page: Vec<u8> = (0..hex.len() / 2).map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap()).collect();
        assert_eq!(u32::from_le_bytes(page[22..26].try_into().unwrap()), 0x80e6_3ecd);
        page[22..26].fill(0);
        assert_eq!(ogg_crc(&page), 0x80e6_3ecd);
    }

    #[test]
    fn crc_of_the_check_string() {
        // CRC-32 with polynomial 04C11DB7, start 0, no reflection, no final xor, computed with an independent bitwise
        // implementation.
        assert_eq!(ogg_crc(b"123456789"), 0x89a1_897f);
        assert_eq!(ogg_crc(&[]), 0);
    }

    #[test]
    fn base64_matches_rfc4648() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foob"), "Zm9vYg==");
        assert_eq!(base64(b"fooba"), "Zm9vYmE=");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64(&[0xfb, 0xff, 0xfe]), "+//+");
    }

    #[test]
    fn toc_sample_counts() {
        // CELT fullband 20 ms, one frame.
        assert_eq!(packet_samples(&[0xF8, 1]), Ok(960));
        // SILK narrowband 10 ms (config 0) and 60 ms (config 3).
        assert_eq!(packet_samples(&[0x00]), Ok(480));
        assert_eq!(packet_samples(&[0x18]), Ok(2880));
        // Hybrid fullband 20 ms (config 15), two frames of equal size (code 1) and of different size (code 2).
        assert_eq!(packet_samples(&[0x79]), Ok(1920));
        assert_eq!(packet_samples(&[0x7A]), Ok(1920));
        // CELT 2.5 ms (config 16), code 3 with 3 frames.
        assert_eq!(packet_samples(&[0x83, 0x03]), Ok(360));
        // Code 3 reads only the low 6 bits of the count byte (the others are the VBR and padding flags).
        assert_eq!(packet_samples(&[0xFB, 0xC2]), Ok(1920));
        // 120 ms is the most a packet may hold.
        assert_eq!(packet_samples(&[0x1B, 2]), Ok(5760));
    }

    #[test]
    fn toc_rejects_bad_packets() {
        assert_eq!(packet_samples(&[]), Err(OpusError::Packet));
        // Code 3 without a count byte, and with a count of 0.
        assert_eq!(packet_samples(&[0xFB]), Err(OpusError::Packet));
        assert_eq!(packet_samples(&[0xFB, 0x00]), Err(OpusError::Packet));
        // 3 frames of 60 ms is over 120 ms.
        assert_eq!(packet_samples(&[0x1B, 3]), Err(OpusError::Packet));
    }

    fn lacing(len: usize) -> Vec<u8> {
        let mut w = OggOpusWriter::new(Vec::new(), 1, &head(2, 312), &SongTags::default(), &[], "").unwrap();
        w.write_packet(&packet(len, 7)).unwrap();
        let pages = parse_pages(&w.finish().unwrap());
        // Page 0 is the head, page 1 the tags, the audio page is the last one.
        pages.last().unwrap().segments.clone()
    }

    #[test]
    fn lacing_values() {
        assert_eq!(lacing(1), vec![1]);
        assert_eq!(lacing(254), vec![254]);
        assert_eq!(lacing(255), vec![255, 0]);
        assert_eq!(lacing(256), vec![255, 1]);
        assert_eq!(lacing(510), vec![255, 255, 0]);
    }

    #[test]
    fn rejects_a_bad_head() {
        let mk = |h: &[u8]| OggOpusWriter::new(Vec::new(), 1, h, &SongTags::default(), &[], "").err();
        assert_eq!(mk(&[]), Some(OpusError::Head));
        assert_eq!(mk(&head(0, 0)), Some(OpusError::Head));
        let mut bad_magic = head(2, 0);
        bad_magic[0] = b'X';
        assert_eq!(mk(&bad_magic), Some(OpusError::Head));
        let mut bad_version = head(2, 0);
        bad_version[8] = 0x10;
        assert_eq!(mk(&bad_version), Some(OpusError::Head));
        assert_eq!(mk(&head(2, 0)[..18]), Some(OpusError::Head));
        assert!(mk(&head(2, 312)).is_none());
    }

    #[test]
    fn tags_without_a_cover() {
        let t = opus_tags(&text("Song", "", ""), &[], "");
        let mut e = b"OpusTags".to_vec();
        e.extend_from_slice(&6u32.to_le_bytes());
        e.extend_from_slice(b"Maglev");
        e.extend_from_slice(&1u32.to_le_bytes());
        e.extend_from_slice(&10u32.to_le_bytes());
        e.extend_from_slice(b"TITLE=Song");
        assert_eq!(t, e);
        // Both fields, in this order.
        let both = opus_tags(&text("Song", "Band", ""), &[], "");
        assert!(both.ends_with(b"\x0b\0\0\0ARTIST=Band"));
        assert_eq!(u32::from_le_bytes(both[18..22].try_into().unwrap()), 2);
    }

    #[test]
    fn album_and_track_come_after_the_artist_and_the_total_needs_a_track() {
        let t = opus_tags(&SongTags { title: "Song", artist: "Band", album: "Récord", track: 4, track_total: 10, lyrics: "" }, &[], "");
        assert_eq!(u32::from_le_bytes(t[18..22].try_into().unwrap()), 5);
        let mut want = Vec::new();
        for c in ["ALBUM=Récord", "TRACKNUMBER=4", "TRACKTOTAL=10"] {
            want.extend_from_slice(&(c.len() as u32).to_le_bytes());
            want.extend_from_slice(c.as_bytes());
        }
        assert!(t.ends_with(&want));
        // A total without a track says nothing.
        assert_eq!(opus_tags(&SongTags { track_total: 9, ..text("Song", "", "") }, &[], ""), opus_tags(&text("Song", "", ""), &[], ""));
    }

    #[test]
    fn lyrics_are_a_lyrics_comment_after_the_artist_and_too_long_lyrics_are_left_out() {
        let words = "One\nTwo";
        let t = opus_tags(&text("Song", "Band", words), &[], "");
        let want = format!("LYRICS={words}");
        assert!(t.ends_with(&[&(want.len() as u32).to_le_bytes()[..], want.as_bytes()].concat()));
        assert_eq!(u32::from_le_bytes(t[18..22].try_into().unwrap()), 3);
        let long = "a".repeat(MAX_LYRICS_BYTES + 1);
        assert_eq!(opus_tags(&text("Song", "", &long), &[], ""), opus_tags(&text("Song", "", ""), &[], ""));
    }

    #[test]
    fn tags_with_a_cover() {
        let t = opus_tags(&text("", "Band", ""), &[1, 2, 3], "image/jpeg");
        assert_eq!(u32::from_le_bytes(t[18..22].try_into().unwrap()), 2);
        let tail = String::from_utf8(t[22..].to_vec()).unwrap_or_default();
        assert!(tail.contains("ARTIST=Band"));
        let block = picture_block(&[1, 2, 3], "image/jpeg");
        // type 3, mime length 10, mime, description length 0, four zero fields, data length 3, data.
        let mut e = Vec::new();
        e.extend_from_slice(&[0, 0, 0, 3, 0, 0, 0, 10]);
        e.extend_from_slice(b"image/jpeg");
        e.extend_from_slice(&[0; 4]);
        e.extend_from_slice(&[0; 16]);
        e.extend_from_slice(&[0, 0, 0, 3, 1, 2, 3]);
        assert_eq!(block, e);
        let tag = format!("METADATA_BLOCK_PICTURE={}", base64(&block));
        assert!(t.windows(tag.len()).any(|w| w == tag.as_bytes()));
        // Too big a cover is dropped, not an error.
        let big = vec![0u8; MAX_COVER_BYTES + 1];
        assert_eq!(u32::from_le_bytes(opus_tags(&SongTags::default(), &big, "image/jpeg")[18..22].try_into().unwrap()), 0);
    }

    #[test]
    fn a_whole_file_round_trips() {
        let h = head(2, 312);
        let pkts: Vec<Vec<u8>> = (0..120).map(|i| packet(30 + (i * 37) % 400, i as u8)).collect();
        let cover: Vec<u8> = (0..70_000u32).map(|i| (i * 31 % 251) as u8).collect();
        let file = write_all(&h, "Title", "Artist", &cover, &pkts);
        let pages = parse_pages(&file);

        // Page 0 is the head alone, begin of stream; the last page ends the stream; sequence and serial are steady.
        assert_eq!(pages[0].flags, 0x02);
        assert_eq!(pages[0].granule, 0);
        assert_eq!(pages[0].segments, vec![19]);
        assert_eq!(pages.last().unwrap().flags & 0x04, 0x04);
        assert!(pages[..pages.len() - 1].iter().all(|p| p.flags & 0x04 == 0));
        for (i, p) in pages.iter().enumerate() {
            assert_eq!(p.sequence, i as u32);
            assert_eq!(p.serial, 0x1234_5678);
        }

        let all = packets(&pages);
        assert_eq!(all.len(), 2 + pkts.len());
        assert_eq!(all[0].0, h);
        assert_eq!(all[1].0, opus_tags(&text("Title", "Artist", ""), &cover, "image/jpeg"));
        for (i, p) in pkts.iter().enumerate() {
            assert_eq!(&all[2 + i].0, p);
        }

        // The tags start on page 1 and span pages; the first audio packet starts a fresh page.
        assert_eq!(all[1].1, all[2].1 - 1);
        assert!(pages[2].flags & 0x01 != 0, "the cover continues onto the next page");
        let first_audio_page = all[2].1;
        assert_eq!(pages[first_audio_page].flags & 0x01, 0);

        // Granule of every page = samples of every packet ending on it and before; -1 where no packet ends.
        for (pi, p) in pages.iter().enumerate().skip(1) {
            let ending: Vec<usize> = (0..pkts.len()).filter(|&i| all[2 + i].1 == pi).collect();
            match ending.last() {
                Some(&last) => assert_eq!(p.granule, 960 * (last as u64 + 1), "page {pi}"),
                None if pi < first_audio_page => assert!(p.granule == 0 || p.granule == u64::MAX),
                None => assert_eq!(p.granule, u64::MAX),
            }
        }
        assert_eq!(pages.last().unwrap().granule, 960 * pkts.len() as u64);
    }

    #[test]
    fn pages_end_after_one_second_or_4k() {
        // 100 packets of 20 ms with 20 bytes: 2 seconds, well under 4 KB per second, so the one-second rule cuts.
        let small: Vec<Vec<u8>> = (0..100).map(|_| packet(20, 1)).collect();
        let pages = parse_pages(&write_all(&head(2, 0), "", "", &[], &small));
        let audio: Vec<&Page> = pages.iter().skip(2).collect();
        assert_eq!(audio.len(), 2);
        assert_eq!(audio[0].granule, 48_000);
        assert_eq!(audio[1].granule, 96_000);
        // Large packets: the 4 KB rule cuts first.
        let big: Vec<Vec<u8>> = (0..10).map(|_| packet(1000, 1)).collect();
        let pages = parse_pages(&write_all(&head(2, 0), "", "", &[], &big));
        let audio: Vec<&Page> = pages.iter().skip(2).collect();
        assert_eq!(audio.len(), 2);
        assert_eq!(audio[0].granule, 5 * 960);
        assert_eq!(audio[1].granule, 10 * 960);
    }

    #[test]
    fn a_page_never_holds_more_than_255_segments() {
        // 300 packets of 1 segment each would pass 255 segments in a second if 4 KB and 1 s did not cut first; use
        // a packet with many segments instead: 100 KB is 393 lacing values.
        let pkts = vec![packet(100_000, 9), packet(20, 1)];
        let pages = parse_pages(&write_all(&head(2, 0), "", "", &[], &pkts));
        assert!(pages.iter().all(|p| p.segments.len() <= 255));
        let all = packets(&pages);
        assert_eq!(all[2].0, pkts[0]);
        assert_eq!(all[3].0, pkts[1]);
        // The page where the long packet is cut has no packet ending on it.
        assert_eq!(pages[2].segments.len(), 255);
        assert_eq!(pages[2].granule, u64::MAX);
        assert_eq!(pages[3].flags & 0x01, 0x01);
    }

    #[test]
    fn a_full_page_between_two_packets_does_not_start_a_continuation() {
        // 300 tiny packets of 2.5 ms (CELT config 16, code 0): one segment each, about 750 bytes and 0.75 s, so the 255
        // segment limit is reached on a packet boundary before the 4 KB and one-second rules cut a page.
        let pkts: Vec<Vec<u8>> = (0..300u32).map(|i| vec![0x80, i as u8, 1]).collect();
        let pages = parse_pages(&write_all(&head(2, 0), "", "", &[], &pkts));
        assert!(pages.iter().all(|p| p.segments.len() <= 255));
        let audio: Vec<&Page> = pages.iter().skip(2).collect();
        assert!(audio.len() >= 2);
        assert_eq!(audio[0].segments.len(), 255);
        assert!(audio.iter().all(|p| p.flags & 0x01 == 0), "no packet is cut, so no page continues one");
        let all = packets(&pages);
        assert_eq!(all.len(), 2 + pkts.len());
        for (i, p) in pkts.iter().enumerate() {
            assert_eq!(&all[2 + i].0, p);
        }
        assert_eq!(audio[0].granule, 255 * 120);
    }

    #[test]
    fn a_stream_without_audio_ends_on_its_tags_page() {
        let pages = parse_pages(&write_all(&head(2, 0), "T", "", &[], &[]));
        assert_eq!(pages.len(), 2);
        assert_eq!(pages[1].flags & 0x04, 0x04);
    }

    #[test]
    fn a_bad_packet_is_refused() {
        let mut w = OggOpusWriter::new(Vec::new(), 1, &head(2, 0), &SongTags::default(), &[], "").unwrap();
        assert_eq!(w.write_packet(&[]), Err(OpusError::Packet));
    }

    #[test]
    fn a_full_disk_is_told_apart() {
        let full = std::io::Error::from_raw_os_error(libc::ENOSPC);
        assert_eq!(io_error(&full), OpusError::NoSpace);
        assert_eq!(io_error(&std::io::Error::from(std::io::ErrorKind::PermissionDenied)), OpusError::Io);
    }

    #[test]
    fn a_file_is_written_and_never_overwritten() {
        let dir = std::env::temp_dir().join(format!("maglev-opus-{}", new_serial()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.opus");
        let mut f = OpusFile::create(&path, &head(2, 312), &text("T", "A", ""), &[], "").unwrap();
        f.write(&packet(50, 3)).unwrap();
        f.finish().unwrap();
        let pages = parse_pages(&std::fs::read(&path).unwrap());
        assert_eq!(pages.len(), 3);
        assert!(OpusFile::create(&path, &head(2, 312), &SongTags::default(), &[], "").is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
