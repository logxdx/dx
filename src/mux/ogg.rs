//! Writing an Ogg stream (RFC 3533): the container of `.opus` (RFC 7845) and `.ogg` Vorbis files. Packets are laced
//! into pages of about 4 KiB; each page's granule position is that of the last packet that ends on it.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

type Res<T> = Result<T, String>;

const PAGE_DATA: usize = 4096;

fn crc_table() -> &'static [u32; 256] {
    static T: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    T.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, e) in t.iter_mut().enumerate() {
            let mut r = (i as u32) << 24;
            for _ in 0..8 {
                r = if r & 0x8000_0000 != 0 { (r << 1) ^ 0x04C1_1DB7 } else { r << 1 };
            }
            *e = r;
        }
        t
    })
}

/// Ogg's CRC-32 (polynomial 0x04C11DB7, no reflection, initial 0).
pub fn crc32(data: &[u8]) -> u32 {
    let t = crc_table();
    data.iter().fold(0u32, |c, b| (c << 8) ^ t[((c >> 24) as u8 ^ b) as usize])
}

pub struct OggWriter {
    w: BufWriter<File>,
    serial: u32,
    seq: u32,
    /// Lacing values and data of the page being built.
    lacing: Vec<u8>,
    data: Vec<u8>,
    /// Granule of the last packet that ended on this page (-1: none did).
    granule: i64,
    /// The page continues a packet begun on the previous one.
    continued: bool,
    first: bool,
    /// The last page made, written when the next one is (so the end-of-stream flag can still go on it).
    held: Option<Vec<u8>>,
}

impl OggWriter {
    pub fn create(path: &Path, serial: u32) -> Res<OggWriter> {
        let f = File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(OggWriter { w: BufWriter::with_capacity(1 << 16, f), serial, seq: 0, lacing: Vec::new(), data: Vec::new(), granule: -1, continued: false, first: true, held: None })
    }

    fn page(&mut self, eos: bool) -> Res<()> {
        let mut flags = 0u8;
        if self.continued {
            flags |= 1;
        }
        if self.first {
            flags |= 2;
        }
        if eos {
            flags |= 4;
        }
        let mut p = Vec::with_capacity(27 + self.lacing.len() + self.data.len());
        p.extend_from_slice(b"OggS");
        p.push(0);
        p.push(flags);
        p.extend_from_slice(&self.granule.to_le_bytes());
        p.extend_from_slice(&self.serial.to_le_bytes());
        p.extend_from_slice(&self.seq.to_le_bytes());
        p.extend_from_slice(&[0, 0, 0, 0]);
        p.push(self.lacing.len() as u8);
        p.extend_from_slice(&self.lacing);
        p.extend_from_slice(&self.data);
        let crc = crc32(&p);
        p[22..26].copy_from_slice(&crc.to_le_bytes());
        if let Some(prev) = self.held.replace(p) {
            self.w.write_all(&prev).map_err(|e| e.to_string())?;
        }
        self.seq += 1;
        self.first = false;
        self.lacing.clear();
        self.data.clear();
        self.granule = -1;
        Ok(())
    }

    /// Adds one packet whose last sample is at `granule`. `flush` ends the page after it (headers must end their
    /// pages; Opus wants OpusHead alone on the first).
    pub fn packet(&mut self, p: &[u8], granule: i64, flush: bool) -> Res<()> {
        let mut rest = p;
        loop {
            if self.lacing.len() == 255 {
                // The page is full in the middle of the packet: the next one continues it.
                self.page(false)?;
                self.continued = true;
            }
            let n = rest.len().min(255);
            self.lacing.push(n as u8);
            self.data.extend_from_slice(&rest[..n]);
            rest = &rest[n..];
            if n < 255 {
                break;
            }
            if rest.is_empty() {
                // A packet of a multiple of 255 bytes ends with a zero lacing value.
                if self.lacing.len() == 255 {
                    self.page(false)?;
                    self.continued = true;
                }
                self.lacing.push(0);
                break;
            }
        }
        self.continued = false;
        self.granule = granule;
        if flush || self.data.len() >= PAGE_DATA {
            self.page(false)?;
        }
        Ok(())
    }

    /// Ends the stream: the last page carries the end-of-stream flag. When the last packet filled its page, that page
    /// gets the flag; an empty page after it would hide the final granule (players trim the end only on the page
    /// marked last).
    pub fn finish(mut self) -> Res<()> {
        if self.lacing.is_empty() && self.held.is_some() {
            let mut p = self.held.take().unwrap();
            p[5] |= 4;
            p[22..26].copy_from_slice(&[0; 4]);
            let crc = crc32(&p);
            p[22..26].copy_from_slice(&crc.to_le_bytes());
            self.w.write_all(&p).map_err(|e| e.to_string())?;
        } else {
            self.page(true)?;
            if let Some(p) = self.held.take() {
                self.w.write_all(&p).map_err(|e| e.to_string())?;
            }
        }
        self.w.flush().map_err(|e| e.to_string())
    }
}

/// The three Vorbis headers from Matroska's Xiph-laced CodecPrivate.
pub fn xiph_unlace(d: &[u8]) -> Option<Vec<&[u8]>> {
    let count = *d.first()? as usize + 1;
    let mut i = 1;
    let mut sizes = Vec::new();
    for _ in 0..count - 1 {
        let mut s = 0usize;
        loop {
            let b = *d.get(i)?;
            i += 1;
            s += b as usize;
            if b != 255 {
                break;
            }
        }
        sizes.push(s);
    }
    let mut out = Vec::new();
    for s in sizes {
        out.push(d.get(i..i + s)?);
        i += s;
    }
    out.push(d.get(i..)?);
    Some(out)
}

/// An OpusTags / Vorbis comment body: vendor and `KEY=value` comments (without the codec's magic prefix).
pub fn comment_body(vendor: &str, comments: &[(String, String)]) -> Vec<u8> {
    let mut v = (vendor.len() as u32).to_le_bytes().to_vec();
    v.extend_from_slice(vendor.as_bytes());
    v.extend_from_slice(&(comments.len() as u32).to_le_bytes());
    for (k, val) in comments {
        let c = format!("{}={val}", k.to_ascii_uppercase());
        v.extend_from_slice(&(c.len() as u32).to_le_bytes());
        v.extend_from_slice(c.as_bytes());
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_matches_libogg() {
        // The CRC of "OggS" with libogg's table.
        assert_eq!(crc32(b"OggS"), 0x5FB0_A94F);
        assert_eq!(xiph_unlace(&[2, 3, 1, b'a', b'b', b'c', b'd', b'e', b'f']).unwrap(), vec![&b"abc"[..], &b"d"[..], &b"ef"[..]]);
    }
}
