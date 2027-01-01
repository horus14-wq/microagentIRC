//! Ordering for already verified addressable Nostr revisions.
//!
//! This is only a comparison primitive. Persistence, scope checks, event
//! verification and future-time limits are required at its call site.

use std::cmp::Ordering;

/// Compare revisions belonging to the same author, kind and `d` tag.
///
/// A positive ordering means `left` wins. Timestamps are seconds and IDs are
/// the 32 decoded event-ID bytes. NIP-01 prefers the lowest ID when times tie.
pub(crate) fn compare(left: (u64, [u8; 32]), right: (u64, [u8; 32])) -> Ordering {
    left.0.cmp(&right.0).then_with(|| right.1.cmp(&left.1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newest_then_lowest_id_wins() {
        let low = [1; 32];
        let high = [2; 32];
        for (left, right, expected) in [
            ((11, high), (10, low), Ordering::Greater),
            ((10, low), (11, high), Ordering::Less),
            ((10, low), (10, high), Ordering::Greater),
            ((10, high), (10, low), Ordering::Less),
            ((10, low), (10, low), Ordering::Equal),
        ] {
            assert_eq!(compare(left, right), expected);
        }
    }
}
