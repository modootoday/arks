//! The tree without entries. Git knows it although no object of that name is
//! stored: `git cat-file -t` answers `tree` for its name in every repository,
//! and a commit may name it. The blob without content is not known that way.

use crate::RawObject;
use arks_object::ObjectKind;
use arks_oid::{Oid, OidKind};

/// `git hash-object -t tree /dev/null`
const SHA1: [u8; 20] = [
    0x4b, 0x82, 0x5d, 0xc6, 0x42, 0xcb, 0x6e, 0xb9, 0xa0, 0x60, 0xe5, 0x4b, 0xf8, 0xd6, 0x92, 0x88,
    0xfb, 0xee, 0x49, 0x04,
];

/// The same in a repository with `--object-format=sha256`.
const SHA256: [u8; 32] = [
    0x6e, 0xf1, 0x9b, 0x41, 0x22, 0x5c, 0x53, 0x69, 0xf1, 0xc1, 0x04, 0xd4, 0x5d, 0x8d, 0x85, 0xef,
    0xa9, 0xb0, 0x57, 0xb5, 0x3b, 0x14, 0xb4, 0xb9, 0xb9, 0x39, 0xdd, 0x74, 0xde, 0xcc, 0x53, 0x21,
];

/// Whether `oid` names the tree without entries, in the hash of the name.
pub(crate) fn is(oid: &Oid) -> bool {
    let name: &[u8] = match oid.kind() {
        OidKind::Sha1 => &SHA1,
        OidKind::Sha256 => &SHA256,
    };
    oid.as_bytes() == name
}

pub(crate) fn object() -> RawObject {
    RawObject {
        kind: ObjectKind::Tree,
        payload: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FilesystemGitStore, MemoryObjectStore, ObjectFormat, ObjectStore, StoreError};

    const BOTH: [ObjectFormat; 2] = [ObjectFormat::Sha1, ObjectFormat::Sha256];

    fn name_of(kind: ObjectKind, format: ObjectFormat) -> Oid {
        let payload = Vec::new();
        RawObject { kind, payload }.oid(format).unwrap()
    }

    #[test]
    fn a_store_knows_the_empty_tree_and_not_the_empty_blob() {
        let dir = tempfile::tempdir().unwrap();
        let files = FilesystemGitStore::new(dir.path().join("objects")).unwrap();
        let memory = MemoryObjectStore::new();
        let stores: [&dyn ObjectStore<Error = StoreError>; 2] = [&files, &memory];
        for format in BOTH {
            let (tree, blob) = (
                name_of(ObjectKind::Tree, format),
                name_of(ObjectKind::Blob, format),
            );
            for store in stores {
                assert_eq!(store.get(&tree).unwrap(), object());
                assert!(store.exists(&tree).unwrap());
                assert!(matches!(store.get(&blob), Err(StoreError::NotFound(_))));
                assert!(!store.exists(&blob).unwrap());
            }
            let seen = files.visit_object(&tree, |kind, payload| (kind, payload.len()));
            assert_eq!(seen.unwrap(), (ObjectKind::Tree, 0));
        }
    }

    #[test]
    fn is_stored_tells_whether_its_object_is_there() {
        let dir = tempfile::tempdir().unwrap();
        let mut files = FilesystemGitStore::new(dir.path().join("objects")).unwrap();
        for format in BOTH {
            let tree = name_of(ObjectKind::Tree, format);
            assert!(!files.is_stored(&tree).unwrap());
            assert!(!files.collect_oids().unwrap().contains(&tree));
            files.put(format, &object()).unwrap();
            assert!(files.is_stored(&tree).unwrap());
            assert!(files.collect_oids().unwrap().contains(&tree));
        }
    }
}
