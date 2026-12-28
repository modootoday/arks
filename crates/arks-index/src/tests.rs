#[cfg(test)]
#[allow(clippy::module_inception)]
mod tests {
    use crate::{
        Index, IndexEntry, IndexError, cmp_entries, entries_sorted, has_wrong_checksum,
        sort_entries,
    };
    use arks_oid::{Oid, OidKind};
    use std::fs;
    use std::process::Command;
    use tempfile::TempDir;

    fn empty_blob() -> Oid {
        Oid::from_hex("e69de29bb2d1d6434b8b29ae775ad8c2e48c5391").unwrap()
    }

    fn sample_entry(path: &str, stage: u16) -> IndexEntry {
        IndexEntry {
            ctime_sec: 1,
            ctime_nsec: 2,
            mtime_sec: 3,
            mtime_nsec: 4,
            dev: 5,
            ino: 6,
            mode: 0o100644,
            uid: 7,
            gid: 8,
            size: 9,
            oid: empty_blob(),
            flags: stage << 12,
            flags_extended: None,
            path: path.into(),
        }
    }

    /// gitformat-index v4: prefix-compressed paths (offset varint strip count,
    /// NUL-terminated suffix, no padding) round-trip, including a strip count
    /// that needs a two-byte varint.
    #[test]
    fn roundtrip_v4_prefix_compression() {
        let long = format!("{}/x", "d".repeat(200));
        let mut entries = vec![
            sample_entry("a/b", 0),
            sample_entry("a/c", 0),
            sample_entry(&long, 0),
            sample_entry("z", 0),
        ];
        sort_entries(&mut entries);
        let idx = Index {
            version: 4,
            entries: entries.clone(),
            extensions: vec![],
        };
        let bytes = idx.write(OidKind::Sha1).unwrap();
        // "a/c" after "a/b": strip 1, suffix "c" + NUL right after the flags.
        let second = 12 + 62 + 4 + 1;
        assert_eq!(&bytes[second + 62..second + 62 + 3], b"\x01c\x00");
        let back = Index::read(&bytes, OidKind::Sha1).unwrap();
        assert_eq!(back.version, 4);
        let paths = |v: &[IndexEntry]| v.iter().map(|e| e.path.clone()).collect::<Vec<_>>();
        assert_eq!(paths(&back.entries), paths(&entries));
        assert!(back.entries.iter().all(|e| e.ino == 6 && e.size == 9));
    }

    #[test]
    fn roundtrip_empty_v2() {
        let idx = Index {
            version: 2,
            entries: vec![],
            extensions: vec![],
        };
        let bytes = idx.write(OidKind::Sha1).unwrap();
        let back = Index::read(&bytes, OidKind::Sha1).unwrap();
        assert_eq!(back.version, 2);
        assert!(back.entries.is_empty());
    }

    #[test]
    fn rewrite_drops_stale_cache_tree_keeps_reuc() {
        let idx = Index {
            version: 2,
            entries: vec![sample_entry("a.txt", 0)],
            extensions: vec![
                crate::IndexExtension {
                    signature: *b"TREE",
                    data: b"\x001 0\n".to_vec(),
                },
                crate::IndexExtension {
                    signature: *b"REUC",
                    data: vec![],
                },
            ],
        };
        let bytes = idx.write(OidKind::Sha1).unwrap();
        let back = Index::read(&bytes, OidKind::Sha1).unwrap();
        let sigs: Vec<[u8; 4]> = back.extensions.iter().map(|e| e.signature).collect();
        assert_eq!(sigs, vec![*b"REUC"]);
    }

    #[test]
    fn roundtrip_single_and_multi_sorted() {
        let mut e = vec![
            sample_entry("a.txt", 0),
            sample_entry("b.txt", 0),
            sample_entry("b.txt", 1),
        ];
        sort_entries(&mut e);
        let idx = Index {
            version: 2,
            entries: e,
            extensions: vec![],
        };
        let bytes = idx.write(OidKind::Sha1).unwrap();
        let back = Index::read(&bytes, OidKind::Sha1).unwrap();
        assert_eq!(back.entries.len(), 3);
        assert_eq!(back.entries[1].path, "b.txt");
        assert_eq!(back.entries[1].stage(), 0);
        assert_eq!(back.entries[2].stage(), 1);
        assert!(entries_sorted(&back.entries));
    }

    #[test]
    fn a_wrong_checksum_is_named_only_when_asked_for() {
        for kind in [OidKind::Sha1, OidKind::Sha256] {
            let mut entry = sample_entry("f", 0);
            entry.oid = arks_oid::Oid::from_hex(&"1".repeat(2 * kind.digest_len())).unwrap();
            let idx = Index {
                version: 2,
                entries: vec![entry],
                extensions: vec![],
            };
            let good = idx.write(kind).unwrap();
            let read = Index::read(&good, kind);
            assert!(read.is_ok());
            let end = good.len() - kind.digest_len();
            let mut zeros = good.clone();
            zeros[end..].fill(0);
            let mut wrong = good.clone();
            *wrong.last_mut().unwrap() ^= 1;
            let mut nearly_zeros = zeros.clone();
            *nearly_zeros.last_mut().unwrap() = 1;
            for (bytes, named) in [
                (good, false),
                (zeros, false),
                (wrong, true),
                (nearly_zeros, true),
            ] {
                assert_eq!(Index::read(&bytes, kind), read);
                assert_eq!(has_wrong_checksum(&bytes, kind), named);
            }
            assert!(!has_wrong_checksum(b"DIRC", kind));
        }
    }

    /// Numbers from a seed, the same in every run.
    struct Numbers(u64);

    impl Numbers {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }
    }

    /// An index of each version with names that share a part of a character.
    fn indexes() -> Vec<(OidKind, Vec<u8>)> {
        let mut all = Vec::new();
        for kind in [OidKind::Sha1, OidKind::Sha256] {
            let tree = crate::CacheTree {
                name: String::new(),
                entry_count: 5,
                oid: Some(Oid::from_hex(&"2".repeat(2 * kind.digest_len())).unwrap()),
                subtrees: Vec::new(),
            };
            for version in [2, 3, 4] {
                let mut entries: Vec<_> = ["a", "d/e", "d/f", "\u{e8}", "\u{e9}"]
                    .map(|path| sample_entry(path, 0))
                    .into();
                for entry in &mut entries {
                    entry.oid = Oid::from_hex(&"1".repeat(2 * kind.digest_len())).unwrap();
                }
                entries[1].flags_extended = (version == 3).then_some(0x2000);
                let index = Index {
                    version,
                    entries,
                    extensions: vec![crate::IndexExtension {
                        signature: *b"REUC",
                        data: vec![1; 9],
                    }],
                };
                let bytes = index.write_with_cache_tree(kind, Some(&tree)).unwrap();
                all.push((kind, bytes));
            }
        }
        all
    }

    /// Every reader ends, and with an answer or an error.
    fn read_all(bytes: &[u8], kind: OidKind, path: &std::path::Path) {
        if let Ok(index) = Index::read(bytes, kind) {
            index.cache_tree(kind);
        }
        has_wrong_checksum(bytes, kind);
        fs::write(path, bytes).unwrap();
        let _ = Index::visit_paths_v2_v3(path, kind, |_| Ok::<(), ()>(()));
        let _ = Index::entry_count_path(path);
    }

    #[test]
    fn a_damaged_index_is_read_or_refused() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("index");
        let mut numbers = Numbers(1993);
        for (kind, good) in indexes() {
            for end in 0..good.len() {
                read_all(&good[..end], kind, &path);
            }
            for at in 0..good.len() - kind.digest_len() {
                for value in [0, 1, 0x7f, 0x80, 0xff] {
                    let mut bytes = good.clone();
                    bytes[at] = value;
                    read_all(&bytes, kind, &path);
                }
            }
            for _ in 0..500 {
                let mut bytes = good.clone();
                for _ in 0..1 + numbers.below(3) {
                    // Four bytes: a count, a length or a part of a name.
                    let at = numbers.below(bytes.len() - 4);
                    let value = [0, 1, 0x7fff_ffff, 0xffff_fff0, u32::MAX][numbers.below(5)];
                    bytes[at..at + 4].copy_from_slice(&value.to_be_bytes());
                }
                read_all(&bytes, kind, &path);
            }
        }
    }

    /// A name can end inside of a character that the next name shares.
    #[test]
    fn version_4_cuts_names_at_any_byte() {
        for (kind, bytes) in indexes() {
            let names: Vec<_> = Index::read(&bytes, kind).unwrap().entries;
            let names: Vec<_> = names.iter().map(|e| e.path.as_str()).collect();
            assert_eq!(names, ["a", "d/e", "d/f", "\u{e8}", "\u{e9}"]);
        }
    }

    /// Each level takes a part of the stack. 2,048 levels did not fit in the 2 MB of a thread in a
    /// debug build; the limit is an eighth of that. Without the cache tree a command is only slower.
    #[test]
    fn a_cache_tree_of_any_depth_is_read_or_refused() {
        let mut data = b"\0-1 1\n".repeat(200_000);
        data.extend_from_slice(b"\0-1 0\n");
        assert!(crate::CacheTree::decode(&data, OidKind::Sha1).is_err());
    }

    #[test]
    fn truncated_and_bad_signature() {
        assert_eq!(
            Index::read(b"DIRC", OidKind::Sha1),
            Err(IndexError::Truncated)
        );
        assert_eq!(
            Index::read(b"XXXX\x00\x00\x00\x02\x00\x00\x00\x00", OidKind::Sha1),
            Err(IndexError::BadSignature)
        );
        let idx = Index {
            version: 2,
            entries: vec![],
            extensions: vec![],
        };
        let mut bytes = idx.write(OidKind::Sha1).unwrap();
        bytes.truncate(bytes.len() - 5);
        assert_eq!(
            Index::read(&bytes, OidKind::Sha1),
            Err(IndexError::Truncated)
        );
    }

    #[test]
    fn unsorted_write_rejected() {
        let idx = Index {
            version: 2,
            entries: vec![sample_entry("z", 0), sample_entry("a", 0)],
            extensions: vec![],
        };
        assert_eq!(idx.write(OidKind::Sha1), Err(IndexError::UnsortedEntries));
    }

    #[test]
    fn path_nul_rejected_on_write() {
        let mut e = sample_entry("ok", 0);
        e.path = "bad\0name".into();
        let idx = Index {
            version: 2,
            entries: vec![e],
            extensions: vec![],
        };
        assert_eq!(idx.write(OidKind::Sha1), Err(IndexError::PathNul));
    }

    #[test]
    fn stage_bits_roundtrip() {
        let e = sample_entry("x", 2);
        let mut entries = vec![e];
        sort_entries(&mut entries);
        let idx = Index {
            version: 2,
            entries,
            extensions: vec![],
        };
        let back = Index::read(&idx.write(OidKind::Sha1).unwrap(), OidKind::Sha1).unwrap();
        assert_eq!(back.entries[0].stage(), 2);
    }

    #[test]
    fn an_object_name_of_the_other_format_is_not_written() {
        let idx = Index {
            version: 2,
            entries: vec![sample_entry("a", 0)],
            extensions: vec![],
        };
        assert!(idx.write(OidKind::Sha1).is_ok());
        assert!(matches!(
            idx.write(OidKind::Sha256),
            Err(IndexError::Corrupt(_))
        ));
    }

    #[test]
    fn write_path_uses_lock() {
        let dir = TempDir::new().unwrap();
        let index_path = dir.path().join("index");
        let idx = Index {
            version: 2,
            entries: vec![sample_entry("locked", 0)],
            extensions: vec![],
        };
        idx.write_path(&index_path, OidKind::Sha1).unwrap();
        assert!(index_path.exists());
        assert!(!dir.path().join("index.lock").exists());
        let back = Index::read_path(&index_path, OidKind::Sha1).unwrap();
        assert_eq!(back.entries[0].path, "locked");
    }

    #[test]
    fn write_path_refuses_existing_lock() {
        let dir = TempDir::new().unwrap();
        let index_path = dir.path().join("index");
        let lock = crate::index_lock_path(&index_path);
        fs::write(&lock, b"999999\n").unwrap();
        let idx = Index {
            version: 2,
            entries: vec![sample_entry("x", 0)],
            extensions: vec![],
        };
        match idx.write_path(&index_path, OidKind::Sha1) {
            Err(IndexError::LockFailed(p)) => {
                assert!(p.contains("index.lock"), "{p}");
            }
            other => panic!("expected LockFailed, got {other:?}"),
        }
        // Must not skip the lock (lease ≠ skip Git locks).
        assert!(!index_path.exists());
        assert!(lock.exists());
    }

    #[test]
    fn memcmp_path_order() {
        let a = sample_entry("B", 0);
        let b = sample_entry("a", 0);
        assert_eq!(cmp_entries(&a, &b), std::cmp::Ordering::Less);
    }

    #[test]
    fn unsupported_version() {
        let mut raw = Vec::new();
        raw.extend_from_slice(b"DIRC");
        raw.extend_from_slice(&1u32.to_be_bytes());
        raw.extend_from_slice(&0u32.to_be_bytes());
        let mut h = arks_hash::Hasher::new(arks_hash::ObjectFormat::Sha1);
        h.update(&raw);
        raw.extend_from_slice(h.finalize().unwrap().as_bytes());
        assert_eq!(
            Index::read(&raw, OidKind::Sha1),
            Err(IndexError::UnsupportedVersion(1))
        );
    }

    #[test]
    fn stock_git_advisory_roundtrip() {
        if Command::new("git").arg("--version").output().is_err() {
            return;
        }
        let dir = TempDir::new().unwrap();
        let status = Command::new("git")
            .args(["init", "-q"])
            .current_dir(dir.path())
            .status()
            .expect("git init");
        assert!(status.success());
        fs::write(dir.path().join("hello.txt"), b"hello\n").unwrap();
        let status = Command::new("git")
            .args(["add", "hello.txt"])
            .current_dir(dir.path())
            .status()
            .expect("git add");
        assert!(status.success());
        let index_path = dir.path().join(".git").join("index");
        let parsed = Index::read_path(&index_path, OidKind::Sha1).unwrap();
        assert!(
            parsed
                .entries
                .iter()
                .any(|e| e.path == "hello.txt" && e.stage() == 0)
        );

        let rewrite = Index {
            version: 2,
            entries: parsed.entries.clone(),
            extensions: vec![],
        };
        rewrite.write_path(&index_path, OidKind::Sha1).unwrap();
        let out = Command::new("git")
            .args(["ls-files", "--stage"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(out.status.success());
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains("hello.txt"));
    }

    fn sha1_oid(byte: u8) -> Oid {
        Oid::from_bytes(OidKind::Sha1, &[byte; 20]).unwrap()
    }

    fn sha256_oid(byte: u8) -> Oid {
        Oid::from_bytes(OidKind::Sha256, &[byte; 32]).unwrap()
    }

    fn skip_worktree_entry(path: &str, mode: u32, oid: Oid) -> IndexEntry {
        IndexEntry {
            ctime_sec: 0,
            ctime_nsec: 0,
            mtime_sec: 0,
            mtime_nsec: 0,
            dev: 0,
            ino: 0,
            mode,
            uid: 0,
            gid: 0,
            size: 0,
            oid,
            flags: crate::CE_EXTENDED,
            flags_extended: Some(crate::CE_SKIP_WORKTREE),
            path: path.into(),
        }
    }

    fn raw_index_with_extension(
        version: u32,
        entries: &[IndexEntry],
        ext_sig: [u8; 4],
        ext_payload: &[u8],
        hash_kind: OidKind,
    ) -> Vec<u8> {
        // Serialize entries cleanly via Index::write, strip trailing checksum,
        // splice the raw extension, then append a valid checksum.
        let base = Index {
            version,
            entries: entries.to_vec(),
            extensions: vec![],
        };
        let mut raw = base.write(hash_kind).unwrap();
        let csum_len = hash_kind.digest_len();
        raw.truncate(raw.len() - csum_len);
        raw.extend_from_slice(&ext_sig);
        raw.extend_from_slice(&(ext_payload.len() as u32).to_be_bytes());
        raw.extend_from_slice(ext_payload);
        let fmt = match hash_kind {
            OidKind::Sha1 => arks_hash::ObjectFormat::Sha1,
            OidKind::Sha256 => arks_hash::ObjectFormat::Sha256,
        };
        let digest = arks_hash::hash_container_bytes(fmt, &raw);
        raw.extend_from_slice(digest.as_bytes());
        raw
    }

    #[test]
    fn link_split_index_extension_remains_refused() {
        let raw = raw_index_with_extension(
            2,
            &[sample_entry("a.txt", 0)],
            *b"LINK",
            &[0u8; 20],
            OidKind::Sha1,
        );
        assert!(matches!(
            Index::read(&raw, OidKind::Sha1),
            Err(IndexError::RefusedExtension(msg)) if msg.contains("LINK")
        ));

        let dir = TempDir::new().unwrap();
        let path = dir.path().join("index");
        fs::write(&path, &raw).unwrap();
        assert!(matches!(
            Index::visit_paths_v2_v3(&path, OidKind::Sha1, |_| Ok::<(), ()>(())),
            Err(IndexError::RefusedExtension(msg)) if msg.contains("LINK")
        ));
    }

    #[test]
    fn sdir_roundtrip_sha1_and_sha256_and_extension_order() {
        for (kind, tree_oid, root_oid) in [
            (OidKind::Sha1, sha1_oid(0xaa), sha1_oid(0x11)),
            (OidKind::Sha256, sha256_oid(0xbb), sha256_oid(0x22)),
        ] {
            let mut root_file = sample_entry("README.md", 0);
            root_file.oid = root_oid;
            let sparse_dir = IndexEntry::sparse_dir("docs/".into(), tree_oid);
            assert!(sparse_dir.is_sparse_dir());
            assert!(sparse_dir.is_skip_worktree());
            assert_eq!(sparse_dir.stage(), 0);
            assert_eq!(sparse_dir.mode, crate::MODE_SPARSE_DIR);
            assert_eq!(sparse_dir.flags, crate::CE_EXTENDED);
            assert_eq!(sparse_dir.flags_extended, Some(crate::CE_SKIP_WORKTREE));

            let mut entries = vec![root_file, sparse_dir];
            sort_entries(&mut entries);
            let mut idx = Index {
                version: 2, // auto-upgrades to 3 because sparse
                entries,
                extensions: vec![crate::IndexExtension {
                    signature: *b"REUC",
                    data: vec![1, 2],
                }],
            };
            assert!(idx.has_sparse_dirs());
            assert!(idx.is_sparse());
            // Calling set_sparse_marker(true) twice must never create duplicate SDIR.
            idx.set_sparse_marker(true);
            idx.set_sparse_marker(true);
            assert_eq!(
                idx.extensions
                    .iter()
                    .filter(|e| e.signature == crate::SDIR_SIGNATURE)
                    .count(),
                1
            );

            let ct = crate::CacheTree {
                name: String::new(),
                entry_count: 2,
                oid: Some(tree_oid),
                subtrees: vec![],
            };
            let bytes = idx.write_with_cache_tree(kind, Some(&ct)).unwrap();
            let back = Index::read(&bytes, kind).unwrap();
            assert_eq!(back.version, 3);
            assert!(back.is_sparse());
            assert!(back.has_sparse_dirs());
            assert_eq!(back.entries.len(), 2);
            assert_eq!(back.entries[0].path, "README.md");
            assert_eq!(back.entries[1].path, "docs/");
            assert!(back.entries[1].is_sparse_dir());
            assert!(back.entries[1].is_skip_worktree());
            assert_eq!(back.entries[1].oid, tree_oid);
            // Extension order: REUC -> TREE -> SDIR (0 bytes, exactly once).
            let sigs: Vec<[u8; 4]> = back.extensions.iter().map(|e| e.signature).collect();
            assert_eq!(
                sigs,
                vec![*b"REUC", crate::TREE_SIGNATURE, crate::SDIR_SIGNATURE]
            );
            let sdir = back
                .extensions
                .iter()
                .find(|e| e.signature == crate::SDIR_SIGNATURE)
                .unwrap();
            assert!(sdir.data.is_empty());
        }
    }

    #[test]
    fn sdir_nonzero_payload_is_fail_closed() {
        let raw = raw_index_with_extension(
            3,
            &[sample_entry("a.txt", 0)],
            crate::SDIR_SIGNATURE,
            &[0x01],
            OidKind::Sha1,
        );
        assert!(matches!(
            Index::read(&raw, OidKind::Sha1),
            Err(IndexError::Corrupt(msg)) if msg.contains("SDIR")
        ));

        let dir = TempDir::new().unwrap();
        let path = dir.path().join("index");
        fs::write(&path, &raw).unwrap();
        assert!(matches!(
            Index::visit_paths_v2_v3(&path, OidKind::Sha1, |_| Ok::<(), ()>(())),
            Err(IndexError::Corrupt(msg)) if msg.contains("SDIR")
        ));

        // Non-zero SDIR payload in-memory must also fail-closed on write.
        let bad_idx = Index {
            version: 3,
            entries: vec![sample_entry("a.txt", 0)],
            extensions: vec![crate::IndexExtension {
                signature: crate::SDIR_SIGNATURE,
                data: vec![42],
            }],
        };
        assert!(matches!(
            bad_idx.write(OidKind::Sha1),
            Err(IndexError::Corrupt(msg)) if msg.contains("SDIR")
        ));
    }

    #[test]
    fn invalid_sparse_dir_entries_fail_closed() {
        // 1. Missing trailing '/'.
        let mut missing_slash = IndexEntry::sparse_dir("docs".into(), sha1_oid(0x11));
        assert!(!missing_slash.is_sparse_dir());
        let idx = Index {
            version: 3,
            entries: vec![missing_slash.clone()],
            extensions: vec![],
        };
        assert!(matches!(
            idx.write(OidKind::Sha1),
            Err(IndexError::Corrupt(_))
        ));

        // 2. Root "/" path rejected.
        missing_slash.path = "/".into();
        let idx = Index {
            version: 3,
            entries: vec![missing_slash],
            extensions: vec![],
        };
        assert!(matches!(
            idx.write(OidKind::Sha1),
            Err(IndexError::Corrupt(_))
        ));

        // 3. Missing CE_SKIP_WORKTREE.
        let mut no_skip = IndexEntry::sparse_dir("docs/".into(), sha1_oid(0x22));
        no_skip.flags_extended = Some(crate::CE_INTENT_TO_ADD);
        assert!(!no_skip.is_skip_worktree());
        let idx = Index {
            version: 3,
            entries: vec![no_skip],
            extensions: vec![],
        };
        assert!(matches!(
            idx.write(OidKind::Sha1),
            Err(IndexError::Corrupt(_))
        ));

        // 4. Non-zero stage.
        let mut bad_stage = IndexEntry::sparse_dir("docs/".into(), sha1_oid(0x33));
        bad_stage.flags = crate::CE_EXTENDED | (1 << 12);
        let idx = Index {
            version: 3,
            entries: vec![bad_stage],
            extensions: vec![],
        };
        assert!(matches!(
            idx.write(OidKind::Sha1),
            Err(IndexError::Corrupt(_))
        ));
    }

    #[test]
    fn ce_namemask_extended_entry_byte_layout_and_long_paths() {
        // Short extended entry ("docs/", len 5) MUST encode exact length 5 in CE_NAMEMASK,
        // NOT 0x0fff.
        let entry = IndexEntry::sparse_dir("docs/".into(), sha1_oid(0x55));
        let idx = Index {
            version: 3,
            entries: vec![entry],
            extensions: vec![],
        };
        let bytes = idx.write(OidKind::Sha1).unwrap();
        // Header = 12 bytes; entry starts at 12.
        // Entry layout (SHA-1): 40 stat + 20 oid = 60 bytes -> flags at 12 + 60 = 72..74.
        let flags_raw = u16::from_be_bytes([bytes[72], bytes[73]]);
        assert_eq!(flags_raw, crate::CE_EXTENDED | 5);
        let ext_raw = u16::from_be_bytes([bytes[74], bytes[75]]);
        assert_eq!(ext_raw, crate::CE_SKIP_WORKTREE);
        assert_eq!(&bytes[76..81], b"docs/");
        // Entry size = 64 + 5 + 1 = 70 -> padded to 72 (3 total NULs).
        assert_eq!(&bytes[81..84], &[0, 0, 0]);
        // Followed directly by 0-byte SDIR extension at 12 + 72 = 84.
        assert_eq!(&bytes[84..88], &crate::SDIR_SIGNATURE);
        assert_eq!(&bytes[88..92], &0u32.to_be_bytes());

        // Long path (>= 4095 bytes) encodes CE_NAMEMASK (0x0fff) and scans cleanly to NUL
        // in both Index::read and visit_paths_v2_v3.
        let long_path = format!("{}/leaf.txt", "a".repeat(4100));
        let long_entry = sample_entry(&long_path, 0);
        let long_idx = Index {
            version: 2,
            entries: vec![long_entry],
            extensions: vec![],
        };
        let long_bytes = long_idx.write(OidKind::Sha1).unwrap();
        let long_flags = u16::from_be_bytes([long_bytes[72], long_bytes[73]]);
        assert_eq!(long_flags, crate::CE_EXTENDED | 0x0fff);
        let decoded = Index::read(&long_bytes, OidKind::Sha1).unwrap();
        assert_eq!(decoded.version, 3);
        assert_eq!(decoded.entries[0].path, long_path);

        let dir = TempDir::new().unwrap();
        let path = dir.path().join("index-long");
        fs::write(&path, &long_bytes).unwrap();
        let mut visited = Vec::new();
        let res = Index::visit_paths_v2_v3(&path, OidKind::Sha1, |p| {
            visited.push(std::str::from_utf8(p).unwrap().to_owned());
            Ok::<(), ()>(())
        })
        .unwrap();
        assert_eq!(res, Some(Ok(())));
        assert_eq!(visited, vec![long_path.clone()]);

        // Also test stock-Git-style v2 entry with name_len == 0x0fff and NO CE_EXTENDED.
        let mut raw_v2 = Vec::new();
        raw_v2.extend_from_slice(b"DIRC");
        raw_v2.extend_from_slice(&2u32.to_be_bytes());
        raw_v2.extend_from_slice(&1u32.to_be_bytes());
        let entry_start = raw_v2.len();
        raw_v2.extend_from_slice(&[0u8; 24]); // ctime..ino
        raw_v2.extend_from_slice(&0o100644u32.to_be_bytes());
        raw_v2.extend_from_slice(&[0u8; 12]); // uid..size
        raw_v2.extend_from_slice(sha1_oid(0x77).as_bytes());
        raw_v2.extend_from_slice(&0x0fffu16.to_be_bytes()); // no CE_EXTENDED, name_len == 0x0fff
        raw_v2.extend_from_slice(long_path.as_bytes());
        raw_v2.push(0);
        let consumed = raw_v2.len() - entry_start;
        let pad = (8 - (consumed % 8)) % 8;
        raw_v2.extend(std::iter::repeat_n(0u8, pad));
        let csum = arks_hash::hash_container_bytes(arks_hash::ObjectFormat::Sha1, &raw_v2);
        raw_v2.extend_from_slice(csum.as_bytes());

        let decoded_v2 = Index::read(&raw_v2, OidKind::Sha1).unwrap();
        assert_eq!(decoded_v2.version, 2);
        assert_eq!(decoded_v2.entries[0].path, long_path);
        assert_eq!(decoded_v2.entries[0].flags_extended, None);

        let v2_path = dir.path().join("index-v2-long");
        fs::write(&v2_path, &raw_v2).unwrap();
        let mut visited_v2 = Vec::new();
        let res_v2 = Index::visit_paths_v2_v3(&v2_path, OidKind::Sha1, |p| {
            visited_v2.push(std::str::from_utf8(p).unwrap().to_owned());
            Ok::<(), ()>(())
        })
        .unwrap();
        assert_eq!(res_v2, Some(Ok(())));
        assert_eq!(visited_v2, vec![long_path]);
    }

    #[test]
    fn expand_sparse_recursive_and_noop_on_non_sparse() {
        let mut regular = Index {
            version: 2,
            entries: vec![sample_entry("README.md", 0)],
            extensions: vec![],
        };
        assert!(!regular.is_sparse());
        let mut called = false;
        let expanded = regular
            .expand_sparse(|_| {
                called = true;
                Ok(vec![])
            })
            .unwrap();
        assert!(!expanded);
        assert!(!called);

        let docs_oid = sha1_oid(0x10);
        let guide_oid = sha1_oid(0x20);
        let file_a_oid = sha1_oid(0x31);
        let file_b_oid = sha1_oid(0x32);
        let file_c_oid = sha1_oid(0x33);

        let mut sparse = Index {
            version: 3,
            entries: vec![
                sample_entry("README.md", 0),
                IndexEntry::sparse_dir("docs/".into(), docs_oid),
            ],
            extensions: vec![
                crate::IndexExtension {
                    signature: *b"REUC",
                    data: vec![9],
                },
                crate::IndexExtension {
                    signature: crate::TREE_SIGNATURE,
                    data: vec![0],
                },
                crate::IndexExtension {
                    signature: crate::SDIR_SIGNATURE,
                    data: vec![],
                },
            ],
        };
        let did_expand = sparse
            .expand_sparse(|oid| {
                if *oid == docs_oid {
                    // Deliberately return entries out of sorted order to verify re-sort.
                    Ok(vec![
                        (0o100755, "z.sh".into(), file_c_oid),
                        (crate::MODE_SPARSE_DIR, "guide".into(), guide_oid),
                        (0o100644, "a.md".into(), file_a_oid),
                    ])
                } else if *oid == guide_oid {
                    Ok(vec![(0o100644, "intro.md".into(), file_b_oid)])
                } else {
                    Err(IndexError::Corrupt("unexpected tree oid".into()))
                }
            })
            .unwrap();
        assert!(did_expand);
        assert!(!sparse.is_sparse());
        assert!(!sparse.has_sparse_dirs());
        assert!(entries_sorted(&sparse.entries));
        let paths: Vec<&str> = sparse.entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(
            paths,
            vec!["README.md", "docs/a.md", "docs/guide/intro.md", "docs/z.sh"]
        );
        for e in &sparse.entries[1..] {
            assert_eq!(e.stage(), 0);
            assert!(e.is_skip_worktree());
            assert_eq!(e.flags & crate::CE_EXTENDED, crate::CE_EXTENDED);
            assert_eq!(e.ctime_sec, 0);
            assert_eq!(e.mtime_sec, 0);
            assert_eq!(e.size, 0);
        }
        assert_eq!(sparse.entries[1].oid, file_a_oid);
        assert_eq!(sparse.entries[2].oid, file_b_oid);
        assert_eq!(sparse.entries[3].mode, 0o100755);
        assert_eq!(sparse.entries[3].oid, file_c_oid);
        // SDIR and stale TREE removed; REUC preserved.
        let sigs: Vec<[u8; 4]> = sparse.extensions.iter().map(|e| e.signature).collect();
        assert_eq!(sigs, vec![*b"REUC"]);
    }

    #[test]
    fn collapse_to_sparse_nested_cones_and_lossless_roundtrip() {
        use std::collections::HashMap;

        // Synthetic in-memory tree store keyed by deterministic SHA-1 of tree entries.
        let mut trees: HashMap<Oid, Vec<(u32, String, Oid)>> = HashMap::new();
        let hash_tree = |items: &[(u32, &str, Oid)]| -> Oid {
            let mut buf = Vec::new();
            for (mode, name, oid) in items {
                buf.extend_from_slice(&mode.to_be_bytes());
                buf.extend_from_slice(name.as_bytes());
                buf.push(0);
                buf.extend_from_slice(oid.as_bytes());
            }
            let d = arks_hash::hash_container_bytes(arks_hash::ObjectFormat::Sha1, &buf);
            Oid::from_bytes(OidKind::Sha1, d.as_bytes()).unwrap()
        };

        let mut entries = vec![
            sample_entry("README.md", 0),
            // Out-of-cone top-level directory with tricky sibling names (`docs-extra` vs `docs/`).
            skip_worktree_entry("docs-extra/note.txt", 0o100644, sha1_oid(0x01)),
            skip_worktree_entry("docs/a.md", 0o100644, sha1_oid(0x02)),
            skip_worktree_entry("docs/sub/b.md", 0o100755, sha1_oid(0x03)),
            // Partially in-cone directory: packages/app/ is in cone, packages/lib/ is out of cone.
            sample_entry("packages/README.md", 0),
            sample_entry("packages/app/main.rs", 0),
            skip_worktree_entry("packages/lib/mod.rs", 0o100644, sha1_oid(0x04)),
            skip_worktree_entry("packages/lib/deep/x.rs", 0o100644, sha1_oid(0x05)),
            // Out-of-cone directory containing one dirty (non-skip-worktree) file + one clean subdir.
            sample_entry("vendor/dirty.txt", 0),
            skip_worktree_entry("vendor/clean/a.rs", 0o100644, sha1_oid(0x06)),
            // Out-of-cone directory with an unmerged conflict (stage 2): must NOT collapse.
            {
                let mut e = skip_worktree_entry("conflict/file.txt", 0o100644, sha1_oid(0x07));
                e.flags = crate::CE_EXTENDED | (2 << 12);
                e
            },
        ];
        sort_entries(&mut entries);
        let original_entries = entries.clone();

        let mut idx = Index {
            version: 2,
            entries,
            extensions: vec![crate::IndexExtension {
                signature: crate::TREE_SIGNATURE,
                data: vec![0],
            }],
        };

        // Active cone: packages/app/ (ancestors: packages/).
        let mut build_order: Vec<Vec<String>> = Vec::new();
        let is_sparse = idx
            .collapse_to_sparse(
                |dir| matches!(dir, "packages/" | "packages/app/"),
                |items| {
                    build_order.push(items.iter().map(|(_, n, _)| (*n).to_owned()).collect());
                    let oid = hash_tree(items);
                    let owned = items
                        .iter()
                        .map(|(m, n, o)| (*m, (*n).to_owned(), *o))
                        .collect();
                    trees.insert(oid, owned);
                    Ok(oid)
                },
            )
            .unwrap();

        assert!(is_sparse);
        assert!(idx.is_sparse());
        assert!(idx.has_sparse_dirs());
        assert_eq!(idx.version, 3);
        assert!(entries_sorted(&idx.entries));
        // Stale TREE dropped, 0-byte SDIR attached.
        assert!(
            idx.extensions
                .iter()
                .all(|e| e.signature != crate::TREE_SIGNATURE)
        );
        assert_eq!(
            idx.extensions
                .iter()
                .filter(|e| e.signature == crate::SDIR_SIGNATURE)
                .count(),
            1
        );

        let collapsed_paths: Vec<&str> = idx.entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(
            collapsed_paths,
            vec![
                "README.md",
                "conflict/file.txt",
                "docs-extra/",
                "docs/",
                "packages/README.md",
                "packages/app/main.rs",
                "packages/lib/",
                "vendor/clean/",
                "vendor/dirty.txt",
            ]
        );
        // Bottom-up order: `docs/sub` built before `docs`, `packages/lib/deep` before `packages/lib`.
        let sub_pos = build_order.iter().position(|v| v == &vec!["b.md"]).unwrap();
        let docs_pos = build_order
            .iter()
            .position(|v| v == &vec!["a.md", "sub"])
            .unwrap();
        assert!(sub_pos < docs_pos);

        // Full binary write -> read -> expand_sparse round-trip back to original entries.
        let encoded = idx.write(OidKind::Sha1).unwrap();
        let mut decoded = Index::read(&encoded, OidKind::Sha1).unwrap();
        assert!(decoded.is_sparse());
        let expanded = decoded
            .expand_sparse(|oid| {
                trees
                    .get(oid)
                    .cloned()
                    .ok_or_else(|| IndexError::Corrupt("missing synthetic tree".into()))
            })
            .unwrap();
        assert!(expanded);
        assert!(!decoded.is_sparse());
        assert_eq!(decoded.entries.len(), original_entries.len());
        for (got, want) in decoded.entries.iter().zip(original_entries.iter()) {
            assert_eq!(got.path, want.path);
            assert_eq!(got.mode, want.mode);
            assert_eq!(got.oid, want.oid);
            assert_eq!(got.stage(), want.stage());
            assert_eq!(got.is_skip_worktree(), want.is_skip_worktree());
        }
    }

    #[test]
    fn collapse_to_sparse_reuses_nested_sparse_dir_and_uses_git_tree_order() {
        let existing_sub_oid = sha1_oid(0xaa);
        let file_dash_oid = sha1_oid(0x01);
        let file_zero_oid = sha1_oid(0x02);
        let mut entries = vec![
            skip_worktree_entry("pkg/foo-bar", 0o100644, file_dash_oid),
            IndexEntry::sparse_dir("pkg/foo/".into(), existing_sub_oid),
            skip_worktree_entry("pkg/foo0", 0o100644, file_zero_oid),
        ];
        sort_entries(&mut entries);
        let mut idx = Index {
            version: 3,
            entries,
            extensions: vec![],
        };
        let mut seen_tree_items: Vec<(u32, String, Oid)> = Vec::new();
        let pkg_oid = sha1_oid(0xbb);
        idx.collapse_to_sparse(
            |_| false,
            |items| {
                seen_tree_items = items
                    .iter()
                    .map(|(m, n, o)| (*m, (*n).to_owned(), *o))
                    .collect();
                Ok(pkg_oid)
            },
        )
        .unwrap();
        assert_eq!(idx.entries.len(), 1);
        assert_eq!(idx.entries[0].path, "pkg/");
        assert_eq!(idx.entries[0].oid, pkg_oid);
        // Canonical Git tree sort order: "foo-bar" ('-') < "foo" (dir '/') < "foo0" ('0').
        assert_eq!(
            seen_tree_items,
            vec![
                (0o100644, "foo-bar".into(), file_dash_oid),
                (crate::MODE_SPARSE_DIR, "foo".into(), existing_sub_oid),
                (0o100644, "foo0".into(), file_zero_oid),
            ]
        );
    }

    #[test]
    fn read_rejects_corrupt_sparse_dir_entry() {
        // Hand-craft a v3 index with mode == MODE_SPARSE_DIR but missing trailing '/'.
        let mut raw = Vec::new();
        raw.extend_from_slice(b"DIRC");
        raw.extend_from_slice(&3u32.to_be_bytes());
        raw.extend_from_slice(&1u32.to_be_bytes());
        let entry_start = raw.len();
        raw.extend_from_slice(&[0u8; 24]); // ctime..ino
        raw.extend_from_slice(&crate::MODE_SPARSE_DIR.to_be_bytes());
        raw.extend_from_slice(&[0u8; 12]); // uid..size
        raw.extend_from_slice(sha1_oid(0x44).as_bytes());
        raw.extend_from_slice(&(crate::CE_EXTENDED | 4).to_be_bytes());
        raw.extend_from_slice(&crate::CE_SKIP_WORKTREE.to_be_bytes());
        raw.extend_from_slice(b"docs\0");
        let consumed = raw.len() - entry_start;
        let pad = (8 - (consumed % 8)) % 8;
        raw.extend(std::iter::repeat_n(0u8, pad));
        let csum = arks_hash::hash_container_bytes(arks_hash::ObjectFormat::Sha1, &raw);
        raw.extend_from_slice(csum.as_bytes());

        assert!(matches!(
            Index::read(&raw, OidKind::Sha1),
            Err(IndexError::Corrupt(_))
        ));
    }

    #[test]
    fn visit_paths_v2_v3_returns_none_on_sparse_index() {
        let dir = TempDir::new().unwrap();

        // Case 1: sparse index with a MODE_SPARSE_DIR entry.
        let p1 = dir.path().join("sparse-with-dir");
        let idx1 = Index {
            version: 3,
            entries: vec![
                sample_entry("README.md", 0),
                IndexEntry::sparse_dir("docs/".into(), sha1_oid(0xab)),
            ],
            extensions: vec![],
        };
        idx1.write_path(&p1, OidKind::Sha1).unwrap();
        let r1 = Index::visit_paths_v2_v3(&p1, OidKind::Sha1, |_| Ok::<(), ()>(())).unwrap();
        assert_eq!(r1, None);

        // Case 2: sparse index with NO sparse-dir entries, only the SDIR extension marker.
        let p2 = dir.path().join("sparse-marker-only");
        let mut idx2 = Index {
            version: 3,
            entries: vec![sample_entry("README.md", 0)],
            extensions: vec![],
        };
        idx2.set_sparse_marker(true);
        idx2.write_path(&p2, OidKind::Sha1).unwrap();
        let r2 = Index::visit_paths_v2_v3(&p2, OidKind::Sha1, |_| Ok::<(), ()>(())).unwrap();
        assert_eq!(r2, None);

        // Case 3: regular v3 index with skip-worktree file (NOT sparse index) still visits.
        let p3 = dir.path().join("regular-v3");
        let idx3 = Index {
            version: 3,
            entries: vec![
                sample_entry("README.md", 0),
                skip_worktree_entry("docs/a.md", 0o100644, sha1_oid(0xcd)),
            ],
            extensions: vec![],
        };
        idx3.write_path(&p3, OidKind::Sha1).unwrap();
        let mut visited = Vec::new();
        let r3 = Index::visit_paths_v2_v3(&p3, OidKind::Sha1, |p| {
            visited.push(std::str::from_utf8(p).unwrap().to_owned());
            Ok::<(), ()>(())
        })
        .unwrap();
        assert_eq!(r3, Some(Ok(())));
        assert_eq!(visited, vec!["README.md", "docs/a.md"]);
    }

    #[test]
    fn write_index_locked_increments_lock_creation_counter() {
        let dir = TempDir::new().unwrap();
        let index_path = dir.path().join("index");
        let idx = Index {
            version: 2,
            entries: vec![sample_entry("tracked.txt", 0)],
            extensions: vec![],
        };

        let before = crate::index_lock_creations();
        idx.write_path(&index_path, OidKind::Sha1).unwrap();
        let after = crate::index_lock_creations();
        assert!(
            after > before,
            "expected index_lock_creations to increment ({before} -> {after})"
        );

        let lock = crate::index_lock_path(&index_path);
        fs::write(&lock, b"external\n").unwrap();
        assert!(idx.write_path(&index_path, OidKind::Sha1).is_err());
    }
}
