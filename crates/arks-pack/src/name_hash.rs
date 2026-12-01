//! Pack delta-window path name hashing (versions 1 and 2).
//!
//! Primary: <https://git-scm.com/docs/git-pack-objects> (`--name-hash-version`)
//!
//! Version 1 matches Git's classic trailing-byte mixer (`pack_name_hash` in
//! `pack-objects.c`): ASCII whitespace is skipped and each remaining byte
//! shifts the accumulator right by 2 bits before adding `(b as u32) << 24`.
//!
//! Version 2 (Git 2.49+ directory-aware packing) hashes parent directory
//! components separately and folds them into the low 16 bits of the basename
//! hash. This keeps trailing filename / extension locality in the high bits
//! while salting the low bits with directory ancestry so identically named
//! files in different directories (`packages/a/CHANGELOG.md` vs
//! `packages/b/CHANGELOG.md`) do not collide even when basenames are long.

/// Delta-window path hashing algorithm selected by `--name-hash-version` /
/// `pack.nameHashVersion`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NameHashVersion {
    /// Classic Git trailing-path name hash (required for `.bitmap` hash-cache).
    #[default]
    V1,
    /// Directory-aware Git 2.49+ name hash for monorepo delta-window locality.
    V2,
}

impl NameHashVersion {
    /// Parse a numeric version (`1` or `2`). Returns `None` for any other value.
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::V1),
            2 => Some(Self::V2),
            _ => None,
        }
    }

    /// Return the numeric version identifier (`1` or `2`).
    pub const fn as_u8(self) -> u8 {
        match self {
            Self::V1 => 1,
            Self::V2 => 2,
        }
    }
}

/// Extend a v1 pack name hash with additional path `bytes`.
///
/// Exact Git v1 mixer: skips ASCII whitespace bytes and updates
/// `hash = (hash >> 2).wrapping_add(u32::from(b) << 24)`.
#[inline]
pub fn pack_name_hash_v1_extend(mut hash: u32, bytes: &[u8]) -> u32 {
    for &b in bytes {
        if !b.is_ascii_whitespace() {
            hash = (hash >> 2).wrapping_add(u32::from(b) << 24);
        }
    }
    hash
}

/// Extend a v2 parent-directory accumulator hash with one directory `component`.
///
/// Hashes `component` independently and folds it with a right-shift rotation
/// and XOR so directory order is preserved and deep monorepo paths are not
/// shifted out by long leaf filenames.
#[inline]
pub fn pack_name_hash_v2_dir_extend(dir_hash: u32, component: &[u8]) -> u32 {
    if component.is_empty() {
        return dir_hash;
    }
    let comp_hash = pack_name_hash_v1_extend(0, component);
    dir_hash.rotate_right(3) ^ comp_hash
}

/// Combine an accumulated v2 parent `dir_hash` with a leaf `basename`.
///
/// Preserves basename locality in the high 16 bits while salting the low 16
/// bits with the folded parent directory hash `(dir_hash >> 16) ^ (dir_hash & 0xffff)`.
#[inline]
pub fn pack_name_hash_v2_combine(dir_hash: u32, basename: &[u8]) -> u32 {
    let base_hash = pack_name_hash_v1_extend(0, basename);
    let dir_salt = (dir_hash >> 16) ^ (dir_hash & 0xffff);
    base_hash ^ dir_salt
}

/// Compute the pack delta-window name hash for `path` using `ver`.
pub fn pack_name_hash(ver: NameHashVersion, path: &[u8]) -> u32 {
    match ver {
        NameHashVersion::V1 => pack_name_hash_v1_extend(0, path),
        NameHashVersion::V2 => {
            let trimmed = path.strip_suffix(b"/").unwrap_or(path);
            let mut dir_hash = 0u32;
            let mut iter = trimmed.split(|&b| b == b'/');
            let Some(mut prev) = iter.next() else {
                return 0;
            };
            for part in iter {
                if !prev.is_empty() {
                    dir_hash = pack_name_hash_v2_dir_extend(dir_hash, prev);
                }
                prev = part;
            }
            pack_name_hash_v2_combine(dir_hash, prev)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference_v1(bytes: &[u8]) -> u32 {
        let mut h = 0u32;
        for &c in bytes {
            if !c.is_ascii_whitespace() {
                h = (h >> 2).wrapping_add(u32::from(c) << 24);
            }
        }
        h
    }

    #[test]
    fn version_roundtrip_and_default() {
        assert_eq!(NameHashVersion::default(), NameHashVersion::V1);
        assert_eq!(NameHashVersion::from_u8(1), Some(NameHashVersion::V1));
        assert_eq!(NameHashVersion::from_u8(2), Some(NameHashVersion::V2));
        assert_eq!(NameHashVersion::from_u8(0), None);
        assert_eq!(NameHashVersion::from_u8(3), None);
        assert_eq!(NameHashVersion::from_u8(255), None);
        assert_eq!(NameHashVersion::V1.as_u8(), 1);
        assert_eq!(NameHashVersion::V2.as_u8(), 2);
    }

    #[test]
    fn v1_exact_parity_and_incremental_consistency() {
        let samples: &[&[u8]] = &[
            b"",
            b"README.md",
            b"src/lib.rs",
            b"a/b/CHANGELOG.md",
            b"dir with spaces/file\tname\n.txt",
            b"packages/service/very_long_monorepo_component_name.rs",
        ];
        for &sample in samples {
            let expected = reference_v1(sample);
            assert_eq!(pack_name_hash(NameHashVersion::V1, sample), expected);
            assert_eq!(pack_name_hash_v1_extend(0, sample), expected);
        }

        // Incremental tree-walk extension matches full-path v1 hash.
        let mut inc = pack_name_hash_v1_extend(0, b"a");
        inc = pack_name_hash_v1_extend(inc, b"/");
        inc = pack_name_hash_v1_extend(inc, b"b");
        inc = pack_name_hash_v1_extend(inc, b"/");
        inc = pack_name_hash_v1_extend(inc, b"CHANGELOG.md");
        assert_eq!(
            inc,
            pack_name_hash(NameHashVersion::V1, b"a/b/CHANGELOG.md")
        );

        // Whitespace is ignored in v1.
        assert_eq!(
            pack_name_hash(NameHashVersion::V1, b"a / b / foo.rs"),
            pack_name_hash(NameHashVersion::V1, b"a/b/foo.rs")
        );
    }

    #[test]
    fn v2_separates_same_basename_in_different_dirs() {
        let h_ab = pack_name_hash(NameHashVersion::V2, b"a/b/CHANGELOG.md");
        let h_xy = pack_name_hash(NameHashVersion::V2, b"x/y/CHANGELOG.md");
        assert_ne!(h_ab, h_xy);
        // High 16 bits preserve basename locality.
        assert_eq!(h_ab >> 16, h_xy >> 16);

        // Long basename collides completely under v1, but v2 keeps them distinct.
        let p1 = b"packages/alpha/very_long_shared_config_filename.json";
        let p2 = b"packages/beta/very_long_shared_config_filename.json";
        assert_eq!(
            pack_name_hash(NameHashVersion::V1, p1),
            pack_name_hash(NameHashVersion::V1, p2)
        );
        assert_ne!(
            pack_name_hash(NameHashVersion::V2, p1),
            pack_name_hash(NameHashVersion::V2, p2)
        );

        // Directory component order matters (`a/b` != `b/a`).
        assert_ne!(
            pack_name_hash(NameHashVersion::V2, b"a/b/index.rs"),
            pack_name_hash(NameHashVersion::V2, b"b/a/index.rs")
        );

        // Deep hierarchy (> 11 levels) still differentiates top-level directories.
        let deep1 = b"org-a/d1/d2/d3/d4/d5/d6/d7/d8/d9/d10/d11/d12/mod.rs";
        let deep2 = b"org-b/d1/d2/d3/d4/d5/d6/d7/d8/d9/d10/d11/d12/mod.rs";
        assert_ne!(
            pack_name_hash(NameHashVersion::V2, deep1),
            pack_name_hash(NameHashVersion::V2, deep2)
        );
    }

    #[test]
    fn v2_same_dir_locality_and_incremental_parity() {
        // Incremental directory extension + basename combine matches full-path API.
        let mut dir = 0u32;
        dir = pack_name_hash_v2_dir_extend(dir, b"crates");
        dir = pack_name_hash_v2_dir_extend(dir, b"arks-pack");
        dir = pack_name_hash_v2_dir_extend(dir, b"src");
        let inc = pack_name_hash_v2_combine(dir, b"writer.rs");
        assert_eq!(
            inc,
            pack_name_hash(NameHashVersion::V2, b"crates/arks-pack/src/writer.rs")
        );

        // Short sibling basenames in the same directory share the exact low-16-bit
        // directory salt and cluster tightly in sort order compared to unrelated files.
        let h_a = pack_name_hash(NameHashVersion::V2, b"src/engine/a.rs");
        let h_b = pack_name_hash(NameHashVersion::V2, b"src/engine/b.rs");
        let h_other_ext = pack_name_hash(NameHashVersion::V2, b"src/engine/a.png");
        assert_eq!(h_a & 0xffff, h_b & 0xffff);
        assert!(h_a.abs_diff(h_b) < h_a.abs_diff(h_other_ext));

        // Root-level paths have zero directory salt and equal v1.
        assert_eq!(
            pack_name_hash(NameHashVersion::V2, b"Cargo.toml"),
            pack_name_hash(NameHashVersion::V1, b"Cargo.toml")
        );
        assert_eq!(pack_name_hash(NameHashVersion::V2, b""), 0);
    }
}
