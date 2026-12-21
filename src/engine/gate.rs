//! The gate between librqbit's check and the first byte written: files of Maglev's own that were in the torrent's
//! folder when it was added are judged once the check has ended, and the torrent waits for the user's answer when
//! some of them match nothing. Without it librqbit writes the torrent's pieces over them as soon as it starts.

use super::*;

/// What the check made of the files that were there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct GateVerdict {
    /// Files whose every byte was verified.
    pub ready: u32,
    /// Files with data in them and no verified piece: somebody else's file of the same name, or a piece's worth
    /// of damage that spoils the only piece they can be checked on.
    pub mismatch: Vec<u32>,
}

/// Judges `gate` (file indices) from per-file verified bytes. A file with some verified bytes matches, whole or
/// partial: its other pieces download. A file with none and only zero bytes is a file a torrent made and never
/// wrote to, so there is nothing to lose in it. Any other byte with no verified piece is a mismatch. `blank` is
/// asked only for those files, because it reads the file.
pub(super) fn judge_gate(
    gate: &[u32],
    verified: &[u64],
    length: &dyn Fn(u32) -> u64,
    blank: &dyn Fn(u32) -> bool,
) -> GateVerdict {
    let mut v = GateVerdict { ready: 0, mismatch: Vec::new() };
    for &i in gate {
        let got = verified.get(i as usize).copied().unwrap_or(0);
        if got > 0 {
            if got >= length(i) {
                v.ready += 1;
            }
        } else if !blank(i) {
            v.mismatch.push(i);
        }
    }
    v
}

impl MaglevEngine {
    /// Judges every torrent whose check has ended and that still has a `gate`. Returns the ids still waiting for
    /// their check: the planner must not touch those. Runs under the tick lock, before the planner.
    pub(super) async fn run_gates(&self, handles: &[Handle20]) -> HashSet<String> {
        let mut waiting = HashSet::new();
        for h in handles {
            let id = h.info_hash().as_string();
            let gate: Vec<u32> = self.meta.lock().get(&id).map(|m| m.gate.clone()).unwrap_or_default();
            if gate.is_empty() {
                continue;
            }
            let stats = h.stats();
            let checked = matches!(rq_state(&stats), RqState::Paused | RqState::Live);
            if !checked || stats.file_progress.is_empty() {
                waiting.insert(id);
                continue;
            }
            let folder = h.output_folder().to_path_buf();
            let files: Vec<(PathBuf, u64)> = h
                .with_metadata(|m| {
                    m.file_infos.iter().map(|fi| (fi.relative_filename.clone(), fi.len)).collect()
                })
                .unwrap_or_default();
            let of = included_file_count(h);
            let verified = stats.file_progress.clone();
            let judged = gate.clone();
            let verdict = tokio::task::spawn_blocking(move || {
                judge_gate(
                    &judged,
                    &verified,
                    &|i| files.get(i as usize).map(|f| f.1).unwrap_or(0),
                    &|i| files.get(i as usize).is_none_or(|f| file_is_blank(&folder.join(&f.0))),
                )
            })
            .await;
            let Ok(verdict) = verdict else {
                waiting.insert(id);
                continue;
            };
            self.meta.lock().update(&id, |m| {
                // A recheck or a folder move in between replaced the gate: this verdict is for the old one.
                if m.gate != gate {
                    return;
                }
                m.gate.clear();
                m.ready = Some(ReadyFiles { ready: verdict.ready, of });
                // Joined with another app's files a take-over left (set at the add), so one answer covers both.
                m.mismatch.extend(verdict.mismatch.iter().copied());
                m.mismatch.sort_unstable();
                m.mismatch.dedup();
                if !m.mismatch.is_empty() {
                    m.health = Some(HEALTH_FILES_MISMATCH.to_string());
                    m.queued = false;
                }
            });
            self.save_meta();
        }
        waiting
    }
}

/// How many files the torrent downloads: the included ones that are not padding.
fn included_file_count(h: &Handle20) -> u32 {
    let only: Option<HashSet<usize>> = h.only_files().map(|o| o.into_iter().collect());
    h.with_metadata(|m| {
        m.file_infos
            .iter()
            .enumerate()
            .filter(|(i, fi)| !fi.attrs.padding && only.as_ref().is_none_or(|o| o.contains(i)))
            .count() as u32
    })
    .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_with_a_verified_piece_matches_and_a_foreign_one_with_none_is_asked_about() {
        let verified = [100u64, 40, 0, 0, 0];
        let len = |i: u32| [100u64, 100, 100, 100, 100][i as usize];
        // 0 whole, 1 partial, 2 holds data, 3 is zeros (made by a torrent, never written), 4 is not in the gate.
        let blank = |i: u32| i == 3;
        let v = judge_gate(&[0, 1, 2, 3], &verified, &len, &blank);
        assert_eq!(v, GateVerdict { ready: 1, mismatch: vec![2] });
        let none = judge_gate(&[], &verified, &len, &|_| false);
        assert_eq!(none, GateVerdict { ready: 0, mismatch: vec![] });
    }

    #[test]
    fn a_blank_file_is_not_read_when_a_piece_of_it_verified() {
        let v = judge_gate(&[0], &[10], &|_| 100, &|_| panic!("read a file that already matched"));
        assert_eq!(v, GateVerdict { ready: 0, mismatch: vec![] });
    }
}
