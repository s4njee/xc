//! What a split would produce, without splitting anything.
//!
//! The split-volumes dialog recomputes its RESULT list on every keystroke, so
//! the function behind it must be pure: no filesystem, no allocation of parts,
//! no side effects at all. It is the same arithmetic
//! [`crate::archive::volume::split`] does — including the part-number width
//! rule, which is easy to get subtly wrong and impossible to notice until an
//! archive has more than 999 parts.

use std::path::{Path, PathBuf};

/// The parts a split of `total_bytes` into `volume_size` chunks would write,
/// with the size of each.
///
/// The width rule is `split`'s: at least three digits, more only when the part
/// count needs them, so the common case is `NAME.001` and a 1,200-part set is
/// `NAME.0001`. Parts are all `volume_size` except the last, which holds the
/// remainder.
///
/// A `volume_size` of zero returns nothing, because `split` refuses it; an
/// empty archive returns one empty part, because `split` writes one.
///
/// ```
/// use std::path::{Path, PathBuf};
/// let plan = xc::engine::volume_plan(2_500, 1_000, Path::new("/tmp/a.tar.zst"));
/// assert_eq!(plan.len(), 3);
/// assert_eq!(plan[0], (PathBuf::from("/tmp/a.tar.zst.001"), 1_000));
/// assert_eq!(plan[2], (PathBuf::from("/tmp/a.tar.zst.003"), 500));
/// ```
pub fn volume_plan(total_bytes: u64, volume_size: u64, dest: &Path) -> Vec<(PathBuf, u64)> {
    if volume_size == 0 {
        return Vec::new();
    }
    // `max(1)` before the division is what gives an empty archive one part
    // rather than none, matching `split`'s loop, which writes a part and reads
    // zero bytes into it.
    let count = total_bytes.max(1).div_ceil(volume_size);
    let width = count.to_string().len().max(3);
    let mut remaining = total_bytes;
    (1..=count)
        .map(|index| {
            let size = remaining.min(volume_size);
            remaining -= size;
            (part_path(dest, index, width), size)
        })
        .collect()
}

/// `NAME.001`. Shared with [`crate::archive::volume`] so the planned names and
/// the written ones cannot disagree.
fn part_path(path: &Path, index: u64, width: usize) -> PathBuf {
    crate::archive::volume::part_path(path, index, width)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dest() -> PathBuf {
        PathBuf::from("/tmp/big.tar.zst")
    }

    #[test]
    fn an_exact_multiple_has_no_short_tail() {
        let plan = volume_plan(3_000, 1_000, &dest());
        assert_eq!(plan.len(), 3);
        assert!(plan.iter().all(|(_, size)| *size == 1_000));
        assert_eq!(plan[2].0, PathBuf::from("/tmp/big.tar.zst.003"));
    }

    #[test]
    fn a_one_byte_remainder_gets_its_own_part() {
        let plan = volume_plan(2_001, 1_000, &dest());
        assert_eq!(plan.len(), 3);
        assert_eq!(plan[2].1, 1);
        assert_eq!(
            plan.iter().map(|(_, size)| *size).sum::<u64>(),
            2_001,
            "the parts must account for every byte"
        );
    }

    #[test]
    fn smaller_than_one_volume_is_a_single_part() {
        let plan = volume_plan(10, 1_000, &dest());
        assert_eq!(plan, vec![(PathBuf::from("/tmp/big.tar.zst.001"), 10)]);
    }

    #[test]
    fn an_empty_archive_still_gets_a_part() {
        let plan = volume_plan(0, 1_000, &dest());
        assert_eq!(plan, vec![(PathBuf::from("/tmp/big.tar.zst.001"), 0)]);
    }

    #[test]
    fn the_width_grows_only_when_the_count_needs_it() {
        // 999 parts still fit three digits.
        let plan = volume_plan(999, 1, &dest());
        assert_eq!(plan[0].0, PathBuf::from("/tmp/big.tar.zst.001"));
        assert_eq!(plan[998].0, PathBuf::from("/tmp/big.tar.zst.999"));
        // 1,000 do not.
        let plan = volume_plan(1_000, 1, &dest());
        assert_eq!(plan[0].0, PathBuf::from("/tmp/big.tar.zst.0001"));
        assert_eq!(plan[999].0, PathBuf::from("/tmp/big.tar.zst.1000"));
    }

    #[test]
    fn a_zero_volume_size_plans_nothing() {
        assert!(volume_plan(1_000, 0, &dest()).is_empty());
    }

    #[test]
    fn every_byte_is_accounted_for_at_awkward_sizes() {
        for total in [1u64, 7, 1_023, 1_024, 1_025, 65_536] {
            for size in [1u64, 3, 512, 1_024] {
                let plan = volume_plan(total, size, &dest());
                assert_eq!(
                    plan.iter().map(|(_, bytes)| *bytes).sum::<u64>(),
                    total,
                    "total {total} at volume size {size}"
                );
            }
        }
    }
}
