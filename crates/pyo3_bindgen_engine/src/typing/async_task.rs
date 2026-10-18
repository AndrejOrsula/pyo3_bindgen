//! Token emission for opt-in, attachment-bound Python task adapters.
//!
//! This leaf has no dependency on live acquisition, IR, or the engine's type model.
//! The caller supplies collision-free helper and wrapper-module identifiers, the
//! wrapper type path, a signature fragment, the raw coroutine-creation expression,
//! the owned result type, and its conversion expression. The generated helper always
//! performs loop preflight before evaluating the coroutine expression.

use proc_macro2::TokenStream;
use quote::quote;
use syn::Ident;

/// Emit the shared wrapper once in the caller's generated binding scope.
///
/// The caller allocates `module_ident` with the same collision checks used for other
/// generated names. Its visibility lets bindings in descendant modules reuse the
/// wrapper without fixing a crate-root location or reserving a global module name.
pub(crate) fn emit_task_support(module_ident: &Ident) -> TokenStream {
    quote! {
        #[doc(hidden)]
        pub mod #module_ident {
            use ::pyo3::types::PyAnyMethods as _;
            use ::pyo3::{Bound, PyAny, PyResult, Python};

            /// Attachment-bound handle for a caller-owned Python asyncio Task.
            #[doc(hidden)]
            pub struct Task<'py, T> {
                task: Bound<'py, PyAny>,
                convert_result:
                    fn(Python<'py>, Bound<'py, PyAny>) -> PyResult<T>,
            }

            impl<'py, T> Task<'py, T> {
                /// Construct a typed view over an already-scheduled Python Task.
                #[doc(hidden)]
                pub fn from_task(
                    task: Bound<'py, PyAny>,
                    convert_result: fn(Python<'py>, Bound<'py, PyAny>) -> PyResult<T>,
                ) -> Self {
                    Self { task, convert_result }
                }

                /// Borrow the actual Python Task so callers can await or inspect it.
                pub fn as_task(&self) -> &Bound<'py, PyAny> {
                    &self.task
                }

                /// Request Python task cancellation. The caller owns cancellation progress.
                pub fn cancel(&self) -> PyResult<bool> {
                    self.task.call_method0("cancel")?.extract()
                }

                /// Whether the Python Task has completed or been cancelled.
                pub fn is_done(&self) -> PyResult<bool> {
                    self.task.call_method0("done")?.extract()
                }

                /// Convert the completed value without blocking the event loop.
                ///
                /// `Ok(None)` means pending. A successful Python `None` value is
                /// represented as `Ok(Some(...))` according to the generated result
                /// type and conversion expression. Python exceptions and cancellation
                /// remain `PyErr` values.
                pub fn result(&self) -> PyResult<::core::option::Option<T>> {
                    let py = self.task.py();
                    if !self.is_done()? {
                        return ::core::result::Result::Ok(::core::option::Option::None);
                    }
                    let value = self.task.call_method0("result")?;
                    (self.convert_result)(py, value).map(::core::option::Option::Some)
                }
            }
        }
    }
}

/// Emit one `<name>_task` helper.
///
/// `parameters` is the comma-terminated list of ordinary generated Rust parameters.
/// `coroutine_creation` must be a `PyResult<Bound<'py, PyAny>>` expression which calls
/// the existing raw binding. It is evaluated only after the supplied loop passes all
/// three preflight checks. `task_type_path` names the wrapper emitted by
/// [`emit_task_support`]. `result_conversion` is a `PyResult<OwnedResult>` expression
/// using locals named `py` and `value`.
// Keep token fragments and allocated identifiers explicit at the generation boundary.
#[expect(clippy::too_many_arguments)]
pub(crate) fn emit_task_helper(
    helper_ident: &Ident,
    loop_ident: &Ident,
    receiver: bool,
    parameters: &TokenStream,
    coroutine_creation: &TokenStream,
    task_type_path: &TokenStream,
    result_type: &TokenStream,
    result_conversion: &TokenStream,
) -> TokenStream {
    let receiver = receiver.then(|| quote!(&self,));
    quote! {
        pub fn #helper_ident<'py>(
            #receiver
            py: ::pyo3::Python<'py>,
            #loop_ident: &::pyo3::Bound<'py, ::pyo3::PyAny>,
            #parameters
        ) -> ::pyo3::PyResult<#task_type_path<'py, #result_type>> {
            use ::pyo3::exceptions::PyRuntimeError;
            use ::pyo3::types::PyAnyMethods as _;

            let __pyo3_bindgen_loop_closed: ::core::primitive::bool =
                #loop_ident.call_method0("is_closed")?.extract()?;
            if __pyo3_bindgen_loop_closed {
                return ::core::result::Result::Err(PyRuntimeError::new_err(
                    "async task adapter requires an open event loop",
                ));
            }

            let __pyo3_bindgen_loop_running: ::core::primitive::bool =
                #loop_ident.call_method0("is_running")?.extract()?;
            if !__pyo3_bindgen_loop_running {
                return ::core::result::Result::Err(PyRuntimeError::new_err(
                    "async task adapter requires a running event loop",
                ));
            }

            let __pyo3_bindgen_current_loop =
                py.import("asyncio")?.call_method0("get_running_loop")?;
            if !__pyo3_bindgen_current_loop.is(#loop_ident) {
                return ::core::result::Result::Err(PyRuntimeError::new_err(
                    "async task adapter must use the running loop on the calling thread",
                ));
            }

            let __pyo3_bindgen_coroutine: ::pyo3::Bound<'py, ::pyo3::PyAny> =
                (#coroutine_creation)?;
            let __pyo3_bindgen_task = match #loop_ident.call_method1(
                "create_task",
                (&__pyo3_bindgen_coroutine,),
            ) {
                ::core::result::Result::Ok(task) => task,
                ::core::result::Result::Err(schedule_error) => {
                    if let ::core::result::Result::Err(close_error) =
                        __pyo3_bindgen_coroutine.call_method0("close")
                    {
                        schedule_error.set_cause(py, ::core::option::Option::Some(close_error));
                    }
                    return ::core::result::Result::Err(schedule_error);
                }
            };

            ::core::result::Result::Ok(#task_type_path::from_task(
                __pyo3_bindgen_task,
                |py, value| {
                    let _ = py;
                    #result_conversion
                },
            ))
        }
    }
}
