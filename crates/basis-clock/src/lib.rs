//! The clock the server goes by.
//!
//! Normally this is `std::time::Instant` and nothing else. With the feature `virtual-time`, which
//! only the comparison in `parity/` turns on, time stands still until it is moved on, so that
//! waiting fifteen seconds for a timeout takes no time at all.

pub use clock::{Busy, Disk, Instant};

#[cfg(not(feature = "virtual-time"))]
mod clock {
    pub use std::time::Instant;

    /// Held while another thread works on something the server waits for.
    pub struct Busy(());

    impl Busy {
        #[allow(clippy::new_without_default)]
        pub fn new() -> Self {
            Self(())
        }
    }

    /// How long a disk takes, which is up to the real one.
    pub struct Disk(());

    impl Disk {
        #[allow(clippy::new_without_default)]
        pub fn new() -> Self {
            Self(())
        }

        pub fn is_done(&self) -> bool {
            true
        }

        pub fn start_next(&mut self) {}
    }
}

#[cfg(feature = "virtual-time")]
pub use clock::{advance, wait_for_others};

#[cfg(feature = "virtual-time")]
mod clock {
    use std::ops::{Add, AddAssign, Sub, SubAssign};
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::SeqCst};
    use std::time::Duration;

    /// Starts late enough for the server to look back.
    static NOW: AtomicU64 = AtomicU64::new(1_000_000_000_000_000);
    static BUSY: AtomicUsize = AtomicUsize::new(0);

    #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
    pub struct Instant(Duration);

    impl Instant {
        pub fn now() -> Self {
            Self(Duration::from_nanos(NOW.load(SeqCst)))
        }

        pub fn duration_since(&self, earlier: Self) -> Duration {
            self.0.saturating_sub(earlier.0)
        }

        pub fn elapsed(&self) -> Duration {
            Self::now().duration_since(*self)
        }
    }

    impl Add<Duration> for Instant {
        type Output = Self;
        fn add(self, by: Duration) -> Self {
            Self(self.0 + by)
        }
    }

    impl AddAssign<Duration> for Instant {
        fn add_assign(&mut self, by: Duration) {
            self.0 += by;
        }
    }

    impl Sub<Duration> for Instant {
        type Output = Self;
        fn sub(self, by: Duration) -> Self {
            Self(self.0 - by)
        }
    }

    impl SubAssign<Duration> for Instant {
        fn sub_assign(&mut self, by: Duration) {
            self.0 -= by;
        }
    }

    impl Sub for Instant {
        type Output = Duration;
        fn sub(self, earlier: Self) -> Duration {
            self.duration_since(earlier)
        }
    }

    pub fn advance(by: Duration) {
        NOW.fetch_add(by.as_nanos() as u64, SeqCst);
    }

    /// Time must not pass while another thread is at work, or it would seem to take ages.
    pub fn wait_for_others() {
        while BUSY.load(SeqCst) > 0 {
            std::thread::sleep(Duration::from_micros(100));
        }
    }

    pub struct Busy(());

    impl Busy {
        #[allow(clippy::new_without_default)]
        pub fn new() -> Self {
            BUSY.fetch_add(1, SeqCst);
            Self(())
        }
    }

    impl Drop for Busy {
        fn drop(&mut self) {
            BUSY.fetch_sub(1, SeqCst);
        }
    }

    /// Without this every request would be done at once, and nothing could happen meanwhile.
    pub struct Disk(Instant);

    impl Disk {
        const REQUEST: Duration = Duration::from_millis(20);

        #[allow(clippy::new_without_default)]
        pub fn new() -> Self {
            Self(Instant::now())
        }

        pub fn is_done(&self) -> bool {
            Instant::now() >= self.0
        }

        pub fn start_next(&mut self) {
            self.0 = Instant::now() + Self::REQUEST;
        }
    }
}
