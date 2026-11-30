//! Property tests against a naive `Vec<char>` model.

use hl_buffer::Buffer;
use hl_text::{Bias, Region};
use proptest::prelude::*;

#[derive(Clone, Debug)]
enum Op {
    Insert(usize, String),
    Erase(usize, usize),
    Replace(usize, usize, String),
}

fn text_strategy() -> impl Strategy<Value = String> {
    prop::collection::vec(
        prop_oneof![
            3 => prop::char::range('a', 'f'),
            2 => Just('\n'),
            1 => Just('\r'),
            1 => Just('é'),
            1 => Just('😀'),
            1 => Just('漢'),
            1 => any::<char>(),
        ],
        0..8,
    )
    .prop_map(|v| v.into_iter().collect())
}

fn op_strategy() -> impl Strategy<Value = Op> {
    let p = 0usize..60;
    prop_oneof![
        (p.clone(), text_strategy()).prop_map(|(a, s)| Op::Insert(a, s)),
        (p.clone(), p.clone()).prop_map(|(a, b)| Op::Erase(a, b)),
        (p.clone(), p, text_strategy()).prop_map(|(a, b, s)| Op::Replace(a, b, s)),
    ]
}

fn norm(s: &str) -> Vec<char> {
    s.replace("\r\n", "\n")
        .replace('\r', "\n")
        .chars()
        .collect()
}

/// Independent marker model. Returns the new position.
fn track(marker: usize, s: usize, e: usize, n: usize, bias: Bias) -> usize {
    if marker < s {
        marker
    } else if marker == s {
        if e == s && bias == Bias::After {
            s + n
        } else {
            s
        }
    } else if marker >= e {
        marker - e + s + n
    } else if bias == Bias::Before {
        s
    } else {
        s + n
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn matches_model(init in text_strategy(), ops in prop::collection::vec(op_strategy(), 0..40),
                     marker0 in 0usize..20) {
        let mut buf = Buffer::from_str(&init);
        let mut model = norm(&init);
        let start = buf.change_count();
        let init_len = model.len();
        let mut mb = marker0.min(model.len());
        let mut ma = mb;

        for op in ops {
            let (a, b, text) = match &op {
                Op::Insert(a, s) => (*a, *a, s.as_str()),
                Op::Erase(a, b) => (*a, *b, ""),
                Op::Replace(a, b, s) => (*a, *b, s.as_str()),
            };
            let ins = norm(text);
            let (s, e) = (a.min(b).min(model.len()), a.max(b).min(model.len()));
            model.splice(s..e, ins.iter().copied());
            let ch = match op {
                Op::Insert(a, _) => buf.insert(a, text),
                Op::Erase(a, b) => buf.erase(Region::new(a, b)),
                Op::Replace(a, b, _) => buf.replace(Region::new(a, b), text),
            };
            prop_assert_eq!((ch.pos, ch.removed, ch.inserted), (s, e - s, ins.len()));
            mb = track(mb, s, e, ins.len(), Bias::Before);
            ma = track(ma, s, e, ins.len(), Bias::After);

            prop_assert_eq!(buf.len(), model.len());
            prop_assert_eq!(buf.text(), model.iter().collect::<String>());
        }

        let lines = model.iter().filter(|&&c| c == '\n').count() + 1;
        prop_assert_eq!(buf.line_count(), lines);
        for pt in 0..=model.len() {
            let (row, col) = buf.rowcol(pt);
            let mrow = model[..pt].iter().filter(|&&c| c == '\n').count();
            let mcol = model[..pt].iter().rev().take_while(|&&c| c != '\n').count();
            prop_assert_eq!((row, col), (mrow, mcol));
            prop_assert_eq!(buf.text_point(row, col), pt);
            prop_assert_eq!(buf.line_of(pt), row);
        }
        // Lines tile the buffer.
        let mut at = 0;
        for l in 0..buf.line_count() {
            let full = buf.full_line_region(l);
            prop_assert_eq!(full.a, at);
            at = full.b;
            let lr = buf.line_region(l);
            prop_assert!(lr.a == full.a && lr.b <= full.b);
            prop_assert!(!buf.substr(lr).contains('\n'));
        }
        prop_assert_eq!(at, model.len());

        prop_assert_eq!(buf.transform_point(marker0.min(init_len), start, Bias::Before), mb);
        prop_assert_eq!(buf.transform_point(marker0.min(init_len), start, Bias::After), ma);
    }

    #[test]
    fn marker_tracking(init in text_strategy(), ops in prop::collection::vec(op_strategy(), 0..30),
                       marker0 in 0usize..10) {
        let mut buf = Buffer::from_str(&init);
        let marker0 = marker0.min(buf.len());
        let start = buf.change_count();
        let (mut mb, mut ma) = (marker0, marker0);
        for op in ops {
            let ch = match &op {
                Op::Insert(a, s) => buf.insert(*a, s),
                Op::Erase(a, b) => buf.erase(Region::new(*a, *b)),
                Op::Replace(a, b, s) => buf.replace(Region::new(*a, *b), s),
            };
            mb = track(mb, ch.pos, ch.pos + ch.removed, ch.inserted, Bias::Before);
            ma = track(ma, ch.pos, ch.pos + ch.removed, ch.inserted, Bias::After);
        }
        prop_assert_eq!(buf.transform_point(marker0, start, Bias::Before), mb);
        prop_assert_eq!(buf.transform_point(marker0, start, Bias::After), ma);
        prop_assert!(mb <= buf.len() && ma <= buf.len());
        let r = buf.transform_region(Region::new(marker0, marker0), start);
        prop_assert_eq!(r, Region::point(ma));
    }
}
