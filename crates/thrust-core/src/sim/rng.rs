//! A seeded splitmix64 generator (no `rand` crate) and the samplers the simulator needs.
//!
//! Contract stubs: the bodies are filled by task `sim-core`.

pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed)
    }

    /// Stub: filled by `sim-core`.
    pub fn next_u64(&mut self) -> u64 {
        self.0
    }

    /// Uniform in `[0, 1)`. Stub: filled by `sim-core`.
    pub fn next_f64(&mut self) -> f64 {
        0.0
    }

    /// A Beta(a, b) sample. Stub: filled by `sim-core`.
    pub fn beta(&mut self, a: f64, b: f64) -> f64 {
        let _ = (a, b);
        0.0
    }
}
