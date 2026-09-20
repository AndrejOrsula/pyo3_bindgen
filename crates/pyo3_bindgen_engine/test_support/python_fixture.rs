//! Whole-test isolation for integration fixtures sharing an embedded interpreter.
//!
//! Acquire before attaching to Python and retain through post-generation observations.
//! Worker threads within one test still exercise real concurrent engine coordination.

use std::sync::{Mutex, MutexGuard};

static FIXTURE_LOCK: Mutex<()> = Mutex::new(());

pub fn isolate() -> MutexGuard<'static, ()> {
    FIXTURE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Keep a fixture worker inside its parent's lifetime, including assertion failures.
#[allow(dead_code)]
pub struct Worker<T>(Option<std::thread::JoinHandle<T>>);

#[allow(dead_code)]
impl<T: Send + 'static> Worker<T> {
    pub fn spawn(work: impl FnOnce() -> T + Send + 'static) -> Self {
        Self(Some(std::thread::spawn(work)))
    }

    pub fn join(mut self) -> std::thread::Result<T> {
        self.0.take().expect("worker is joined once").join()
    }
}

impl<T> Drop for Worker<T> {
    fn drop(&mut self) {
        if let Some(worker) = self.0.take() {
            let _ = worker.join();
        }
    }
}
