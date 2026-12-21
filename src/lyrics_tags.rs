//! The song's words added to an MP3, Opus or M4A file that is already saved, for lyrics found after the file was written
//! (the lookup took longer than the conversion's wait). [`add_lyrics_file`] writes a copy at `dst` (which must not exist)
//! with the lyrics tag added or replaced and everything else kept; Kotlin checks the song did not change meanwhile and
//! renames the copy over it.
//!
//! - MP3: the ID3v2.3 tag Maglev writes (`mp3.rs`) is rebuilt with its frames kept in order, any `USLT` dropped and the
//!   new `USLT` added at the end; the MP3 frames after the tag are copied as they are. A file with no tag gets one that
//!   holds only the lyrics. Any other ID3 version, or a tag with flags (unsynchronisation, an extended header), is
//!   refused: Maglev never writes one, so it is not Maglev's file.
//! - Opus: the `OpusTags` packet (RFC 7845 section 5.2) is rebuilt with its vendor, its comments and anything after them
//!   kept, any `LYRICS=` comment dropped and the new one added, and laid out on fresh pages after the `OpusHead` page.
//!   The audio pages after it are copied byte for byte when the tags take as many pages as before; otherwise each gets
//!   its sequence number moved by the difference and its CRC written again. Only a file whose tags end exactly at the end
//!   of a page is taken (RFC 7845 section 3 asks for that, and `ogg_opus.rs` writes it so).
//! - M4A: [`mp4_tags::tag_file`] with only the lyrics, which keeps every other tag.
//!
//! Specs: <https://id3.org/id3v2.3.0>, <https://www.rfc-editor.org/rfc/rfc3533>, <https://www.rfc-editor.org/rfc/rfc7845>.

use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::Path;

use crate::mp4_tags::{self, Mp4TagError, Mp4Tags};
use crate::ogg_opus::ogg_crc;

/// Longer lyrics are refused: a song's words are a few KB, and the tag writers leave out more than this too.
pub const MAX_LYRICS_BYTES: usize = 64 * 1024;

/// An ID3 tag or an `OpusTags` packet bigger than this is not read into memory (a cover is at most 128 KB).
const MAX_TAG_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LyricsTagError {
    /// Not a file this module adds lyrics to: another format, a tag layout Maglev never writes, or a broken file.
    Unsupported,
    /// The lyrics are empty or longer than [`MAX_LYRICS_BYTES`].
    BadLyrics,
    /// The copy could not be read or written.
    Io,
    /// The copy could not be written because the storage is full.
    NoSpace,
}

/// Splits a read or write error into "the storage is full" and everything else, as the other writers do.
fn io_error(e: &io::Error) -> LyricsTagError {
    let full = e.kind() == io::ErrorKind::StorageFull
        || matches!(e.raw_os_error(), Some(code) if code == libc::ENOSPC || code == libc::EDQUOT);
    if full {
        LyricsTagError::NoSpace
    } else {
        LyricsTagError::Io
    }
}

/// The body of an ID3v2.3 `USLT` frame: encoding 1 (UTF-16 with a byte order mark), language `XXX` (unknown, as
/// ID3v2.3 allows), an empty content descriptor, then the text. `USLT` is unsynced, so the text is plain lines: Kotlin
/// strips LRC timestamps before it gets here, and synced lyrics live only in the `.lrc` next to the file. `mp3.rs`
/// writes the same frame when the lyrics are known before the file is written.
pub fn uslt_body(lyrics: &str) -> Vec<u8> {
    let mut body = vec![1u8];
    body.extend_from_slice(b"XXX");
    // The empty descriptor: a byte order mark and the UTF-16 terminator.
    body.extend_from_slice(&[0xFF, 0xFE, 0, 0]);
    body.extend_from_slice(&[0xFF, 0xFE]);
    for unit in lyrics.chars().filter(|c| *c != '\0').collect::<String>().encode_utf16() {
        body.extend_from_slice(&unit.to_le_bytes());
    }
    body
}

/// Writes a copy of the saved song at `src` to `dst` (which must not exist) with `lyrics` (plain text) as its lyrics
/// tag. The kind of file is read from its first bytes. A failed copy is deleted. Not synced: Kotlin syncs it before the
/// rename.
pub fn add_lyrics_file(src: &Path, dst: &Path, lyrics: &str) -> Result<(), LyricsTagError> {
    let lyrics = lyrics.trim();
    if lyrics.is_empty() || lyrics.len() > MAX_LYRICS_BYTES {
        return Err(LyricsTagError::BadLyrics);
    }
    let mut r = BufReader::with_capacity(256 * 1024, File::open(src).map_err(|e| io_error(&e))?);
    let first = r.fill_buf().map_err(|e| io_error(&e))?;
    if first.len() >= 8 && &first[4..8] == b"ftyp" {
        drop(r);
        let tags = Mp4Tags { lyrics: lyrics.to_string(), ..Mp4Tags::default() };
        return mp4_tags::tag_file(src, dst, &tags, true).map(|_| ()).map_err(|e| match e {
            Mp4TagError::NotPlain => LyricsTagError::Unsupported,
            Mp4TagError::Io => LyricsTagError::Io,
            Mp4TagError::NoSpace => LyricsTagError::NoSpace,
        });
    }
    let ogg = first.starts_with(b"OggS");
    let mp3 = first.starts_with(b"ID3") || (first.len() >= 2 && first[0] == 0xFF && first[1] & 0xE0 == 0xE0);
    if !ogg && !mp3 {
        return Err(LyricsTagError::Unsupported);
    }
    let out = OpenOptions::new().write(true).create_new(true).open(dst).map_err(|e| io_error(&e))?;
    let mut w = BufWriter::with_capacity(256 * 1024, out);
    let done = if ogg { opus_with_lyrics(&mut r, &mut w, lyrics) } else { mp3_with_lyrics(&mut r, &mut w, lyrics) }
        .and_then(|()| w.flush().map_err(|e| io_error(&e)));
    if done.is_err() {
        drop(w);
        let _ = std::fs::remove_file(dst);
    }
    done
}

/// Reads exactly `buf.len()` bytes; a file that ends first is not one this module can read.
fn read_all<R: Read>(r: &mut R, buf: &mut [u8]) -> Result<(), LyricsTagError> {
    r.read_exact(buf).map_err(|e| if e.kind() == io::ErrorKind::UnexpectedEof { LyricsTagError::Unsupported } else { io_error(&e) })
}

fn copy_rest<R: Read, W: Write>(r: &mut R, w: &mut W) -> Result<(), LyricsTagError> {
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = match r.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(io_error(&e)),
        };
        w.write_all(&buf[..n]).map_err(|e| io_error(&e))?;
    }
}

fn synchsafe(n: u32) -> [u8; 4] {
    [(n >> 21) as u8 & 0x7f, (n >> 14) as u8 & 0x7f, (n >> 7) as u8 & 0x7f, n as u8 & 0x7f]
}

/// The MP3 at `r` with its ID3v2.3 tag rebuilt to hold `lyrics` (see the module notes), written to `w`.
fn mp3_with_lyrics<R: Read, W: Write>(r: &mut R, w: &mut W, lyrics: &str) -> Result<(), LyricsTagError> {
    let mut head = [0u8; 10];
    read_all(r, &mut head)?;
    let mut frames = Vec::new();
    let had_tag = &head[..3] == b"ID3";
    if had_tag {
        // Version 2.3, no flags, and a size of four 7-bit bytes.
        if head[3] != 3 || head[5] != 0 || head[6..10].iter().any(|b| b & 0x80 != 0) {
            return Err(LyricsTagError::Unsupported);
        }
        let size = head[6..10].iter().fold(0usize, |n, b| n << 7 | *b as usize);
        if size > MAX_TAG_BYTES {
            return Err(LyricsTagError::Unsupported);
        }
        let mut tag = vec![0u8; size];
        read_all(r, &mut tag)?;
        let mut pos = 0;
        while pos + 10 <= tag.len() {
            let id = &tag[pos..pos + 4];
            // Padding: the frames have ended.
            if id[0] == 0 {
                break;
            }
            if !id.iter().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()) {
                return Err(LyricsTagError::Unsupported);
            }
            let len = u32::from_be_bytes([tag[pos + 4], tag[pos + 5], tag[pos + 6], tag[pos + 7]]) as usize;
            // Checked: a length near the top of a 32-bit usize must not wrap round to a small end.
            let end = len.checked_add(10).and_then(|n| pos.checked_add(n)).filter(|e| *e <= tag.len()).ok_or(LyricsTagError::Unsupported)?;
            if id != b"USLT" {
                frames.extend_from_slice(&tag[pos..end]);
            }
            pos = end;
        }
    }
    let body = uslt_body(lyrics);
    frames.extend_from_slice(b"USLT");
    frames.extend_from_slice(&(body.len() as u32).to_be_bytes());
    frames.extend_from_slice(&[0, 0]);
    frames.extend_from_slice(&body);
    if frames.len() > MAX_TAG_BYTES {
        return Err(LyricsTagError::Unsupported);
    }
    let mut out = Vec::with_capacity(10 + frames.len());
    out.extend_from_slice(b"ID3\x03\x00\x00");
    out.extend_from_slice(&synchsafe(frames.len() as u32));
    out.extend_from_slice(&frames);
    w.write_all(&out).map_err(|e| io_error(&e))?;
    // A file with no tag started with sound: the bytes read as a tag header are its first sound bytes.
    if !had_tag {
        w.write_all(&head).map_err(|e| io_error(&e))?;
    }
    copy_rest(r, w)
}

/// One Ogg page as it was read.
struct Page {
    head: [u8; 27],
    lacing: Vec<u8>,
    body: Vec<u8>,
}

impl Page {
    fn serial(&self) -> u32 {
        u32::from_le_bytes([self.head[14], self.head[15], self.head[16], self.head[17]])
    }

    fn sequence(&self) -> u32 {
        u32::from_le_bytes([self.head[18], self.head[19], self.head[20], self.head[21]])
    }

    fn bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(27 + self.lacing.len() + self.body.len());
        out.extend_from_slice(&self.head);
        out.extend_from_slice(&self.lacing);
        out.extend_from_slice(&self.body);
        out
    }
}

/// The next page, or None at the end of the file.
fn read_page<R: Read>(r: &mut R) -> Result<Option<Page>, LyricsTagError> {
    let mut head = [0u8; 27];
    let mut got = 0;
    while got < head.len() {
        match r.read(&mut head[got..]) {
            Ok(0) if got == 0 => return Ok(None),
            Ok(0) => return Err(LyricsTagError::Unsupported),
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(io_error(&e)),
        }
    }
    if &head[..4] != b"OggS" || head[4] != 0 {
        return Err(LyricsTagError::Unsupported);
    }
    let mut lacing = vec![0u8; head[26] as usize];
    read_all(r, &mut lacing)?;
    let mut body = vec![0u8; lacing.iter().map(|n| *n as usize).sum()];
    read_all(r, &mut body)?;
    Ok(Some(Page { head, lacing, body }))
}

/// A page with its CRC written (RFC 3533 section 6).
fn sealed(mut page: Vec<u8>) -> Vec<u8> {
    page[22..26].fill(0);
    let crc = ogg_crc(&page);
    page[22..26].copy_from_slice(&crc.to_le_bytes());
    page
}

/// `packet` laid out alone on fresh pages from sequence number `first` on. Every page but the last carries granule -1
/// (no packet ends on it); the last carries `granule`.
fn packet_pages(packet: &[u8], serial: u32, first: u32, granule: u64) -> Vec<Vec<u8>> {
    let mut lacing = vec![255u8; packet.len() / 255];
    lacing.push((packet.len() % 255) as u8);
    let chunks: Vec<&[u8]> = lacing.chunks(255).collect();
    let mut pages = Vec::with_capacity(chunks.len());
    let mut off = 0;
    for (i, segs) in chunks.iter().enumerate() {
        let len: usize = segs.iter().map(|n| *n as usize).sum();
        let last = i + 1 == chunks.len();
        let mut p = Vec::with_capacity(27 + segs.len() + len);
        p.extend_from_slice(b"OggS");
        p.push(0);
        p.push(if i > 0 { 0x01 } else { 0 });
        p.extend_from_slice(&(if last { granule } else { u64::MAX }).to_le_bytes());
        p.extend_from_slice(&serial.to_le_bytes());
        p.extend_from_slice(&first.wrapping_add(i as u32).to_le_bytes());
        p.extend_from_slice(&[0; 4]);
        p.push(segs.len() as u8);
        p.extend_from_slice(segs);
        p.extend_from_slice(&packet[off..off + len]);
        off += len;
        pages.push(sealed(p));
    }
    pages
}

fn le32(b: &[u8], at: usize) -> Option<usize> {
    b.get(at..at + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as usize)
}

/// The `OpusTags` packet with every `LYRICS=` comment replaced by one holding `lyrics`; None when it doesn't read.
fn tags_with_lyrics(tags: &[u8], lyrics: &str) -> Option<Vec<u8>> {
    if !tags.starts_with(b"OpusTags") {
        return None;
    }
    let vendor_len = le32(tags, 8)?;
    let vendor_end = 12usize.checked_add(vendor_len).filter(|e| *e + 4 <= tags.len())?;
    let count = le32(tags, vendor_end)?;
    let mut pos = vendor_end + 4;
    let mut kept: Vec<&[u8]> = Vec::new();
    for _ in 0..count {
        let len = le32(tags, pos)?;
        let end = (pos + 4).checked_add(len).filter(|e| *e <= tags.len())?;
        let c = &tags[pos + 4..end];
        let key = c.split(|b| *b == b'=').next().unwrap_or(&[]);
        if !key.eq_ignore_ascii_case(b"LYRICS") {
            kept.push(c);
        }
        pos = end;
    }
    let new = format!("LYRICS={lyrics}");
    let mut out = Vec::with_capacity(tags.len() + new.len() + 4);
    out.extend_from_slice(&tags[..vendor_end]);
    out.extend_from_slice(&((kept.len() + 1) as u32).to_le_bytes());
    for c in kept {
        out.extend_from_slice(&(c.len() as u32).to_le_bytes());
        out.extend_from_slice(c);
    }
    out.extend_from_slice(&(new.len() as u32).to_le_bytes());
    out.extend_from_slice(new.as_bytes());
    // Whatever follows the comments (RFC 7845 allows binary data there) stays.
    out.extend_from_slice(&tags[pos..]);
    Some(out)
}

/// The Ogg Opus file at `r` with its `OpusTags` rebuilt to hold `lyrics` (see the module notes), written to `w`.
fn opus_with_lyrics<R: Read, W: Write>(r: &mut R, w: &mut W, lyrics: &str) -> Result<(), LyricsTagError> {
    let head = read_page(r)?.ok_or(LyricsTagError::Unsupported)?;
    // The OpusHead page: first of its stream, one whole packet.
    let one_packet = head.lacing.last().is_some_and(|n| *n < 255) && head.lacing[..head.lacing.len() - 1].iter().all(|n| *n == 255);
    if head.head[5] & 0x02 == 0 || !head.body.starts_with(b"OpusHead") || !one_packet {
        return Err(LyricsTagError::Unsupported);
    }
    let serial = head.serial();
    let mut tags = Vec::new();
    let mut old_pages: u32 = 0;
    let granule;
    loop {
        let p = read_page(r)?.ok_or(LyricsTagError::Unsupported)?;
        let continued = p.head[5] & 0x01 != 0;
        if p.serial() != serial || continued != (old_pages > 0) || p.lacing.is_empty() {
            return Err(LyricsTagError::Unsupported);
        }
        // Every segment but the page's last must be full, or another packet would start on this page.
        if p.lacing[..p.lacing.len() - 1].iter().any(|n| *n < 255) {
            return Err(LyricsTagError::Unsupported);
        }
        old_pages += 1;
        tags.extend_from_slice(&p.body);
        if tags.len() > MAX_TAG_BYTES {
            return Err(LyricsTagError::Unsupported);
        }
        if *p.lacing.last().unwrap_or(&255) < 255 {
            granule = u64::from_le_bytes(p.head[6..14].try_into().unwrap_or([0; 8]));
            break;
        }
    }
    let packet = tags_with_lyrics(&tags, lyrics).ok_or(LyricsTagError::Unsupported)?;
    let pages = packet_pages(&packet, serial, head.sequence().wrapping_add(1), granule);
    w.write_all(&head.bytes()).map_err(|e| io_error(&e))?;
    for p in &pages {
        w.write_all(p).map_err(|e| io_error(&e))?;
    }
    let shift = (pages.len() as u32).wrapping_sub(old_pages);
    if shift == 0 {
        return copy_rest(r, w);
    }
    while let Some(p) = read_page(r)? {
        if p.serial() != serial {
            return Err(LyricsTagError::Unsupported);
        }
        let mut bytes = p.bytes();
        bytes[18..22].copy_from_slice(&p.sequence().wrapping_add(shift).to_le_bytes());
        w.write_all(&sealed(bytes)).map_err(|e| io_error(&e))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ogg_opus::{OggOpusWriter, SongTags};

    fn frame(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut f = id.to_vec();
        f.extend_from_slice(&(body.len() as u32).to_be_bytes());
        f.extend_from_slice(&[0, 0]);
        f.extend_from_slice(body);
        f
    }

    fn id3(frames: &[Vec<u8>], padding: usize) -> Vec<u8> {
        let mut body: Vec<u8> = frames.concat();
        body.resize(body.len() + padding, 0);
        let mut t = b"ID3\x03\x00\x00".to_vec();
        t.extend_from_slice(&synchsafe(body.len() as u32));
        t.extend_from_slice(&body);
        t
    }

    /// The frames of a tag at the start of `file`, and where the sound starts.
    type Frames = Vec<([u8; 4], Vec<u8>)>;

    fn frames_of(file: &[u8]) -> (Frames, usize) {
        assert_eq!(&file[..6], b"ID3\x03\x00\x00");
        let size = file[6..10].iter().fold(0usize, |n, b| n << 7 | *b as usize);
        let tag = &file[10..10 + size];
        let mut out = Vec::new();
        let mut pos = 0;
        while pos + 10 <= tag.len() && tag[pos] != 0 {
            let len = u32::from_be_bytes(tag[pos + 4..pos + 8].try_into().unwrap()) as usize;
            out.push((tag[pos..pos + 4].try_into().unwrap(), tag[pos + 10..pos + 10 + len].to_vec()));
            pos += 10 + len;
        }
        (out, 10 + size)
    }

    fn mp3(input: &[u8], lyrics: &str) -> Result<Vec<u8>, LyricsTagError> {
        let mut out = Vec::new();
        mp3_with_lyrics(&mut &input[..], &mut out, lyrics).map(|()| out)
    }

    #[test]
    fn mp3_lyrics_replace_the_old_uslt_and_keep_every_other_frame_and_the_sound() {
        let sound: Vec<u8> = [0xFF, 0xFB, 0x90, 0x64].iter().copied().chain((0..5000u32).map(|i| i as u8)).collect();
        let input = [id3(&[frame(b"TIT2", b"\x00Song\x00"), frame(b"USLT", b"old"), frame(b"APIC", &[7; 300])], 64), sound.clone()].concat();
        let out = mp3(&input, "Line one\n二行目").unwrap();
        let (frames, at) = frames_of(&out);
        let ids: Vec<&[u8]> = frames.iter().map(|f| &f.0[..]).collect();
        assert_eq!(ids, [&b"TIT2"[..], b"APIC", b"USLT"]);
        assert_eq!(frames[1].1, vec![7; 300]);
        assert_eq!(frames[2].1, uslt_body("Line one\n二行目"));
        assert_eq!(&out[at..], &sound[..]);
        // Doing it twice leaves one USLT, the newest.
        let again = mp3(&out, "New").unwrap();
        let (frames, at) = frames_of(&again);
        assert_eq!(frames.iter().filter(|f| &f.0 == b"USLT").count(), 1);
        assert_eq!(frames.last().unwrap().1, uslt_body("New"));
        assert_eq!(&again[at..], &sound[..]);
    }

    #[test]
    fn an_mp3_with_no_tag_gets_one_with_only_the_lyrics() {
        let sound: Vec<u8> = [0xFF, 0xFB, 0x90, 0x64].iter().copied().chain(std::iter::repeat_n(3, 100)).collect();
        let out = mp3(&sound, "Words").unwrap();
        let (frames, at) = frames_of(&out);
        assert_eq!(frames.len(), 1);
        assert_eq!(&frames[0].0, b"USLT");
        assert_eq!(&out[at..], &sound[..]);
    }

    #[test]
    fn a_tag_maglev_never_writes_is_refused() {
        let mut v24 = id3(&[frame(b"TIT2", b"\x00S\x00")], 0);
        v24[3] = 4;
        assert_eq!(mp3(&v24, "x"), Err(LyricsTagError::Unsupported));
        let mut flagged = id3(&[frame(b"TIT2", b"\x00S\x00")], 0);
        flagged[5] = 0x80;
        assert_eq!(mp3(&flagged, "x"), Err(LyricsTagError::Unsupported));
        let mut broken = id3(&[frame(b"TIT2", b"\x00S\x00")], 0);
        broken[17] = 0x7f;
        assert_eq!(mp3(&broken, "x"), Err(LyricsTagError::Unsupported));
    }

    fn opus_head() -> Vec<u8> {
        let mut h = b"OpusHead".to_vec();
        h.extend_from_slice(&[1, 2, 0x38, 0x01, 0x80, 0xBB, 0, 0, 0, 0, 0]);
        h
    }

    /// An Ogg Opus file as `ogg_opus.rs` writes it, with a cover of `cover` bytes and some 20 ms packets.
    fn opus_file(cover: usize, lyrics: &str) -> (Vec<u8>, Vec<Vec<u8>>) {
        let mut jpeg = vec![0xFF, 0xD8, 0xFF];
        jpeg.resize(cover, 9);
        let pic: &[u8] = if cover == 0 { &[] } else { &jpeg };
        let mut w = OggOpusWriter::new(Vec::new(), 0x5eed, &opus_head(), &SongTags { title: "Song", artist: "Band", lyrics, ..Default::default() }, pic, "image/jpeg").unwrap();
        // TOC config 31 (CELT 20 ms), one frame.
        let packets: Vec<Vec<u8>> = (0..300).map(|i| [&[0xF8u8][..], &vec![i as u8; 40 + i % 200]].concat()).collect();
        for p in &packets {
            w.write_packet(p).unwrap();
        }
        (w.finish().unwrap(), packets)
    }

    struct Parsed {
        packets: Vec<Vec<u8>>,
        granules: Vec<u64>,
        pages: usize,
    }

    /// Checks every page (magic, CRC, one serial, sequence from 0 with no gap, end of stream on the last) and joins the
    /// packets.
    fn parse(file: &[u8]) -> Parsed {
        let mut r = file;
        let mut packets = Vec::new();
        let mut granules = Vec::new();
        let mut cur = Vec::new();
        let mut seq = 0;
        let mut serial = None;
        let mut last_flags = 0;
        while let Some(p) = read_page(&mut r).unwrap() {
            let bytes = p.bytes();
            assert_eq!(sealed(bytes.clone()), bytes, "CRC of page {seq}");
            assert_eq!(p.sequence(), seq);
            assert_eq!(*serial.get_or_insert(p.serial()), p.serial());
            let mut off = 0;
            for n in &p.lacing {
                cur.extend_from_slice(&p.body[off..off + *n as usize]);
                off += *n as usize;
                if *n < 255 {
                    packets.push(std::mem::take(&mut cur));
                }
            }
            granules.push(u64::from_le_bytes(p.head[6..14].try_into().unwrap()));
            last_flags = p.head[5];
            seq += 1;
        }
        assert!(cur.is_empty());
        assert_ne!(last_flags & 0x04, 0, "end of stream on the last page");
        Parsed { packets, granules, pages: seq as usize }
    }

    /// Where the first page after the tags starts.
    fn sound_start(file: &[u8]) -> usize {
        let mut r = file;
        let mut ended = 0;
        while ended < 2 {
            ended += read_page(&mut r).unwrap().unwrap().lacing.iter().filter(|n| **n < 255).count();
        }
        file.len() - r.len()
    }

    fn comments(tags: &[u8]) -> Vec<String> {
        let vendor = le32(tags, 8).unwrap();
        let count = le32(tags, 12 + vendor).unwrap();
        let mut pos = 16 + vendor;
        (0..count)
            .map(|_| {
                let len = le32(tags, pos).unwrap();
                let c = String::from_utf8(tags[pos + 4..pos + 4 + len].to_vec()).unwrap();
                pos += 4 + len;
                c
            })
            .collect()
    }

    fn opus(input: &[u8], lyrics: &str) -> Result<Vec<u8>, LyricsTagError> {
        let mut out = Vec::new();
        opus_with_lyrics(&mut &input[..], &mut out, lyrics).map(|()| out)
    }

    #[test]
    fn opus_lyrics_are_added_and_the_sound_pages_are_kept() {
        let (input, packets) = opus_file(5000, "");
        let before = parse(&input);
        let out = opus(&input, "One\nTwo").unwrap();
        let after = parse(&out);
        assert_eq!(after.pages, before.pages, "the tags still fit their page");
        assert_eq!(after.packets[0], opus_head());
        let c = comments(&after.packets[1]);
        assert_eq!(c[..2], ["TITLE=Song".to_string(), "ARTIST=Band".to_string()]);
        assert!(c[2].starts_with("METADATA_BLOCK_PICTURE="));
        assert_eq!(c[3], "LYRICS=One\nTwo");
        assert_eq!(&after.packets[2..], &packets[..]);
        assert_eq!(after.granules, before.granules);
        // Same page count: the sound pages are the same bytes.
        let sound = input.len() - sound_start(&input);
        assert_eq!(out[out.len() - sound..], input[input.len() - sound..]);
    }

    #[test]
    fn opus_lyrics_that_need_another_page_move_the_sequence_numbers() {
        let (input, packets) = opus_file(120 * 1024, "old words");
        let before = parse(&input);
        let long = "la ".repeat(20_000);
        let out = opus(&input, long.trim()).unwrap();
        let after = parse(&out);
        assert_eq!(after.pages, before.pages + 1);
        let c = comments(&after.packets[1]);
        assert_eq!(c.iter().filter(|c| c.to_ascii_uppercase().starts_with("LYRICS=")).count(), 1);
        assert_eq!(c.last().unwrap(), &format!("LYRICS={}", long.trim()));
        assert_eq!(&after.packets[2..], &packets[..]);
        // The sound pages keep their granules, one page later.
        assert!(after.granules.ends_with(&before.granules[before.granules.len() - 8..]));
        // And back: shorter lyrics take the page away again.
        let back = parse(&opus(&out, "short").unwrap());
        assert_eq!(back.pages, before.pages);
        assert_eq!(&back.packets[2..], &packets[..]);
    }

    #[test]
    fn something_else_is_refused() {
        assert_eq!(opus(b"OggS not really", "x"), Err(LyricsTagError::Unsupported));
        let (input, _) = opus_file(0, "");
        let mut no_head = input.clone();
        no_head[28..36].copy_from_slice(b"NotOpus!");
        assert_eq!(opus(&no_head, "x"), Err(LyricsTagError::Unsupported));
    }

    #[test]
    fn add_lyrics_file_writes_a_new_file_never_over_one_and_refuses_empty_lyrics() {
        let dir = std::env::temp_dir().join(format!("maglev-lyrics-tags-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("song.opus");
        let dst = dir.join("song.opus.tmp");
        let _ = std::fs::remove_file(&dst);
        std::fs::write(&src, opus_file(0, "").0).unwrap();
        assert_eq!(add_lyrics_file(&src, &dst, "  "), Err(LyricsTagError::BadLyrics));
        add_lyrics_file(&src, &dst, "Words").unwrap();
        assert!(comments(&parse(&std::fs::read(&dst).unwrap()).packets[1]).contains(&"LYRICS=Words".to_string()));
        // dst exists now: never written over.
        assert_eq!(add_lyrics_file(&src, &dst, "Words"), Err(LyricsTagError::Io));
        let txt = dir.join("notes.txt");
        std::fs::write(&txt, b"hello there, not a song").unwrap();
        let _ = std::fs::remove_file(dir.join("notes.tmp"));
        assert_eq!(add_lyrics_file(&txt, &dir.join("notes.tmp"), "x"), Err(LyricsTagError::Unsupported));
        assert!(!dir.join("notes.tmp").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Where each page of `file` starts.
    fn page_starts(file: &[u8]) -> Vec<usize> {
        let mut r = file;
        let mut out = Vec::new();
        loop {
            let at = file.len() - r.len();
            if read_page(&mut r).unwrap().is_none() {
                return out;
            }
            out.push(at);
        }
    }

    /// Gives the page at `at` the stream serial `serial`, with a CRC that matches, so only the serial is wrong.
    fn set_serial(file: &mut [u8], at: usize, serial: u32) {
        let len = 27 + file[at + 26] as usize + file[at + 27..at + 27 + file[at + 26] as usize].iter().map(|n| *n as usize).sum::<usize>();
        file[at + 14..at + 18].copy_from_slice(&serial.to_le_bytes());
        let page = sealed(file[at..at + len].to_vec());
        file[at..at + len].copy_from_slice(&page);
    }

    #[test]
    fn opus_tags_a_multiple_of_255_long_end_with_an_empty_segment_even_on_a_page_of_its_own() {
        let (input, packets) = opus_file(0, "");
        let before = parse(&input);
        // The new packet is the old one plus a comment: its 4-byte length and "LYRICS=" and the words.
        for (target, extra_pages) in [(255 * 40, 0), (255 * 255, 1)] {
            let words = "a".repeat(target - before.packets[1].len() - 4 - "LYRICS=".len());
            let out = opus(&input, &words).unwrap();
            let after = parse(&out);
            assert_eq!(after.packets[1].len(), target);
            assert_eq!(after.pages, before.pages + extra_pages);
            assert_eq!(&after.packets[2..], &packets[..]);
            if extra_pages == 1 {
                // 255 full segments fill the first page; the packet's closing 0 goes alone on the next one.
                let mut r = &out[..];
                let pages: Vec<Page> = std::iter::from_fn(|| read_page(&mut r).unwrap()).take(3).collect();
                assert_eq!(pages[1].lacing, vec![255u8; 255]);
                assert_eq!(pages[2].lacing, vec![0u8]);
                assert_ne!(pages[2].head[5] & 0x01, 0, "continues the packet");
            }
            // And such a file reads back: new lyrics replace these.
            let back = parse(&opus(&out, "short").unwrap());
            assert_eq!(back.pages, before.pages);
            assert_eq!(&back.packets[2..], &packets[..]);
            assert_eq!(comments(&back.packets[1]).last().unwrap(), "LYRICS=short");
        }
    }

    #[test]
    fn a_page_of_another_stream_is_refused() {
        // In the tags.
        let (input, _) = opus_file(0, "");
        let starts = page_starts(&input);
        let mut other = input.clone();
        set_serial(&mut other, starts[1], 0x1234);
        assert_eq!(opus(&other, "x"), Err(LyricsTagError::Unsupported));
        // Among the sound pages, when the tags take another page and every sound page is written again.
        let (big, _) = opus_file(120 * 1024, "old words");
        let long = "la ".repeat(20_000);
        assert_eq!(parse(&opus(&big, long.trim()).unwrap()).pages, parse(&big).pages + 1);
        let starts = page_starts(&big);
        let mut other = big.clone();
        set_serial(&mut other, starts[starts.len() - 2], 0x1234);
        assert_eq!(opus(&other, long.trim()), Err(LyricsTagError::Unsupported));
    }

    #[test]
    fn an_id3_frame_longer_than_its_tag_is_refused() {
        let sound = [0xFF, 0xFB, 0x90, 0x64, 1, 2, 3];
        for len in [u32::MAX, u32::MAX - 9, u32::MAX - 10, 1 << 24] {
            let mut input = [id3(&[frame(b"TIT2", b"\x00Song\x00")], 32), sound.to_vec()].concat();
            // The first frame's size: after the 10-byte tag header and the 4-byte frame id.
            input[14..18].copy_from_slice(&len.to_be_bytes());
            assert_eq!(mp3(&input, "x"), Err(LyricsTagError::Unsupported), "frame size {len}");
        }
    }

    #[test]
    fn lyrics_up_to_the_limit_are_written_and_longer_ones_refused() {
        let dir = std::env::temp_dir().join(format!("maglev-lyrics-limit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("song.mp3");
        let sound: Vec<u8> = [0xFF, 0xFB, 0x90, 0x64].iter().copied().chain(std::iter::repeat_n(5, 100)).collect();
        std::fs::write(&src, &sound).unwrap();
        // The limit counts bytes: two-byte characters reach it at half as many.
        for (i, (ok, over)) in [("a".repeat(MAX_LYRICS_BYTES), "a".repeat(MAX_LYRICS_BYTES + 1)), ("é".repeat(MAX_LYRICS_BYTES / 2), "é".repeat(MAX_LYRICS_BYTES / 2) + "a")]
            .iter()
            .enumerate()
        {
            let dst = dir.join(format!("ok-{i}.mp3"));
            let _ = std::fs::remove_file(&dst);
            add_lyrics_file(&src, &dst, ok).unwrap();
            let out = std::fs::read(&dst).unwrap();
            let (frames, _) = frames_of(&out);
            assert_eq!(frames.last().unwrap().1, uslt_body(ok));
            let refused = dir.join(format!("over-{i}.mp3"));
            let _ = std::fs::remove_file(&refused);
            assert_eq!(add_lyrics_file(&src, &refused, over), Err(LyricsTagError::BadLyrics));
            assert!(!refused.exists());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
