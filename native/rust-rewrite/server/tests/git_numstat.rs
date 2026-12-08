#[path = "../src/git_numstat.rs"]
mod git_numstat;

use git_numstat::{
    MAX_NUMSTAT_BYTES, MAX_NUMSTAT_ENTRIES, NumstatEntry, NumstatError, parse_numstat,
};

#[test]
fn empty_and_ordinary_output_preserve_input_order_and_duplicates() {
    assert!(parse_numstat(b"").unwrap().is_empty());
    let rows = parse_numstat(b"12\t2\tfile a\x000\t9\tfile b\x003\t4\tfile a\0").unwrap();
    assert_eq!(
        rows,
        [
            NumstatEntry {
                path: b"file a",
                previous_path: None,
                insertions: 12,
                deletions: 2
            },
            NumstatEntry {
                path: b"file b",
                previous_path: None,
                insertions: 0,
                deletions: 9
            },
            NumstatEntry {
                path: b"file a",
                previous_path: None,
                insertions: 3,
                deletions: 4
            }
        ]
    );
}

#[test]
fn binary_counts_and_renames_keep_opaque_paths() {
    let rows = parse_numstat(
        b"-\t-\tgraphic.gif\x002\t5\t\0old dir\t/file\n\0new dir\n/file\t\xff\0-\t3\t leading tab\tline\n\0",
    )
    .unwrap();
    assert_eq!((rows[0].insertions, rows[0].deletions), (0, 0));
    assert_eq!(rows[1].previous_path, Some(b"old dir\t/file\n".as_slice()));
    assert_eq!(rows[1].path, b"new dir\n/file\t\xff");
    assert_eq!((rows[1].insertions, rows[1].deletions), (2, 5));
    assert_eq!(rows[2].path, b" leading tab\tline\n");
    assert_eq!((rows[2].insertions, rows[2].deletions), (0, 3));
}

#[test]
fn malformed_or_truncated_output_is_not_partially_accepted() {
    for bad in [
        b"\0".as_slice(),
        b"1\t2\tpath",
        b"1\t2\tpath\0\0",
        b"1\t2\tpath\0garbage\0",
        b"1\t2\0",
        b"1\t\tpath\0",
        b"+1\t2\tpath\0",
        b"0\t-2\tpath\0",
        b"1\t0\t\0",
        b"1\t0\t\0old\0",
        b"1\t0\t\0old\0new",
        b"1\t0\t\0\0new\0",
        b"1\t0\t\0old\0\0",
        b":100644 100644 deadbeef deadbeef M\0file\0",
    ] {
        assert_eq!(parse_numstat(bad), Err(NumstatError::Malformed));
    }
}

#[test]
fn counts_are_lossless_at_the_limit_and_overflow_is_refused() {
    let max = 9_007_199_254_740_991;
    let rows = parse_numstat(b"9007199254740991\t000\tf\0").unwrap();
    assert_eq!((rows[0].insertions, rows[0].deletions), (max, 0));
    assert_eq!(
        parse_numstat(b"0\t9007199254740992\tf\0"),
        Err(NumstatError::CountOverflow)
    );
    assert_eq!(
        parse_numstat(b"18446744073709551616\t0\tf\0"),
        Err(NumstatError::CountOverflow)
    );
}

#[test]
fn byte_and_row_ceilings_are_enforced() {
    let prefix = b"1\t0\t";
    let mut exact = prefix.to_vec();
    exact.resize(MAX_NUMSTAT_BYTES - 1, b'x');
    exact.push(0);
    assert_eq!(parse_numstat(&exact).unwrap().len(), 1);
    exact.push(0);
    assert_eq!(parse_numstat(&exact), Err(NumstatError::Limit));

    let mut rows = b"1\t0\tx\0".repeat(MAX_NUMSTAT_ENTRIES);
    assert_eq!(parse_numstat(&rows).unwrap().len(), MAX_NUMSTAT_ENTRIES);
    rows.extend_from_slice(b"1\t0\tx\0");
    assert_eq!(parse_numstat(&rows), Err(NumstatError::Limit));
}
