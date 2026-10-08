use std::process::ExitCode;

fn main() -> ExitCode {
    // Worker/probe modes install thread-local seccomp before any Tokio runtime can
    // create sibling threads that would otherwise remain outside the filter.
    match std::env::args().nth(1).as_deref() {
        Some("--worker") => return pyo3_bindgen_ir_service::run_worker_stdio(),
        Some("--sandbox-probe") => return pyo3_bindgen_ir_service::run_sandbox_probe_stdio(),
        Some(_) => {
            eprintln!("usage: pyo3_bindgen_ir_service [--worker|--sandbox-probe]");
            return ExitCode::from(2);
        }
        None => {}
    }

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(_) => {
            eprintln!("IR service failed to start or stopped unexpectedly");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(pyo3_bindgen_ir_service::serve()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => {
            eprintln!("IR service failed to start or stopped unexpectedly");
            ExitCode::FAILURE
        }
    }
}
