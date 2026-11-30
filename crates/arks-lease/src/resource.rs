//! Cd-1 resource-id prefix helpers ([[adr:root/20261109032955]]).
//!
//! Opaque strings remain valid. Prefixed forms are the G18 oracle convention.
//! Holding a lease never skips Git locks on Git-compat paths.

/// Prefix for ref-namespace exclusive coordination.
pub const PREFIX_REFNS: &str = "refns:";

/// Prefix for index-writer exclusive coordination.
pub const PREFIX_INDEX: &str = "index:";

/// Prefix for linked-worktree / common-dir domain coordination (Cd-2).
pub const PREFIX_DOMAIN_WORKTREE: &str = "domain:worktree:";

/// Prefix for submodule git-dir domain coordination (Cd-2).
pub const PREFIX_DOMAIN_SUBMODULE: &str = "domain:submodule:";

/// Prefix for hook-critical-section budget coordination (Cd-3).
pub const PREFIX_HOOK: &str = "hook:";

/// Prefix for maintenance/gc writer coordination (Cd-3).
pub const PREFIX_MAINT: &str = "maint:";

/// Build a `refns:<git-ref-prefix>` resource id.
pub fn refns(prefix: impl AsRef<str>) -> String {
    let p = prefix.as_ref();
    if p.starts_with(PREFIX_REFNS) {
        p.to_string()
    } else {
        format!("{PREFIX_REFNS}{p}")
    }
}

/// Build an `index:<scope>` resource id.
pub fn index_scope(scope: impl AsRef<str>) -> String {
    let s = scope.as_ref();
    if s.starts_with(PREFIX_INDEX) {
        s.to_string()
    } else {
        format!("{PREFIX_INDEX}{s}")
    }
}

/// Build a `domain:worktree:<id>` resource id.
pub fn domain_worktree(id: impl AsRef<str>) -> String {
    let s = id.as_ref();
    if s.starts_with(PREFIX_DOMAIN_WORKTREE) {
        s.to_string()
    } else {
        format!("{PREFIX_DOMAIN_WORKTREE}{s}")
    }
}

/// Build a `domain:submodule:<path>` resource id.
pub fn domain_submodule(path: impl AsRef<str>) -> String {
    let s = path.as_ref();
    if s.starts_with(PREFIX_DOMAIN_SUBMODULE) {
        s.to_string()
    } else {
        format!("{PREFIX_DOMAIN_SUBMODULE}{s}")
    }
}

/// Build a `hook:<scope>` resource id.
pub fn hook_scope(scope: impl AsRef<str>) -> String {
    let s = scope.as_ref();
    if s.starts_with(PREFIX_HOOK) {
        s.to_string()
    } else {
        format!("{PREFIX_HOOK}{s}")
    }
}

/// Build a `maint:<scope>` resource id.
pub fn maint_scope(scope: impl AsRef<str>) -> String {
    let s = scope.as_ref();
    if s.starts_with(PREFIX_MAINT) {
        s.to_string()
    } else {
        format!("{PREFIX_MAINT}{s}")
    }
}

/// True when `id` uses a Cd-1..Cd-3 typed prefix.
pub fn is_typed(id: &str) -> bool {
    id.starts_with(PREFIX_REFNS)
        || id.starts_with(PREFIX_INDEX)
        || id.starts_with(PREFIX_DOMAIN_WORKTREE)
        || id.starts_with(PREFIX_DOMAIN_SUBMODULE)
        || id.starts_with(PREFIX_HOOK)
        || id.starts_with(PREFIX_MAINT)
}

/// Validate a lease resource identifier against path-traversal and control-byte
/// injection (`NUL`, leading `/` or `\`, Windows drive prefixes `C:`, UNC paths,
/// and `..` traversal segments).
pub fn validate_resource_id(resource_id: &str) -> Result<(), crate::error::LeaseError> {
    if resource_id.is_empty() {
        return Err(crate::error::LeaseError::InvalidPath(
            "resource id must not be empty".into(),
        ));
    }
    if resource_id.contains('\0') {
        return Err(crate::error::LeaseError::InvalidPath(
            "resource id must not contain NUL bytes".into(),
        ));
    }
    let payload = [
        PREFIX_DOMAIN_WORKTREE,
        PREFIX_DOMAIN_SUBMODULE,
        PREFIX_REFNS,
        PREFIX_INDEX,
        PREFIX_HOOK,
        PREFIX_MAINT,
    ]
    .iter()
    .find_map(|p| resource_id.strip_prefix(p))
    .unwrap_or(resource_id);
    let trimmed = payload.trim();
    if trimmed.starts_with('/')
        || trimmed.starts_with('\\')
        || (trimmed.len() >= 2
            && trimmed.as_bytes()[0].is_ascii_alphabetic()
            && trimmed.as_bytes()[1] == b':')
    {
        return Err(crate::error::LeaseError::InvalidPath(format!(
            "lease resource must not use absolute, UNC, or drive-prefixed paths: {resource_id:?}"
        )));
    }
    let normalized = trimmed.replace('\\', "/");
    for seg in normalized.split('/') {
        if seg.trim() == ".." {
            return Err(crate::error::LeaseError::InvalidPath(format!(
                "path traversal '..' is not allowed in lease resource: {resource_id:?}"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::LeaseError;

    #[test]
    fn accepts_valid_typed_and_opaque_resources() {
        for ok in [
            "refns:refs/heads/main",
            "index:default",
            "domain:worktree:wt-1",
            "domain:submodule:vendor/lib",
            "hook:pre-commit",
            "maint:gc",
            "custom-resource-42",
        ] {
            assert!(validate_resource_id(ok).is_ok(), "should accept {ok}");
        }
    }

    #[test]
    fn rejects_traversal_absolute_drive_unc_and_nul() {
        for bad in [
            "",
            "bad\0id",
            "../escape",
            "a/../../escape",
            "domain:submodule:../../etc/passwd",
            "domain:worktree:/etc/passwd",
            "index:\\\\server\\share\\idx",
            "domain:submodule:C:\\Windows\\System32",
            "refns:refs/heads/../../HEAD",
            "/abs/path",
            "\\abs\\path",
            "C:/drive/path",
        ] {
            assert!(
                matches!(validate_resource_id(bad), Err(LeaseError::InvalidPath(_))),
                "must reject {bad:?}"
            );
        }
    }
}
