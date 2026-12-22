//! The files of a finished or removed download: final names, stream parts and deleting what is left.

use super::*;

// ---- files --------------------------------------------------------------------------------------------------------

/// Renames the part file to its final name (a free one if that is taken) and removes the sidecar.
pub(super) fn finish_files(rec: &mut DlRecord) -> Result<(), String> {
    let folder = PathBuf::from(&rec.folder);
    if rec.mux_needed {
        // Kotlin wrote `<name>` (joined stream parts or extracted audio track). Remove any staging parts and sidecar.
        let len = std::fs::metadata(final_path(&folder, &rec.name)).map_err(|e| e.to_string())?.len();
        remove_stream_parts(&folder, &rec.name);
        let _ = std::fs::remove_file(part_path(&folder, &rec.name));
        let _ = std::fs::remove_file(sidecar_path(&folder, &rec.name));
        rec.mux_needed = false;
        rec.mux_progress = None;
        rec.ts_fallback = None;
        rec.size = Some(len);
        rec.held = len;
        return Ok(());
    }
    let part = part_path(&folder, &rec.name);
    let old = rec.name.clone();
    // A stream that couldn't be rewrapped into an MP4 (`finish_mux` cleared `mux_needed`) keeps its bytes as they came:
    // an MPEG-TS file, so it takes the `.ts` name it would have had without the rewrap.
    let wanted = if rec.remux_to_mp4 {
        rec.ts_fallback.clone().unwrap_or_else(|| ts_name(&old))
    } else if rec.stream.is_none() && !has_extension(&old) {
        // Last look: a name that still has no extension takes one from the file's first bytes.
        sniff_part(&folder, &old).map_or_else(|| old.clone(), |ext| format!("{old}.{ext}"))
    } else {
        old.clone()
    };
    let name = if rec.remux_to_mp4 && !part.exists() && final_path(&folder, &wanted).is_file() {
        // The rename was done before Android closed Maglev, and the list was saved with the `.ts` name first.
        wanted
    } else {
        let name = unique_name(&wanted, |n| final_path(&folder, n).exists());
        std::fs::rename(&part, final_path(&folder, &name)).map_err(|e| e.to_string())?;
        name
    };
    let _ = std::fs::remove_file(sidecar_path(&folder, &old));
    rec.remux_to_mp4 = false;
    rec.ts_fallback = None;
    // A stream's size was an estimate until now.
    if rec.stream.is_some() {
        if let Ok(m) = std::fs::metadata(final_path(&folder, &name)) {
            rec.size = Some(m.len());
        }
    }
    rec.name = name;
    rec.held = rec.size.unwrap_or(rec.held);
    Ok(())
}

/// Makes the part file and its sidecar exist under `new` as well as `old` (hard links), and returns the old paths to
/// remove once the saved list holds `new`. `None`, with nothing changed, when a link can't be made: a move instead
/// would leave the saved record pointing at a name that is gone until the next save.
pub(super) fn stage_name(folder: &Path, old: &str, new: &str) -> Option<Vec<PathBuf>> {
    let (old_part, new_part) = (part_path(folder, old), part_path(folder, new));
    std::fs::hard_link(&old_part, &new_part).ok()?;
    let mut leftovers = vec![old_part];
    let (old_side, new_side) = (sidecar_path(folder, old), sidecar_path(folder, new));
    if old_side.exists() {
        if std::fs::hard_link(&old_side, &new_side).is_err() {
            let _ = std::fs::remove_file(&new_part);
            return None;
        }
        leftovers.push(old_side);
    }
    Some(leftovers)
}

/// The extension of the part file's content, read from its first bytes.
pub(super) fn sniff_part(folder: &Path, name: &str) -> Option<&'static str> {
    use std::io::Read;
    let mut buf = [0u8; 512];
    let mut f = File::open(part_path(folder, name)).ok()?;
    let mut got = 0;
    while got < buf.len() {
        match f.read(&mut buf[got..]) {
            Ok(0) | Err(_) => break,
            Ok(n) => got += n,
        }
    }
    sniff_extension(&buf[..got])
}

/// `Film 1080p.mp4` -> `Film 1080p.ts` (and `.m4a`, `.m4v`, `.mov`): the name a stream keeps when its rewrap into an
/// MP4 falls back.
pub(super) fn ts_name(name: &str) -> String {
    // `get` and not slicing: the name may be in any script, and a cut inside a character must not panic.
    let cut = name.len().saturating_sub(4);
    match (name.get(..cut), name.get(cut..)) {
        (Some(stem), Some(ext)) if !stem.is_empty() && [".mp4", ".m4a", ".m4v", ".mov"].iter().any(|e| ext.eq_ignore_ascii_case(e)) => {
            format!("{stem}.ts")
        }
        _ => format!("{name}.ts"),
    }
}

/// The video and audio parts and the temporary join output of a stream download.
fn remove_stream_parts(folder: &Path, name: &str) {
    for suffix in [".video.part", ".audio.part", ".mux.tmp"] {
        let _ = std::fs::remove_file(folder.join(format!("{name}{suffix}")));
    }
}

/// Removes the part file and the sidecar (a restart after `FILE_CHANGED`).
pub(super) fn delete_partial(rec: &DlRecord) {
    if rec.name.is_empty() {
        return;
    }
    let folder = PathBuf::from(&rec.folder);
    let _ = std::fs::remove_file(part_path(&folder, &rec.name));
    let _ = std::fs::remove_file(sidecar_path(&folder, &rec.name));
    remove_stream_parts(&folder, &rec.name);
}

/// `Remove`: the part file (or, for a finished download, the file) goes when asked. The sidecar goes too, unless an
/// unfinished part is kept: without its record, adding the link again could only start over beside a part nobody owns.
pub(super) fn delete_files(rec: &DlRecord, delete: bool, was_finished: bool) {
    if rec.name.is_empty() {
        return;
    }
    let folder = PathBuf::from(&rec.folder);
    let kept_part = !delete
        && !was_finished
        && (part_path(&folder, &rec.name).is_file()
            || [".video.part", ".audio.part"].iter().any(|s| folder.join(format!("{}{s}", rec.name)).is_file()));
    if !kept_part {
        let _ = std::fs::remove_file(sidecar_path(&folder, &rec.name));
    }
    if delete && !was_finished {
        remove_stream_parts(&folder, &rec.name);
    }
    if delete {
        if was_finished {
            let _ = std::fs::remove_file(final_path(&folder, &rec.name));
        } else {
            let _ = std::fs::remove_file(part_path(&folder, &rec.name));
        }
    }
}
