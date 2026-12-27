//! Tables of the reftable format: what git wrote is read, what is written keeps to the format,
//! and joining the tables loses nothing and disturbs nobody.
//! Cite: <https://git-scm.com/docs/reftable>.
//!
//! The files with logs in `tests/reftable` were written by git 2.56.1, `reftable.blockSize` 512.

use arks_oid::{Oid, OidKind};
use arks_refs::RefsError;
use arks_refs::reftable::{
    DEFAULT_BLOCK_SIZE, LogRecord, LogUpdate, RefRecord, RefValue, ReftableStack, TableReader,
    write_table,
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

fn log(kind: OidKind, name: &str, index: u64, message: &[u8]) -> LogRecord {
    LogRecord {
        refname: name.into(),
        update_index: index,
        update: Some(LogUpdate {
            old_oid: oid(kind, index as usize),
            new_oid: oid(kind, index as usize + 1),
            name: b"n".to_vec(),
            email: b"n@example.com".to_vec(),
            time: 1_700_000_000 + index,
            tz_offset: -330,
            message: message.to_vec(),
        }),
    }
}

fn direct(name: &str, kind: OidKind, n: usize) -> (String, RefValue) {
    (name.to_string(), RefValue::Direct(oid(kind, n)))
}

/// `(ref, zone, message)` of every log record.
fn logs_of(table: &[u8]) -> Vec<(String, i16, Vec<u8>)> {
    let table = TableReader::from_bytes(table.to_vec()).unwrap();
    table.verify().unwrap();
    let logs = table.all_logs().unwrap().into_iter();
    logs.map(|log| {
        let update = log.update.unwrap();
        (log.refname, update.tz_offset, update.message)
    })
    .collect()
}

#[test]
fn logs_that_git_wrote_are_read() {
    let without_index = logs_of(include_bytes!("reftable/logs-without-index.ref"));
    let latin1 = b"commit: caf\xe9 in latin-1\n".to_vec();
    let one = b"commit (initial): one\n".to_vec();
    let mut want = Vec::new();
    for name in ["HEAD", "refs/heads/main"] {
        want.push((name.to_string(), -330, latin1.clone()));
        want.push((name.to_string(), 130, latin1.clone()));
        want.push((name.to_string(), 0, one.clone()));
    }
    assert_eq!(without_index, want);

    let with_index = logs_of(include_bytes!("reftable/logs-with-index.ref"));
    let of_main = with_index.iter().filter(|log| log.0 == "refs/heads/main");
    let of_main: Vec<_> = of_main.map(|log| log.2.clone()).collect();
    assert_eq!(with_index.len(), 22);
    assert_eq!(of_main.len(), 11);
    assert_eq!(of_main[0], b"commit: commit number 8\n");
    assert_eq!(of_main[10], one);
}

/// The first block of such a file is a log block, and nothing in the footer says so.
#[test]
fn tables_of_git_with_nothing_but_logs_are_read() {
    for table in [
        &include_bytes!("reftable/only-logs-sha1.ref")[..],
        include_bytes!("reftable/only-logs-sha256.ref"),
    ] {
        let want = ("HEAD".to_string(), 130, b"reset: moving to HEAD\n".to_vec());
        assert_eq!(logs_of(table), [want]);
        let table = TableReader::from_bytes(table.to_vec()).unwrap();
        assert_eq!(table.footer().log_position, 0);
        assert!(table.all_refs().unwrap().is_empty());
        assert!(table.seek_ref("HEAD").unwrap().is_none());
    }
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

#[test]
fn written_logs_are_read_again() {
    for kind in KINDS {
        for count in [1, 2, 20, 400] {
            for with_ref in [false, true] {
                let refs = [RefRecord {
                    refname: "HEAD".into(),
                    update_index: count,
                    value: RefValue::Symbolic("refs/heads/main".into()),
                }];
                let refs = if with_ref { &refs[..] } else { &[] };
                // One message alone is longer than a block.
                let text = |n: u64| "word ".repeat(if n == 2 { 2000 } else { n as usize % 30 });
                let newest_first = (1..=count).rev();
                let logs: Vec<_> = newest_first
                    .map(|n| log(kind, "HEAD", n, text(n).as_bytes()))
                    .collect();
                let table = write_table(refs, &logs, 1, count, kind, DEFAULT_BLOCK_SIZE).unwrap();
                let reader = TableReader::from_bytes(table).unwrap();
                reader.verify().unwrap();
                assert_eq!(reader.all_logs().unwrap(), logs);
                assert_eq!(reader.all_refs().unwrap(), refs);
                assert_eq!(reader.footer().log_position == 0, !with_ref);
                assert_eq!(reader.footer().log_index_position == 0, count == 1);
            }
        }
    }
}

#[test]
fn a_log_block_with_another_length_is_refused() {
    let table = include_bytes!("reftable/only-logs-sha1.ref");
    for change in [1u8, 0xff] {
        let mut table = table.to_vec();
        table[24 + 3] = table[24 + 3].wrapping_add(change);
        let reader = TableReader::from_bytes(table).unwrap();
        assert!(matches!(reader.all_logs(), Err(RefsError::Corrupt(_))));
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

fn messages(stack: &ReftableStack, name: &str) -> Vec<String> {
    let logs = stack.log_of(name).unwrap().into_iter();
    logs.map(|log| String::from_utf8(log.update.unwrap().message).unwrap())
        .collect()
}

#[test]
fn joining_keeps_logs_and_deletions() {
    let dir = TempDir::new().unwrap();
    let stack = stack(&dir);
    let kind = OidKind::Sha1;
    let main = "refs/heads/main";
    for n in 1..=3 {
        let logs = vec![log(kind, main, n, format!("{n}").as_bytes())];
        let refs = vec![direct(main, kind, n as usize + 1)];
        stack.append_transaction(refs, logs).unwrap();
    }
    let gone = LogRecord {
        update: None,
        ..log(kind, main, 2, b"")
    };
    let only_log = log(kind, "HEAD", 4, b"head");
    stack
        .append_transaction(vec![], vec![gone, only_log])
        .unwrap();
    assert_eq!(messages(&stack, main), ["3", "1"]);
    stack.compact_all().unwrap();
    assert_eq!(stack.table_names().unwrap().len(), 1);
    assert_eq!(messages(&stack, main), ["3", "1"]);
    assert_eq!(messages(&stack, "HEAD"), ["head"]);
    let list = stack.list_refs("refs/").unwrap();
    assert_eq!(list, [(main.to_string(), oid(kind, 4))]);
    stack.verify().unwrap();
    only_the_tables(&stack);
}

/// Who holds `<table>.lock` is joining that table.
#[test]
fn a_locked_table_is_left_alone_and_the_write_counts() {
    let dir = TempDir::new().unwrap();
    let stack = stack(&dir);
    let kind = OidKind::Sha1;
    stack
        .append_transaction(vec![direct("refs/heads/a", kind, 1)], vec![])
        .unwrap();
    let locked = stack.table_names().unwrap()[0].clone();
    let lock = stack.dir().join(format!("{locked}.lock"));
    fs::write(&lock, "").unwrap();
    for name in ["refs/heads/b", "refs/heads/c"] {
        stack.update_checked(name, oid(kind, 2), None).unwrap();
    }
    assert_eq!(stack.list_refs("refs/").unwrap().len(), 3);
    assert_eq!(stack.table_names().unwrap()[0], locked);
    let why = stack.compact_all().unwrap_err();
    assert_eq!(why.to_string(), "unable to compact stack: data is locked");
    assert!(lock.exists());
    assert!(!stack.dir().join("tables.list.lock").exists());

    fs::remove_file(&lock).unwrap();
    // A table of another process that is not in the list yet.
    let other = stack
        .dir()
        .join("0x000000000009-0x000000000009-00000000.ref");
    fs::write(&other, "").unwrap();
    stack.compact_all().unwrap();
    assert_eq!(stack.table_names().unwrap().len(), 1);
    assert_eq!(stack.list_refs("refs/").unwrap().len(), 3);
    fs::remove_file(&other).unwrap();
    only_the_tables(&stack);
}

/// A joined table can have the content, and so the name, of the oldest one.
#[test]
fn a_joined_table_with_the_name_of_an_old_one_stays() {
    let dir = TempDir::new().unwrap();
    let stack = stack(&dir);
    let kind = OidKind::Sha1;
    for n in 1..=3 {
        let refs = vec![direct("refs/heads/main", kind, n)];
        stack.append_transaction(refs, vec![]).unwrap();
    }
    stack.compact_all().unwrap();
    let first = stack.table_names().unwrap()[0].clone();
    let gone = RefRecord {
        refname: "refs/heads/never".into(),
        update_index: 3,
        value: RefValue::Deletion,
    };
    let second = write_table(&[gone], &[], 3, 3, kind, DEFAULT_BLOCK_SIZE).unwrap();
    fs::write(stack.dir().join("second.ref"), second).unwrap();
    fs::write(stack.tables_list_path(), format!("{first}\nsecond.ref\n")).unwrap();
    stack.compact_all().unwrap();
    assert_eq!(stack.table_names().unwrap(), [first]);
    assert_eq!(stack.list_refs("refs/").unwrap().len(), 1);
    only_the_tables(&stack);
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

/// Writers give the lock of the list back while they join.
#[test]
fn writers_at_the_same_time_lose_nothing() {
    let dir = TempDir::new().unwrap();
    let stack = stack(&dir);
    std::thread::scope(|scope| {
        for writer in 0..4 {
            let stack = stack.clone();
            scope.spawn(move || {
                for n in 0..25 {
                    let name = format!("refs/heads/{writer}/{n}");
                    loop {
                        match stack.update_checked(&name, oid(OidKind::Sha1, n), None) {
                            Ok(_) => break,
                            Err(RefsError::LockFailed(_)) => std::thread::yield_now(),
                            Err(why) => panic!("{name}: {why}"),
                        }
                    }
                }
            });
        }
        let stack = stack.clone();
        scope.spawn(move || {
            for _ in 0..200 {
                stack.list_refs("refs/").unwrap();
            }
        });
    });
    assert_eq!(stack.list_refs("refs/heads/").unwrap().len(), 100);
    stack.compact_all().unwrap();
    stack.verify().unwrap();
    only_the_tables(&stack);
}
