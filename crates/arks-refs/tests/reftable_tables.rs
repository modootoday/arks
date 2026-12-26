//! Tables of the reftable format keep to the block size that their header names.
//! Cite: <https://git-scm.com/docs/reftable>.

use arks_oid::{Oid, OidKind};
use arks_refs::RefsError;
use arks_refs::reftable::{
    DEFAULT_BLOCK_SIZE, RefRecord, RefValue, ReftableStack, TableReader, write_table,
};
use std::fs;
use tempfile::TempDir;

const KINDS: [OidKind; 2] = [OidKind::Sha1, OidKind::Sha256];

fn oid(kind: OidKind, n: usize) -> Oid {
    let hex = match kind {
        OidKind::Sha1 => format!("{n:040x}"),
        OidKind::Sha256 => format!("{n:064x}"),
    };
    Oid::from_hex(&hex).unwrap()
}

/// The lengths of the ref blocks, read from their headers.
fn ref_block_lengths(table: &[u8]) -> Vec<usize> {
    let reader = TableReader::from_bytes(table.to_vec()).unwrap();
    let block_size = reader.header().block_size as usize;
    let header = reader.header().header_size();
    let end = match reader.footer().ref_index_position {
        0 => header + 1,
        index => index as usize,
    };
    let starts = (0..end).step_by(block_size);
    let blocks = starts.map(|at| if at == 0 { header } else { at });
    // The blocks of an index can stand before the one that the footer names.
    blocks
        .take_while(|at| table[*at] != b'i')
        .map(|at| {
            assert_eq!(table[at], b'r');
            let len = [0, table[at + 1], table[at + 2], table[at + 3]];
            u32::from_be_bytes(len) as usize
        })
        .collect()
}

#[test]
fn no_ref_block_is_longer_than_the_table_says() {
    for kind in KINDS {
        let lengths = [1, 30, 31, 32, 33, 34, 35, 50, 100, 400, 2000].map(|len| (len, 201));
        let counts = [51, 53, 64, 65].map(|count| (50, count));
        for (len, count) in lengths.into_iter().chain(counts) {
            let name = |n: usize| format!("refs/heads/{n:03}-{}", "x".repeat(len));
            let refs = (0..count).map(|n| RefRecord {
                refname: name(n),
                update_index: 1,
                value: RefValue::Direct(oid(kind, n)),
            });
            let refs: Vec<_> = refs.collect();
            let table = write_table(&refs, &[], 1, 1, kind, DEFAULT_BLOCK_SIZE).unwrap();
            let lengths = ref_block_lengths(&table);
            let longest = lengths.iter().max().unwrap();
            assert!(
                *longest <= DEFAULT_BLOCK_SIZE as usize,
                "{len}: {lengths:?}"
            );

            let reader = TableReader::from_bytes(table).unwrap();
            reader.verify().unwrap();
            assert_eq!(reader.all_refs().unwrap(), refs);
            for n in [0, 50, count - 1] {
                let found = reader.seek_ref(&name(n)).unwrap().unwrap();
                assert_eq!(found.value, RefValue::Direct(oid(kind, n)));
            }
        }
    }
}

fn stack(dir: &TempDir) -> ReftableStack {
    let stack = ReftableStack::open(dir.path().join("reftable"), OidKind::Sha1);
    stack.init().unwrap();
    stack
}

fn files(stack: &ReftableStack) -> Vec<String> {
    let entries = fs::read_dir(stack.dir()).unwrap();
    let mut names: Vec<_> = entries
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// The list and the tables that it names, and nothing else.
fn only_the_tables(stack: &ReftableStack) {
    let mut want = stack.table_names().unwrap();
    want.push("tables.list".into());
    assert_eq!(files(stack), want);
}

/// git ends with "entry too large" and changes nothing.
#[test]
fn a_ref_that_fits_into_no_block_is_refused() {
    let dir = TempDir::new().unwrap();
    let stack = stack(&dir);
    let kind = OidKind::Sha1;
    stack
        .update_checked("refs/heads/a", oid(kind, 1), None)
        .unwrap();
    let before = files(&stack);
    let name = format!("refs/heads/{}", "x/".repeat(2100) + "x");
    let why = stack.update_checked(&name, oid(kind, 1), None).unwrap_err();
    assert!(matches!(why, RefsError::TooLarge), "{why}");
    assert_eq!(files(&stack), before);
}

/// `blocks-too-long.ref` was written by arks 1.3.16: `HEAD`, `main` and 70 branches with names of
/// 54 characters. Its header says 4096, its first block is longer, and git lists 63 refs.
#[test]
fn a_table_with_a_block_too_long_is_written_anew() {
    for by_a_write in [true, false] {
        let dir = TempDir::new().unwrap();
        let stack = stack(&dir);
        let table = include_bytes!("reftable/blocks-too-long.ref");
        fs::write(stack.dir().join("old.ref"), table).unwrap();
        fs::write(stack.tables_list_path(), "old.ref\n").unwrap();
        let before = stack.list_refs("refs/heads/").unwrap();
        assert_eq!(before.len(), 71);
        let why = stack.verify().unwrap_err().to_string();
        assert!(why.contains("longer than the block size"), "{why}");
        if by_a_write {
            let new = oid(OidKind::Sha1, 1);
            stack.update_checked("refs/tags/one", new, None).unwrap();
        } else {
            stack.compact_all().unwrap();
        }
        stack.verify().unwrap();
        assert_eq!(stack.list_refs("refs/heads/").unwrap(), before);
        only_the_tables(&stack);
    }
}
