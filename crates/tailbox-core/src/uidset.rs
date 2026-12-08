//! Compaction and parsing of IMAP UID sets (`1:3,7,10:12`).

/// Maximum number of UIDs a parsed set may expand to.
const MAX_ELEMENTS: u64 = 10_000_000;

/// Compact UIDs into an IMAP sequence set such as `1:3,7,10:12`.
///
/// The input is sorted and deduplicated first; an empty slice gives an empty string.
///
/// ```
/// use tailbox_core::uidset::compact_uids;
/// assert_eq!(compact_uids(&[12, 1, 2, 3, 7, 10, 11, 3]), "1:3,7,10:12");
/// assert_eq!(compact_uids(&[]), "");
/// ```
pub fn compact_uids(uids: &[u32]) -> String {
    let mut v = uids.to_vec();
    v.sort_unstable();
    v.dedup();
    let mut out = String::new();
    let mut i = 0;
    while i < v.len() {
        let start = v[i];
        let mut end = start;
        while i + 1 < v.len() && v[i + 1] == end.wrapping_add(1) && end != u32::MAX {
            i += 1;
            end = v[i];
        }
        i += 1;
        if !out.is_empty() {
            out.push(',');
        }
        out.push_str(&start.to_string());
        if end != start {
            out.push(':');
            out.push_str(&end.to_string());
        }
    }
    out
}

fn parse_num(s: &str) -> Option<u32> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// Parse an IMAP sequence set into a sorted, deduplicated list of UIDs.
///
/// Returns `None` when the text is malformed (`*`, signs, empty parts, stray characters) or
/// when it would expand to more than 10 000 000 UIDs. Reversed ranges (`5:3`) are accepted as
/// in RFC 3501. The empty string gives an empty list.
///
/// ```
/// use tailbox_core::uidset::parse_uid_set;
/// assert_eq!(parse_uid_set("1:3,7"), Some(vec![1, 2, 3, 7]));
/// assert_eq!(parse_uid_set("1:"), None);
/// ```
pub fn parse_uid_set(s: &str) -> Option<Vec<u32>> {
    if s.is_empty() {
        return Some(Vec::new());
    }
    let mut out = Vec::new();
    let mut total: u64 = 0;
    for part in s.split(',') {
        let (a, b) = if let Some((a, b)) = part.split_once(':') {
            (parse_num(a)?, parse_num(b)?)
        } else {
            let n = parse_num(part)?;
            (n, n)
        };
        let (lo, hi) = (a.min(b), a.max(b));
        total += u64::from(hi - lo) + 1;
        if total > MAX_ELEMENTS {
            return None;
        }
        out.extend(lo..=hi);
    }
    out.sort_unstable();
    out.dedup();
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn compacts() {
        let cases: &[(&[u32], &str)] = &[
            (&[], ""),
            (&[5], "5"),
            (&[1, 2], "1:2"),
            (&[1, 2, 3, 7, 10, 11, 12], "1:3,7,10:12"),
            (&[12, 11, 10, 7, 3, 2, 1, 1], "1:3,7,10:12"),
            (&[1, 3, 5], "1,3,5"),
            (&[u32::MAX - 1, u32::MAX], "4294967294:4294967295"),
            (&[u32::MAX], "4294967295"),
        ];
        for (input, want) in cases {
            assert_eq!(compact_uids(input), *want, "{input:?}");
        }
    }

    #[test]
    fn parses() {
        assert_eq!(parse_uid_set(""), Some(vec![]));
        assert_eq!(
            parse_uid_set("1:3,7,10:12"),
            Some(vec![1, 2, 3, 7, 10, 11, 12])
        );
        assert_eq!(parse_uid_set("5:3"), Some(vec![3, 4, 5]));
        assert_eq!(parse_uid_set("3,3,1:3"), Some(vec![1, 2, 3]));
    }

    #[test]
    fn rejects_malformed() {
        for s in [
            "*",
            "1:*",
            "1:",
            ":2",
            "1,,2",
            "1,",
            ",1",
            "a",
            "+1",
            "-1",
            "1:2:3",
            " 1",
            "1 ",
            "99999999999",
        ] {
            assert_eq!(parse_uid_set(s), None, "{s:?}");
        }
    }

    #[test]
    fn rejects_huge_ranges() {
        assert_eq!(parse_uid_set("1:10000001"), None);
        assert_eq!(parse_uid_set("1:5000000,6000000:11000000"), None);
        assert!(parse_uid_set("1:10000000").is_some());
    }

    proptest! {
        #[test]
        fn round_trip(uids in proptest::collection::vec(any::<u32>(), 0..50)) {
            let mut want = uids.clone();
            want.sort_unstable();
            want.dedup();
            prop_assert_eq!(parse_uid_set(&compact_uids(&uids)), Some(want));
        }

        #[test]
        fn round_trip_dense(uids in proptest::collection::vec(1u32..200, 0..100)) {
            let mut want = uids.clone();
            want.sort_unstable();
            want.dedup();
            prop_assert_eq!(parse_uid_set(&compact_uids(&uids)), Some(want));
        }
    }
}
