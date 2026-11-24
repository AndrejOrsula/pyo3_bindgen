//! Compare Python's `math.pi` with Rust's standard-library constant.
use pyo3::Python;
use std::f64::consts;

pyo3_bindgen::import_python!("math");

fn main() {
    Python::attach(|py| {
        let python_pi = math::pi(py).expect("Python math.pi should be available");
        let rust_pi = consts::PI;
        assert_eq!(python_pi, rust_pi, "Python math.pi should match Rust's PI");
        println!("Python Pi: {python_pi}");
    });
}
