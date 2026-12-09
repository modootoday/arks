//! Line-level Myers diff-hunk decomposition, overlap detection, spec parsing,
//! and isolated hunk patching for Kinetic Virtual Lanes.

use crate::conflict::{LineEdit, compute_line_edits, merge_text_three_way, split_lines_keep_eol};
use crate::error::KineticError;
use crate::lanes::HunkOwnership;
use crate::lanes::store::validate_repo_rel_path;
use sha2::{Digest, Sha256};

/// Compute a collision-free SHA-256 hex digest identifying a hunk's path,
/// base line slice, and new line slice.
pub fn compute_hunk_hash(path: &str, base_lines: &[&[u8]], new_lines: &[&[u8]]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"arks-lane-hunk-v1\0");
    hasher.update((path.len() as u64).to_be_bytes());
    hasher.update(path.as_bytes());
    hasher.update((base_lines.len() as u64).to_be_bytes());
    for line in base_lines {
        hasher.update((line.len() as u64).to_be_bytes());
        hasher.update(line);
    }
    hasher.update((new_lines.len() as u64).to_be_bytes());
    for line in new_lines {
        hasher.update((line.len() as u64).to_be_bytes());
        hasher.update(line);
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Decompose line differences between `base_bytes` and `new_bytes` into Myers
/// diff hunks using unified-diff 1-based line coordinates.
pub fn decompose_file_hunks(
    path: &str,
    base_bytes: &[u8],
    new_bytes: &[u8],
) -> Result<Vec<HunkOwnership>, KineticError> {
    let clean_path = validate_repo_rel_path(path)?;
    if base_bytes == new_bytes {
        return Ok(Vec::new());
    }
    if base_bytes.contains(&0) || new_bytes.contains(&0) {
        return Err(KineticError::InvalidOp(format!(
            "binary file `{clean_path}` cannot be line-decomposed; use file-level ownership"
        )));
    }
    let base_lines = split_lines_keep_eol(base_bytes);
    let new_lines = split_lines_keep_eol(new_bytes);
    let edits = compute_line_edits(&base_lines, &new_lines);
    let mut hunks = Vec::with_capacity(edits.len());
    for edit in edits {
        let base_count = edit.base_end - edit.base_start;
        let new_count = edit.side_end - edit.side_start;
        let base_start = if base_count > 0 {
            edit.base_start + 1
        } else {
            edit.base_start
        };
        let new_start = if new_count > 0 {
            edit.side_start + 1
        } else {
            edit.side_start
        };
        let hunk_hash = compute_hunk_hash(
            &clean_path,
            &base_lines[edit.base_start..edit.base_end],
            &new_lines[edit.side_start..edit.side_end],
        );
        hunks.push(HunkOwnership {
            path: clean_path.clone(),
            base_start,
            base_count,
            new_start,
            new_count,
            hunk_hash,
        });
    }
    Ok(hunks)
}

/// Convert a 1-based [`HunkOwnership`] back to exact 0-based half-open coordinates
/// `(base_start, base_end, new_start, new_end)`.
pub fn hunk_to_zero_based(hunk: &HunkOwnership) -> (usize, usize, usize, usize) {
    let b0 = if hunk.base_count > 0 {
        hunk.base_start.saturating_sub(1)
    } else {
        hunk.base_start
    };
    let b1 = b0 + hunk.base_count;
    let n0 = if hunk.new_count > 0 {
        hunk.new_start.saturating_sub(1)
    } else {
        hunk.new_start
    };
    let n1 = n0 + hunk.new_count;
    (b0, b1, n0, n1)
}

/// Return `true` iff two [`HunkOwnership`] entries refer to the same `path` and
/// have overlapping base line intervals (matching `K-Merge` 3-way conflict clusters).
pub fn hunks_overlap(a: &HunkOwnership, b: &HunkOwnership) -> bool {
    if a.path != b.path {
        return false;
    }
    let (a0, a1, _, _) = hunk_to_zero_based(a);
    let (b0, b1, _, _) = hunk_to_zero_based(b);
    base_ranges_overlap(a0, a1, b0, b1)
}

pub(crate) fn base_ranges_overlap(a0: usize, a1: usize, b0: usize, b1: usize) -> bool {
    if a0 == a1 && b0 == b1 {
        a0 == b0
    } else if a0 == a1 {
        a0 >= b0 && a0 <= b1
    } else if b0 == b1 {
        b0 >= a0 && b0 <= a1
    } else {
        a0 < b1 && b0 < a1
    }
}

/// Parse `<path>:<start>-<end>` or `<path>:<line>` (1-based inclusive line numbers).
pub fn parse_hunk_spec(spec: &str) -> Result<(String, usize, usize), KineticError> {
    let Some((raw_path, raw_span)) = spec.rsplit_once(':') else {
        return Err(KineticError::InvalidFormat(format!(
            "invalid hunk spec `{spec}`: expected `<path>:<start>-<end>` or `<path>:<line>`"
        )));
    };
    let path = validate_repo_rel_path(raw_path)?;
    let (start, end) = if let Some((s, e)) = raw_span.split_once('-') {
        let start = s.parse::<usize>().map_err(|_| {
            KineticError::InvalidFormat(format!("invalid hunk start line in `{spec}`"))
        })?;
        let end = e.parse::<usize>().map_err(|_| {
            KineticError::InvalidFormat(format!("invalid hunk end line in `{spec}`"))
        })?;
        (start, end)
    } else {
        let line = raw_span.parse::<usize>().map_err(|_| {
            KineticError::InvalidFormat(format!("invalid hunk line number in `{spec}`"))
        })?;
        (line, line)
    };
    if start > end {
        return Err(KineticError::InvalidFormat(format!(
            "invalid hunk spec `{spec}`: start line {start} > end line {end}"
        )));
    }
    Ok((path, start, end))
}

/// True if `hunk`'s new-file or base-file line range intersects 1-based inclusive `[start, end]`.
pub(crate) fn hunk_matches_line_span(hunk: &HunkOwnership, start: usize, end: usize) -> bool {
    let new_matches = if hunk.new_count > 0 {
        let n_end = hunk.new_start + hunk.new_count - 1;
        hunk.new_start <= end && start <= n_end
    } else {
        start <= hunk.new_start + 1 && hunk.new_start <= end
    };
    let base_matches = if hunk.base_count > 0 {
        let b_end = hunk.base_start + hunk.base_count - 1;
        hunk.base_start <= end && start <= b_end
    } else {
        start <= hunk.base_start + 1 && hunk.base_start <= end
    };
    new_matches || base_matches
}

/// Apply ONLY the `selected` hunks (extracted from `wt_bytes` relative to `base_bytes`)
/// onto `base_bytes`, leaving all other working-tree hunks out.
pub fn apply_hunks_to_bytes(
    path: &str,
    base_bytes: &[u8],
    wt_bytes: &[u8],
    selected: &[HunkOwnership],
) -> Result<Vec<u8>, KineticError> {
    let clean_path = validate_repo_rel_path(path)?;
    if selected.is_empty() {
        return Ok(base_bytes.to_vec());
    }
    if base_bytes.contains(&0) || wt_bytes.contains(&0) {
        return Err(KineticError::InvalidOp(format!(
            "binary file `{clean_path}` cannot be hunk-patched"
        )));
    }
    let base_lines = split_lines_keep_eol(base_bytes);
    let wt_lines = split_lines_keep_eol(wt_bytes);
    let edits = compute_line_edits(&base_lines, &wt_lines);

    let mut wt_hunks = Vec::with_capacity(edits.len());
    for edit in &edits {
        let base_count = edit.base_end - edit.base_start;
        let new_count = edit.side_end - edit.side_start;
        let base_start = if base_count > 0 {
            edit.base_start + 1
        } else {
            edit.base_start
        };
        let new_start = if new_count > 0 {
            edit.side_start + 1
        } else {
            edit.side_start
        };
        let hunk_hash = compute_hunk_hash(
            &clean_path,
            &base_lines[edit.base_start..edit.base_end],
            &wt_lines[edit.side_start..edit.side_end],
        );
        wt_hunks.push((
            edit,
            HunkOwnership {
                path: clean_path.clone(),
                base_start,
                base_count,
                new_start,
                new_count,
                hunk_hash,
            },
        ));
    }

    let mut chosen_edits: Vec<&LineEdit> = Vec::with_capacity(selected.len());
    for sel in selected {
        if sel.path != clean_path {
            return Err(KineticError::InvalidFormat(format!(
                "hunk path `{}` does not match `{clean_path}`",
                sel.path
            )));
        }
        if let Some((edit, _)) = wt_hunks.iter().find(|(_, wh)| {
            wh.hunk_hash == sel.hunk_hash
                && wh.base_start == sel.base_start
                && wh.base_count == sel.base_count
        }) {
            chosen_edits.push(edit);
            continue;
        }
        if let Some((edit, _)) = wt_hunks
            .iter()
            .find(|(_, wh)| wh.hunk_hash == sel.hunk_hash)
        {
            chosen_edits.push(edit);
            continue;
        }
        if let Some((_, overlapping)) = wt_hunks.iter().find(|(_, wh)| hunks_overlap(sel, wh)) {
            return Err(KineticError::InvalidConflict(format!(
                "hunk conflict on `{clean_path}` at lines {}-{}: working tree changed (expected hash {}, found {})",
                overlapping.base_start,
                overlapping.base_start + overlapping.base_count.saturating_sub(1),
                &sel.hunk_hash[..8.min(sel.hunk_hash.len())],
                &overlapping.hunk_hash[..8.min(overlapping.hunk_hash.len())],
            )));
        }
        return Err(KineticError::NotFound(format!(
            "owned hunk on `{clean_path}` at base line {} (hash {}) is no longer present in working tree",
            sel.base_start,
            &sel.hunk_hash[..8.min(sel.hunk_hash.len())]
        )));
    }

    chosen_edits.sort_by_key(|e| (e.base_start, e.base_end));
    chosen_edits.dedup_by_key(|e| (e.base_start, e.base_end, e.side_start, e.side_end));

    let eol: &[u8] = if base_bytes.windows(2).any(|w| w == b"\r\n")
        || wt_bytes.windows(2).any(|w| w == b"\r\n")
    {
        b"\r\n"
    } else {
        b"\n"
    };

    let mut out = Vec::with_capacity(base_bytes.len().max(wt_bytes.len()));
    let mut cursor = 0usize;
    for edit in chosen_edits {
        if edit.base_start < cursor {
            return Err(KineticError::InvalidConflict(format!(
                "overlapping selected edits on `{clean_path}` around base line {}",
                edit.base_start + 1
            )));
        }
        if cursor < edit.base_start {
            if !out.is_empty() && !out.ends_with(b"\n") {
                out.extend_from_slice(eol);
            }
            for line in &base_lines[cursor..edit.base_start] {
                out.extend_from_slice(line);
            }
        }
        if edit.side_start < edit.side_end {
            if !out.is_empty() && !out.ends_with(b"\n") {
                out.extend_from_slice(eol);
            }
            for line in &wt_lines[edit.side_start..edit.side_end] {
                out.extend_from_slice(line);
            }
        }
        cursor = edit.base_end;
    }
    if cursor < base_lines.len() {
        if !out.is_empty() && !out.ends_with(b"\n") {
            out.extend_from_slice(eol);
        }
        for line in &base_lines[cursor..] {
            out.extend_from_slice(line);
        }
    }
    Ok(out)
}

/// Project a file patched relative to `comp_base_bytes` onto `lane_head_bytes`
/// via algebraic 3-way merge (`lane_head + (comp_with_hunks - comp_base)`),
/// failing closed if the lane's edits overlap changes already committed on sibling lanes.
pub fn project_hunks_onto_base(
    comp_base_bytes: &[u8],
    lane_head_bytes: &[u8],
    comp_with_hunks_bytes: &[u8],
    path: &str,
    lane_name: &str,
) -> Result<Vec<u8>, KineticError> {
    if comp_base_bytes == lane_head_bytes {
        return Ok(comp_with_hunks_bytes.to_vec());
    }
    if comp_base_bytes.contains(&0)
        || lane_head_bytes.contains(&0)
        || comp_with_hunks_bytes.contains(&0)
    {
        return Err(KineticError::InvalidConflict(format!(
            "lane `{lane_name}` binary change on `{path}` cannot be 3-way projected onto diverged base"
        )));
    }
    let merged = merge_text_three_way(comp_base_bytes, lane_head_bytes, comp_with_hunks_bytes);
    if merged.has_conflicts {
        return Err(KineticError::InvalidConflict(format!(
            "lane `{lane_name}` hunk on `{path}` conflicts with committed lane base"
        )));
    }
    Ok(merged.bytes)
}
