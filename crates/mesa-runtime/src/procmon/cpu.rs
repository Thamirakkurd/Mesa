//! Normalised CPU-usage metering for the PPK monitor.

use std::time::Duration;

/// Converts cumulative `/proc` tick counts into a capacity-normalised permille.
pub struct CpuMeter {
    prev_ticks: Option<u64>,
    clk_tck: u64,
    ncpu: u64,
}

impl CpuMeter {
    pub fn new(clk_tck: u64, ncpu: u64) -> Self {
        Self {
            prev_ticks: None,
            clk_tck,
            ncpu,
        }
    }

    /// Return permille of total CPU capacity used since the previous sample.
    ///
    /// The first sample only primes the baseline and returns 0. Processes that
    /// exit reduce the total, so the tick delta saturates at zero.
    pub fn sample(&mut self, ticks: u64, elapsed: Duration) -> u32 {
        let prev = match self.prev_ticks {
            Some(prev) => prev,
            None => {
                self.prev_ticks = Some(ticks);
                return 0;
            }
        };
        self.prev_ticks = Some(ticks);

        let delta = ticks.saturating_sub(prev);
        let capacity = elapsed.as_secs_f64() * self.clk_tck as f64 * self.ncpu as f64;
        if delta == 0 || capacity <= 0.0 {
            return 0;
        }
        let permille = (delta as f64 * 1000.0 / capacity) as u32;
        permille.min(1000)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::CpuMeter;

    #[test]
    fn first_sample_only_primes_the_baseline() {
        let mut meter = CpuMeter::new(100, 2);
        assert_eq!(meter.sample(0, Duration::from_secs(1)), 0);
    }

    #[test]
    fn fifty_ticks_over_one_second_on_two_cpus_is_250_permille() {
        let mut meter = CpuMeter::new(100, 2);
        meter.sample(0, Duration::from_secs(1));
        assert_eq!(meter.sample(50, Duration::from_secs(1)), 250);
    }

    #[test]
    fn a_negative_delta_reports_zero() {
        let mut meter = CpuMeter::new(100, 2);
        meter.sample(100, Duration::from_secs(1));
        assert_eq!(meter.sample(50, Duration::from_secs(1)), 0);
    }

    #[test]
    fn result_is_clamped_to_one_thousand() {
        let mut meter = CpuMeter::new(100, 1);
        meter.sample(0, Duration::from_secs(1));
        assert_eq!(meter.sample(u64::MAX - 1, Duration::from_millis(1)), 1000);
    }
}
