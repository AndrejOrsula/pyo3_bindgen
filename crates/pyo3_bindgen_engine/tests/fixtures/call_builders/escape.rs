mod live {
    include!("../live.rs");
}
mod ir {
    include!("../ir.rs");
}
fn main() {
    let _ = pyo3::Python::attach(|py| live::builder_probe::describe_builder(py, 1));
    let _ = pyo3::Python::attach(|py| ir::builder_probe::describe_builder(py, 1));
}
