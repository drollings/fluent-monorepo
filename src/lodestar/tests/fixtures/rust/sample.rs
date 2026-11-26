/// Adds one.
pub fn add(a: u64, b: u64) -> u64 {
    a + b
}

pub struct Counter {
    pub n: u64,
}

impl Counter {
    /// Bumps the counter and logs the step.
    pub fn bump(&mut self, step: u64) {
        log(step);
        self.n += step;
    }
}

fn helper() {
    add(1, 2);
}
