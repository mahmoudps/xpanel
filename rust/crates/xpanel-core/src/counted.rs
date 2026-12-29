//! A count of what is under way.

use std::sync::atomic::{AtomicUsize, Ordering};

/// One more in a total for as long as it lives. The total goes down again however the work ends, also
/// when a client goes away and its request is dropped half way.
#[derive(Debug)]
pub struct Counted<'a>(&'a AtomicUsize);

impl<'a> Counted<'a> {
    /// `None` when `total` holds `most` already.
    pub fn below(total: &'a AtomicUsize, most: usize) -> Option<Self> {
        let counted = Self(total);
        (total.fetch_add(1, Ordering::SeqCst) < most).then_some(counted)
    }
}

impl Drop for Counted<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_total_goes_down_when_the_work_ends_or_is_refused() {
        let total = AtomicUsize::new(0);
        let first = Counted::below(&total, 1);
        assert!(first.is_some());
        assert!(Counted::below(&total, 1).is_none());
        assert_eq!(total.load(Ordering::SeqCst), 1);
        drop(first);
        assert_eq!(total.load(Ordering::SeqCst), 0);
        assert!(Counted::below(&total, 1).is_some());
    }
}
