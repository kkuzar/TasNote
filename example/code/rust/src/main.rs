use calc::{Calculator, sum};

fn main() {
    let mut calc = Calculator::new();
    calc.add(40.0);
    println!("{} {}", calc.add(2.0), sum(&[1.0, 2.0]));
}
