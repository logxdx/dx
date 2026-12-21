//! File names for URL downloads: a small RFC 6266 `Content-Disposition` reader, the URL path fallback and a
//! sanitiser that makes any name safe to create inside the download folder.
//!
//! Precedence: `filename*` > `filename` > last URL path segment > `download`.

/// Longest file name we create, in bytes. Android file systems allow 255; `.part` and the sidecar suffix are added on top.
pub const MAX_NAME_BYTES: usize = 200;
pub const FALLBACK_NAME: &str = "download";

/// Names Windows reserves. Android does not care, but the file is often copied to a PC.
const RESERVED: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8", "com9", "lpt1",
    "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// Percent-decodes bytes. A bad escape is kept as is.
pub fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() && hex(b[i + 1]).is_some() && hex(b[i + 2]).is_some() {
            out.push(hex(b[i + 1]).unwrap_or(0) * 16 + hex(b[i + 2]).unwrap_or(0));
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    out
}

fn hex(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

/// Decodes an RFC 5987 value such as `UTF-8''na%C3%AFve.txt`. Only UTF-8 and ISO-8859-1 are understood.
fn decode_ext_value(v: &str) -> Option<String> {
    let mut parts = v.splitn(3, '\'');
    let charset = parts.next()?.trim().to_ascii_lowercase();
    let _lang = parts.next()?;
    let encoded = parts.next()?;
    let bytes = percent_decode(encoded);
    match charset.as_str() {
        "utf-8" | "utf8" => String::from_utf8(bytes).ok(),
        "iso-8859-1" | "latin1" => Some(bytes.iter().map(|&b| b as char).collect()),
        _ => None,
    }
}

/// Splits a header into `(name, value)` parameters. Handles quoted strings with `\` escapes and `;` inside quotes.
fn params(header: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let chars: Vec<char> = header.chars().collect();
    let mut i = 0;
    // Skip the disposition type.
    while i < chars.len() && chars[i] != ';' {
        i += 1;
    }
    while i < chars.len() {
        // At ';'.
        i += 1;
        while i < chars.len() && (chars[i] == ' ' || chars[i] == '\t') {
            i += 1;
        }
        let mut name = String::new();
        while i < chars.len() && chars[i] != '=' && chars[i] != ';' {
            name.push(chars[i]);
            i += 1;
        }
        let name = name.trim().to_ascii_lowercase();
        if i >= chars.len() || chars[i] == ';' {
            continue;
        }
        i += 1; // '='
        while i < chars.len() && (chars[i] == ' ' || chars[i] == '\t') {
            i += 1;
        }
        let mut value = String::new();
        if i < chars.len() && chars[i] == '"' {
            i += 1;
            while i < chars.len() && chars[i] != '"' {
                if chars[i] == '\\' && i + 1 < chars.len() {
                    i += 1;
                }
                value.push(chars[i]);
                i += 1;
            }
            i += 1; // closing quote
            while i < chars.len() && chars[i] != ';' {
                i += 1;
            }
        } else {
            while i < chars.len() && chars[i] != ';' {
                value.push(chars[i]);
                i += 1;
            }
        }
        out.push((name, value.trim().to_string()));
    }
    out
}

/// A plain `filename` value with its `%XX` escapes decoded once. A value with no valid escape (`100% done.mp4`) or one
/// that does not decode to UTF-8 is returned as it is. `+` is never a space here.
fn decode_plain_value(v: &str) -> String {
    if !v.contains('%') {
        return v.to_string();
    }
    let bytes = percent_decode(v);
    if bytes == v.as_bytes() {
        return v.to_string();
    }
    String::from_utf8(bytes).unwrap_or_else(|_| v.to_string())
}

/// The raw file name from a `Content-Disposition` value (`filename*` wins over `filename`). Not sanitised.
pub fn parse_filename(header: &str) -> Option<String> {
    let ps = params(header);
    if let Some((_, v)) = ps.iter().find(|(k, _)| k == "filename*") {
        if let Some(n) = decode_ext_value(v) {
            if !n.trim().is_empty() {
                return Some(n);
            }
        }
    }
    if let Some((_, v)) = ps.iter().find(|(k, _)| k == "filename") {
        if !v.trim().is_empty() {
            // Some servers percent-encode inside the quotes, even the slash of a folder name. Decode once, and only a
            // value that holds a real escape and decodes to UTF-8; `sanitize_filename` still keeps the last part only.
            return Some(decode_plain_value(v));
        }
    }
    None
}

/// The last path segment of a URL, percent-decoded. Query and fragment are ignored.
pub fn filename_from_url(url: &str) -> Option<String> {
    let after_scheme = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let path_start = after_scheme.find('/')?;
    let path = &after_scheme[path_start..];
    let path = path.split(['?', '#']).next().unwrap_or("");
    let seg = path.rsplit('/').find(|s| !s.is_empty())?;
    let decoded = String::from_utf8(percent_decode(seg)).ok()?;
    if decoded.trim().is_empty() {
        None
    } else {
        Some(decoded)
    }
}

/// Makes `raw` a safe single file name: no path parts, no control or reserved characters, no leading dots,
/// at most [`MAX_NAME_BYTES`] bytes with the extension kept. Never returns an empty string.
pub fn sanitize_filename(raw: &str) -> String {
    // Only the last path component counts, for both separators.
    let last = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let mut s: String = last
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0') {
                '_'
            } else if is_invisible(c) {
                '\u{0}'
            } else {
                c
            }
        })
        .filter(|&c| c != '\u{0}')
        .collect();
    s = s.trim_matches(|c: char| c == ' ' || c == '.').to_string();
    if s.is_empty() {
        return FALLBACK_NAME.to_string();
    }
    let stem_lower = s.split('.').next().unwrap_or("").to_ascii_lowercase();
    if RESERVED.contains(&stem_lower.as_str()) {
        s.insert(0, '_');
    }
    truncate_keeping_extension(&s, MAX_NAME_BYTES)
}

/// Zero-width and bidi control characters hide the real extension of a file.
fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}'
    )
}

fn truncate_keeping_extension(name: &str, max: usize) -> String {
    if name.len() <= max {
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 && name.len() - i <= 16 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    let room = max.saturating_sub(ext.len());
    let mut cut = room.min(stem.len());
    while cut > 0 && !stem.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}{}", &stem[..cut], ext)
}

/// Picks the name for a download. `final_url` is the URL after redirects.
pub fn choose_name(content_disposition: Option<&str>, final_url: &str) -> String {
    if let Some(n) = content_disposition.and_then(parse_filename) {
        let s = sanitize_filename(&n);
        if s != FALLBACK_NAME || n.trim().eq_ignore_ascii_case(FALLBACK_NAME) {
            return s;
        }
    }
    if let Some(n) = filename_from_url(final_url) {
        return sanitize_filename(&n);
    }
    FALLBACK_NAME.to_string()
}

/// True when `name` already ends in a short letters-and-digits extension (`a.mp4`, `Live at 3.30pm`). A leading dot
/// alone (`.hidden`) is not an extension.
pub fn has_extension(name: &str) -> bool {
    match name.rsplit_once('.') {
        Some((stem, e)) => !stem.is_empty() && (1..=5).contains(&e.len()) && e.chars().all(|c| c.is_ascii_alphanumeric()),
        None => false,
    }
}

/// The extension for a `Content-Type`. The generic types (`application/octet-stream`, `text/plain`) say nothing.
pub fn extension_for_content_type(content_type: &str) -> Option<&'static str> {
    let ct = content_type.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    Some(match ct.as_str() {
        "video/mp4" | "video/x-m4v" => "mp4",
        "video/mp2t" | "video/mpeg2" => "ts",
        "video/webm" | "audio/webm" => "webm",
        "video/x-matroska" => "mkv",
        "video/quicktime" => "mov",
        "video/x-flv" => "flv",
        "video/3gpp" => "3gp",
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/mp4" | "audio/x-m4a" | "audio/m4a" => "m4a",
        "audio/aac" | "audio/aacp" => "aac",
        "audio/ogg" | "application/ogg" => "ogg",
        "audio/opus" => "opus",
        "audio/flac" | "audio/x-flac" => "flac",
        "audio/wav" | "audio/x-wav" | "audio/wave" => "wav",
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "image/avif" => "avif",
        "application/pdf" => "pdf",
        "application/zip" => "zip",
        "application/vnd.android.package-archive" => "apk",
        _ => return None,
    })
}

/// `name` with the extension of its `Content-Type` added when it has none. A name that has an extension is never changed.
pub fn with_type_extension(name: &str, content_type: Option<&str>) -> String {
    if has_extension(name) {
        return name.to_string();
    }
    match content_type.and_then(extension_for_content_type) {
        Some(ext) => format!("{name}.{ext}"),
        None => name.to_string(),
    }
}

/// The extension of a file, read from its first bytes (a few hundred are enough). `None` when the start is not a type
/// we know, so the name stays as it is.
pub fn sniff_extension(b: &[u8]) -> Option<&'static str> {
    let starts = |p: &[u8]| b.starts_with(p);
    let within = |n: usize, p: &[u8]| b[..n.min(b.len())].windows(p.len()).any(|w| w == p);
    if b.len() >= 12 && &b[4..8] == b"ftyp" {
        // Still images use the same box: AVIF and HEIC photos must not be named as video.
        let image = |brand: &[u8]| -> Option<&'static str> {
            match brand {
                b"avif" | b"avis" => Some("avif"),
                b"heic" | b"heix" | b"heim" | b"heis" | b"hevc" | b"hevx" => Some("heic"),
                _ => None,
            }
        };
        // A generic image brand names the real one among the compatible brands that follow.
        let box_end = (u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize).clamp(16, b.len().max(16));
        let compatible = || b.get(16..box_end.min(b.len())).into_iter().flat_map(|c| c.chunks_exact(4)).find_map(image);
        return match &b[8..12] {
            b"qt  " => Some("mov"),
            b"M4A " | b"M4B " | b"M4P " => Some("m4a"),
            x if x.starts_with(b"3gp") => Some("3gp"),
            b"mif1" | b"msf1" => Some(compatible().unwrap_or("heif")),
            // A camera raw file, not a video.
            b"crx " => None,
            x => image(x).or(Some("mp4")),
        };
    }
    // MPEG-TS: a sync byte every 188 bytes.
    if b.len() > 188 && b[0] == 0x47 && b[188] == 0x47 && (b.len() <= 376 || b[376] == 0x47) {
        return Some("ts");
    }
    if starts(b"ID3") {
        return Some("mp3");
    }
    if b.len() >= 2 && b[0] == 0xFF && (b[1] & 0xE0) == 0xE0 {
        if b[1] == 0xF1 || b[1] == 0xF9 {
            return Some("aac");
        }
        // Layer bits 00 are not MP3; version bits 01 are reserved.
        if (b[1] >> 1) & 3 != 0 && (b[1] >> 3) & 3 != 1 {
            return Some("mp3");
        }
    }
    if starts(&[0x1A, 0x45, 0xDF, 0xA3]) {
        return Some(if within(64, b"webm") { "webm" } else { "mkv" });
    }
    if starts(b"OggS") {
        return Some(if within(64, b"OpusHead") { "opus" } else { "ogg" });
    }
    if starts(b"fLaC") {
        return Some("flac");
    }
    if b.len() >= 12 && starts(b"RIFF") {
        match &b[8..12] {
            b"WAVE" => return Some("wav"),
            b"WEBP" => return Some("webp"),
            _ => {}
        }
    }
    if starts(b"FLV\x01") {
        return Some("flv");
    }
    if starts(&[0xFF, 0xD8, 0xFF]) {
        return Some("jpg");
    }
    if starts(&[0x89, b'P', b'N', b'G']) {
        return Some("png");
    }
    if starts(b"GIF8") {
        return Some("gif");
    }
    if starts(b"%PDF") {
        return Some("pdf");
    }
    if starts(&[b'P', b'K', 3, 4]) {
        return Some("zip");
    }
    if starts(b"#EXTM3U") {
        return Some("m3u8");
    }
    None
}

/// `name`, then `name (1).ext`, `name (2).ext` ... until `taken` says the name is free.
pub fn unique_name(name: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(name) {
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    for n in 1..10_000u32 {
        let candidate = format!("{stem} ({n}){ext}");
        if !taken(&candidate) {
            return candidate;
        }
    }
    format!("{stem} ({}){ext}", std::process::id())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_quoted_filename() {
        assert_eq!(
            parse_filename(r#"attachment; filename="report 2024.pdf""#).as_deref(),
            Some("report 2024.pdf")
        );
    }

    #[test]
    fn token_filename_without_quotes() {
        assert_eq!(parse_filename("attachment; filename=movie.mkv").as_deref(), Some("movie.mkv"));
    }

    #[test]
    fn quoted_filename_with_escape_and_semicolon() {
        assert_eq!(
            parse_filename(r#"attachment; filename="a\"b;c.txt""#).as_deref(),
            Some(r#"a"b;c.txt"#)
        );
    }

    #[test]
    fn extended_filename_wins_over_plain() {
        let h = "attachment; filename=\"fallback.txt\"; filename*=UTF-8''na%C3%AFve%20caf%C3%A9.txt";
        assert_eq!(parse_filename(h).as_deref(), Some("naïve café.txt"));
        let h2 = "attachment; filename*=UTF-8''na%C3%AFve.txt; filename=\"fallback.txt\"";
        assert_eq!(parse_filename(h2).as_deref(), Some("naïve.txt"));
    }

    #[test]
    fn extended_filename_in_latin1() {
        assert_eq!(
            parse_filename("attachment; filename*=iso-8859-1'en'%E9t%E9.txt").as_deref(),
            Some("été.txt")
        );
    }

    #[test]
    fn bad_extended_value_falls_back_to_plain() {
        let h = "attachment; filename*=UTF-8''%FF%FE.txt; filename=\"ok.txt\"";
        assert_eq!(parse_filename(h).as_deref(), Some("ok.txt"));
    }

    #[test]
    fn no_filename_gives_none() {
        assert_eq!(parse_filename("inline"), None);
        assert_eq!(parse_filename("attachment; size=3"), None);
    }

    #[test]
    fn url_segment_is_decoded_and_stops_at_query() {
        assert_eq!(
            filename_from_url("https://example.com/files/My%20Song.mp3?token=abc#x").as_deref(),
            Some("My Song.mp3")
        );
        assert_eq!(filename_from_url("https://example.com/"), None);
        assert_eq!(filename_from_url("https://example.com"), None);
        assert_eq!(filename_from_url("https://example.com/dir/").as_deref(), Some("dir"));
    }

    #[test]
    fn sanitise_strips_paths_in_both_directions() {
        assert_eq!(sanitize_filename("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_filename("C:\\Windows\\evil.exe"), "evil.exe");
        assert_eq!(sanitize_filename("/"), FALLBACK_NAME);
    }

    #[test]
    fn sanitise_replaces_bad_characters_and_controls() {
        assert_eq!(sanitize_filename("a:b*c?d\"e<f>g|h.txt"), "a_b_c_d_e_f_g_h.txt");
        assert_eq!(sanitize_filename("a\u{0}b\nc.txt"), "a_b_c.txt");
    }

    #[test]
    fn sanitise_trims_dots_and_spaces() {
        assert_eq!(sanitize_filename("  ..hidden.txt. "), "hidden.txt");
        assert_eq!(sanitize_filename("..."), FALLBACK_NAME);
        assert_eq!(sanitize_filename(""), FALLBACK_NAME);
    }

    #[test]
    fn sanitise_drops_invisible_characters() {
        assert_eq!(sanitize_filename("photo\u{202E}gpj.exe"), "photogpj.exe");
        assert_eq!(sanitize_filename("a\u{200B}b.txt"), "ab.txt");
    }

    #[test]
    fn sanitise_prefixes_reserved_device_names() {
        assert_eq!(sanitize_filename("CON.txt"), "_CON.txt");
        assert_eq!(sanitize_filename("nul"), "_nul");
        assert_eq!(sanitize_filename("console.txt"), "console.txt");
    }

    #[test]
    fn sanitise_limits_length_and_keeps_the_extension() {
        let long = format!("{}.mkv", "é".repeat(300));
        let s = sanitize_filename(&long);
        assert!(s.len() <= MAX_NAME_BYTES, "{}", s.len());
        assert!(s.ends_with(".mkv"));
        assert!(s.starts_with('é'));
    }

    #[test]
    fn choose_prefers_disposition_over_url() {
        let n = choose_name(Some("attachment; filename=\"real.zip\""), "https://x.test/path/other.bin");
        assert_eq!(n, "real.zip");
    }

    #[test]
    fn choose_falls_back_to_url_then_default() {
        assert_eq!(choose_name(None, "https://x.test/path/other.bin?x=1"), "other.bin");
        assert_eq!(choose_name(Some("inline"), "https://x.test/"), FALLBACK_NAME);
    }

    #[test]
    fn choose_sanitises_a_hostile_disposition() {
        let n = choose_name(Some("attachment; filename=\"../../x/evil.sh\""), "https://x.test/a.bin");
        assert_eq!(n, "evil.sh");
    }

    #[test]
    fn unique_name_adds_a_counter_before_the_extension() {
        let taken = |n: &str| n == "a.txt" || n == "a (1).txt";
        assert_eq!(unique_name("a.txt", taken), "a (2).txt");
        assert_eq!(unique_name("b.txt", taken), "b.txt");
        assert_eq!(unique_name("noext", |n| n == "noext"), "noext (1)");
    }

    #[test]
    fn percent_decode_keeps_bad_escapes() {
        assert_eq!(percent_decode("a%2Fb"), b"a/b".to_vec());
        assert_eq!(percent_decode("100%"), b"100%".to_vec());
        assert_eq!(percent_decode("%zz"), b"%zz".to_vec());
        assert_eq!(percent_decode("%4"), b"%4".to_vec());
    }

    #[test]
    fn a_bare_name_takes_the_extension_of_its_content_type() {
        assert_eq!(with_type_extension("video", Some("video/mp4")), "video.mp4");
        assert_eq!(with_type_extension("stream", Some("video/MP2T; charset=x")), "stream.ts");
        assert_eq!(with_type_extension("видео", Some("audio/mpeg")), "видео.mp3");
        assert_eq!(with_type_extension("動画 name", Some("video/quicktime")), "動画 name.mov");
        assert_eq!(with_type_extension("a8f3k2", Some("image/jpeg")), "a8f3k2.jpg");
    }

    #[test]
    fn a_name_with_an_extension_or_a_generic_type_is_left_alone() {
        assert_eq!(with_type_extension("a.mp4", Some("video/webm")), "a.mp4");
        assert_eq!(with_type_extension("a.bin", Some("video/mp4")), "a.bin");
        assert_eq!(with_type_extension("video", Some("application/octet-stream")), "video");
        assert_eq!(with_type_extension("video", Some("text/plain")), "video");
        assert_eq!(with_type_extension("video", None), "video");
        assert!(!has_extension(".hidden"));
        assert!(!has_extension("noext"));
        assert!(has_extension("x.tar.gz"));
    }

    #[test]
    fn sniffing_knows_the_common_types() {
        let mut ftyp = vec![0, 0, 0, 0x18];
        ftyp.extend_from_slice(b"ftypisom");
        assert_eq!(sniff_extension(&ftyp), Some("mp4"));
        let mut m4a = vec![0, 0, 0, 0x18];
        m4a.extend_from_slice(b"ftypM4A ");
        assert_eq!(sniff_extension(&m4a), Some("m4a"));
        let mut mov = vec![0, 0, 0, 0x14];
        mov.extend_from_slice(b"ftypqt  ");
        assert_eq!(sniff_extension(&mov), Some("mov"));
        // Photos share the box with video: their brands keep them images.
        let brand = |major: &[u8; 4], compat: &[u8]| {
            let mut v = ((16 + compat.len()) as u32).to_be_bytes().to_vec();
            v.extend_from_slice(b"ftyp");
            v.extend_from_slice(major);
            v.extend_from_slice(&[0, 0, 0, 0]);
            v.extend_from_slice(compat);
            v
        };
        assert_eq!(sniff_extension(&brand(b"avif", b"avifmif1miaf")), Some("avif"));
        assert_eq!(sniff_extension(&brand(b"heic", b"mif1heic")), Some("heic"));
        assert_eq!(sniff_extension(&brand(b"mif1", b"mif1avifmiaf")), Some("avif"));
        assert_eq!(sniff_extension(&brand(b"mif1", b"mif1heic")), Some("heic"));
        assert_eq!(sniff_extension(&brand(b"mif1", b"mif1")), Some("heif"));
        assert_eq!(sniff_extension(&brand(b"crx ", b"crx isom")), None);
        assert_eq!(sniff_extension(&brand(b"mp42", b"isommp42")), Some("mp4"));
        let mut ts = vec![0u8; 400];
        for i in [0, 188, 376] {
            ts[i] = 0x47;
        }
        assert_eq!(sniff_extension(&ts), Some("ts"));
        let mut not_ts = vec![0u8; 400];
        not_ts[0] = 0x47;
        assert_eq!(sniff_extension(&not_ts), None);
        assert_eq!(sniff_extension(b"ID3\x04\0\0\0\0\0\0"), Some("mp3"));
        assert_eq!(sniff_extension(&[0xFF, 0xFB, 0x90, 0x00]), Some("mp3"));
        assert_eq!(sniff_extension(&[0xFF, 0xF1, 0x50, 0x80]), Some("aac"));
        assert_eq!(sniff_extension(&[0xFF, 0xF9, 0x50, 0x80]), Some("aac"));
        let mut webm = vec![0x1A, 0x45, 0xDF, 0xA3, 0x9F, 0x42, 0x82, 0x84];
        webm.extend_from_slice(b"webm");
        assert_eq!(sniff_extension(&webm), Some("webm"));
        let mut mkv = vec![0x1A, 0x45, 0xDF, 0xA3, 0x9F, 0x42, 0x82, 0x88];
        mkv.extend_from_slice(b"matroska");
        assert_eq!(sniff_extension(&mkv), Some("mkv"));
        assert_eq!(sniff_extension(b"OggS\0\x02"), Some("ogg"));
        let mut opus = b"OggS\0\x02".to_vec();
        opus.extend_from_slice(&[0; 20]);
        opus.extend_from_slice(b"OpusHead");
        assert_eq!(sniff_extension(&opus), Some("opus"));
        assert_eq!(sniff_extension(b"fLaC\0\0"), Some("flac"));
        assert_eq!(sniff_extension(b"RIFF\x24\0\0\0WAVEfmt "), Some("wav"));
        assert_eq!(sniff_extension(b"RIFF\x24\0\0\0WEBPVP8 "), Some("webp"));
        assert_eq!(sniff_extension(b"FLV\x01\x05"), Some("flv"));
        assert_eq!(sniff_extension(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("jpg"));
        assert_eq!(sniff_extension(&[0x89, b'P', b'N', b'G', 13, 10]), Some("png"));
        assert_eq!(sniff_extension(b"GIF89a"), Some("gif"));
        assert_eq!(sniff_extension(b"%PDF-1.7"), Some("pdf"));
        assert_eq!(sniff_extension(&[b'P', b'K', 3, 4, 0]), Some("zip"));
        assert_eq!(sniff_extension(b"#EXTM3U\n"), Some("m3u8"));
        assert_eq!(sniff_extension(b"hello world"), None);
        assert_eq!(sniff_extension(b""), None);
    }
}
