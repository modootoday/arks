//! Journal integrity verification, orphan temp cleanup, dangling head recovery,
//! and retained commit OID scanning.

use super::gc::GcLockGuard;
use super::{
    JOURNAL_SUBDIRS, JournalIntegrityReport, Operation, OperationJournal, RepoView,
    WriterPinRecord, compute_operation_id, is_vanishing_entry_error,
};
use crate::atomic::{
    clean_orphan_tmp_files, read_file_if_exists_retrying, remove_file_if_exists, sha256_hex,
};
use crate::error::KineticError;
use crate::format::{
    is_two_hex_dir_name, journal_dir, journal_heads_dir, journal_ops_dir, journal_views_dir,
    list_object_files, resolve_object_path,
};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

impl OperationJournal {
    /// Audit `heads/`, `ops/`, `views/`, `pins/`, and `inflight/` for corruption,
    /// broken links, content-hash mismatches, and orphaned `.tmp` artifacts without
    /// mutating any files or panicking on corrupt payloads.
    pub fn verify_integrity(&self) -> Result<JournalIntegrityReport, KineticError> {
        let mut report = JournalIntegrityReport::default();
        let jdir = journal_dir(&self.common_dir);
        if !jdir.is_dir() {
            return Ok(report);
        }

        // 1. Scan all journal subdirectories (including 2-hex buckets under `ops/` & `views/`)
        // for orphaned `.tmp` files.
        for sub in JOURNAL_SUBDIRS {
            let dir = jdir.join(sub);
            if !dir.is_dir() {
                continue;
            }
            let allow_two_hex = matches!(sub, "ops" | "views");
            for (name, path, is_file, is_dir) in sorted_dir_entries(&dir)? {
                if name.ends_with(".tmp") && is_file {
                    report.orphan_tmp_files.push(path.display().to_string());
                } else if allow_two_hex && is_dir && is_two_hex_dir_name(&name) {
                    for (child_name, child_path, child_is_file, _) in sorted_dir_entries(&path)? {
                        if child_name.ends_with(".tmp") && child_is_file {
                            report
                                .orphan_tmp_files
                                .push(child_path.display().to_string());
                        }
                    }
                }
            }
        }
        report.orphan_tmp_files.sort();

        // 2. Verify every head file in `heads/`.
        let heads_dir = journal_heads_dir(&self.common_dir);
        let ops_dir = journal_ops_dir(&self.common_dir);
        let views_dir = journal_views_dir(&self.common_dir);
        if heads_dir.is_dir() {
            for (name, path, is_file, _) in sorted_dir_entries(&heads_dir)? {
                if name.ends_with(".tmp") || name.starts_with('.') {
                    continue;
                }
                let path_str = path.display().to_string();
                if !is_file {
                    report.findings.push((
                        path_str,
                        format!("unexpected non-file entry `{name}` in heads/"),
                    ));
                    continue;
                }
                report.checked_heads += 1;
                match read_file_if_exists_retrying(&path) {
                    Ok(Some(bytes)) => match std::str::from_utf8(&bytes) {
                        Ok(contents) => {
                            if contents.trim() != name {
                                report.findings.push((
                                    path_str.clone(),
                                    format!(
                                        "head file content `{}` does not match filename `{name}`",
                                        contents.trim()
                                    ),
                                ));
                            }
                        }
                        Err(err) => {
                            report.findings.push((
                                path_str.clone(),
                                format!("corrupt head file (invalid UTF-8): {err}"),
                            ));
                        }
                    },
                    Ok(None) => {
                        report.checked_heads = report.checked_heads.saturating_sub(1);
                        continue;
                    }
                    Err(err) => {
                        report
                            .findings
                            .push((path_str.clone(), format!("unreadable head file: {err}")));
                    }
                }
                if !resolve_object_path(&ops_dir, &name, "json").is_some_and(|p| p.is_file()) {
                    report.findings.push((
                        path_str,
                        format!(
                            "dangling head `{name}`: missing operation file in {}",
                            ops_dir.display()
                        ),
                    ));
                } else if let Err(err) = self.load_op_exact(&name) {
                    report.findings.push((
                        path_str,
                        format!("head `{name}` references corrupt operation: {err}"),
                    ));
                }
            }
        }

        // 3. Verify every `ops/<xx>/<rest>.json` and legacy flat `ops/<id>.json`.
        if ops_dir.is_dir() {
            for (name, path, is_file, is_dir) in sorted_dir_entries(&ops_dir)? {
                if name.ends_with(".tmp") || name.starts_with('.') {
                    continue;
                }
                let path_str = path.display().to_string();
                if is_dir {
                    if is_two_hex_dir_name(&name) {
                        for (child_name, child_path, child_is_file, _) in sorted_dir_entries(&path)?
                        {
                            if child_name.ends_with(".tmp") || child_name.starts_with('.') {
                                continue;
                            }
                            let child_str = child_path.display().to_string();
                            if !child_is_file {
                                report.findings.push((
                                    child_str,
                                    format!(
                                        "unexpected non-file entry `{child_name}` in ops/{name}/"
                                    ),
                                ));
                                continue;
                            }
                            let Some(rest) = child_name.strip_suffix(".json") else {
                                report.findings.push((
                                    child_str,
                                    format!(
                                        "unexpected non-json entry `{child_name}` in ops/{name}/"
                                    ),
                                ));
                                continue;
                            };
                            if rest.is_empty() {
                                report.findings.push((
                                    child_str,
                                    format!(
                                        "unexpected empty-stem json entry `{child_name}` in ops/{name}/"
                                    ),
                                ));
                                continue;
                            }
                            let full_id = format!("{name}{rest}");
                            verify_single_op_file(&child_path, &full_id, &views_dir, &mut report);
                        }
                    } else {
                        report.findings.push((
                            path_str,
                            format!("unexpected non-2-hex directory `{name}` in ops/"),
                        ));
                    }
                    continue;
                }
                if !is_file {
                    report.findings.push((
                        path_str,
                        format!("unexpected non-file entry `{name}` in ops/"),
                    ));
                    continue;
                }
                let Some(stem) = name.strip_suffix(".json") else {
                    report.findings.push((
                        path_str,
                        format!("unexpected non-json entry `{name}` in ops/"),
                    ));
                    continue;
                };
                if stem.is_empty() {
                    report.findings.push((
                        path_str,
                        format!("unexpected empty-stem json entry `{name}` in ops/"),
                    ));
                    continue;
                }
                verify_single_op_file(&path, stem, &views_dir, &mut report);
            }
        }

        // 4. Verify every `views/<xx>/<rest>.json` and legacy flat `views/<id>.json`.
        if views_dir.is_dir() {
            for (name, path, is_file, is_dir) in sorted_dir_entries(&views_dir)? {
                if name.ends_with(".tmp") || name.starts_with('.') {
                    continue;
                }
                let path_str = path.display().to_string();
                if is_dir {
                    if is_two_hex_dir_name(&name) {
                        for (child_name, child_path, child_is_file, _) in sorted_dir_entries(&path)?
                        {
                            if child_name.ends_with(".tmp") || child_name.starts_with('.') {
                                continue;
                            }
                            let child_str = child_path.display().to_string();
                            if !child_is_file {
                                report.findings.push((
                                    child_str,
                                    format!(
                                        "unexpected non-file entry `{child_name}` in views/{name}/"
                                    ),
                                ));
                                continue;
                            }
                            let Some(rest) = child_name.strip_suffix(".json") else {
                                report.findings.push((
                                    child_str,
                                    format!(
                                        "unexpected non-json entry `{child_name}` in views/{name}/"
                                    ),
                                ));
                                continue;
                            };
                            if rest.is_empty() {
                                report.findings.push((
                                    child_str,
                                    format!(
                                        "unexpected empty-stem json entry `{child_name}` in views/{name}/"
                                    ),
                                ));
                                continue;
                            }
                            let full_id = format!("{name}{rest}");
                            verify_single_view_file(&child_path, &full_id, &mut report);
                        }
                    } else {
                        report.findings.push((
                            path_str,
                            format!("unexpected non-2-hex directory `{name}` in views/"),
                        ));
                    }
                    continue;
                }
                if !is_file {
                    report.findings.push((
                        path_str,
                        format!("unexpected non-file entry `{name}` in views/"),
                    ));
                    continue;
                }
                let Some(stem) = name.strip_suffix(".json") else {
                    report.findings.push((
                        path_str,
                        format!("unexpected non-json entry `{name}` in views/"),
                    ));
                    continue;
                };
                if stem.is_empty() {
                    report.findings.push((
                        path_str,
                        format!("unexpected empty-stem json entry `{name}` in views/"),
                    ));
                    continue;
                }
                verify_single_view_file(&path, stem, &mut report);
            }
        }

        // 5. Verify any persisted writer pin records in `pins/`.
        let pins_dir = jdir.join("pins");
        if pins_dir.is_dir() {
            for (name, path, is_file, _) in sorted_dir_entries(&pins_dir)? {
                if name.ends_with(".tmp") || name.starts_with('.') || !is_file {
                    continue;
                }
                if !name.ends_with(".pin") {
                    continue;
                }
                let path_str = path.display().to_string();
                match read_file_if_exists_retrying(&path) {
                    Ok(Some(bytes)) => {
                        if let Err(err) = serde_json::from_slice::<WriterPinRecord>(&bytes) {
                            report
                                .findings
                                .push((path_str, format!("corrupt writer pin JSON: {err}")));
                        }
                    }
                    Ok(None) => {}
                    Err(err) => {
                        report
                            .findings
                            .push((path_str, format!("unreadable writer pin: {err}")));
                    }
                }
            }
        }

        Ok(report)
    }

    /// Remove orphaned `.tmp` files under `ops/`, `views/`, `heads/`, `pins/`, and `inflight/`.
    pub fn clean_orphan_temps(&self) -> Result<usize, KineticError> {
        let jdir = journal_dir(&self.common_dir);
        if !jdir.is_dir() {
            return Ok(0);
        }
        let mut removed = 0usize;
        for sub in JOURNAL_SUBDIRS {
            let dir = jdir.join(sub);
            removed += clean_orphan_tmp_files(&dir)?;
        }
        Ok(removed)
    }

    /// Inspect `heads/` and remove dangling head pointers ONLY when at least one valid
    /// head (`ops/<id>.json` and its view both load cleanly) remains.
    ///
    /// Acquires `gc.lock` before inspecting/modifying `heads/`, propagates transient I/O
    /// errors fail-closed without deleting healthy heads, and fails closed if all heads
    /// are dangling so committed history is never silently wiped.
    pub fn recover_dangling_heads(&self) -> Result<Vec<String>, KineticError> {
        let jdir = journal_dir(&self.common_dir);
        let heads_dir = journal_heads_dir(&self.common_dir);
        if !jdir.is_dir() || !heads_dir.is_dir() {
            return Ok(Vec::new());
        }
        let _lock = GcLockGuard::acquire(&jdir.join("gc.lock"))?;
        let heads = self.head_op_ids()?;
        if heads.is_empty() {
            return Ok(Vec::new());
        }
        let mut valid_heads = Vec::new();
        let mut dangling_heads = Vec::new();
        for head_id in heads {
            let head_path = heads_dir.join(&head_id);
            let Some(bytes) = read_file_if_exists_retrying(&head_path)? else {
                // Head was superseded/removed concurrently by an active writer; skip.
                continue;
            };
            let content_ok = std::str::from_utf8(&bytes)
                .map(|contents| contents.trim() == head_id)
                .unwrap_or(false);
            if !content_ok {
                dangling_heads.push(head_id);
                continue;
            }
            match self
                .load_op_exact(&head_id)
                .and_then(|op| self.load_view(&op.view_id))
            {
                Ok(_) => valid_heads.push(head_id),
                Err(
                    KineticError::NotFound(_)
                    | KineticError::InvalidOp(_)
                    | KineticError::InvalidFormat(_)
                    | KineticError::Json(_),
                ) => {
                    dangling_heads.push(head_id);
                }
                Err(err) => return Err(err),
            }
        }
        if dangling_heads.is_empty() {
            return Ok(Vec::new());
        }
        if valid_heads.is_empty() {
            return Err(KineticError::InvalidOp(format!(
                "refusing to recover dangling head(s) [{}]: zero valid heads remain",
                dangling_heads.join(", ")
            )));
        }
        for head_id in &dangling_heads {
            remove_file_if_exists(&heads_dir.join(head_id))?;
        }
        if let Some(first) = dangling_heads.first() {
            // `sync_parent_dir` syncs `path.parent()`, so passing a child path inside
            // `heads_dir` fsyncs `heads/` itself after unlinking dangling heads.
            crate::atomic::sync_parent_dir(&heads_dir.join(first))?;
        }
        Ok(dangling_heads)
    }

    /// Scan all surviving `RepoView` snapshots in `journal/views/` (both 2-hex sharded
    /// and legacy flat) and collect every referenced Git commit OID hex across `refs`,
    /// `workspaces`, `visible_heads`, `change_index`, and `head_oid`.
    pub fn collect_retained_commit_oids(&self) -> Result<BTreeSet<String>, KineticError> {
        let mut oids = BTreeSet::new();
        let views_dir = journal_views_dir(&self.common_dir);
        if !views_dir.is_dir() {
            return Ok(oids);
        }
        for (full_id, path) in list_object_files(&views_dir, "json")? {
            let Some(bytes) = read_file_if_exists_retrying(&path)? else {
                continue;
            };
            let actual = sha256_hex(&bytes);
            if actual != full_id {
                return Err(KineticError::InvalidFormat(format!(
                    "corrupt view `{full_id}`: content sha256 `{actual}` does not match filename"
                )));
            }
            let view: RepoView = serde_json::from_slice(&bytes)?;
            if let Some(h) = view.head_oid {
                oids.insert(h);
            }
            for state in view.refs.values() {
                for t in state.targets() {
                    oids.insert(t.to_string());
                }
            }
            for ws in view.workspaces.values() {
                oids.insert(ws.commit_oid.clone());
            }
            for head in view.visible_heads {
                oids.insert(head);
            }
            for commits in view.change_index.values() {
                for c in commits {
                    oids.insert(c.clone());
                }
            }
        }
        Ok(oids)
    }
}

fn verify_single_op_file(
    path: &Path,
    expected_id: &str,
    views_dir: &Path,
    report: &mut JournalIntegrityReport,
) {
    let path_str = path.display().to_string();
    report.checked_ops += 1;
    let bytes = match read_file_if_exists_retrying(path) {
        Ok(Some(b)) => b,
        Ok(None) => {
            report.checked_ops = report.checked_ops.saturating_sub(1);
            return;
        }
        Err(err) => {
            report
                .findings
                .push((path_str, format!("unreadable operation file: {err}")));
            return;
        }
    };
    let op: Operation = match serde_json::from_slice(&bytes) {
        Ok(o) => o,
        Err(err) => {
            report
                .findings
                .push((path_str, format!("corrupt operation JSON: {err}")));
            return;
        }
    };
    if op.op_id != expected_id {
        report.findings.push((
            path_str.clone(),
            format!(
                "operation op_id `{}` does not match filename stem `{expected_id}`",
                op.op_id
            ),
        ));
    }
    match compute_operation_id(&op) {
        Ok(expected) if expected != op.op_id => {
            report.findings.push((
                path_str.clone(),
                format!(
                    "operation body sha256 `{expected}` does not match op_id `{}`",
                    op.op_id
                ),
            ));
        }
        Ok(_) => {}
        Err(err) => {
            report.findings.push((
                path_str.clone(),
                format!("failed to compute operation body hash: {err}"),
            ));
        }
    }
    if !resolve_object_path(views_dir, &op.view_id, "json").is_some_and(|p| p.is_file()) {
        report.findings.push((
            path_str,
            format!(
                "operation `{expected_id}` references missing view `{}`",
                op.view_id
            ),
        ));
    }
}

fn verify_single_view_file(path: &Path, expected_id: &str, report: &mut JournalIntegrityReport) {
    let path_str = path.display().to_string();
    report.checked_views += 1;
    let bytes = match read_file_if_exists_retrying(path) {
        Ok(Some(b)) => b,
        Ok(None) => {
            report.checked_views = report.checked_views.saturating_sub(1);
            return;
        }
        Err(err) => {
            report
                .findings
                .push((path_str, format!("unreadable view file: {err}")));
            return;
        }
    };
    let actual = sha256_hex(&bytes);
    if actual != expected_id {
        report.findings.push((
            path_str.clone(),
            format!("view content sha256 `{actual}` does not match filename stem `{expected_id}`"),
        ));
    }
    if let Err(err) = serde_json::from_slice::<RepoView>(&bytes) {
        report
            .findings
            .push((path_str, format!("corrupt view JSON: {err}")));
    }
}

fn sorted_dir_entries(dir: &Path) -> Result<Vec<(String, PathBuf, bool, bool)>, KineticError> {
    let mut entries = Vec::new();
    let read_dir = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(entries),
        Err(err) => return Err(err.into()),
    };
    for entry in read_dir {
        let entry = match entry {
            Ok(e) => e,
            Err(err) if is_vanishing_entry_error(&err) => continue,
            Err(err) => return Err(err.into()),
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        let ft = match entry.file_type() {
            Ok(ft) => ft,
            Err(err) if is_vanishing_entry_error(&err) => continue,
            Err(err) => return Err(err.into()),
        };
        entries.push((name, path, ft.is_file(), ft.is_dir()));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(entries)
}
