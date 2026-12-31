//! Something that is used up and grows back: a token bucket.

use basis_clock::Instant;
use std::ops::{Add, Sub};
use std::time::Duration;

/// C# counts messages in single precision and bytes in double.
pub trait Amount: Copy + PartialOrd + Add<Output = Self> + Sub<Output = Self> {
    const NOTHING: Self;
    fn seconds(time: Duration) -> Self;
}

impl Amount for f32 {
    const NOTHING: Self = 0.0;
    fn seconds(time: Duration) -> Self {
        time.as_secs_f32()
    }
}

impl Amount for f64 {
    const NOTHING: Self = 0.0;
    fn seconds(time: Duration) -> Self {
        time.as_secs_f64()
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Bucket<T = f64> {
    left: T,
    counted: Instant,
}

impl<T: Amount> Bucket<T> {
    pub fn new(left: T, now: Instant) -> Self {
        Self { left, counted: now }
    }

    pub fn left(&self) -> T {
        self.left
    }

    /// When [`Self::refill`] was last called.
    pub fn counted(&self) -> Instant {
        self.counted
    }

    /// Adds what has grown back since the last time, up to `most`. `growth` says how much that is
    /// for a number of seconds.
    pub fn refill(&mut self, most: T, now: Instant, growth: impl FnOnce(T) -> T) -> &mut Self {
        let grown = self.left + growth(T::seconds(now.duration_since(self.counted)));
        self.left = if grown < most { grown } else { most };
        self.counted = now;
        self
    }

    /// Takes `amount` if that much is left.
    pub fn take(&mut self, amount: T) -> bool {
        let enough = self.left >= amount;
        if enough {
            self.left = self.left - amount;
        }
        enough
    }

    /// Takes `amount` if anything is left, even if it is less.
    pub fn overdraw(&mut self, amount: T) -> bool {
        let any = self.left > T::NOTHING;
        if any {
            self.charge(amount);
        }
        any
    }

    /// Takes `amount` whatever is left.
    pub fn charge(&mut self, amount: T) {
        self.left = self.left - amount;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_grows_back_up_to_its_size() {
        let now = Instant::now();
        let later = |seconds| now + Duration::from_secs(seconds);
        let mut bucket = Bucket::new(2.0, now);
        assert!(bucket.take(2.0) && !bucket.take(1.0));
        assert!(bucket.refill(2.0, later(1), |seconds| seconds).take(1.0));
        assert!(!bucket.take(0.5));
        bucket.refill(2.0, later(100), |seconds| seconds);
        assert_eq!((bucket.left(), bucket.counted()), (2.0, later(100)));
    }

    #[test]
    fn it_can_be_overdrawn_once() {
        let mut bucket = Bucket::new(1.0f32, Instant::now());
        assert!(bucket.overdraw(5.0) && !bucket.overdraw(1.0));
        assert_eq!(bucket.left(), -4.0);
    }
}
