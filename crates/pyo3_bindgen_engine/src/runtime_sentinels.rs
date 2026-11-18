use crate::io_utils;
use pyo3::exceptions::{PyAttributeError, PyKeyError, PyModuleNotFoundError, PyRuntimeError};
use pyo3::prelude::*;
use pyo3::sync::{PyOnceLock, critical_section};
use pyo3::types::{PyDict, PyDictMethods, PyModule, PyModuleMethods, PyString};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::{iter, mem};

#[derive(Clone, Copy)]
pub(crate) enum StdlibModule {
    Inspect,
    Functools,
    CFunctools,
    Enum,
    Typing,
    Dataclasses,
    Types,
    Pkgutil,
    Builtins,
    Annotationlib,
}

struct ModuleSnapshot {
    module: Py<PyModule>,
    dictionary: Py<PyDict>,
    /// Keep keys other code adds while canonicalizing. Only `builtins` sets this: a name
    /// added there cannot shadow a builtin, whereas a global added to another module can
    /// shadow one inside that module's canonical functions.
    preserves_additions: bool,
}

impl ModuleSnapshot {
    fn capture(module: Bound<'_, PyModule>, eager_attributes: &[&str]) -> PyResult<Self> {
        // Some supported runtimes expose stdlib compatibility attributes lazily. In
        // CPython 3.14t, for example, `typing.ForwardRef` is absent from both
        // `typing.__dict__` and `dir(typing)` until the first attribute access. Force every
        // sentinel consumed by the engine before copying the dictionary; missing
        // version-specific attributes remain legitimately absent.
        for attribute in eager_attributes {
            match module.getattr(*attribute) {
                Ok(_) => {}
                Err(error) if error.is_instance_of::<PyAttributeError>(module.py()) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(Self {
            dictionary: module.dict().copy()?.unbind(),
            module: module.unbind(),
            preserves_additions: false,
        })
    }

    fn preserving_additions(mut self) -> Self {
        self.preserves_additions = true;
        self
    }

    fn capture_validated(
        module: Bound<'_, PyModule>,
        expected_module: &str,
        eager_attributes: &[&str],
        anchors: &[(&str, &str, &str)],
    ) -> PyResult<Self> {
        let snapshot = Self::capture(module.clone(), eager_attributes)?;
        validate_pristine_module(&module, expected_module, anchors)?;
        Ok(snapshot)
    }
}

/// Reject a first snapshot whose stable stdlib anchors were already replaced.
///
/// Live introspection is trusted, not a security sandbox; this check targets the accidental
/// preloaded-module footgun. A protected module and each anchor must still advertise the
/// canonical stdlib module/name pair before their identities become the process baseline.
fn validate_pristine_module(
    module: &Bound<'_, PyModule>,
    expected_module: &str,
    anchors: &[(&str, &str, &str)],
) -> PyResult<()> {
    let actual_module = module.name()?.to_string();
    if actual_module != expected_module {
        return Err(PyRuntimeError::new_err(format!(
            "refusing to prime live runtime: expected stdlib module '{expected_module}', found '{actual_module}'"
        )));
    }
    for &(attribute, expected_origin, expected_name) in anchors {
        let value = module.getattr(attribute).map_err(|error| {
            PyRuntimeError::new_err(format!(
                "refusing to prime live runtime: stdlib anchor '{expected_module}.{attribute}' is unavailable: {error}"
            ))
        })?;
        let origin = value
            .getattr(pyo3::intern!(module.py(), "__module__"))
            .and_then(|origin| origin.extract::<String>())
            .map_err(|error| {
                PyRuntimeError::new_err(format!(
                    "refusing to prime live runtime: stdlib anchor '{expected_module}.{attribute}' has no canonical origin: {error}"
                ))
            })?;
        let name = value
            .getattr(pyo3::intern!(module.py(), "__name__"))
            .and_then(|name| name.extract::<String>())
            .map_err(|error| {
                PyRuntimeError::new_err(format!(
                    "refusing to prime live runtime: stdlib anchor '{expected_module}.{attribute}' has no canonical name: {error}"
                ))
            })?;
        if origin != expected_origin || name != expected_name {
            return Err(PyRuntimeError::new_err(format!(
                "refusing to prime live runtime: stdlib anchor '{expected_module}.{attribute}' is already replaced (found '{origin}.{name}')"
            )));
        }
    }
    Ok(())
}

struct RuntimeStdlib {
    inspect: ModuleSnapshot,
    functools: ModuleSnapshot,
    c_functools: ModuleSnapshot,
    enum_module: ModuleSnapshot,
    typing: ModuleSnapshot,
    dataclasses: ModuleSnapshot,
    types: ModuleSnapshot,
    pkgutil: ModuleSnapshot,
    builtins: ModuleSnapshot,
    annotationlib: Option<ModuleSnapshot>,
}

static RUNTIME_STDLIB: PyOnceLock<RuntimeStdlib> = PyOnceLock::new();

thread_local! {
    static STDLIB_INIT_DEPTH: Cell<usize> = const { Cell::new(0) };
    static RESTORE_DEPTH: Cell<usize> = const { Cell::new(0) };
    static ACTIVE_CHANGES: RefCell<HashMap<usize, Rc<RefCell<RecordedChanges>>>> = RefCell::new(HashMap::new());
    static INTEGRITY_FAILURE: RefCell<Option<PyErr>> = const { RefCell::new(None) };
}

struct StdlibInitGuard;

impl StdlibInitGuard {
    fn enter() -> PyResult<Self> {
        let reentrant = STDLIB_INIT_DEPTH.with(|depth| {
            if depth.get() > 0 {
                true
            } else {
                depth.set(1);
                false
            }
        });
        if reentrant {
            tracing::error!(
                operation_id = "unavailable",
                component = "stdlib_sentinel_initialization",
                outcome = "reentrant_rejected",
                "reentrant runtime sentinel initialization rejected before PyOnceLock entry"
            );
            Err(PyRuntimeError::new_err(
                "reentrant runtime sentinel initialization is unsupported; prime the live runtime before installing import hooks that invoke pyo3_bindgen",
            ))
        } else {
            Ok(Self)
        }
    }
}

impl Drop for StdlibInitGuard {
    fn drop(&mut self) {
        STDLIB_INIT_DEPTH.with(|depth| {
            debug_assert_eq!(
                depth.get(),
                1,
                "stdlib sentinel init depth must be 1 on guard drop"
            );
            depth.set(0);
        });
    }
}

struct RestoreDepthGuard {
    outermost: bool,
}

impl RestoreDepthGuard {
    fn enter() -> Self {
        let outermost = RESTORE_DEPTH.with(|depth| {
            let outermost = depth.get() == 0;
            depth.set(depth.get() + 1);
            outermost
        });
        if outermost {
            INTEGRITY_FAILURE.with(|failure| {
                failure.borrow_mut().take();
            });
        }
        Self { outermost }
    }
}

impl Drop for RestoreDepthGuard {
    fn drop(&mut self) {
        RESTORE_DEPTH.with(|depth| {
            debug_assert!(
                depth.get() > 0,
                "restore depth must be positive on guard drop, got {}",
                depth.get()
            );
            depth.set(depth.get() - 1);
        });
        if self.outermost {
            let changes = ACTIVE_CHANGES.with(|changes| mem::take(&mut *changes.borrow_mut()));
            drop(changes);
            INTEGRITY_FAILURE.with(|failure| {
                failure.borrow_mut().take();
            });
        }
    }
}

#[derive(Default)]
struct RecordedChanges {
    values: Vec<(Py<PyAny>, Option<Py<PyAny>>)>,
    exact_entry_required: bool,
}

impl RecordedChanges {
    fn clone_ref(&self, py: Python<'_>) -> Self {
        Self {
            values: self
                .values
                .iter()
                .map(|(key, value)| {
                    (
                        key.clone_ref(py),
                        value.as_ref().map(|value| value.clone_ref(py)),
                    )
                })
                .collect(),
            exact_entry_required: self.exact_entry_required,
        }
    }
}

#[derive(Default)]
struct RestorationTarget<'py> {
    desired: Option<Bound<'py, PyDict>>,
    retry: bool,
}

struct RestoreState {
    actual: Py<PyDict>,
    previous: Py<PyDict>,
    installed: Py<PyDict>,
    changes: Rc<RefCell<RecordedChanges>>,
    preserves_additions: bool,
}

struct RestoreGuard<'py> {
    py: Python<'py>,
    states: Option<Vec<RestoreState>>,
}

impl<'py> RestoreGuard<'py> {
    fn new(py: Python<'py>, capacity: usize) -> Self {
        Self {
            py,
            states: Some(Vec::with_capacity(capacity)),
        }
    }

    fn push(&mut self, state: RestoreState) {
        self.states
            .as_mut()
            .expect("restore states remain available until finish")
            .push(state);
    }

    fn restore(&self) -> PyResult<()> {
        restore_states(
            self.py,
            self.states
                .as_deref()
                .expect("restore states remain available until finish"),
        )
    }

    fn disarm(mut self) {
        self.states.take();
    }

    fn finish(mut self) -> PyResult<()> {
        let result = self.restore();
        self.states.take();
        result
    }
}

impl Drop for RestoreGuard<'_> {
    fn drop(&mut self) {
        if let Some(states) = self.states.take() {
            // A panic is already in flight, so restoration is necessarily best-effort.
            // Report a failed cleanup through Python's unraisable hook instead of
            // silently hiding possible process-global corruption.
            if let Err(error) = restore_states(self.py, &states) {
                error.write_unraisable(self.py, None);
            }
        }
    }
}

fn restore_states(py: Python<'_>, states: &[RestoreState]) -> PyResult<()> {
    const MAX_RESTORE_PASSES: usize = 16;
    let mut first_error = None;
    // Replacing an operation-installed object can synchronously execute its Python
    // finalizer. Keep every displaced value alive until the whole snapshot has been
    // restored, then reassert after those finalizers run. A reentrant finalizer can keep
    // installing new finalizable values forever, so fail closed instead of looping
    // without bound.
    //
    // This only covers destruction caused synchronously by releasing these references.
    // It deliberately does not force a process-wide garbage collection: cyclic objects
    // and runtimes with deferred finalization may run target callbacks later. Live
    // introspection executes trusted in-process code and is not a transactional sandbox.
    // Freeze a target only after its source snapshot has been verified and applied.
    // A stale snapshot consumes a pass and is recomputed; accepted targets remain fixed
    // so synchronous finalizers released by cleanup are repaired by later passes.
    let mut targets = iter::repeat_with(RestorationTarget::default)
        .take(states.len())
        .collect::<Vec<_>>();
    for pass in 1..=MAX_RESTORE_PASSES {
        let mut displaced = Vec::new();
        let applied = reassert_states(py, states, &mut targets, &mut displaced, &mut first_error);
        drop(displaced);

        if applied && states_match(py, states, &targets) {
            if pass > 1 {
                tracing::debug!(
                    operation_id = "unavailable",
                    component = "stdlib_snapshot_restoration",
                    outcome = "stabilized",
                    restore_passes = pass,
                    "stdlib snapshot restoration stabilized"
                );
            }
            if let Some(error) = first_error {
                latch_integrity_failure(py, &error);
                return Err(error);
            }
            return Ok(());
        }
    }

    record_first_error(
        &mut first_error,
        PyRuntimeError::new_err(format!(
            "stdlib restoration did not stabilize after {MAX_RESTORE_PASSES} passes"
        )),
    );
    let error = first_error.expect("restoration instability always records an error");
    tracing::error!(
        operation_id = "unavailable",
        component = "stdlib_snapshot_restoration",
        outcome = "failed",
        restore_passes = MAX_RESTORE_PASSES,
        "stdlib snapshot restoration failed to stabilize"
    );
    tracing::debug!(error = %error, "stdlib snapshot restoration failure detail");
    latch_integrity_failure(py, &error);
    Err(error)
}

fn reassert_states<'py>(
    py: Python<'py>,
    states: &[RestoreState],
    targets: &mut [RestorationTarget<'py>],
    displaced: &mut Vec<Py<PyAny>>,
    first_error: &mut Option<PyErr>,
) -> bool {
    let mut applied = true;
    let states_with_targets = states.iter().zip(targets);
    for (state, accepted) in states_with_targets {
        let actual = state.actual.bind(py);
        let current = dictionary_entries(actual);
        let first_application = accepted.desired.is_none();
        let target = match &accepted.desired {
            // A rejected retry must preserve changes to an already restored view too,
            // including deletions of additions that canonicalization had hidden.
            Some(desired) if accepted.retry => restoration_target(
                &current,
                desired,
                desired,
                &RecordedChanges::default(),
                true,
            ),
            Some(desired) => Ok(desired.clone()),
            None => restoration_target(
                &current,
                state.previous.bind(py),
                state.installed.bind(py),
                &state.changes.borrow(),
                state.preserves_additions,
            ),
        }
        .unwrap_or_else(|error| {
            record_first_error(first_error, error);
            state.previous.bind(py).clone()
        });
        if reassert_dictionary(actual, &target, &current, None, displaced, first_error) {
            if let Some(previous_target) = accepted.desired.replace(target) {
                displaced.push(previous_target.into_any().unbind());
            }
            accepted.retry = false;
            if first_application {
                // Release superseded journal values only after the accepted target owns
                // everything it restores, and inside the finalizer stabilization loop.
                for (key, value) in mem::take(&mut state.changes.borrow_mut().values) {
                    displaced.push(key);
                    displaced.extend(value);
                }
            }
        } else {
            accepted.retry = true;
            applied = false;
        }
    }
    applied
}

fn states_match(
    py: Python<'_>,
    states: &[RestoreState],
    targets: &[RestorationTarget<'_>],
) -> bool {
    states.iter().zip(targets).all(|(state, target)| {
        target
            .desired
            .as_ref()
            .is_some_and(|target| dictionary_matches(state.actual.bind(py), target))
    })
}

fn dictionary_entries(dictionary: &Bound<'_, PyDict>) -> Vec<(Py<PyAny>, Py<PyAny>)> {
    critical_section::with_critical_section(dictionary.as_any(), || {
        dictionary
            .iter()
            .map(|(key, value)| (key.unbind(), value.unbind()))
            .collect()
    })
}

fn exact_string_keys(py: Python<'_>, entries: &[(Py<PyAny>, Py<PyAny>)]) -> bool {
    entries
        .iter()
        .all(|(key, _)| key.bind(py).is_exact_instance_of::<PyString>())
}

/// Entries of `dictionary` in insertion order, read under its critical section, or `None`
/// when a key is not an exact `str`, whose lookup could run Python code.
fn exact_string_entries(dictionary: &Bound<'_, PyDict>) -> Option<Vec<(Py<PyAny>, Py<PyAny>)>> {
    let entries = dictionary_entries(dictionary);
    exact_string_keys(dictionary.py(), &entries).then_some(entries)
}

/// The target-visible dictionary after removing the engine's temporary view.
///
/// Keys still holding installed identities return to the latest journaled target change,
/// or their entry value. Other current identities and deletions survive. Additions hidden
/// by canonicalization return from the journal. Non-exact-string keys force exact entry
/// restoration without invoking their Python hash/equality methods.
fn restoration_target<'py>(
    current: &[(Py<PyAny>, Py<PyAny>)],
    previous: &Bound<'py, PyDict>,
    installed: &Bound<'py, PyDict>,
    changes: &RecordedChanges,
    preserves_additions: bool,
) -> PyResult<Bound<'py, PyDict>> {
    let py = previous.py();
    let Some(entry) = exact_string_entries(previous) else {
        return Ok(previous.clone());
    };
    if !exact_string_keys(py, current)
        || changes.exact_entry_required
        || exact_string_entries(installed).is_none()
    {
        return Ok(previous.clone());
    }
    let target = PyDict::new(py);
    // Entry order remains stable for untouched keys; operation additions follow it.
    for (key, value) in entry {
        target.set_item(key, value)?;
    }
    for (key, value) in &changes.values {
        match value {
            Some(value) => target.set_item(key, value)?,
            None => {
                if target.contains(key)? {
                    target.del_item(key)?;
                }
            }
        }
    }
    let current_values = PyDict::new(py);
    for (key, value) in current {
        current_values.set_item(key, value)?;
        let installed_here = installed
            .get_item(key)?
            .is_some_and(|installed_value| installed_value.is(value));
        if !installed_here {
            target.set_item(key, value)?;
        }
    }
    let installed_string_entries = exact_string_entries(installed).into_iter().flatten();
    for (key, _) in installed_string_entries {
        // An absent installed key was deleted after the last reassertion.
        if !current_values.contains(&key)? && target.contains(&key)? {
            target.del_item(key)?;
        }
    }
    // Builtins additions stay visible, so their absence is a target deletion. Other
    // modules' entry additions were hidden by setup and must return unless overwritten.
    if preserves_additions {
        let previous_string_entries = exact_string_entries(previous).into_iter().flatten();
        for (key, _) in previous_string_entries {
            if !installed.contains(&key)?
                && !current_values.contains(&key)?
                && target.contains(&key)?
            {
                target.del_item(key)?;
            }
        }
    }
    Ok(target)
}

/// Journal only differences the next canonicalization will displace. Values replaced
/// in the journal join the pass's retained references so their finalizers cannot run
/// while another module is still being reconciled. Inner guards share the outer journal.
fn record_changes(
    current: &[(Py<PyAny>, Py<PyAny>)],
    desired: &Bound<'_, PyDict>,
    changes: &RefCell<RecordedChanges>,
    displaced: &mut Vec<Py<PyAny>>,
) -> PyResult<()> {
    let mut changes = changes.borrow_mut();
    let py = desired.py();
    if !exact_string_keys(py, current) {
        changes.exact_entry_required = true;
        return Ok(());
    }
    let current_values = PyDict::new(py);
    for (key, value) in current {
        current_values.set_item(key, value)?;
        if desired
            .get_item(key)?
            .is_some_and(|installed| installed.is(value))
        {
            continue;
        }
        journal_change(
            py,
            &mut changes,
            key.clone_ref(py),
            Some(value.clone_ref(py)),
            displaced,
        )?;
    }
    let desired_string_entries = exact_string_entries(desired).into_iter().flatten();
    for (key, _) in desired_string_entries {
        if !current_values.contains(&key)? {
            journal_change(py, &mut changes, key, None, displaced)?;
        }
    }
    Ok(())
}

fn journal_change(
    py: Python<'_>,
    changes: &mut RecordedChanges,
    key: Py<PyAny>,
    value: Option<Py<PyAny>>,
    displaced: &mut Vec<Py<PyAny>>,
) -> PyResult<()> {
    // Both keys are exact strings, so equality cannot invoke target callbacks. Keep
    // Python keys themselves: valid Python strings can contain lone surrogates which
    // cannot be represented by Rust's UTF-8 String.
    for (previous_key, previous_value) in &mut changes.values {
        if previous_key.bind(py).eq(key.bind(py))? {
            displaced.push(mem::replace(previous_key, key));
            if let Some(old) = mem::replace(previous_value, value) {
                displaced.push(old);
            }
            return Ok(());
        }
    }
    changes.values.push((key, value));
    Ok(())
}

/// The dictionary a module is canonicalized to while the operation runs: its snapshot,
/// followed, when the module preserves additions, by the exact-`str` keys other code has
/// added since.
fn canonical_target<'py>(
    current: &[(Py<PyAny>, Py<PyAny>)],
    installed: &Bound<'py, PyDict>,
    preserves_additions: bool,
) -> PyResult<Bound<'py, PyDict>> {
    if !preserves_additions {
        return Ok(installed.clone());
    }
    if !exact_string_keys(installed.py(), current) {
        return Ok(installed.clone());
    }
    let target = installed.copy()?;
    for (key, value) in current {
        if installed.get_item(key)?.is_none() {
            target.set_item(key, value)?;
        }
    }
    Ok(target)
}

/// Apply a target only while the entries used to compute it are still current.
/// A rejected snapshot consumes the caller's bounded pass; no journal or dictionary
/// writes occur, so the next pass can compute a target preserving the concurrent change.
fn reassert_dictionary(
    actual: &Bound<'_, PyDict>,
    desired: &Bound<'_, PyDict>,
    current_entries: &[(Py<PyAny>, Py<PyAny>)],
    changes: Option<&RefCell<RecordedChanges>>,
    displaced: &mut Vec<Py<PyAny>>,
    first_error: &mut Option<PyErr>,
) -> bool {
    #[cfg(test)]
    tests::after_target_snapshot(actual);

    // Retain every displaced key and value until all modules have been rebuilt. No
    // finalizer can run while another module is being reconciled, even on a stale pass.
    let py = actual.py();
    for (key, value) in current_entries {
        displaced.push(key.clone_ref(py));
        displaced.push(value.clone_ref(py));
    }
    let desired_entries = desired.iter().collect::<Vec<_>>();
    let exact_string_keys = exact_string_keys(py, current_entries)
        && desired_entries
            .iter()
            .all(|(key, _)| key.is_exact_instance_of::<PyString>());
    // Prepare the journal outside the section too: its temporary Python dictionary
    // allocations can trigger GC. Commit it with Rust moves only after verification.
    let mut pending_changes = changes.map(|changes| RefCell::new(changes.borrow().clone_ref(py)));
    if let Some(pending) = &pending_changes {
        if let Err(error) = record_changes(current_entries, desired, pending, displaced) {
            record_first_error(first_error, error);
        }
    }
    let mut commit_journal = |displaced: &mut Vec<Py<PyAny>>| {
        if let (Some(changes), Some(pending)) = (changes, pending_changes.take()) {
            let old = mem::replace(&mut *changes.borrow_mut(), pending.into_inner());
            for (key, value) in old.values {
                displaced.push(key);
                displaced.extend(value);
            }
        }
    };
    if exact_string_keys {
        // Verify every key/value identity and length under the same critical section
        // that reconciles. Only exact strings are hashed/compared; retained references
        // prevent finalizers, so no Python code runs and the section is never suspended.
        critical_section::with_critical_section(actual.as_any(), || {
            if !dictionary_has_entries(actual, current_entries) {
                return false;
            }
            commit_journal(displaced);
            reconcile_dictionary(actual, current_entries, &desired_entries, first_error);
            true
        })
    } else {
        // Hashing or comparing a non-exact string can run Python code. Preserve the
        // exact-entry fallback outside the critical section, retaining all old entries.
        commit_journal(displaced);
        actual.clear();
        if let Err(error) = actual.update(desired.as_mapping()) {
            record_first_error(first_error, error);
        }
        true
    }
}

/// Identity-only comparison; the caller holds `actual`'s critical section.
fn dictionary_has_entries(actual: &Bound<'_, PyDict>, entries: &[(Py<PyAny>, Py<PyAny>)]) -> bool {
    actual.len() == entries.len()
        && actual
            .iter()
            .zip(entries)
            .all(|((key, value), (expected_key, expected_value))| {
                key.is(expected_key) && value.is(expected_value)
            })
}

/// Rewrite `actual` into `desired` without removing a key both hold, except to restore
/// insertion order.
///
/// On a free-threaded interpreter other threads read these stdlib dictionaries while the
/// engine restores them, so clearing and refilling one hides every builtin from them for
/// a moment (a concurrent `class` statement then fails with `NameError` for `object`).
/// Instead, keys absent from `desired` are deleted, changed values are replaced in place,
/// and only the keys from the first one out of insertion order onward are deleted and
/// reinserted, one at a time. Every key is an exact `str`, so no step runs a Python hash
/// or equality callback, and the caller retains every displaced key and value.
fn reconcile_dictionary(
    actual: &Bound<'_, PyDict>,
    current_entries: &[(Py<PyAny>, Py<PyAny>)],
    desired_entries: &[(Bound<'_, PyAny>, Bound<'_, PyAny>)],
    first_error: &mut Option<PyErr>,
) {
    let py = actual.py();
    let desired_positions = desired_entries
        .iter()
        .enumerate()
        .map(|(position, (key, _))| (key.as_ptr(), position))
        .collect::<HashMap<_, _>>();
    let current_positions = current_entries
        .iter()
        .map(|(key, _)| desired_positions.get(&key.as_ptr()).copied())
        .collect::<Vec<_>>();
    let mut current_values = vec![None; desired_entries.len()];
    let current_values_with_positions = current_entries.iter().zip(&current_positions);
    for ((_, value), position) in current_values_with_positions {
        if let Some(position) = position {
            current_values[*position] = Some(value);
        }
    }

    let current_keys_with_positions = current_entries.iter().zip(&current_positions);
    for ((key, _), position) in current_keys_with_positions {
        if position.is_none() {
            delete_entry(actual, key.bind(py), first_error);
        }
    }
    let ordered = ordered_prefix(&current_positions);
    let desired_entries_with_positions = desired_entries.iter().enumerate();
    for (position, (key, value)) in desired_entries_with_positions {
        let current = current_values[position];
        if position < ordered {
            if current.is_some_and(|current| current.is(value)) {
                continue;
            }
        } else if current.is_some() {
            delete_entry(actual, key, first_error);
        }
        if let Err(error) = actual.set_item(key, value) {
            record_first_error(first_error, error);
        }
    }
}

fn delete_entry(
    actual: &Bound<'_, PyDict>,
    key: &Bound<'_, PyAny>,
    first_error: &mut Option<PyErr>,
) {
    // Another thread may already have deleted the key, which is the outcome wanted here.
    if let Err(error) = actual.del_item(key) {
        if !error.is_instance_of::<PyKeyError>(actual.py()) {
            record_first_error(first_error, error);
        }
    }
}

/// The number of leading desired entries a dictionary already holds in insertion order.
///
/// `current_positions` maps each current key, in order, to its desired position (`None`
/// for a key `desired` lacks). Deleting the unmatched keys leaves the matched ones in
/// order, and reinsertion is needed only from the first that is not at its position.
fn ordered_prefix(current_positions: &[Option<usize>]) -> usize {
    current_positions
        .iter()
        .flatten()
        .zip(0..)
        .take_while(|(position, expected)| **position == *expected)
        .count()
}

fn dictionary_matches(actual: &Bound<'_, PyDict>, desired: &Bound<'_, PyDict>) -> bool {
    if actual.len() != desired.len() {
        return false;
    }
    // Snapshots are private, but another thread may resize a live stdlib dictionary, and
    // PyO3 panics when a dictionary changes size during iteration. Traverse it under its
    // critical section, comparing identities only, so no Python code runs inside.
    let desired_entries = desired.iter().collect::<Vec<_>>();
    critical_section::with_critical_section(actual.as_any(), || {
        actual.len() == desired_entries.len()
            && actual.iter().zip(&desired_entries).all(
                |((actual_key, actual_value), (desired_key, desired_value))| {
                    actual_key.is(desired_key) && actual_value.is(desired_value)
                },
            )
    })
}

fn record_first_error(first_error: &mut Option<PyErr>, error: PyErr) {
    if first_error.is_none() {
        *first_error = Some(error);
    }
}

fn latch_integrity_failure(py: Python<'_>, error: &PyErr) {
    INTEGRITY_FAILURE.with(|failure| {
        let mut failure = failure.borrow_mut();
        if failure.is_none() {
            *failure = Some(error.clone_ref(py));
        }
    });
}

fn latched_integrity_failure(py: Python<'_>) -> Option<PyErr> {
    INTEGRITY_FAILURE.with(|failure| failure.borrow().as_ref().map(|error| error.clone_ref(py)))
}

fn optional_module_snapshot(
    py: Python<'_>,
    module_name: &str,
    eager_attributes: &[&str],
    anchors: &[(&str, &str, &str)],
) -> PyResult<Option<ModuleSnapshot>> {
    match py.import(module_name) {
        Ok(module) => {
            ModuleSnapshot::capture_validated(module, module_name, eager_attributes, anchors)
                .map(Some)
        }
        Err(error) if is_exact_missing_module(py, &error, module_name) => Ok(None),
        Err(error) => Err(error),
    }
}

pub(crate) fn is_exact_missing_module(py: Python<'_>, error: &PyErr, module_name: &str) -> bool {
    error.is_instance_of::<PyModuleNotFoundError>(py)
        && error
            .value(py)
            .getattr("name")
            .and_then(|name| name.extract::<String>())
            .is_ok_and(|name| name == module_name)
}

#[cfg(test)]
pub(crate) struct TestAttributeRestore {
    module: Py<PyModule>,
    name: String,
    original: Option<Py<PyAny>>,
}

#[cfg(test)]
impl TestAttributeRestore {
    pub(crate) fn new(py: Python<'_>, module: &Bound<'_, PyModule>, name: &str) -> PyResult<Self> {
        let original = match module.getattr(name) {
            Ok(value) => Some(value.unbind()),
            Err(error) if error.is_instance_of::<PyAttributeError>(py) => None,
            Err(error) => return Err(error),
        };
        Ok(Self {
            module: module.clone().unbind(),
            name: name.to_owned(),
            original,
        })
    }
}

#[cfg(test)]
impl Drop for TestAttributeRestore {
    fn drop(&mut self) {
        Python::attach(|py| {
            let Ok(_runtime_permit) = io_utils::acquire_python_runtime(py) else {
                return;
            };
            let module = self.module.bind(py);
            match &self.original {
                Some(original) => {
                    let _ = module.setattr(self.name.as_str(), original.bind(py));
                }
                None => {
                    if let Err(error) = module.delattr(self.name.as_str()) {
                        if !error.is_instance_of::<PyAttributeError>(py) {
                            error.write_unraisable(py, Some(module));
                        }
                    }
                }
            }
        });
    }
}

fn stdlib(py: Python<'_>) -> PyResult<&RuntimeStdlib> {
    if let Some(stdlib) = RUNTIME_STDLIB.get(py) {
        return Ok(stdlib);
    }
    // `PyOnceLock` deliberately has undefined reentrant-initialization behavior and may
    // deadlock. Python imports execute arbitrary meta-path hooks synchronously, so reject
    // same-thread recursion before entering the cell. Ordinary concurrent callers retain
    // PyOnceLock's detach-and-wait behavior; calls after initialization take the fast path.
    let _init_guard = StdlibInitGuard::enter()?;
    RUNTIME_STDLIB.get_or_try_init(py, || {
        Ok(RuntimeStdlib {
            inspect: ModuleSnapshot::capture_validated(
                py.import(pyo3::intern!(py, "inspect"))?,
                "inspect",
                &[
                    "signature",
                    "getattr_static",
                    "isfunction",
                    "ismethod",
                    "iscoroutinefunction",
                    "isasyncgenfunction",
                    "isroutine",
                    "Signature",
                ],
                &[("signature", "inspect", "signature")],
            )?,
            functools: ModuleSnapshot::capture_validated(
                py.import(pyo3::intern!(py, "functools"))?,
                "functools",
                &["partial", "partialmethod"],
                &[("partial", "functools", "partial")],
            )?,
            c_functools: ModuleSnapshot::capture_validated(
                py.import(pyo3::intern!(py, "_functools"))?,
                "_functools",
                &["partial"],
                &[("partial", "functools", "partial")],
            )?,
            enum_module: ModuleSnapshot::capture_validated(
                py.import(pyo3::intern!(py, "enum"))?,
                "enum",
                &["Enum", "Flag", "IntFlag", "IntEnum", "StrEnum"],
                &[("Enum", "enum", "Enum")],
            )?,
            typing: ModuleSnapshot::capture_validated(
                py.import(pyo3::intern!(py, "typing"))?,
                "typing",
                &[
                    "ClassVar",
                    "ForwardRef",
                    "TypeVar",
                    "_AnyMeta",
                    "_CallableType",
                    "_GenericAlias",
                    "_LiteralGenericAlias",
                    "_SpecialForm",
                    "_SpecialGenericAlias",
                    "_TupleType",
                    "_UnionGenericAlias",
                ],
                &[("TypeVar", "typing", "TypeVar")],
            )?,
            dataclasses: ModuleSnapshot::capture_validated(
                py.import(pyo3::intern!(py, "dataclasses"))?,
                "dataclasses",
                &["InitVar", "KW_ONLY", "fields"],
                &[("fields", "dataclasses", "fields")],
            )?,
            types: ModuleSnapshot::capture_validated(
                py.import(pyo3::intern!(py, "types"))?,
                "types",
                &["GenericAlias", "UnionType"],
                // Every supported interpreter (3.9+) has `types.GenericAlias`, so a deleted or
                // substituted one is rejected. `UnionType` is deliberately eager-only: it
                // arrives in 3.10 and both consumers already degrade to `false` when it is
                // missing.
                &[("GenericAlias", "types", "GenericAlias")],
            )?,
            pkgutil: ModuleSnapshot::capture_validated(
                py.import(pyo3::intern!(py, "pkgutil"))?,
                "pkgutil",
                &["iter_modules"],
                &[("iter_modules", "pkgutil", "iter_modules")],
            )?,
            builtins: ModuleSnapshot::capture_validated(
                py.import(pyo3::intern!(py, "builtins"))?,
                "builtins",
                &["classmethod", "property", "staticmethod"],
                &[("property", "builtins", "property")],
            )?
            .preserving_additions(),
            annotationlib: optional_module_snapshot(
                py,
                "annotationlib",
                &["Format", "ForwardRef", "get_annotations"],
                &[("get_annotations", "annotationlib", "get_annotations")],
            )?,
        })
    })
}

pub(crate) fn prime(py: Python<'_>) -> PyResult<()> {
    let _runtime_permit = io_utils::acquire_python_runtime(py)?;
    stdlib(py).map(|_| ())
}

pub(crate) fn is_primed(py: Python<'_>) -> bool {
    RUNTIME_STDLIB.get(py).is_some()
}

fn module_snapshot(stdlib: &RuntimeStdlib, module: StdlibModule) -> Option<&ModuleSnapshot> {
    match module {
        StdlibModule::Inspect => Some(&stdlib.inspect),
        StdlibModule::Functools => Some(&stdlib.functools),
        StdlibModule::CFunctools => Some(&stdlib.c_functools),
        StdlibModule::Enum => Some(&stdlib.enum_module),
        StdlibModule::Typing => Some(&stdlib.typing),
        StdlibModule::Dataclasses => Some(&stdlib.dataclasses),
        StdlibModule::Types => Some(&stdlib.types),
        StdlibModule::Pkgutil => Some(&stdlib.pkgutil),
        StdlibModule::Builtins => Some(&stdlib.builtins),
        StdlibModule::Annotationlib => stdlib.annotationlib.as_ref(),
    }
}

fn module_snapshots(stdlib: &RuntimeStdlib) -> [Option<&ModuleSnapshot>; 10] {
    [
        Some(&stdlib.inspect),
        Some(&stdlib.functools),
        Some(&stdlib.c_functools),
        Some(&stdlib.enum_module),
        Some(&stdlib.typing),
        Some(&stdlib.dataclasses),
        Some(&stdlib.types),
        Some(&stdlib.pkgutil),
        Some(&stdlib.builtins),
        stdlib.annotationlib.as_ref(),
    ]
}

/// Reassert every canonical module dictionary immediately before returning a helper.
///
/// Live `__dir__`, descriptor, and annotation callbacks can mutate stdlib globals after
/// [`with_restored`] first installs the snapshots. All consumers call these accessors
/// directly before invoking the returned helper. Replacing canonical entries is not
/// enough: an added module global can shadow a builtin used by the canonical function.
/// Restore the exact key set and value identities, then reassert after synchronous
/// finalizers run. `builtins` is the exception: names added there cannot shadow a builtin,
/// so they are kept (for example `_` from `gettext.install()` during an import), while
/// its snapshotted keys are still reasserted. The outer guard remains responsible for
/// returning the target-visible dictionaries after parsing. Every displaced target
/// change is journaled after outer setup, including changes made inside nested guards.
fn reassert_all(py: Python<'_>, stdlib: &RuntimeStdlib) -> PyResult<()> {
    const MAX_CANONICAL_PASSES: usize = 16;
    // Outside `with_restored`, return snapshotted objects without mutating the public
    // stdlib dictionaries. Production helper calls run inside that guard; direct type
    // classification remains side-effect free.
    if !RESTORE_DEPTH.with(|depth| depth.get() > 0) {
        return Ok(());
    }

    let mut first_error = None;
    let canonical = |snapshot: &ModuleSnapshot,
                     current: &[(Py<PyAny>, Py<PyAny>)],
                     first_error: &mut Option<PyErr>| {
        let installed = snapshot.dictionary.bind(py);
        canonical_target(current, installed, snapshot.preserves_additions).unwrap_or_else(|error| {
            record_first_error(first_error, error);
            installed.clone()
        })
    };
    for _ in 0..MAX_CANONICAL_PASSES {
        let mut displaced = Vec::new();
        let mut applied = true;
        let snapshots = module_snapshots(stdlib).into_iter().flatten();
        for snapshot in snapshots {
            let actual = snapshot.module.bind(py).dict();
            let current = dictionary_entries(&actual);
            let target = canonical(snapshot, &current, &mut first_error);
            let changes = ACTIVE_CHANGES
                .with(|changes| changes.borrow().get(&(actual.as_ptr() as usize)).cloned());
            applied &= reassert_dictionary(
                &actual,
                &target,
                &current,
                changes.as_deref(),
                &mut displaced,
                &mut first_error,
            );
        }
        drop(displaced);

        let matches = module_snapshots(stdlib)
            .into_iter()
            .flatten()
            .all(|snapshot| {
                let actual = snapshot.module.bind(py).dict();
                let current = dictionary_entries(&actual);
                let target = canonical(snapshot, &current, &mut first_error);
                dictionary_matches(&actual, &target)
            });
        if applied && matches {
            if let Some(error) = first_error {
                latch_integrity_failure(py, &error);
                return Err(error);
            }
            return Ok(());
        }
    }

    record_first_error(
        &mut first_error,
        PyRuntimeError::new_err(format!(
            "stdlib canonicalization did not stabilize after {MAX_CANONICAL_PASSES} passes"
        )),
    );
    let error = first_error.expect("canonicalization instability always records an error");
    latch_integrity_failure(py, &error);
    Err(error)
}

pub(crate) fn attr<'py>(
    py: Python<'py>,
    module: StdlibModule,
    name: &str,
) -> PyResult<Bound<'py, PyAny>> {
    let _runtime_permit = io_utils::acquire_python_runtime(py)?;
    let stdlib = stdlib(py)?;
    reassert_all(py, stdlib)?;
    module_snapshot(stdlib, module)
        .and_then(|snapshot| snapshot.dictionary.bind(py).get_item(name).ok().flatten())
        .ok_or_else(|| {
            PyAttributeError::new_err(format!(
                "snapshotted stdlib module has no attribute {name:?}"
            ))
        })
}

pub(crate) fn optional_attr<'py>(
    py: Python<'py>,
    module: StdlibModule,
    name: &str,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    let _runtime_permit = io_utils::acquire_python_runtime(py)?;
    let stdlib = stdlib(py)?;
    reassert_all(py, stdlib)?;
    match module_snapshot(stdlib, module) {
        Some(snapshot) => snapshot.dictionary.bind(py).get_item(name),
        None => Ok(None),
    }
}

pub(crate) fn inspect_module(py: Python<'_>) -> PyResult<Bound<'_, PyModule>> {
    let _runtime_permit = io_utils::acquire_python_runtime(py)?;
    let stdlib = stdlib(py)?;
    reassert_all(py, stdlib)?;
    Ok(stdlib.inspect.module.bind(py).clone())
}

/// Temporarily expose the pre-target stdlib dictionaries while live parsing runs.
///
/// Snapshotted function objects retain their original module globals. Restoring the
/// module entries as well as holding the function objects therefore protects internal
/// dependencies such as `inspect.iscoroutinefunction -> functools.partial`. Before this
/// function returns, including on parsing failure, every key that still holds the
/// identity the engine installed returns to the latest displaced target change, or its
/// entry value when no such change exists. Other changes made while the operation ran
/// survive, including changes hidden by later helper reassertions
/// (see [`restoration_target`]). Entry canonicalization records no changes; nested guards
/// share the outermost guard's journal.
pub(crate) fn with_restored<T, E>(
    py: Python<'_>,
    operation: impl FnOnce() -> Result<T, E>,
) -> Result<T, E>
where
    E: From<PyErr>,
{
    let _runtime_permit = io_utils::acquire_python_runtime(py).map_err(E::from)?;
    let restore_depth = RestoreDepthGuard::enter();
    let stdlib = stdlib(py).map_err(E::from)?;
    let snapshots = module_snapshots(stdlib);
    let mut restore_guard = RestoreGuard::new(py, snapshots.len());
    let setup_result = (|| {
        // Capture every target-visible dictionary before changing any of them. A
        // displaced object's finalizer can mutate another stdlib module, so interleaving
        // capture and canonicalization would record a finalizer-created state as that
        // later module's entry state.
        let available_snapshots = snapshots.into_iter().flatten();
        for snapshot in available_snapshots {
            let actual = snapshot.module.bind(py).dict();
            let previous = actual.copy().map_err(E::from)?;
            restore_guard.push(RestoreState {
                actual: actual.clone().unbind(),
                previous: previous.unbind(),
                installed: snapshot.dictionary.clone_ref(py),
                preserves_additions: snapshot.preserves_additions,
                changes: ACTIVE_CHANGES.with(|changes| {
                    changes
                        .borrow()
                        .get(&(actual.as_ptr() as usize))
                        .cloned()
                        .unwrap_or_else(|| Rc::new(RefCell::new(RecordedChanges::default())))
                }),
            });
        }
        reassert_all(py, stdlib).map_err(E::from)
    })();
    if let Err(error) = setup_result {
        return resolve_with_restoration(Err(error), restore_guard.finish());
    }

    if restore_depth.outermost {
        ACTIVE_CHANGES.with(|changes| {
            let mut changes = changes.borrow_mut();
            let restore_states = restore_guard.states.as_deref().into_iter().flatten();
            for state in restore_states {
                changes.insert(state.actual.as_ptr() as usize, Rc::clone(&state.changes));
            }
        });
    }

    let mut result = Some(operation());
    let mut integrity_failure = latched_integrity_failure(py);
    if integrity_failure.is_some() {
        // Returning an integrity error discards the operation result. Drop it while the
        // entry-state snapshot is still available: owned Python values can run finalizers
        // which mutate stdlib dictionaries and must therefore precede cleanup.
        drop(result.take());
    }

    if let Err(error) = restore_guard.restore() {
        restore_guard.disarm();
        // Cleanup failure takes precedence because target-visible process-global state
        // may remain corrupted even if an earlier canonicalization failure was latched.
        return Err(E::from(error));
    }

    if integrity_failure.is_none() {
        integrity_failure = latched_integrity_failure(py);
        if integrity_failure.is_some() {
            // A reentrant finalizer can first latch an integrity failure during cleanup.
            // Discard the now-unsuccessful result, then restore the retained entry snapshot
            // once more so that result finalizers cannot poison the returned process state.
            drop(result.take());
            if let Err(error) = restore_guard.finish() {
                return Err(E::from(error));
            }
        } else {
            restore_guard.disarm();
        }
    } else {
        restore_guard.disarm();
    }

    if let Some(error) = integrity_failure {
        // Sentinel consumers may deliberately turn ordinary target-introspection errors
        // into `false`/`None`. Exact stdlib canonicalization failures are different:
        // they mean process-global integrity was not established. Latch the first such
        // failure for the whole outer operation so even a fail-soft consumer cannot
        // accidentally convert it into successful generation.
        return Err(E::from(error));
    }
    result.expect("a successful operation retains its result")
}

fn resolve_with_restoration<T, E>(
    operation: Result<T, E>,
    restoration: PyResult<()>,
) -> Result<T, E>
where
    E: From<PyErr>,
{
    match (operation, restoration) {
        // A cleanup failure means process-global sentinels may remain corrupted. It
        // therefore takes precedence over the ordinary operation error.
        (Err(_), Err(cleanup_error)) => Err(E::from(cleanup_error)),
        (Err(error), Ok(())) => Err(error),
        (Ok(_), Err(error)) => Err(E::from(error)),
        (Ok(value), Ok(())) => Ok(value),
    }
}

pub(crate) fn functools_partial(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
    attr(py, StdlibModule::CFunctools, "partial")
}

pub(crate) fn functools_partialmethod(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
    attr(py, StdlibModule::Functools, "partialmethod")
}

pub(crate) fn inspect_signature(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
    attr(py, StdlibModule::Inspect, "signature")
}

pub(crate) fn inspect_getattr_static(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
    attr(py, StdlibModule::Inspect, "getattr_static")
}

pub(crate) fn inspect_isfunction(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
    attr(py, StdlibModule::Inspect, "isfunction")
}

pub(crate) fn inspect_ismethod(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
    attr(py, StdlibModule::Inspect, "ismethod")
}

pub(crate) fn inspect_iscoroutinefunction(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
    attr(py, StdlibModule::Inspect, "iscoroutinefunction")
}

pub(crate) fn inspect_isasyncgenfunction(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
    attr(py, StdlibModule::Inspect, "isasyncgenfunction")
}

pub(crate) fn inspect_isroutine(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
    attr(py, StdlibModule::Inspect, "isroutine")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io_utils;
    #[cfg(not(any(PyPy, GraalPy)))]
    use crate::typing::Type;
    #[cfg(not(any(PyPy, GraalPy)))]
    use pyo3::exceptions::PyValueError;
    #[cfg(not(any(PyPy, GraalPy)))]
    use pyo3::types::PyList;
    use std::sync::mpsc;
    use std::{slice, thread};

    /// Runs an observation closure on drop (for example while unwinding through `with_restored`).
    struct UnwindObserver<F: FnOnce()>(Option<F>);

    impl<F: FnOnce()> Drop for UnwindObserver<F> {
        fn drop(&mut self) {
            if let Some(observe) = self.0.take() {
                observe();
            }
        }
    }

    #[cfg(not(any(PyPy, GraalPy)))]
    struct UnraisableObservation {
        event_count: usize,
        detail: Option<(bool, String, String)>,
    }

    #[cfg(not(any(PyPy, GraalPy)))]
    fn unstable_finalizer_globals<'py>(
        py: Python<'py>,
        inspect: &Bound<'py, PyModule>,
        builtins: &Bound<'py, PyModule>,
        marker: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyDict>> {
        let globals = PyDict::new(py);
        globals.set_item("inspect", inspect)?;
        globals.set_item("builtins", builtins)?;
        globals.set_item("marker", marker)?;
        py.run(
            pyo3::ffi::c_str!(
                r#"
remaining = 64

# A non-string key selects exact-entry fallback, so the Bomb is displaced rather
# than retained as a legitimate target replacement. Each finalizer rearms both.
class Bomb:
    def __del__(self):
        global remaining
        inspect.signature = marker
        if remaining:
            remaining -= 1
            builtins.property = Bomb()
            builtins.__dict__[0] = None
"#
            ),
            Some(&globals),
            None,
        )?;
        Ok(globals)
    }

    #[cfg(not(any(PyPy, GraalPy)))]
    fn disarm_finalizer_chain(
        globals: &Bound<'_, PyDict>,
        inspect: &Bound<'_, PyModule>,
        builtins: &Bound<'_, PyModule>,
        original_property: &Bound<'_, PyAny>,
        target_signature: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        globals.set_item("remaining", 0)?;
        // Replacing the last Bomb runs one finalizer, which may touch inspect.
        builtins.setattr("property", original_property)?;
        if builtins.dict().contains(0)? {
            builtins.dict().del_item(0)?;
        }
        inspect.setattr("signature", target_signature)?;
        Ok(())
    }

    #[cfg(not(any(PyPy, GraalPy)))]
    #[test]
    fn type_classification_propagates_canonicalization_failure() {
        Python::initialize();
        Python::attach(|py| {
            io_utils::with_suppressed_python_output(py, false, false, || {
                prime(py)?;
                let inspect = py.import(pyo3::intern!(py, "inspect"))?;
                let builtins = py.import(pyo3::intern!(py, "builtins"))?;
                let _inspect_restore = TestAttributeRestore::new(py, &inspect, "signature")?;
                let _builtins_restore = TestAttributeRestore::new(py, &builtins, "property")?;

                let original_property = builtins.getattr("property")?;
                let canonical_signature = inspect.getattr("signature")?;
                let marker = py.eval(pyo3::ffi::c_str!("object()"), None, None)?;
                let alias = py.eval(
                    pyo3::ffi::c_str!("__import__('typing').List[int]"),
                    None,
                    None,
                )?;
                let globals = unstable_finalizer_globals(py, &inspect, &builtins, &marker)?;
                // Sixteen finalizers each mutate a module already visited in the pass.
                // The seventeenth canonicalization pass would succeed, so a consumer
                // which swallows the first accessor error can continue with corrupted
                // process-global state and still let outer cleanup succeed.
                globals.set_item("remaining", 15)?;

                let result: crate::Result<Type> = with_restored(py, || {
                    py.run(
                        pyo3::ffi::c_str!(
                            "builtins.property = Bomb(); builtins.__dict__[0] = None"
                        ),
                        Some(&globals),
                        None,
                    )?;
                    Type::try_from(alias.clone())
                });
                disarm_finalizer_chain(
                    &globals,
                    &inspect,
                    &builtins,
                    &original_property,
                    &canonical_signature,
                )?;

                let error =
                    result.expect_err("canonicalization failure must abort type classification");
                let crate::PyBindgenError::PyError(error) = error else {
                    panic!("unexpected classification error: {error}");
                };
                assert!(
                    error.is_instance_of::<PyRuntimeError>(py)
                        && error
                            .to_string()
                            .contains("stdlib canonicalization did not stabilize"),
                    "unexpected canonicalization failure: {error}",
                );

                let recovered: crate::Result<Type> =
                    with_restored(py, || Type::try_from(alias.clone()));
                assert_eq!(
                    recovered?,
                    Type::PyList(Box::new(Type::PyInt)),
                    "a completed outer guard must clear its integrity latch",
                );
                Ok(())
            })
            .expect("type classification propagates canonicalization failure: Python test body must succeed");
        });
    }

    #[cfg(not(any(PyPy, GraalPy)))]
    #[test]
    fn discarded_success_value_is_dropped_before_integrity_cleanup() {
        Python::initialize();
        Python::attach(|py| {
            io_utils::with_suppressed_python_output(py, false, false, || {
                prime(py)?;
                let inspect = py.import(pyo3::intern!(py, "inspect"))?;
                let builtins = py.import(pyo3::intern!(py, "builtins"))?;
                let _inspect_restore = TestAttributeRestore::new(py, &inspect, "signature")?;
                let _builtins_restore = TestAttributeRestore::new(py, &builtins, "property")?;

                let original_property = builtins.getattr("property")?;
                let canonical_signature = inspect.getattr("signature")?;
                let marker = py.eval(pyo3::ffi::c_str!("object()"), None, None)?;
                let result_marker = py.eval(pyo3::ffi::c_str!("object()"), None, None)?;
                let alias = py.eval(
                    pyo3::ffi::c_str!("__import__('typing').List[int]"),
                    None,
                    None,
                )?;
                let globals = unstable_finalizer_globals(py, &inspect, &builtins, &marker)?;
                globals.set_item("remaining", 15)?;
                globals.set_item("result_marker", &result_marker)?;
                py.run(
                    pyo3::ffi::c_str!(
                        r#"
result_finalized = False
class ResultBomb:
    def __del__(self):
        global result_finalized
        result_finalized = True
        inspect.signature = result_marker
        # Exact-entry fallback makes cleanup order observable under the preservation
        # contract: this key must be gone before with_restored returns.
        inspect.__dict__[0] = result_marker
"#
                    ),
                    Some(&globals),
                    None,
                )?;

                let result: crate::Result<Py<PyAny>> = with_restored(py, || {
                    py.run(
                        pyo3::ffi::c_str!(
                            "builtins.property = Bomb(); builtins.__dict__[0] = None"
                        ),
                        Some(&globals),
                        None,
                    )?;
                    let _ = Type::try_from(alias.clone())?;
                    Ok(py
                        .eval(pyo3::ffi::c_str!("ResultBomb()"), Some(&globals), None)?
                        .unbind())
                });
                let result_was_finalized = globals
                    .get_item("result_finalized")?
                    .expect("result finalization flag exists")
                    .extract::<bool>()?;
                let signature_was_restored = inspect.getattr("signature")?.is(&canonical_signature);
                let non_string_key_was_removed = !inspect.dict().contains(0)?;
                if !non_string_key_was_removed {
                    inspect.dict().del_item(0)?;
                }
                disarm_finalizer_chain(
                    &globals,
                    &inspect,
                    &builtins,
                    &original_property,
                    &canonical_signature,
                )?;

                let error = result.expect_err("latched integrity failure must discard success");
                assert!(
                    matches!(
                        error,
                        crate::PyBindgenError::PyError(ref error)
                            if error.is_instance_of::<PyRuntimeError>(py)
                                && error
                                    .to_string()
                                    .contains("stdlib canonicalization did not stabilize")
                    ),
                    "unexpected canonicalization failure: {error}",
                );
                assert!(
                    result_was_finalized && signature_was_restored && non_string_key_was_removed,
                    "discarded success value finalized after stdlib integrity cleanup",
                );
                Ok(())
            })
            .expect("discarded success value is dropped before integrity cleanup: Python test body must succeed");
        });
    }

    #[cfg(not(any(PyPy, GraalPy)))]
    #[test]
    fn nested_guard_cannot_hide_a_latched_integrity_failure() {
        Python::initialize();
        Python::attach(|py| {
            io_utils::with_suppressed_python_output(py, false, false, || {
                prime(py)?;
                let inspect = py.import(pyo3::intern!(py, "inspect"))?;
                let builtins = py.import(pyo3::intern!(py, "builtins"))?;
                let _inspect_restore = TestAttributeRestore::new(py, &inspect, "signature")?;
                let _builtins_restore = TestAttributeRestore::new(py, &builtins, "property")?;

                let original_property = builtins.getattr("property")?;
                let canonical_signature = inspect.getattr("signature")?;
                let marker = py.eval(pyo3::ffi::c_str!("object()"), None, None)?;
                let alias = py.eval(
                    pyo3::ffi::c_str!("__import__('typing').List[int]"),
                    None,
                    None,
                )?;
                let globals = unstable_finalizer_globals(py, &inspect, &builtins, &marker)?;
                globals.set_item("remaining", 15)?;

                let result: crate::Result<()> = with_restored(py, || {
                    let _swallowed: crate::Result<Type> = with_restored(py, || {
                        py.run(
                            pyo3::ffi::c_str!(
                                "builtins.property = Bomb(); builtins.__dict__[0] = None"
                            ),
                            Some(&globals),
                            None,
                        )?;
                        Type::try_from(alias.clone())
                    });
                    Ok(())
                });
                disarm_finalizer_chain(
                    &globals,
                    &inspect,
                    &builtins,
                    &original_property,
                    &canonical_signature,
                )?;

                let error =
                    result.expect_err("an outer guard must retain a nested integrity failure");
                assert!(
                    matches!(
                        error,
                        crate::PyBindgenError::PyError(ref error)
                            if error.is_instance_of::<PyRuntimeError>(py)
                                && error
                                    .to_string()
                                    .contains("stdlib canonicalization did not stabilize")
                    ),
                    "unexpected nested canonicalization failure: {error}",
                );
                Ok(())
            })
            .expect("nested guard cannot hide a latched integrity failure: Python test body must succeed");
        });
    }

    #[cfg(not(any(PyPy, GraalPy)))]
    #[test]
    fn outer_guard_propagates_a_swallowed_nested_cleanup_failure() {
        Python::initialize();
        Python::attach(|py| {
            io_utils::with_suppressed_python_output(py, false, false, || {
                prime(py)?;
                let inspect = py.import(pyo3::intern!(py, "inspect"))?;
                let builtins = py.import(pyo3::intern!(py, "builtins"))?;
                let _inspect_restore = TestAttributeRestore::new(py, &inspect, "signature")?;
                let _builtins_restore = TestAttributeRestore::new(py, &builtins, "property")?;

                let original_property = builtins.getattr("property")?;
                let canonical_signature = inspect.getattr("signature")?;
                let marker = py.eval(pyo3::ffi::c_str!("object()"), None, None)?;
                let globals = unstable_finalizer_globals(py, &inspect, &builtins, &marker)?;
                globals.set_item("remaining", 15)?;

                let result: crate::Result<()> = with_restored(py, || {
                    let _swallowed: crate::Result<()> = with_restored(py, || {
                        py.run(
                            pyo3::ffi::c_str!(
                                "builtins.property = Bomb(); builtins.__dict__[0] = None"
                            ),
                            Some(&globals),
                            None,
                        )?;
                        Ok(())
                    });
                    Ok(())
                });
                disarm_finalizer_chain(
                    &globals,
                    &inspect,
                    &builtins,
                    &original_property,
                    &canonical_signature,
                )?;

                let error =
                    result.expect_err("an outer guard must retain a nested cleanup failure");
                assert!(
                    matches!(
                        error,
                        crate::PyBindgenError::PyError(ref error)
                            if error.is_instance_of::<PyRuntimeError>(py)
                                && error
                                    .to_string()
                                    .contains("stdlib restoration did not stabilize")
                    ),
                    "unexpected nested cleanup failure: {error}",
                );
                Ok(())
            })
            .expect("outer guard propagates a swallowed nested cleanup failure: Python test body must succeed");
        });
    }

    #[test]
    fn optional_module_suppresses_only_exact_absence() {
        Python::initialize();
        Python::attach(|py| {
            let exact = PyModuleNotFoundError::new_err("annotationlib is absent");
            exact.value(py).setattr("name", "annotationlib").expect(
                "optional module suppresses only exact absence: Python test attribute must be set",
            );
            assert!(is_exact_missing_module(py, &exact, "annotationlib"));

            let dependency = PyModuleNotFoundError::new_err("dependency is absent");
            dependency
                .value(py)
                .setattr("name", "annotationlib_dependency")
                .expect("optional module suppresses only exact absence: Python test attribute must be set");
            assert!(
                !is_exact_missing_module(py, &dependency, "annotationlib"),
                "a missing transitive dependency must propagate",
            );

            let runtime = PyRuntimeError::new_err("broken import hook");
            assert!(
                !is_exact_missing_module(py, &runtime, "annotationlib"),
                "unexpected import failures must propagate",
            );
        });
    }

    #[test]
    fn restoration_is_unwind_safe() {
        Python::initialize();
        let (tx, rx) = mpsc::channel();
        let unwind = thread::spawn(move || {
            Python::attach(|py| {
                io_utils::with_suppressed_python_output(py, false, false, || {
                    prime(py)?;
                    let inspect = py.import(pyo3::intern!(py, "inspect"))?;
                    let _restore = TestAttributeRestore::new(py, &inspect, "signature")?;
                    let added_name = "__pyo3_bindgen_added_during_unwind";
                    let _added_restore = TestAttributeRestore::new(py, &inspect, added_name)?;
                    if inspect.hasattr(added_name)? {
                        inspect.delattr(added_name)?;
                    }
                    let poison = py.eval(pyo3::ffi::c_str!("lambda value: value"), None, None)?;
                    inspect.setattr(pyo3::intern!(py, "signature"), &poison)?;

                    let _observer = UnwindObserver(Some(|| {
                        let observed = (|| -> PyResult<(bool, bool)> {
                            Ok((
                                inspect.getattr(pyo3::intern!(py, "signature"))?.is(&poison),
                                inspect.getattr(added_name)?.is(&poison),
                            ))
                        })();
                        let _ = tx.send(observed);
                    }));
                    Ok(with_restored(py, || -> PyResult<()> {
                        inspect.setattr(added_name, &poison)?;
                        panic!("intentional restoration regression panic")
                    })?)
                })
                .expect("restoration is unwind safe: Python test body must succeed");
            });
        })
        .join();
        let payload = unwind.expect_err("the regression operation must panic");
        assert_eq!(
            payload.downcast_ref::<&str>(),
            Some(&"intentional restoration regression panic"),
            "the injected panic, not a setup failure, must unwind the operation",
        );
        let (signature_restored, added_preserved) = rx
            .recv()
            .expect("observer must record post-unwind state")
            .expect("restoration is unwind safe: Python observation must succeed");
        assert!(
            signature_restored,
            "panic cleanup did not restore the target-visible inspect.signature",
        );
        assert!(
            added_preserved,
            "panic cleanup lost an attribute added by the operation",
        );
    }

    #[test]
    fn cleanup_preserves_operation_changes_to_the_entry_dictionary() {
        Python::initialize();
        Python::attach(|py| {
            io_utils::with_suppressed_python_output(py, false, false, || {
                prime(py)?;
                let inspect = py.import(pyo3::intern!(py, "inspect"))?;
                let preserved_name = "__pyo3_bindgen_preexisting_noncanonical";
                let added_name = "__pyo3_bindgen_added_during_operation";
                let _preserved_restore = TestAttributeRestore::new(py, &inspect, preserved_name)?;
                let _added_restore = TestAttributeRestore::new(py, &inspect, added_name)?;

                let original = py.eval(pyo3::ffi::c_str!("object()"), None, None)?;
                let replacement = py.eval(pyo3::ffi::c_str!("object()"), None, None)?;
                inspect.setattr(preserved_name, &original)?;
                if inspect.hasattr(added_name)? {
                    inspect.delattr(added_name)?;
                }

                let result: PyResult<()> = with_restored(py, || {
                    inspect.setattr(preserved_name, &replacement)?;
                    inspect.setattr(added_name, &replacement)?;
                    Ok(())
                });
                result?;

                assert!(
                    inspect.getattr(preserved_name)?.is(&replacement),
                    "cleanup lost a replacement of a noncanonical entry attribute",
                );
                assert!(
                    inspect.getattr(added_name)?.is(&replacement),
                    "cleanup lost an attribute added by the operation",
                );
                Ok(())
            })
            .expect("cleanup preserves operation changes to the entry dictionary: Python test body must succeed");
        });
    }

    #[test]
    fn canonicalization_does_not_invoke_a_non_string_key() {
        Python::initialize();
        Python::attach(|py| {
            io_utils::with_suppressed_python_output(py, false, false, || {
                prime(py)?;
                let inspect = py.import(pyo3::intern!(py, "inspect"))?;
                let mutation_name = "__pyo3_bindgen_mutating_key_callback";
                let _mutation_restore = TestAttributeRestore::new(py, &inspect, mutation_name)?;
                if inspect.hasattr(mutation_name)? {
                    inspect.delattr(mutation_name)?;
                }

                let globals = PyDict::new(py);
                globals.set_item("inspect", &inspect)?;
                globals.set_item(
                    "marker",
                    py.eval(pyo3::ffi::c_str!("object()"), None, None)?,
                )?;
                py.run(
                    pyo3::ffi::c_str!(
                        r#"
class MutatingKey:
    armed = False

    def __hash__(self):
        if self.armed:
            self.armed = False
            inspect.__dict__["__pyo3_bindgen_mutating_key_callback"] = marker
        return 8675309

key = MutatingKey()
inspect.__dict__[key] = marker
key.armed = True
"#
                    ),
                    Some(&globals),
                    None,
                )?;
                let key = globals
                    .get_item("key")?
                    .expect("the custom dictionary key exists");

                let observation: PyResult<(bool, bool)> = with_restored(py, || {
                    Ok((
                        !inspect
                            .dict()
                            .iter()
                            .any(|(candidate, _)| candidate.is(&key)),
                        !inspect.hasattr(mutation_name)?,
                    ))
                });

                // Gather the postconditions and remove the deliberately noncanonical test
                // key before asserting, keeping this process-global regression hermetic.
                let key_was_restored = inspect
                    .dict()
                    .iter()
                    .any(|(candidate, _)| candidate.is(&key));
                let callback_entry_was_removed = !inspect.hasattr(mutation_name)?;
                let callback_never_ran = key.getattr("armed")?.extract::<bool>()?;
                key.setattr("armed", false)?;
                inspect.dict().del_item(&key)?;
                let (key_was_hidden, callback_entry_was_hidden) = observation?;

                assert!(
                    key_was_hidden && callback_entry_was_hidden && callback_never_ran,
                    "the guarded operation did not see the exact canonical dictionary",
                );
                assert!(
                    key_was_restored && callback_entry_was_removed,
                    "cleanup did not restore the exact entry dictionary after a mutating key",
                );
                Ok(())
            })
            .expect(
                "canonicalization does not invoke a non string key: Python test body must succeed",
            );
        });
    }

    #[cfg(not(any(PyPy, GraalPy)))]
    #[test]
    fn canonicalization_reasserts_after_displaced_value_finalizers() {
        Python::initialize();
        Python::attach(|py| {
            io_utils::with_suppressed_python_output(py, false, false, || {
                prime(py)?;
                let inspect = py.import(pyo3::intern!(py, "inspect"))?;
                let builtins = py.import(pyo3::intern!(py, "builtins"))?;
                let added_name = "__pyo3_bindgen_added_during_canonicalization";
                // Drop in reverse order: removing the Bomb runs its finalizer, then the
                // inspect and added-entry guards repair those deliberate test mutations.
                let _added_restore = TestAttributeRestore::new(py, &inspect, added_name)?;
                let _inspect_restore = TestAttributeRestore::new(py, &inspect, "signature")?;
                let _builtins_restore = TestAttributeRestore::new(py, &builtins, "property")?;
                if inspect.hasattr(added_name)? {
                    inspect.delattr(added_name)?;
                }

                let canonical_signature = inspect.getattr("signature")?;
                let poison = py.eval(pyo3::ffi::c_str!("lambda value: value"), None, None)?;
                let marker = py.eval(pyo3::ffi::c_str!("object()"), None, None)?;
                inspect.setattr("signature", &poison)?;

                let globals = PyDict::new(py);
                globals.set_item("inspect", &inspect)?;
                globals.set_item("builtins", &builtins)?;
                globals.set_item("marker", &marker)?;
                globals.set_item("finalized", false)?;
                py.run(
                    pyo3::ffi::c_str!(
                        r#"
class Bomb:
    def __del__(self):
        global finalized
        finalized = True
        inspect.signature = marker
        inspect.__dict__["__pyo3_bindgen_added_during_canonicalization"] = marker
"#
                    ),
                    Some(&globals),
                    None,
                )?;

                let canonical_observation: PyResult<(bool, bool, bool)> = with_restored(py, || {
                    py.run(
                        pyo3::ffi::c_str!(
                            "builtins.property = Bomb(); builtins.__dict__[0] = None"
                        ),
                        Some(&globals),
                        None,
                    )?;
                    // Replacing the operation-created Bomb releases its last reference.
                    // Its finalizer mutates inspect, so this accessor must run a second
                    // exact-canonicalization pass before returning.
                    let _ = inspect_signature(py)?;
                    Ok((
                        globals
                            .get_item("finalized")?
                            .expect("finalized sentinel exists")
                            .extract::<bool>()?,
                        inspect.getattr("signature")?.is(&canonical_signature),
                        !inspect.hasattr(added_name)?,
                    ))
                });
                let (finalizer_ran, signature_was_canonical, added_entry_was_absent) =
                    canonical_observation?;

                assert!(
                    finalizer_ran && signature_was_canonical && added_entry_was_absent,
                    "a displaced-value finalizer corrupted the canonical operation view",
                );
                assert!(
                    inspect.getattr("signature")?.is(&marker)
                        && inspect.getattr(added_name)?.is(&marker),
                    "cleanup lost changes made by the displaced-value finalizer",
                );
                Ok(())
            })
            .expect("canonicalization reasserts after displaced value finalizers: Python test body must succeed");
        });
    }

    #[test]
    fn cleanup_tolerates_already_missing_keys_and_restores_later_modules() {
        Python::initialize();
        Python::attach(|py| {
            io_utils::with_suppressed_python_output(py, false, false, || {
                prime(py)?;
                let inspect = py.import(pyo3::intern!(py, "inspect"))?;
                let builtins = py.import(pyo3::intern!(py, "builtins"))?;
                let _inspect_restore = TestAttributeRestore::new(py, &inspect, "signature")?;
                let _builtins_restore = TestAttributeRestore::new(py, &builtins, "property")?;

                inspect.delattr(pyo3::intern!(py, "signature"))?;
                let poison = py.get_type::<PyAny>();
                builtins.setattr(pyo3::intern!(py, "property"), &poison)?;

                let result: PyResult<()> = with_restored(py, || {
                    inspect.delattr(pyo3::intern!(py, "signature"))?;
                    Ok(())
                });
                result?;

                assert!(
                    !inspect.hasattr(pyo3::intern!(py, "signature"))?,
                    "an originally-missing key must stay missing",
                );
                assert!(
                    builtins
                        .getattr(pyo3::intern!(py, "property"))?
                        .is(poison.as_any()),
                    "an already-missing earlier key aborted restoration of a later module",
                );
                Ok(())
            })
            .expect("cleanup tolerates already missing keys and restores later modules: Python test body must succeed");
        });
    }

    #[cfg(not(any(PyPy, GraalPy)))]
    #[test]
    fn cleanup_reasserts_after_displaced_value_finalizers() {
        Python::initialize();
        Python::attach(|py| {
            io_utils::with_suppressed_python_output(py, false, false, || {
                prime(py)?;
                let inspect = py.import(pyo3::intern!(py, "inspect"))?;
                let builtins = py.import(pyo3::intern!(py, "builtins"))?;
                let _inspect_restore = TestAttributeRestore::new(py, &inspect, "signature")?;
                let _builtins_restore = TestAttributeRestore::new(py, &builtins, "property")?;
                let added_name = "__pyo3_bindgen_added_by_finalizer";
                let _added_restore = TestAttributeRestore::new(py, &inspect, added_name)?;
                if inspect.hasattr(added_name)? {
                    inspect.delattr(added_name)?;
                }

                let poison = py.eval(pyo3::ffi::c_str!("lambda value: value"), None, None)?;
                let marker = py.eval(pyo3::ffi::c_str!("object()"), None, None)?;
                inspect.setattr(pyo3::intern!(py, "signature"), &poison)?;

                let globals = PyDict::new(py);
                globals.set_item("inspect", &inspect)?;
                globals.set_item("builtins", &builtins)?;
                globals.set_item("marker", &marker)?;
                globals.set_item("finalized", false)?;

                let result: PyResult<()> = with_restored(py, || {
                    py.run(
                        pyo3::ffi::c_str!(
                            r#"
class Bomb:
    def __del__(self):
        global finalized
        finalized = True
        inspect.signature = marker
        inspect.__dict__["__pyo3_bindgen_added_by_finalizer"] = marker

builtins.property = Bomb()
builtins.__dict__[0] = None
"#
                        ),
                        Some(&globals),
                        None,
                    )
                });
                result?;

                assert!(
                    globals
                        .get_item("finalized")?
                        .expect("finalized sentinel exists")
                        .extract::<bool>()?,
                    "the displaced value's finalizer did not exercise the regression",
                );
                assert!(
                    inspect.getattr(pyo3::intern!(py, "signature"))?.is(&poison),
                    "a displaced value finalizer mutated an already-restored module",
                );
                assert!(
                    !inspect.hasattr(added_name)?,
                    "a displaced value finalizer left a newly added module attribute",
                );
                Ok(())
            })
            .expect(
                "cleanup reasserts after displaced value finalizers: Python test body must succeed",
            );
        });
    }

    #[cfg(not(any(PyPy, GraalPy)))]
    #[test]
    fn cleanup_failure_takes_precedence_over_operation_failure() {
        Python::initialize();
        Python::attach(|py| {
            io_utils::with_suppressed_python_output(py, false, false, || {
                prime(py)?;
                let inspect = py.import(pyo3::intern!(py, "inspect"))?;
                let builtins = py.import(pyo3::intern!(py, "builtins"))?;
                let _inspect_restore = TestAttributeRestore::new(py, &inspect, "signature")?;
                let _builtins_restore = TestAttributeRestore::new(py, &builtins, "property")?;

                let original_property = builtins.getattr("property")?;
                let poison = py.eval(pyo3::ffi::c_str!("lambda value: value"), None, None)?;
                let marker = py.eval(pyo3::ffi::c_str!("object()"), None, None)?;
                inspect.setattr("signature", &poison)?;
                let globals = unstable_finalizer_globals(py, &inspect, &builtins, &marker)?;

                let result: PyResult<()> = with_restored(py, || -> PyResult<()> {
                    py.run(
                        pyo3::ffi::c_str!(
                            "builtins.property = Bomb(); builtins.__dict__[0] = None"
                        ),
                        Some(&globals),
                        None,
                    )?;
                    Err(PyValueError::new_err(
                        "ordinary operation failure",
                    ))
                });
                let cleanup_error = result.err();
                disarm_finalizer_chain(&globals, &inspect, &builtins, &original_property, &poison)?;

                let cleanup_error =
                    cleanup_error.expect("an unstable cleanup must fail the operation");
                assert!(
                    cleanup_error.is_instance_of::<PyRuntimeError>(py),
                    "cleanup failure was hidden by the ordinary operation error: {cleanup_error}",
                );
                assert!(
                    cleanup_error.to_string().contains("did not stabilize"),
                    "unexpected cleanup failure: {cleanup_error}",
                );
                Ok(())
            })
            .expect("cleanup failure takes precedence over operation failure: Python test body must succeed");
        });
    }

    #[cfg(not(any(PyPy, GraalPy)))]
    #[test]
    fn panic_cleanup_reports_non_stabilization_as_unraisable() {
        Python::initialize();
        let (tx, rx) = mpsc::channel();
        let unwind = thread::spawn(move || {
            Python::attach(|py| {
                io_utils::with_suppressed_python_output(py, false, false, || {
                    prime(py)?;
                    let inspect = py.import(pyo3::intern!(py, "inspect"))?;
                    let builtins = py.import(pyo3::intern!(py, "builtins"))?;
                    let sys = py.import(pyo3::intern!(py, "sys"))?;
                    let _inspect_restore = TestAttributeRestore::new(py, &inspect, "signature")?;
                    let _builtins_restore = TestAttributeRestore::new(py, &builtins, "property")?;
                    let _hook_restore = TestAttributeRestore::new(py, &sys, "unraisablehook")?;

                    let original_property = builtins.getattr("property")?;
                    let poison = py.eval(pyo3::ffi::c_str!("lambda value: value"), None, None)?;
                    let marker = py.eval(pyo3::ffi::c_str!("object()"), None, None)?;
                    inspect.setattr("signature", &poison)?;
                    let globals = unstable_finalizer_globals(py, &inspect, &builtins, &marker)?;

                    let events = PyList::empty(py);
                    let hook_globals = PyDict::new(py);
                    hook_globals.set_item("events", &events)?;
                    let hook = py.eval(
                        pyo3::ffi::c_str!("lambda args: events.append(args.exc_value)"),
                        Some(&hook_globals),
                        None,
                    )?;
                    sys.setattr("unraisablehook", hook)?;

                    let _observer = UnwindObserver(Some(|| {
                        let observed = (|| -> PyResult<UnraisableObservation> {
                            disarm_finalizer_chain(
                                &globals,
                                &inspect,
                                &builtins,
                                &original_property,
                                &poison,
                            )?;
                            let event_count = events.len();
                            let detail = if event_count > 0 {
                                let cleanup_error = events.get_item(0)?;
                                Some((
                                    cleanup_error.is_instance_of::<PyRuntimeError>(),
                                    cleanup_error.str()?.to_string_lossy().into_owned(),
                                    format!("{cleanup_error:?}"),
                                ))
                            } else {
                                None
                            };
                            Ok(UnraisableObservation {
                                event_count,
                                detail,
                            })
                        })();
                        let _ = tx.send(observed);
                    }));
                    Ok(with_restored(py, || -> PyResult<()> {
                        py.run(
                            pyo3::ffi::c_str!(
                                "builtins.property = Bomb(); builtins.__dict__[0] = None"
                            ),
                            Some(&globals),
                            None,
                        )?;
                        panic!("intentional unstable-cleanup panic")
                    })?)
                })
                .expect("panic cleanup reports non stabilization as unraisable: Python test body must succeed");
            });
        })
        .join();
        let payload = unwind.expect_err("the regression operation must panic");
        assert_eq!(
            payload.downcast_ref::<&str>(),
            Some(&"intentional unstable-cleanup panic"),
            "the injected panic, not a setup failure, must unwind the operation",
        );
        let observation = rx
            .recv()
            .expect("observer must record post-unwind state")
            .expect("panic cleanup reports non stabilization as unraisable: Python observation must succeed");
        assert_eq!(
            observation.event_count, 1,
            "panic cleanup must report exactly one unraisable error",
        );
        let (is_runtime_error, message, debug_repr) = observation.detail.expect("event_count == 1");
        assert!(
            is_runtime_error,
            "unexpected unraisable cleanup error: {debug_repr}",
        );
        assert!(
            message.contains("did not stabilize"),
            "unexpected unraisable cleanup error: {debug_repr}",
        );
    }

    #[test]
    fn gettext_builtin_addition_survives_helper_reassertion_and_exit() {
        Python::initialize();
        Python::attach(|py| -> PyResult<()> {
            let _permit = io_utils::acquire_python_runtime(py)?;
            prime(py)?;
            let builtins = py.import("builtins")?;
            let _restore = TestAttributeRestore::new(py, &builtins, "_")?;
            let translation = with_restored(py, || -> PyResult<_> {
                py.import("gettext")?
                    .getattr("NullTranslations")?
                    .call0()?
                    .call_method0("install")?;
                let translation = builtins.getattr("_")?;
                let _ = inspect_signature(py)?;
                assert!(builtins.getattr("_")?.is(&translation));
                Ok(translation)
            })?;
            assert!(builtins.getattr("_")?.is(&translation));
            Ok(())
        })
        .expect("gettext builtin addition survives helper reassertion and exit: Python test body must succeed");
    }

    #[test]
    fn helper_reassertion_journals_latest_replacements_deletions_and_additions() {
        Python::initialize();
        Python::attach(|py| -> PyResult<()> {
            let _permit = io_utils::acquire_python_runtime(py)?;
            prime(py)?;
            let inspect = py.import("inspect")?;
            let _signature_restore = TestAttributeRestore::new(py, &inspect, "signature")?;
            let _isfunction_restore = TestAttributeRestore::new(py, &inspect, "isfunction")?;
            let _addition_restore = TestAttributeRestore::new(py, &inspect, "isinstance")?;
            let canonical = inspect.getattr("signature")?;
            let entry = py.eval(pyo3::ffi::c_str!("object()"), None, None)?;
            let first = py.eval(pyo3::ffi::c_str!("object()"), None, None)?;
            let latest = py.eval(pyo3::ffi::c_str!("object()"), None, None)?;
            inspect.setattr("signature", &entry)?;
            with_restored(py, || -> PyResult<()> {
                assert!(inspect.getattr("signature")?.is(&canonical));
                inspect.setattr("signature", &first)?;
                inspect.delattr("isfunction")?;
                inspect.setattr("isinstance", &first)?;
                let _ = inspect_signature(py)?;
                assert!(inspect.getattr("signature")?.is(&canonical));
                assert!(inspect.hasattr("isfunction")?);
                assert!(!inspect.hasattr("isinstance")?);
                inspect.setattr("signature", &latest)?;
                inspect.setattr("isinstance", &latest)?;
                let _ = inspect_signature(py)?;
                Ok(())
            })?;
            assert!(inspect.getattr("signature")?.is(&latest));
            assert!(!inspect.hasattr("isfunction")?);
            assert!(inspect.getattr("isinstance")?.is(&latest));
            Ok(())
        })
        .expect("helper reassertion journals latest replacements deletions and additions: Python test body must succeed");
    }

    #[test]
    fn journal_preserves_exact_unicode_key_objects() {
        Python::initialize();
        Python::attach(|py| -> PyResult<()> {
            let _permit = io_utils::acquire_python_runtime(py)?;
            prime(py)?;
            let inspect = py.import("inspect")?;
            let key = py.eval(pyo3::ffi::c_str!(r"'pyo3_bindgen_\ud800'"), None, None)?;
            let marker = py.eval(pyo3::ffi::c_str!("object()"), None, None)?;
            let result = with_restored(py, || -> PyResult<()> {
                inspect.dict().set_item(&key, &marker)?;
                let _ = inspect_signature(py)?;
                Ok(())
            });
            let observed = inspect.dict().get_item(&key);
            let same_key = inspect
                .dict()
                .iter()
                .any(|(candidate, _)| candidate.is(&key));
            if inspect.dict().contains(&key)? {
                inspect.dict().del_item(&key)?;
            }
            result?;
            assert!(observed?.is_some_and(|value| value.is(&marker)));
            assert!(
                same_key,
                "journal restoration replaced the target's key object"
            );
            Ok(())
        })
        .expect("journal preserves exact unicode key objects: Python test body must succeed");
    }

    #[test]
    fn untouched_installed_key_returns_to_noncanonical_entry_identity() {
        Python::initialize();
        Python::attach(|py| -> PyResult<()> {
            let _permit = io_utils::acquire_python_runtime(py)?;
            prime(py)?;
            let inspect = py.import("inspect")?;
            let _restore = TestAttributeRestore::new(py, &inspect, "signature")?;
            let canonical = inspect.getattr("signature")?;
            let entry = py.eval(pyo3::ffi::c_str!("object()"), None, None)?;
            inspect.setattr("signature", &entry)?;
            with_restored(py, || -> PyResult<()> {
                assert!(inspect_signature(py)?.is(&canonical));
                Ok(())
            })?;
            assert!(inspect.getattr("signature")?.is(&entry));
            Ok(())
        })
        .expect("untouched installed key returns to noncanonical entry identity: Python test body must succeed");
    }

    #[test]
    fn nested_guards_share_outer_changes_and_keep_changes_after_the_last_helper() {
        Python::initialize();
        Python::attach(|py| -> PyResult<()> {
            let _permit = io_utils::acquire_python_runtime(py)?;
            prime(py)?;
            let inspect = py.import("inspect")?;
            let _signature_restore = TestAttributeRestore::new(py, &inspect, "signature")?;
            let _addition_restore = TestAttributeRestore::new(py, &inspect, "isinstance")?;
            let _isfunction_restore = TestAttributeRestore::new(py, &inspect, "isfunction")?;
            let first = py.eval(pyo3::ffi::c_str!("object()"), None, None)?;
            let latest = py.eval(pyo3::ffi::c_str!("object()"), None, None)?;
            with_restored(py, || -> PyResult<()> {
                inspect.setattr("signature", &first)?;
                inspect.setattr("isinstance", &first)?;
                with_restored(py, || -> PyResult<()> {
                    assert!(!inspect.hasattr("isinstance")?);
                    let _ = inspect_signature(py)?;
                    Ok(())
                })?;
                let _ = inspect_signature(py)?;
                inspect.setattr("signature", &latest)?;
                inspect.delattr("isfunction")?;
                Ok(())
            })?;
            assert!(inspect.getattr("signature")?.is(&latest));
            assert!(inspect.getattr("isinstance")?.is(&first));
            assert!(!inspect.hasattr("isfunction")?);
            Ok(())
        })
        .expect("nested guards share outer changes and keep changes after the last helper: Python test body must succeed");
    }

    #[cfg(not(any(PyPy, GraalPy)))]
    #[test]
    fn superseded_journal_values_finalize_inside_cleanup_stabilization() {
        Python::initialize();
        Python::attach(|py| -> PyResult<()> {
            let _permit = io_utils::acquire_python_runtime(py)?;
            prime(py)?;
            let inspect = py.import("inspect")?;
            let _signature_restore = TestAttributeRestore::new(py, &inspect, "signature")?;
            let _addition_restore = TestAttributeRestore::new(py, &inspect, "journal_bomb")?;
            let canonical = inspect.getattr("signature")?;
            let globals = PyDict::new(py);
            globals.set_item("inspect", &inspect)?;
            py.run(
                pyo3::ffi::c_str!(
                    r#"
finalized = False
class Bomb:
    def __del__(self):
        global finalized
        finalized = True
        inspect.signature = None
"#
                ),
                Some(&globals),
                None,
            )?;
            with_restored(py, || -> PyResult<()> {
                py.run(
                    pyo3::ffi::c_str!("inspect.journal_bomb = Bomb()"),
                    Some(&globals),
                    None,
                )?;
                let _ = inspect_signature(py)?;
                assert!(!globals.get_item("finalized")?.expect("superseded journal values finalize inside cleanup stabilization: expected dictionary test entry must be present").extract::<bool>()?);
                inspect.setattr("journal_bomb", py.None())?;
                Ok(())
            })?;
            assert!(globals.get_item("finalized")?.expect("superseded journal values finalize inside cleanup stabilization: expected dictionary test entry must be present").extract::<bool>()?);
            assert!(inspect.getattr("signature")?.is(&canonical));
            assert!(inspect.getattr("journal_bomb")?.is_none());
            Ok(())
        })
        .expect("superseded journal values finalize inside cleanup stabilization: Python test body must succeed");
    }

    type ReconciliationHook = Box<dyn for<'py> FnMut(&Bound<'py, PyDict>)>;

    thread_local! {
        static AFTER_TARGET_SNAPSHOT: RefCell<Option<ReconciliationHook>> = RefCell::new(None);
    }

    pub(super) fn after_target_snapshot(actual: &Bound<'_, PyDict>) {
        AFTER_TARGET_SNAPSHOT.with(|hook| {
            if let Some(hook) = &mut *hook.borrow_mut() {
                hook(actual);
            }
        });
    }

    struct SnapshotHook;

    impl SnapshotHook {
        fn install(hook: ReconciliationHook) -> Self {
            AFTER_TARGET_SNAPSHOT.with(|slot| {
                assert!(slot.borrow_mut().replace(hook).is_none());
            });
            Self
        }
    }

    impl Drop for SnapshotHook {
        fn drop(&mut self) {
            AFTER_TARGET_SNAPSHOT.with(|slot| slot.borrow_mut().take());
        }
    }

    #[test]
    fn restoration_retries_a_concurrent_write_after_target_snapshot() {
        Python::initialize();
        Python::attach(|py| -> PyResult<()> {
            let installed = private_dictionary(py, 4)?;
            let previous = private_dictionary(py, 4)?;
            let actual = installed.copy()?;
            let marker = py.None();
            let calls = Rc::new(Cell::new(0));
            let hook_calls = Rc::clone(&calls);
            let _hook = SnapshotHook::install(Box::new(move |actual| {
                hook_calls.set(hook_calls.get() + 1);
                if hook_calls.get() == 1 {
                    // Keep the length unchanged: length alone cannot detect this race.
                    actual.set_item("k0", &marker).expect("restoration retries a concurrent write after target snapshot: dictionary test entry must be set");
                    actual.del_item("k1").expect("restoration retries a concurrent write after target snapshot: dictionary test entry must be set");
                    actual.set_item("concurrent_addition", &marker).expect("restoration retries a concurrent write after target snapshot: dictionary test entry must be set");
                }
            }));
            let state = RestoreState {
                actual: actual.clone().unbind(),
                previous: previous.clone().unbind(),
                installed: installed.unbind(),
                changes: Rc::default(),
                preserves_additions: false,
            };
            restore_states(py, &[state])?;
            assert!(actual.get_item("k0")?.expect("restoration retries a concurrent write after target snapshot: expected dictionary test entry must be present").is_none());
            assert!(!actual.contains("k1")?);
            assert!(actual.get_item("concurrent_addition")?.expect("restoration retries a concurrent write after target snapshot: expected dictionary test entry must be present").is_none());
            assert!(
                actual
                    .get_item("k3")?
                    .expect("restoration retries a concurrent write after target snapshot: expected dictionary test entry must be present")
                    .is(previous.get_item("k3")?.expect("restoration retries a concurrent write after target snapshot: expected dictionary test entry must be present"))
            );
            assert_eq!(calls.get(), 2, "a stale snapshot must consume one pass");
            Ok(())
        })
        .expect("restoration retries a concurrent write after target snapshot: Python test body must succeed");
    }

    #[test]
    fn restoration_recomputes_a_stale_previously_accepted_target() {
        Python::initialize();
        Python::attach(|py| -> PyResult<()> {
            let installed = private_dictionary(py, 2)?;
            let previous = private_dictionary(py, 2)?;
            previous.set_item("hidden_addition", 1)?;
            let actual = installed.copy()?;
            let state = RestoreState {
                actual: actual.clone().unbind(),
                previous: previous.unbind(),
                installed: installed.unbind(),
                changes: Rc::default(),
                preserves_additions: false,
            };
            let mut targets = [RestorationTarget::default()];
            let mut displaced = Vec::new();
            let mut error = None;
            assert!(reassert_states(
                py,
                slice::from_ref(&state),
                &mut targets,
                &mut displaced,
                &mut error
            ));
            let calls = Rc::new(Cell::new(0));
            let hook_calls = Rc::clone(&calls);
            let _hook = SnapshotHook::install(Box::new(move |actual| {
                hook_calls.set(hook_calls.get() + 1);
                if hook_calls.get() == 1 {
                    actual.set_item("k0", actual.py().None()).expect("restoration recomputes a stale previously accepted target: dictionary test entry must be set");
                    actual.del_item("hidden_addition").expect("restoration recomputes a stale previously accepted target: dictionary test entry must be set");
                }
            }));
            assert!(!reassert_states(
                py,
                slice::from_ref(&state),
                &mut targets,
                &mut displaced,
                &mut error
            ));
            assert!(reassert_states(
                py,
                slice::from_ref(&state),
                &mut targets,
                &mut displaced,
                &mut error
            ));
            assert!(error.is_none());
            assert!(actual.get_item("k0")?.expect("restoration recomputes a stale previously accepted target: expected dictionary test entry must be present").is_none());
            assert!(!actual.contains("hidden_addition")?);
            assert!(states_match(py, &[state], &targets));
            Ok(())
        })
        .expect("restoration recomputes a stale previously accepted target: Python test body must succeed");
    }

    #[test]
    fn reassertion_rejects_each_kind_of_stale_snapshot() {
        Python::initialize();
        Python::attach(|py| -> PyResult<()> {
            for mutation in 0..3 {
                let desired = private_dictionary(py, 2)?;
                let actual = desired.copy()?;
                let current = dictionary_entries(&actual);
                let _hook = SnapshotHook::install(Box::new(move |actual| match mutation {
                    0 => actual.set_item("k0", actual.py().None()).expect("reassertion rejects each kind of stale snapshot: dictionary test entry must be set"),
                    1 => {
                        let value = actual.get_item("k1").expect("reassertion rejects each kind of stale snapshot: dictionary test entry must be set").expect("reassertion rejects each kind of stale snapshot: dictionary test entry must be set");
                        actual.del_item("k1").expect("reassertion rejects each kind of stale snapshot: dictionary test entry must be set");
                        actual
                            .set_item(PyString::new(actual.py(), "k1"), value)
                            .expect("reassertion rejects each kind of stale snapshot: dictionary test entry must be set");
                    }
                    _ => actual.set_item("extra", actual.py().None()).expect("reassertion rejects each kind of stale snapshot: dictionary test entry must be set"),
                }));
                let changes = RefCell::new(RecordedChanges::default());
                let mut displaced = Vec::new();
                let mut error = None;
                assert!(!reassert_dictionary(
                    &actual,
                    &desired,
                    &current,
                    Some(&changes),
                    &mut displaced,
                    &mut error
                ));
                assert!(error.is_none());
                assert!(
                    changes.borrow().values.is_empty(),
                    "a stale pass must not journal"
                );
                assert!(
                    !dictionary_matches(&actual, &desired),
                    "a stale pass must not write"
                );
            }
            Ok(())
        })
        .expect("reassertion rejects each kind of stale snapshot: Python test body must succeed");
    }

    #[test]
    fn persistent_concurrent_writes_exhaust_the_restoration_pass_bound() {
        Python::initialize();
        Python::attach(|py| -> PyResult<()> {
            let _depth = RestoreDepthGuard::enter();
            let installed = private_dictionary(py, 2)?;
            let previous = private_dictionary(py, 2)?;
            let actual = installed.copy()?;
            let calls = Rc::new(Cell::new(0));
            let hook_calls = Rc::clone(&calls);
            let _hook = SnapshotHook::install(Box::new(move |actual| {
                hook_calls.set(hook_calls.get() + 1);
                actual.set_item("k0", PyDict::new(actual.py())).expect("persistent concurrent writes exhaust the restoration pass bound: dictionary test entry must be set");
            }));
            let state = RestoreState {
                actual: actual.clone().unbind(),
                previous: previous.unbind(),
                installed: installed.clone().unbind(),
                changes: Rc::default(),
                preserves_additions: false,
            };
            let error = restore_states(py, &[state])
                .expect_err("a persistent writer must exhaust the bound");
            assert!(error.is_instance_of::<PyRuntimeError>(py));
            assert!(
                error
                    .to_string()
                    .contains("did not stabilize after 16 passes")
            );
            assert_eq!(calls.get(), 16);
            assert!(actual.get_item("k0")?.expect("persistent concurrent writes exhaust the restoration pass bound: expected dictionary test entry must be present").is_instance_of::<PyDict>());
            assert!(
                actual
                    .get_item("k1")?
                    .expect("persistent concurrent writes exhaust the restoration pass bound: expected dictionary test entry must be present")
                    .is(installed.get_item("k1")?.expect("persistent concurrent writes exhaust the restoration pass bound: expected dictionary test entry must be present"))
            );
            Ok(())
        })
        .expect("persistent concurrent writes exhaust the restoration pass bound: Python test body must succeed");
    }

    #[test]
    fn canonicalization_retries_concurrent_builtin_additions_after_target_snapshot() {
        Python::initialize();
        Python::attach(|py| -> PyResult<()> {
            let _permit = io_utils::acquire_python_runtime(py)?;
            prime(py)?;
            let builtins = py.import("builtins")?;
            let _first_restore =
                TestAttributeRestore::new(py, &builtins, "pyo3_bindgen_race_first")?;
            let _second_restore =
                TestAttributeRestore::new(py, &builtins, "pyo3_bindgen_race_second")?;
            with_restored(py, || -> PyResult<()> {
                builtins.setattr("pyo3_bindgen_race_first", 1)?;
                let pointer = builtins.dict().as_ptr();
                let calls = Rc::new(Cell::new(0));
                let hook_calls = Rc::clone(&calls);
                let _hook = SnapshotHook::install(Box::new(move |actual| {
                    if actual.as_ptr() == pointer {
                        hook_calls.set(hook_calls.get() + 1);
                        if hook_calls.get() == 1 {
                            actual.set_item("pyo3_bindgen_race_first", 2).expect("canonicalization retries concurrent builtin additions after target snapshot: dictionary test entry must be set");
                            actual.set_item("pyo3_bindgen_race_second", 3).expect("canonicalization retries concurrent builtin additions after target snapshot: dictionary test entry must be set");
                        }
                    }
                }));
                let _ = inspect_signature(py)?;
                assert_eq!(
                    calls.get(),
                    2,
                    "a stale canonical snapshot must consume one pass"
                );
                assert_eq!(
                    builtins
                        .getattr("pyo3_bindgen_race_first")?
                        .extract::<i32>()?,
                    2
                );
                assert_eq!(
                    builtins
                        .getattr("pyo3_bindgen_race_second")?
                        .extract::<i32>()?,
                    3
                );
                Ok(())
            })?;
            assert_eq!(
                builtins
                    .getattr("pyo3_bindgen_race_first")?
                    .extract::<i32>()?,
                2
            );
            assert_eq!(
                builtins
                    .getattr("pyo3_bindgen_race_second")?
                    .extract::<i32>()?,
                3
            );
            Ok(())
        })
        .expect("canonicalization retries concurrent builtin additions after target snapshot: Python test body must succeed");
    }

    /// A private dictionary with `count` exact-string keys `k0`, `k1`, ... and fresh
    /// object values, so tampering never touches a shared stdlib module.
    fn private_dictionary(py: Python<'_>, count: usize) -> PyResult<Bound<'_, PyDict>> {
        let dictionary = PyDict::new(py);
        for index in 0..count {
            let value = py.get_type::<PyAny>().call0()?;
            dictionary.set_item(PyString::intern(py, &format!("k{index}")), value)?;
        }
        Ok(dictionary)
    }

    #[test]
    fn private_dictionary_does_not_depend_on_the_mutable_object_builtin() {
        Python::initialize();
        Python::attach(|py| -> PyResult<()> {
            let _runtime_permit = io_utils::acquire_python_runtime(py)?;
            let builtins = py.import(pyo3::intern!(py, "builtins"))?;
            let _restore = TestAttributeRestore::new(py, &builtins, "object")?;
            builtins.delattr("object")?;

            let dictionary = private_dictionary(py, 1)?;
            assert!(dictionary.contains("k0")?);
            Ok(())
        })
        .expect("private dictionary creation must not depend on the mutable object builtin");
    }

    fn reassert_cleanly(actual: &Bound<'_, PyDict>, desired: &Bound<'_, PyDict>) {
        let mut displaced = Vec::new();
        let mut first_error = None;
        let current = dictionary_entries(actual);
        assert!(reassert_dictionary(
            actual,
            desired,
            &current,
            None,
            &mut displaced,
            &mut first_error
        ));
        assert!(first_error.is_none(), "unexpected error: {first_error:?}");
        assert!(dictionary_matches(actual, desired));
    }

    #[test]
    fn ordered_prefix_stops_at_the_first_key_out_of_place() {
        assert_eq!(ordered_prefix(&[]), 0);
        assert_eq!(ordered_prefix(&[Some(0), Some(1), Some(2)]), 3);
        assert_eq!(
            ordered_prefix(&[Some(0), None, Some(1), Some(3), Some(2)]),
            2
        );
        assert_eq!(ordered_prefix(&[Some(1), Some(0)]), 0);
        assert_eq!(ordered_prefix(&[Some(0), Some(2)]), 1);
    }

    #[test]
    fn reassertion_restores_the_exact_keys_values_and_order() {
        Python::initialize();
        Python::attach(|py| -> PyResult<()> {
            let desired = private_dictionary(py, 8)?;

            // An added key and a replaced value are repaired in place.
            let actual = desired.copy()?;
            actual.set_item("shadow", 1)?;
            actual.set_item("k3", 2)?;
            reassert_cleanly(&actual, &desired);

            // A deleted key and a key moved to the end are reinserted in order.
            let actual = desired.copy()?;
            actual.del_item("k2")?;
            let moved = actual.get_item("k5")?.expect("k5 is present");
            actual.del_item("k5")?;
            actual.set_item("k5", moved)?;
            reassert_cleanly(&actual, &desired);

            // An equal key of another identity gives way to the desired key object.
            let actual = desired.copy()?;
            let value = actual.get_item("k7")?.expect("k7 is present");
            actual.del_item("k7")?;
            actual.set_item(PyString::new(py, "k7"), value)?;
            reassert_cleanly(&actual, &desired);

            // A key that is not an exact `str` takes the clearing path.
            let actual = desired.copy()?;
            let key = py.eval(
                pyo3::ffi::c_str!("type('Name', (str,), {})('extra')"),
                None,
                None,
            )?;
            actual.set_item(key, 1)?;
            reassert_cleanly(&actual, &desired);
            Ok(())
        })
        .expect(
            "reassertion restores the exact keys values and order: Python test body must succeed",
        );
    }

    #[test]
    fn reassertion_never_hides_an_unchanged_key_from_a_concurrent_reader() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        // A stress test: on a free-threaded interpreter another thread can read a stdlib
        // dictionary while the engine restores it, and a key that was never displaced
        // must stay visible throughout. Overlap is likely there, not guaranteed; a GIL
        // build cannot interleave inside one restoration, so it always passes.
        Python::initialize();
        let (actual, desired) = Python::attach(|py| -> PyResult<_> {
            let desired = private_dictionary(py, 64)?;
            Ok((desired.copy()?.unbind(), desired.unbind()))
        })
        .expect("reassertion never hides an unchanged key from a concurrent reader: Python test body must succeed");
        let stop = Arc::new(AtomicBool::new(false));
        let reading = Arc::new(AtomicBool::new(false));
        let reader = {
            let actual = Python::attach(|py| actual.clone_ref(py));
            let stop = Arc::clone(&stop);
            let reading = Arc::clone(&reading);
            thread::spawn(move || {
                let mut misses = 0_usize;
                while !stop.load(Ordering::Relaxed) {
                    Python::attach(|py| {
                        let actual = actual.bind(py);
                        for key in ["k0", "k1", "k31"] {
                            if !actual.contains(key).expect("reassertion never hides an unchanged key from a concurrent reader: dictionary membership check must succeed") {
                                misses += 1;
                            }
                        }
                    });
                    reading.store(true, Ordering::Relaxed);
                }
                misses
            })
        };
        while !reading.load(Ordering::Relaxed) {
            thread::yield_now();
        }
        for round in 0..10_000_usize {
            Python::attach(|py| {
                let actual = actual.bind(py);
                actual.set_item("shadow", round).expect("reassertion never hides an unchanged key from a concurrent reader: dictionary test entry must be set");
                actual.set_item("k40", round).expect("reassertion never hides an unchanged key from a concurrent reader: dictionary test entry must be set");
                // Moving `k48` to the end forces the reinsertion path from there on.
                let moved = actual.get_item("k48").expect("reassertion never hides an unchanged key from a concurrent reader: dictionary test entry must be set").expect("reassertion never hides an unchanged key from a concurrent reader: dictionary test entry must be set");
                actual.del_item("k48").expect("reassertion never hides an unchanged key from a concurrent reader: dictionary test entry must be set");
                actual.set_item("k48", moved).expect("reassertion never hides an unchanged key from a concurrent reader: dictionary test entry must be set");
                reassert_cleanly(actual, desired.bind(py));
            });
        }
        stop.store(true, Ordering::Relaxed);
        assert_eq!(reader.join().expect("reassertion never hides an unchanged key from a concurrent reader: test fixture operation must succeed"), 0, "an unchanged key disappeared");
    }
}
