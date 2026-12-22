//! Packs yt-dlp's extractor code (`vendor/yt-dlp`, Python) into one gzipped blob that the binary carries
//! (`src/extract/ytdlp.rs` unpacks it once into the cache directory and runs it in the embedded RustPython).
//! Record format: u32 path length, path (UTF-8, `/`-separated), u32 data length, data; all little-endian.

use std::io::Write;
use std::path::{Path, PathBuf};

fn walk(dir: &Path, base: &Path, out: &mut Vec<(String, PathBuf)>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir).expect("vendor/yt-dlp is readable").flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let p = e.path();
        if p.is_dir() {
            if p.file_name().is_some_and(|n| n == "__pycache__") {
                continue;
            }
            walk(&p, base, out);
        } else if p.extension().is_some_and(|x| x == "py") {
            let rel = p.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/");
            out.push((rel, p));
        }
    }
}

fn main() {
    let base = PathBuf::from("vendor/yt-dlp");
    println!("cargo:rerun-if-changed=vendor/yt-dlp");
    println!("cargo:rerun-if-changed=build.rs");
    let mut files = Vec::new();
    walk(&base, &base, &mut files);
    let mut raw = Vec::new();
    // FNV-1a over every path and file: the pack's id, which names its cache directory.
    let mut h: u64 = 0xcbf29ce484222325;
    let mut fnv = |b: &[u8]| {
        for x in b {
            h ^= *x as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
    };
    for (rel, path) in &files {
        println!("cargo:rerun-if-changed={}", path.display());
        let data = std::fs::read(path).expect("read a vendored file");
        raw.extend_from_slice(&(rel.len() as u32).to_le_bytes());
        raw.extend_from_slice(rel.as_bytes());
        raw.extend_from_slice(&(data.len() as u32).to_le_bytes());
        raw.extend_from_slice(&data);
        fnv(rel.as_bytes());
        fnv(&data);
    }
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("ytdlp.pack.gz");
    let mut gz = flate2::write::GzEncoder::new(std::fs::File::create(&out).unwrap(), flate2::Compression::best());
    gz.write_all(&raw).unwrap();
    gz.finish().unwrap();
    println!("cargo:rustc-env=DX_YTDLP_PACK_ID={h:016x}");
    println!("cargo:rustc-env=DX_YTDLP_FILES={}", files.len());
}
