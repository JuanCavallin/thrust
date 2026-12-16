//! A seeded splitmix64 generator (no `rand` crate) and the samplers the simulator needs.

/// splitmix64 (Steele, Lea, Flood 2014): 64 bits of state, a full period of 2^64 and good
/// statistical quality for simulation. Not for cryptography.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `[0, 1)`: the top 53 bits as a fraction.
    pub fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 * (1.0 / (1u64 << 53) as f64)
    }

    /// A Beta(a, b) sample from two gamma draws: X / (X + Y), X ~ Gamma(a), Y ~ Gamma(b).
    /// A shape that is not a positive finite number gives 0.5.
    pub fn beta(&mut self, a: f64, b: f64) -> f64 {
        if !(a.is_finite() && b.is_finite() && a > 0.0 && b > 0.0) {
            return 0.5;
        }
        let x = self.gamma(a);
        let y = self.gamma(b);
        let sum = x + y;
        if sum > 0.0 && sum.is_finite() {
            (x / sum).clamp(0.0, 1.0)
        } else {
            0.5
        }
    }

    /// Uniform in `(0, 1]`, safe for `ln`.
    fn open_f64(&mut self) -> f64 {
        1.0 - self.next_f64()
    }

    /// A standard normal sample (Box-Muller, one of the pair).
    fn normal(&mut self) -> f64 {
        let u1 = self.open_f64();
        let u2 = self.next_f64();
        (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
    }

    /// A Gamma(shape, 1) sample (Marsaglia-Tsang 2000); shape < 1 boosts through shape + 1.
    fn gamma(&mut self, shape: f64) -> f64 {
        if shape < 1.0 {
            let u = self.open_f64();
            return self.gamma(shape + 1.0) * u.powf(1.0 / shape);
        }
        let d = shape - 1.0 / 3.0;
        let c = 1.0 / (9.0 * d).sqrt();
        loop {
            let x = self.normal();
            let v = 1.0 + c * x;
            if v <= 0.0 {
                continue;
            }
            let v = v * v * v;
            let u = self.open_f64();
            let x2 = x * x;
            if u < 1.0 - 0.0331 * x2 * x2 || u.ln() < 0.5 * x2 + d * (1.0 - v + v.ln()) {
                return d * v;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splitmix64_matches_the_reference_sequence() {
        // First outputs of the reference splitmix64 for seed 0.
        let mut r = Rng::new(0);
        assert_eq!(r.next_u64(), 0xE220_A839_7B1D_CDAF);
        assert_eq!(r.next_u64(), 0x6E78_9E6A_A1B9_65F4);
    }

    #[test]
    fn same_seed_same_stream() {
        let mut a = Rng::new(42);
        let mut b = Rng::new(42);
        for _ in 0..100 {
            assert_eq!(a.next_u64(), b.next_u64());
        }
        assert_ne!(Rng::new(1).next_u64(), Rng::new(2).next_u64());
    }

    #[test]
    fn next_f64_is_in_unit_interval() {
        let mut r = Rng::new(7);
        for _ in 0..10_000 {
            let x = r.next_f64();
            assert!((0.0..1.0).contains(&x));
        }
    }

    #[test]
    fn beta_has_the_expected_mean_and_range() {
        for &(a, b) in &[(1.0, 1.0), (2.0, 5.0), (5.0, 2.0), (0.5, 0.5), (3.0, 3.0)] {
            let mut r = Rng::new(99);
            let n = 20_000;
            let mut sum = 0.0;
            for _ in 0..n {
                let x = r.beta(a, b);
                assert!((0.0..=1.0).contains(&x), "beta({a},{b}) gave {x}");
                sum += x;
            }
            let mean = sum / n as f64;
            let want = a / (a + b);
            assert!(
                (mean - want).abs() < 0.01,
                "beta({a},{b}) mean {mean}, want {want}"
            );
        }
    }

    #[test]
    fn beta_with_a_bad_shape_is_one_half() {
        let mut r = Rng::new(1);
        assert_eq!(r.beta(0.0, 1.0), 0.5);
        assert_eq!(r.beta(1.0, f64::NAN), 0.5);
        assert_eq!(r.beta(-1.0, 2.0), 0.5);
    }
}
