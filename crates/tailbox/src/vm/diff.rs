//! Minimal change between two row lists, so the list model is spliced instead of rebuilt and
//! the scroll position survives updates.

use std::ops::Range;

/// What to splice into the old list to get the new one: replace `old[range]` with
/// `new[range.start .. range.start + inserted]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Splice {
    /// Range of the old list to remove.
    pub remove: Range<usize>,
    /// Range of the new list to insert at `remove.start`.
    pub insert: Range<usize>,
}

impl Splice {
    /// Nothing changed.
    pub const fn is_noop(&self) -> bool {
        self.remove.start == self.remove.end && self.insert.start == self.insert.end
    }
}

/// Trim the common prefix and suffix; the middle is the splice.
///
/// ```
/// use tailbox::vm::diff::diff;
/// let s = diff(&[1, 2, 3, 4], &[1, 9, 9, 4]);
/// assert_eq!((s.remove, s.insert), (1..3, 1..3));
/// assert!(diff(&[1], &[1]).is_noop());
/// ```
pub fn diff<T: PartialEq>(old: &[T], new: &[T]) -> Splice {
    let prefix = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let max_suffix = old.len().min(new.len()) - prefix;
    let suffix = old
        .iter()
        .rev()
        .zip(new.iter().rev())
        .take(max_suffix)
        .take_while(|(a, b)| a == b)
        .count();
    Splice {
        remove: prefix..old.len() - suffix,
        insert: prefix..new.len() - suffix,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(old: &[i32], new: &[i32]) -> Vec<i32> {
        let s = diff(old, new);
        let mut out = old.to_vec();
        out.splice(s.remove, new[s.insert].iter().copied());
        out
    }

    #[test]
    fn splicing_the_diff_reproduces_the_new_list() {
        let cases: &[(&[i32], &[i32])] = &[
            (&[], &[]),
            (&[], &[1, 2]),
            (&[1, 2], &[]),
            (&[1, 2, 3], &[1, 2, 3]),
            (&[1, 2, 3], &[0, 1, 2, 3]),
            (&[1, 2, 3], &[1, 2, 3, 4]),
            (&[1, 2, 3], &[1, 3]),
            (&[1, 2, 3], &[3, 2, 1]),
            (&[1, 1, 1], &[1, 1]),
            (&[1, 1], &[1, 1, 1]),
        ];
        for (old, new) in cases {
            assert_eq!(&apply(old, new), new, "{old:?} -> {new:?}");
        }
    }

    #[test]
    fn identical_lists_are_a_noop_and_edits_are_minimal() {
        assert!(diff(&[1, 2], &[1, 2]).is_noop());
        let s = diff(&[1, 2, 3, 4, 5], &[1, 2, 9, 4, 5]);
        assert_eq!((s.remove, s.insert), (2..3, 2..3));
        let s = diff(&[1, 2, 3], &[1, 3]);
        assert_eq!((s.remove, s.insert), (1..2, 1..1));
    }
}
