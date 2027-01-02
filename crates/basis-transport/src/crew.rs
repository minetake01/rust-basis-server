//! Work shared out to as many threads as it is worth. To wake one costs time as well, so a server
//! with few players stays on one thread.

use basis_clock::Instant;
use rayon::iter::{IntoParallelIterator, ParallelIterator};

/// How long a thread should be busy at least, in seconds.
const WORTH_WAKING: f64 = 0.001;
/// How much the latest round counts in the estimate.
const WEIGHT: f64 = 0.1;

/// For one kind of work that is done again and again.
#[derive(Default)]
pub struct Crew {
    /// How long one job takes, in seconds, going by the rounds so far.
    each: f64,
}

impl Crew {
    fn parts(&self, jobs: usize) -> usize {
        let worth = (self.each * jobs as f64 / WORTH_WAKING).ceil() as usize;
        worth.clamp(1, rayon::current_num_threads()).min(jobs)
    }

    /// Gives `some` all jobs, in one or several parts. The results are in the order of the jobs.
    pub fn run<T: Send, R: Send>(
        &mut self,
        jobs: Vec<T>,
        some: impl Fn(Vec<T>) -> Vec<R> + Sync,
    ) -> Vec<R> {
        let count = jobs.len();
        if count == 0 {
            return Vec::new();
        }
        let timed = |jobs: Vec<T>| {
            let start = Instant::now();
            let done = some(jobs);
            (done, start.elapsed().as_secs_f64())
        };
        let size = count.div_ceil(self.parts(count));
        let (done, spent) = if size >= count {
            timed(jobs)
        } else {
            let mut jobs = jobs.into_iter();
            let parts = std::iter::from_fn(|| {
                let part: Vec<T> = jobs.by_ref().take(size).collect();
                (!part.is_empty()).then_some(part)
            });
            let parts: Vec<Vec<T>> = parts.collect();
            let parts: Vec<(Vec<R>, f64)> = parts.into_par_iter().map(timed).collect();
            let spent = parts.iter().map(|(_, spent)| spent).sum();
            (
                parts.into_iter().flat_map(|(done, _)| done).collect(),
                spent,
            )
        };
        self.each += (spent / count as f64 - self.each) * WEIGHT;
        done
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn results_keep_their_order_however_many_take_part() {
        for each in [0.0, 1e-5, 1.0] {
            for count in [0, 1, 2, 7, 1000] {
                let mut crew = Crew { each };
                let double = |jobs: Vec<u32>| jobs.into_iter().map(|job| job * 2).collect();
                let expected: Vec<u32> = (0..count).map(|job| job * 2).collect();
                assert_eq!(crew.run((0..count).collect(), double), expected);
            }
        }
    }

    #[test]
    fn little_work_stays_on_one_thread() {
        let parts = |each, jobs| Crew { each }.parts(jobs);
        assert_eq!(parts(0.0, 1000), 1);
        assert_eq!(parts(0.000_001, 1000), 1);
        assert_eq!(parts(1.0, 1), 1);
        assert_eq!(parts(1.0, 100_000), rayon::current_num_threads());
    }
}
