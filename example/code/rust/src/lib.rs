//! A tiny calculator, used by the TasNote sample vault.

/// Keeps a running total.
pub struct Calculator {
    total: f64,
}

impl Calculator {
    pub fn new() -> Self {
        Self { total: 0.0 }
    }

    pub fn add(&mut self, value: f64) -> f64 {
        self.total += value;
        self.total
    }

    pub fn total(&self) -> f64 {
        self.total
    }
}

impl Default for Calculator {
    fn default() -> Self {
        Self::new()
    }
}

pub fn sum(values: &[f64]) -> f64 {
    let mut calc = Calculator::new();
    for v in values {
        calc.add(*v);
    }
    calc.total()
}
