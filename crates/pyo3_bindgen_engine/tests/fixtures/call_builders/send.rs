mod live {
    include!("../live.rs");
}
mod ir {
    include!("../ir.rs");
}
fn main() {
    pyo3::Python::attach(|py| {
        let live = live::builder_probe::describe_builder(py, 1).unwrap();
        let ir = ir::builder_probe::describe_builder(py, 1).unwrap();
        std::thread::scope(|scope| {
            scope.spawn(move || live.call());
            scope.spawn(move || ir.call());
        });
    });
}
