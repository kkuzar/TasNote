#![allow(clippy::single_range_in_vec_init)] // Expected match lists with one range are intended.

use super::*;
use std::{
    io::Write as _,
    os::unix::fs::PermissionsExt,
    sync::atomic::AtomicBool,
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;

/// Small deterministic generator (xorshift64*), so failures replay.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) % n.max(1)
    }

    fn text(&mut self, max: u64) -> String {
        const ALPHABET: &[u8] = b"ab\n\r xyz\n";
        (0..1 + self.below(max))
            .map(|_| ALPHABET[self.below(ALPHABET.len() as u64) as usize] as char)
            .collect()
    }
}

fn write(content: &[u8]) -> (TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file.txt");
    fs::write(&path, content).unwrap();
    (dir, path)
}

/// Opens `content` with a small checkpoint so tests cross many chunks; `spawn = false` keeps the index idle.
fn open(content: &[u8], chunk: u64, spawn: bool) -> (TempDir, Buffer) {
    let (dir, path) = write(content);
    let buffer = Buffer::open_with(&path, chunk, spawn).unwrap();
    (dir, buffer)
}

fn finish(b: &Buffer) {
    if b.index.spawned() {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !b.lines_complete() {
            assert!(Instant::now() < deadline, "line index did not complete");
            thread::sleep(Duration::from_millis(1));
        }
    } else {
        while b.index.step() {}
    }
}

fn all(b: &Buffer) -> Vec<u8> {
    b.read(0..b.len()).into_owned()
}

fn naive_line_of(data: &[u8], offset: usize) -> u64 {
    newlines(&data[..offset])
}

fn naive_line_start(data: &[u8], line: u64) -> Option<u64> {
    if line == 0 {
        return Some(0);
    }
    memchr::memchr_iter(b'\n', data)
        .nth(line as usize - 1)
        .map(|p| p as u64 + 1)
}

fn no_cancel() -> AtomicBool {
    AtomicBool::new(false)
}

fn query(p: &str, regex: bool, case: bool) -> Query {
    Query::new(p, regex, case).unwrap()
}

fn find_all(b: &Buffer, q: &Query, from: u64) -> Vec<Range<u64>> {
    let mut out = Vec::new();
    assert!(b.find(
        q,
        from,
        &no_cancel(),
        |_| {},
        |r| {
            out.push(r);
            true
        }
    ));
    out
}

fn dir_entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

// ---- Piece table ----

#[test]
fn random_edits_match_a_vec_model() {
    for seed in 1..=60u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let init = rng.text(300).into_bytes();
        let chunk = 1 + rng.below(9);
        let (_dir, mut b) = open(&init, chunk, false);
        let mut model = init.clone();
        let (mut undo, mut redo): (Vec<Vec<u8>>, Vec<Vec<u8>>) = (Vec::new(), Vec::new());
        for step in 0..300 {
            if step == 150 {
                finish(&b); // The first half runs with an idle index: unknown counts, estimates.
            }
            let len = model.len() as u64;
            let a = rng.below(len + 1);
            let z = a + rng.below(len - a + 1);
            let before = model.clone();
            let edit = match rng.below(10) {
                0..=3 => {
                    let t = rng.text(20);
                    b.insert(a, &t);
                    model.splice(a as usize..a as usize, t.bytes());
                    true
                }
                4 | 5 if z > a => {
                    b.delete(a..z);
                    model.drain(a as usize..z as usize);
                    true
                }
                6 => {
                    let t = rng.text(5);
                    b.replace(a..z, &t);
                    model.splice(a as usize..z as usize, t.bytes());
                    true
                }
                7 => {
                    assert_eq!(b.undo(), !undo.is_empty());
                    if let Some(m) = undo.pop() {
                        redo.push(std::mem::replace(&mut model, m));
                    }
                    false
                }
                8 => {
                    assert_eq!(b.redo(), !redo.is_empty());
                    if let Some(m) = redo.pop() {
                        undo.push(std::mem::replace(&mut model, m));
                    }
                    false
                }
                9 => {
                    let t = rng.text(5);
                    b.transaction(|b| {
                        b.insert(a, &t);
                        b.delete(0..1);
                    });
                    model.splice(a as usize..a as usize, t.bytes());
                    model.remove(0);
                    true
                }
                _ => false,
            };
            // Each edit is one undo step in the buffer, even when the bytes did not change.
            if edit {
                undo.push(before);
                redo.clear();
            }
            assert_eq!(b.len(), model.len() as u64, "seed {seed} step {step}");
            assert_eq!(all(&b), model, "seed {seed} step {step}");
            assert_eq!(b.edited(), !undo.is_empty(), "seed {seed} step {step}");
            let (r0, r1) = (rng.below(len + 1), rng.below(len + 1));
            let (r0, r1) = (r0.min(r1).min(b.len()), r0.max(r1).min(b.len()));
            assert_eq!(&*b.read(r0..r1), &model[r0 as usize..r1 as usize]);

            let off = rng.below(b.len() + 1);
            let pos = b.line_of(off);
            if b.lines_complete() {
                assert!(pos.exact);
            }
            if pos.exact {
                assert_eq!(
                    pos.line,
                    naive_line_of(&model, off as usize),
                    "seed {seed} step {step} off {off}"
                );
            }
            if b.lines_complete() {
                let total = newlines(&model);
                assert_eq!(
                    b.line_count(),
                    LinePos {
                        line: total + 1,
                        exact: true
                    }
                );
                let n = rng.below(total + 2);
                assert_eq!(
                    b.offset_of_line(n),
                    naive_line_start(&model, n),
                    "seed {seed} step {step} line {n}"
                );
            }
        }
    }
}

#[test]
fn typing_extends_one_piece_and_undoes_per_key() {
    let (_dir, mut b) = open(b"hello", CHECKPOINT_FOR_TESTS, true);
    for (i, c) in "abc".chars().enumerate() {
        b.insert(5 + i as u64, &c.to_string());
    }
    assert_eq!(b.pieces.len(), 2);
    assert_eq!(all(&b), b"helloabc");
    assert!(b.undo());
    assert_eq!(all(&b), b"helloab");
    assert!(b.redo());
    assert_eq!(all(&b), b"helloabc");
}

#[test]
fn transaction_is_one_undo_step() {
    let (_dir, mut b) = open(b"one two", CHECKPOINT_FOR_TESTS, true);
    b.transaction(|b| {
        b.replace(0..3, "1");
        b.transaction(|b| b.insert(0, ">"));
        b.delete(b.len() - 1..b.len());
    });
    assert_eq!(all(&b), b">1 tw");
    assert!(b.undo());
    assert_eq!(all(&b), b"one two");
    assert!(!b.edited());
    assert!(!b.undo());
}

#[test]
#[should_panic(expected = "out of")]
fn edit_out_of_range_panics() {
    let (_dir, mut b) = open(b"abc", CHECKPOINT_FOR_TESTS, true);
    b.delete(2..4);
}

const CHECKPOINT_FOR_TESTS: u64 = 4;

// ---- Line index ----

#[test]
fn line_index_is_exact_against_naive() {
    let cases: &[&[u8]] = &[
        b"",
        b"a",
        b"\n",
        b"\n\n\n",
        b"a\nb",
        b"a\nb\n",
        b"one\r\ntwo\r\nthree",
        b"x\r\n\r\n\r\ny",
        b"long line without newline at the end, long enough to cross chunks",
    ];
    for &data in cases {
        for chunk in [1, 2, 3, 7, index::CHECKPOINT] {
            let (_dir, b) = open(data, chunk, false);
            finish(&b);
            assert_eq!(b.lines_progress(), (data.len() as u64, data.len() as u64));
            for off in 0..=data.len() {
                let pos = b.line_of(off as u64);
                assert_eq!(
                    pos,
                    LinePos {
                        line: naive_line_of(data, off),
                        exact: true
                    },
                    "{data:?} chunk {chunk} off {off}"
                );
            }
            let total = newlines(data);
            assert_eq!(b.line_count().line, total + 1);
            for n in 0..=total + 2 {
                assert_eq!(
                    b.offset_of_line(n),
                    naive_line_start(data, n),
                    "{data:?} chunk {chunk} line {n}"
                );
            }
            // Round trip: every line start maps back to its line.
            for n in 0..=total {
                let start = b.offset_of_line(n).unwrap();
                assert_eq!(b.line_of(start).line, n);
            }
        }
    }
}

#[test]
fn approximate_lines_before_completion_stay_in_bounds() {
    // 1000 lines of 10 bytes: the density estimate should be close.
    let data = b"123456789\n".repeat(1000);
    let (_dir, b) = open(&data, 64, false);
    assert_eq!(b.lines_progress(), (0, data.len() as u64));
    assert!(!b.lines_complete());
    assert_eq!(b.offset_of_line(1), None);
    assert!(!b.line_of(5000).exact);
    for _ in 0..10 {
        b.index.step();
    }
    let (scanned, total) = b.lines_progress();
    assert_eq!((scanned, total), (640, 10_000));
    let known = naive_line_of(&data, scanned as usize);
    for off in (0..=data.len() as u64).step_by(37) {
        let pos = b.line_of(off);
        let truth = naive_line_of(&data, off as usize);
        if off <= scanned {
            assert_eq!(
                pos,
                LinePos {
                    line: truth,
                    exact: true
                }
            );
        } else {
            assert!(!pos.exact);
            assert!(
                pos.line >= known && pos.line <= known + (off - scanned),
                "off {off}: {}",
                pos.line
            );
            assert!(
                pos.line.abs_diff(truth) <= truth / 20 + 1,
                "off {off}: {} vs {truth}",
                pos.line
            );
        }
    }
    finish(&b);
    assert_eq!(
        b.line_of(5000),
        LinePos {
            line: 500,
            exact: true
        }
    );
}

#[test]
fn edits_adjust_line_results() {
    let data = b"l0\nl1\nl2\nl3\nl4\n".repeat(20);
    let (_dir, mut b) = open(&data, 8, true);
    finish(&b);
    b.insert(3, "new\nlines\n");
    b.delete(40..52);
    let model = all(&b);
    for off in 0..=model.len() {
        assert_eq!(b.line_of(off as u64).line, naive_line_of(&model, off));
    }
    for n in 0..=newlines(&model) + 1 {
        assert_eq!(b.offset_of_line(n), naive_line_start(&model, n));
    }
}

// ---- Visible window ----

#[test]
fn lines_at_caps_long_lines_and_strips_crlf() {
    let long = "x".repeat(25_000);
    let data = format!("short\n{long}\r\nend");
    for spawn in [true, false] {
        let (_dir, b) = open(data.as_bytes(), 1024, spawn);
        if spawn {
            finish(&b);
        }
        let lines = b.lines_at(0, 10, 100);
        assert_eq!(lines.len(), 3);
        assert_eq!(
            (lines[0].start, lines[0].len, &lines[0].text[..]),
            (0, 5, &b"short"[..])
        );
        assert_eq!(
            (lines[1].start, lines[1].len, lines[1].text.len()),
            (6, 25_000, 100)
        );
        assert!(lines[1].is_long() && !lines[0].is_long());
        assert_eq!(lines[1].rest(), 24_900);
        assert_eq!(
            (lines[2].start, &lines[2].text[..], lines[2].rest()),
            (25_008, &b"end"[..], 0)
        );
        // From the middle of the long line: the window starts at that line.
        let mid = b.lines_at(12_345, 2, 10);
        assert_eq!(mid.iter().map(|l| l.start).collect::<Vec<_>>(), [6, 25_008]);
    }
}

#[test]
fn lines_at_uses_the_index_for_lines_longer_than_the_scan_window() {
    let long = "y".repeat(3 * LINE_SCAN as usize);
    let data = format!("a\n{long}\nb\n");
    let (_dir, b) = open(data.as_bytes(), 4096, true);
    finish(&b);
    let lines = b.lines_at(2 * LINE_SCAN, 5, 8);
    assert_eq!(lines.len(), 3);
    assert_eq!(
        (lines[0].start, lines[0].len, &lines[0].text[..]),
        (2, 3 * LINE_SCAN, &b"yyyyyyyy"[..])
    );
    assert_eq!((&lines[1].text[..], lines[2].len), (&b"b"[..], 0));
}

#[test]
fn lines_before_the_index_scan_at_most_the_window() {
    // One line of 3 scan windows, then a short one; the index has not started.
    let long = "y".repeat(3 * LINE_SCAN as usize);
    let data = format!("{long}\nb");
    let (_dir, b) = open(data.as_bytes(), CHECKPOINT_FOR_TESTS, false);
    assert!(!b.lines_complete());
    // The end is past the window: unknown, so the line runs to the end of the text.
    let lines = b.lines_at(0, 5, 4);
    assert_eq!(lines.len(), 1);
    assert_eq!((lines[0].start, lines[0].len), (0, b.len()));
    // The start is past the window: the window edge stands in for it.
    let at = 2 * LINE_SCAN + 7;
    assert_eq!(b.lines_at(at, 1, 4)[0].start, at - LINE_SCAN);
    // Once the index is complete, both are exact.
    finish(&b);
    let lines = b.lines_at(at, 5, 4);
    assert_eq!(lines.len(), 2);
    assert_eq!((lines[0].start, lines[0].len), (0, 3 * LINE_SCAN));
    assert_eq!(&lines[1].text[..], b"b");
}

#[test]
fn empty_file_has_one_empty_line_and_accepts_edits() {
    let (_dir, mut b) = open(b"", CHECKPOINT_FOR_TESTS, true);
    finish(&b);
    assert!(b.is_empty() && !b.edited());
    assert_eq!(
        b.lines_at(0, 10, 10),
        [LineSlice {
            start: 0,
            len: 0,
            text: vec![]
        }]
    );
    assert_eq!(
        b.line_count(),
        LinePos {
            line: 1,
            exact: true
        }
    );
    b.insert(0, "hi\n");
    assert_eq!(all(&b), b"hi\n");
    assert_eq!(b.lines_at(0, 10, 10).len(), 2);
}

#[test]
fn open_rejects_a_directory() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        Buffer::open(dir.path()).err().unwrap().kind(),
        io::ErrorKind::InvalidInput
    );
}

// ---- Sniff ----

#[test]
fn sniff_cases() {
    let text = |encoding, line_ending| Kind::Text {
        encoding,
        line_ending,
    };
    assert_eq!(sniff(b""), text(Encoding::Utf8, LineEnding::None));
    assert_eq!(sniff(b"a\nb\n"), text(Encoding::Utf8, LineEnding::Lf));
    assert_eq!(sniff(b"a\r\nb\r\n"), text(Encoding::Utf8, LineEnding::Crlf));
    assert_eq!(sniff(b"a\rb\r"), text(Encoding::Utf8, LineEnding::Cr));
    assert_eq!(sniff(b"a\r\nb\n"), text(Encoding::Utf8, LineEnding::Mixed));
    assert_eq!(
        sniff(b"\xEF\xBB\xBFhi\n"),
        text(Encoding::Utf8Bom, LineEnding::Lf)
    );
    assert_eq!(
        sniff(b"\xFF\xFEh\0i\0\r\0\n\0"),
        text(Encoding::Utf16Le, LineEnding::Crlf)
    );
    assert_eq!(
        sniff(b"\xFE\xFF\0h\0\n"),
        text(Encoding::Utf16Be, LineEnding::Lf)
    );
    assert_eq!(sniff(b"ELF\0\x01\x02"), Kind::Binary);
    // A NUL after the first 8 KB is not seen; a `\r` cut at the window end is not a CR ending.
    let mut late = vec![b'a'; SNIFF_LEN - 1];
    late.extend_from_slice(b"\r\n\0");
    assert_eq!(sniff(&late), text(Encoding::Utf8, LineEnding::None));
    let (_dir, b) = open(b"x\r\ny\r\n", CHECKPOINT_FOR_TESTS, true);
    assert_eq!(b.kind(), text(Encoding::Utf8, LineEnding::Crlf));
}

// ---- Find ----

#[test]
fn find_across_chunk_boundaries() {
    let data = b"..needle..NEEDLE...nee\ndle..needle";
    let (_dir, b) = open(data, CHECKPOINT_FOR_TESTS, true);
    let q = query("needle", false, true);
    for chunk in 1..=12 {
        let mut found = Vec::new();
        assert!(b.find_chunked(
            &q,
            0,
            chunk,
            8,
            &no_cancel(),
            |_| {},
            |r| {
                found.push(r);
                true
            }
        ));
        assert_eq!(found, [2..8, 28..34], "chunk {chunk}");
    }
}

#[test]
fn find_across_the_real_4_mib_boundary() {
    let mut data = vec![b'a'; FIND_CHUNK as usize - 3];
    data.extend_from_slice(b"needle");
    data.extend(vec![b'b'; 100]);
    let (_dir, b) = open(&data, index::CHECKPOINT, true);
    let start = FIND_CHUNK - 3;
    assert_eq!(
        find_all(&b, &query("needle", false, true), 0),
        [start..start + 6]
    );
}

#[test]
fn find_regex_case_and_from() {
    let (_dir, b) = open(b"Foo foo FOO\nfoo1 bar22\nfoo", CHECKPOINT_FOR_TESTS, true);
    assert_eq!(
        find_all(&b, &query("foo", false, true), 0),
        [4..7, 12..15, 23..26]
    );
    assert_eq!(find_all(&b, &query("foo", false, false), 0).len(), 5);
    assert_eq!(
        find_all(&b, &query("foo", false, false), 5),
        [8..11, 12..15, 23..26]
    );
    assert_eq!(
        find_all(&b, &query(r"[a-z]+\d+", true, true), 0),
        [12..16, 17..22]
    );
    assert_eq!(find_all(&b, &query("^foo$", true, true), 0), [23..26]);
    assert_eq!(find_all(&b, &query("a.c", false, true), 0), []); // A literal: `.` is not a wildcard.
    assert!(Query::new("(", true, true).is_err());
    // `^` keeps its real context at chunk starts: no false line start mid-line.
    let mut found = Vec::new();
    b.find_chunked(
        &query("^oo", true, true),
        0,
        5,
        8,
        &no_cancel(),
        |_| {},
        |r| {
            found.push(r);
            true
        },
    );
    assert_eq!(found, []);
}

#[test]
fn find_runs_on_the_edited_view_and_counts() {
    let (_dir, mut b) = open(b"alpha beta", CHECKPOINT_FOR_TESTS, true);
    b.insert(5, " ne");
    b.insert(0, "edle ");
    b.insert(b.len(), " needle"); // "edle alpha ne beta needle"
    let q = query("needle", false, true);
    assert_eq!(find_all(&b, &q, 0), [b.len() - 6..b.len()]);
    let spans = query("alpha ne", false, true);
    assert_eq!(find_all(&b, &spans, 0).len(), 1); // "alpha" + inserted " ne".
    assert_eq!(
        b.count_matches(&query("a", false, true), &no_cancel(), |_| {}),
        Some(3)
    );
}

#[test]
fn find_cancel_and_stop() {
    let data = b"x".repeat(100);
    let (_dir, b) = open(&data, CHECKPOINT_FOR_TESTS, true);
    let q = query("x", false, true);
    let canceled = AtomicBool::new(true);
    assert!(!b.find(
        &q,
        0,
        &canceled,
        |_| {},
        |_| panic!("no match after cancel")
    ));
    assert_eq!(b.count_matches(&q, &canceled, |_| {}), None);
    // Cancel from progress after the first chunk.
    let cancel = AtomicBool::new(false);
    let mut seen = 0;
    let mut reports = Vec::new();
    let done = b.find_chunked(
        &q,
        0,
        10,
        4,
        &cancel,
        |p| {
            reports.push(p);
            cancel.store(true, Relaxed);
        },
        |_| {
            seen += 1;
            true
        },
    );
    assert!(!done);
    assert_eq!((seen, reports), (10, vec![10]));
    // `on_match` returning false stops the search.
    let mut first = None;
    assert!(!b.find(
        &q,
        0,
        &no_cancel(),
        |_| {},
        |r| {
            first = Some(r);
            false
        }
    ));
    assert_eq!(first, Some(0..1));
}

#[test]
fn replace_all_is_one_undo_step() {
    let (_dir, mut b) = open(b"cat dog cat\ncat", CHECKPOINT_FOR_TESTS, true);
    finish(&b);
    let q = query("cat", false, true);
    assert_eq!(b.count_matches(&q, &no_cancel(), |_| {}), Some(3));
    assert_eq!(
        b.replace_all(&q, "lion\n", &no_cancel(), |_| {}),
        Replaced::Done(3)
    );
    assert_eq!(all(&b), b"lion\n dog lion\n\nlion\n");
    assert_eq!(b.line_count().line, 5);
    assert_eq!(b.offset_of_line(2), Some(15));
    assert_eq!(b.add.len(), 5, "the replacement is stored once");
    assert!(b.undo());
    assert_eq!(all(&b), b"cat dog cat\ncat");
    assert!(!b.undo());
    assert_eq!(
        b.replace_all(&q, "", &AtomicBool::new(true), |_| {}),
        Replaced::Canceled
    );
    assert_eq!(
        b.replace_all(&query("zebra", false, true), "x", &no_cancel(), |_| {}),
        Replaced::Done(0)
    );
    assert!(!b.edited());
}

#[test]
fn replace_all_refuses_more_matches_than_the_cap() {
    let (_dir, mut b) = open(b"a a a a a", CHECKPOINT_FOR_TESTS, true);
    let q = query("a", false, true);
    let mut seen = 0;
    let result = b.replace_all_capped(&q, "b", 3, &no_cancel(), |_| seen += 1);
    assert_eq!(result, Replaced::TooMany);
    assert_eq!(all(&b), b"a a a a a", "unchanged");
    assert!(!b.edited() && !b.undo());
    // Exactly at the cap is fine.
    let (_dir, mut b) = open(b"a a a", CHECKPOINT_FOR_TESTS, true);
    assert_eq!(
        b.replace_all_capped(&q, "b", 3, &no_cancel(), |_| {}),
        Replaced::Done(3)
    );
    assert_eq!(all(&b), b"b b b");
}

#[test]
fn find_stops_inside_a_chunk_once_canceled() {
    // All 100 matches are in one chunk: a cancel from the first match stops the rest.
    let data = b"x".repeat(100);
    let (_dir, b) = open(&data, CHECKPOINT_FOR_TESTS, true);
    let cancel = AtomicBool::new(false);
    let mut seen = 0;
    let done = b.find(
        &query("x", false, true),
        0,
        &cancel,
        |_| {},
        |_| {
            seen += 1;
            cancel.store(true, Relaxed);
            true
        },
    );
    assert!(!done);
    assert_eq!(seen, 1);
}

// ---- Save and disk changes ----

#[test]
fn save_round_trip_keeps_permissions_and_leaves_no_temp_file() {
    let (dir, path) = write(b"first line\nsecond line\n");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
    let mut b = Buffer::open(&path).unwrap();
    b.replace(0..5, "1st");
    b.insert(b.len(), "third\n");
    let mut reported = 0;
    b.save(&no_cancel(), |n| reported = n).unwrap();
    let expected = b"1st line\nsecond line\nthird\n";
    assert_eq!(reported, expected.len() as u64);
    assert_eq!(fs::read(&path).unwrap(), expected);
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o640
    );
    assert_eq!(dir_entries(dir.path()), ["file.txt"]);
    assert!(!b.edited() && !b.undo() && !b.changed_on_disk());
    assert!(b.add.is_empty());
    assert_eq!(all(&b), expected);
    finish(&b);
    assert_eq!(b.line_count().line, 4);
    // Delete everything and save an empty file.
    b.delete(0..b.len());
    b.save(&no_cancel(), |_| {}).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"");
    assert!(b.is_empty() && !b.edited());
}

#[test]
fn save_without_edits_is_a_no_op() {
    let (_dir, path) = write(b"same");
    let mtime = fs::metadata(&path).unwrap().modified().unwrap();
    let mut b = Buffer::open(&path).unwrap();
    b.insert(0, "x");
    b.undo();
    let mut called = false;
    b.save(&no_cancel(), |_| called = true).unwrap();
    assert!(!called);
    assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), mtime);
}

#[test]
fn failed_save_keeps_the_original() {
    let (dir, path) = write(b"original");
    let mut b = Buffer::open(&path).unwrap();
    b.insert(0, "edited ");
    // A read-only directory: the temp file cannot be created.
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o555)).unwrap();
    let err = b.save(&no_cancel(), |_| {}).unwrap_err();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(fs::read(&path).unwrap(), b"original");
    assert!(b.edited());
    // Cancel while writing: original untouched, temp file removed, edits still there.
    let cancel = AtomicBool::new(true);
    assert_eq!(
        b.save(&cancel, |_| {}).unwrap_err().kind(),
        io::ErrorKind::Interrupted
    );
    assert_eq!(fs::read(&path).unwrap(), b"original");
    assert_eq!(dir_entries(dir.path()), ["file.txt"]);
    assert_eq!(all(&b), b"edited original");
    b.save(&no_cancel(), |_| {}).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"edited original");
}

#[test]
fn free_space_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    assert!(sys::available_space(dir.path()).unwrap() > 0);
    assert!(sys::available_space(&dir.path().join("missing")).is_err());
}

#[test]
fn changed_on_disk_detects_length_mtime_replace_and_delete() {
    let (_dir, path) = write(b"abc");
    let b = Buffer::open(&path).unwrap();
    assert!(!b.changed_on_disk());
    assert_eq!(b.disk_change(), None);
    let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_modified(SystemTime::now() + Duration::from_secs(60))
        .unwrap();
    assert!(b.changed_on_disk(), "mtime");
    assert_eq!(b.disk_change(), Some(DiskChange::InPlace), "mtime");

    let b = Buffer::open(&path).unwrap();
    fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"d")
        .unwrap();
    assert!(b.changed_on_disk(), "length");
    assert_eq!(b.disk_change(), Some(DiskChange::InPlace), "length");

    let b = Buffer::open(&path).unwrap();
    let other = path.with_extension("new");
    fs::write(&other, b"wxyz").unwrap(); // Same length and mtime: only the inode differs.
    let mtime = fs::metadata(&path).unwrap().modified().unwrap();
    fs::File::options()
        .write(true)
        .open(&other)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
    fs::rename(&other, &path).unwrap();
    assert!(b.changed_on_disk(), "inode");
    assert_eq!(b.disk_change(), Some(DiskChange::Replaced), "inode");
    assert_eq!(
        all(&b),
        b"abcd",
        "the old mapping stays readable after a rename"
    );

    fs::remove_file(&path).unwrap();
    assert!(b.changed_on_disk(), "deleted");
    assert_eq!(b.disk_change(), Some(DiskChange::Gone), "deleted");
}

#[test]
fn write_to_never_touches_the_mapped_file() {
    let (dir, path) = write(b"original text");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
    let mut b = Buffer::open(&path).unwrap();
    b.replace(0..8, "edited");
    let err = b.write_to(&path, &no_cancel(), |_| {}).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    // A hard link is the same file too.
    let link = dir.path().join("link.txt");
    fs::hard_link(&path, &link).unwrap();
    let err = b.write_to(&link, &no_cancel(), |_| {}).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    fs::remove_file(&link).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"original text");
    assert_eq!(all(&b), b"edited text", "the mapping is intact");

    // A new file gets the text and the permissions of the open file.
    let copy = dir.path().join("copy.txt");
    let mut reported = 0;
    b.write_to(&copy, &no_cancel(), |n| reported = n).unwrap();
    assert_eq!(fs::read(&copy).unwrap(), b"edited text");
    assert_eq!(reported, 11);
    assert_eq!(
        fs::metadata(&copy).unwrap().permissions().mode() & 0o777,
        0o640
    );
    // An existing other file is replaced whole, with no temp file left; the buffer is unchanged.
    fs::write(&copy, b"a much longer old content than the text").unwrap();
    b.write_to(&copy, &no_cancel(), |_| {}).unwrap();
    assert_eq!(fs::read(&copy).unwrap(), b"edited text");
    assert_eq!(dir_entries(dir.path()), ["copy.txt", "file.txt"]);
    assert!(b.edited() && !b.changed_on_disk());
    // A file that replaced the open one (new inode) can be written over.
    fs::rename(&copy, &path).unwrap();
    assert_eq!(b.disk_change(), Some(DiskChange::Replaced));
    b.write_to(&path, &no_cancel(), |_| {}).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"edited text");
}

#[test]
fn save_through_a_symlink_keeps_the_link() {
    let (dir, path) = write(b"target text");
    let link = dir.path().join("link.txt");
    std::os::unix::fs::symlink(&path, &link).unwrap();
    let mut b = Buffer::open(&link).unwrap();
    b.insert(0, "new ");
    b.save(&no_cancel(), |_| {}).unwrap();
    assert!(
        fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(fs::read(&path).unwrap(), b"new target text");
    assert_eq!(dir_entries(dir.path()), ["file.txt", "link.txt"]);
    assert_eq!(all(&b), b"new target text");
    assert!(!b.changed_on_disk());
}

// ---- Benchmark ----

#[test]
#[ignore = "writes a 2 GiB file; run: cargo test -p tas-buffer --release -- --ignored --nocapture"]
fn benchmark_two_gib_file() {
    const LINE: &[u8; 64] = b"0123456789 abcdefghij ABCDEFGHIJ 0123456789 abcdefghijk needle!\n";
    const BLOCKS: u64 = 2048;
    let block = LINE.repeat(16 * 1024); // 1 MiB
    let lines = BLOCKS * 16 * 1024;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big.txt");
    let t = Instant::now();
    let mut f = File::create(&path).unwrap();
    for _ in 0..BLOCKS {
        f.write_all(&block).unwrap();
    }
    f.sync_all().unwrap();
    drop(f);
    let size = BLOCKS << 20;
    eprintln!("write 2 GiB: {:?}", t.elapsed());

    let t = Instant::now();
    let mut b = Buffer::open(&path).unwrap();
    let open = t.elapsed();
    eprintln!(
        "open: {open:?}, line_of(end) before completion: {:?}",
        b.line_of(size)
    );
    assert!(open < Duration::from_millis(50), "open took {open:?}");
    finish(&b);
    let index = t.elapsed();
    eprintln!(
        "line index: {index:?} = {:.1} GiB/s",
        2.0 / index.as_secs_f64()
    );
    assert_eq!(
        b.line_count(),
        LinePos {
            line: lines + 1,
            exact: true
        }
    );

    let t = Instant::now();
    let mid = b.offset_of_line(lines / 2).unwrap();
    let window = b.lines_at(mid, 80, 400);
    eprintln!("offset_of_line + lines_at(80): {:?}", t.elapsed());
    assert_eq!((mid, window.len(), window[0].len), (lines / 2 * 64, 80, 63));

    let t = Instant::now();
    b.insert(mid, "inserted\nline\n");
    let count = b.line_count();
    eprintln!("insert + line_count: {:?}", t.elapsed());
    assert_eq!(
        count,
        LinePos {
            line: lines + 3,
            exact: true
        }
    );

    let t = Instant::now();
    let q = Query::new("needle!", false, true).unwrap();
    let n = b.count_matches(&q, &no_cancel(), |_| {}).unwrap();
    let find = t.elapsed();
    eprintln!(
        "count_matches literal: {find:?} = {:.1} GiB/s",
        2.0 / find.as_secs_f64()
    );
    assert_eq!(n, lines);
    drop(b);
    drop(dir);
}
