use super::engine::{alnum_score, merge_adjacent};
use super::*;

#[test]
fn date_widths() {
    assert_eq!(date_width("iso"), 25);
    assert_eq!(date_width("relative"), 22);
    assert_eq!(date_width("format:%Y"), 4);
    assert_eq!(date_width("local"), 30);
}

#[test]
fn merge_runs() {
    let e = |lno, s_lno, num, origin| Entry {
        lno,
        s_lno,
        num,
        origin,
        ignored: false,
    };
    let m = merge_adjacent(vec![e(2, 2, 1, 0), e(0, 0, 2, 0), e(3, 9, 1, 0)]);
    assert_eq!(m.len(), 2);
    assert_eq!(m[0].num, 3);
}

#[test]
fn scores() {
    assert_eq!(alnum_score(&[b"alpha\n".to_vec(), b"beta\n".to_vec()]), 10);
}
