#[allow(
    clippy::all,
    clippy::nursery,
    clippy::pedantic,
    clippy::restriction,
    missing_docs,
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    rustdoc::all,
    unused
)]
///Synthetic universal base trait of every generated Python-object newtype.
///
///Exposes the wrapped Python handle so default-bodied accessor/method
///traits can reach it generically. Also provides generic checked
///downcasts to any concrete newtype. Emitted once per generation.
pub trait PyObjectBase {
    ///Borrow the wrapped Python object handle.
    fn __pyo3_obj(&self) -> &::pyo3::Py<::pyo3::types::PyAny>;
    ///Borrow the wrapped Python object, bound to `py`.
    #[inline]
    fn bind<'py>(
        &self,
        py: ::pyo3::marker::Python<'py>,
    ) -> &::pyo3::Bound<'py, ::pyo3::types::PyAny> {
        self.__pyo3_obj().bind(py)
    }
    ///Borrow the wrapped Python object as an untyped `PyAny`.
    #[inline]
    fn as_any<'py>(
        &self,
        py: ::pyo3::marker::Python<'py>,
    ) -> &::pyo3::Bound<'py, ::pyo3::types::PyAny> {
        self.bind(py)
    }
    ///Checked downcast to a concrete newtype `U` via `isinstance`.
    ///
    ///Returns `Ok(Some(U))` when the wrapped object is an instance of
    ///`U`'s Python class, `Ok(None)` otherwise.
    fn try_downcast<U: PyTypeMarker>(
        &self,
        py: ::pyo3::marker::Python<'_>,
    ) -> ::pyo3::PyResult<::std::option::Option<U>>
    where
        Self: ::core::marker::Sized,
    {
        let expected_type = __pyo3_bindgen_resolve_py_type(
            py,
            <U as PyTypeMarker>::PY_CLASS,
        )?;
        let obj = self.__pyo3_obj().bind(py);
        if ::pyo3::types::PyAnyMethods::is_instance(obj, expected_type.as_any())? {
            ::std::result::Result::Ok(
                ::std::option::Option::Some(
                    <U as PyTypeMarker>::__from_obj(self.__pyo3_obj().clone_ref(py)),
                ),
            )
        } else {
            ::std::result::Result::Ok(::std::option::Option::None)
        }
    }
    ///Checked downcast to a concrete newtype `U`, erroring on mismatch.
    ///
    ///Like [`try_downcast`](Self::try_downcast) but maps a type mismatch
    ///to a Python `TypeError`.
    fn downcast<U: PyTypeMarker>(
        &self,
        py: ::pyo3::marker::Python<'_>,
    ) -> ::pyo3::PyResult<U>
    where
        Self: ::core::marker::Sized,
    {
        match self.try_downcast::<U>(py)? {
            ::std::option::Option::Some(value) => ::std::result::Result::Ok(value),
            ::std::option::Option::None => {
                ::std::result::Result::Err(
                    ::pyo3::exceptions::PyTypeError::new_err(
                        "checked downcast failed: object is not an instance of the target Python class",
                    ),
                )
            }
        }
    }
}
#[allow(
    clippy::all,
    clippy::nursery,
    clippy::pedantic,
    clippy::restriction,
    missing_docs,
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    rustdoc::all,
    unused
)]
///Generic type marker for every generated Python-object newtype.
///
///Records the registered Python class name and the unchecked
///wrap/unwrap of the underlying handle, powering the zero-cost upcast
///impls and the checked downcasts. Emitted once per generation.
pub trait PyTypeMarker: ::core::marker::Sized + PyObjectBase {
    ///Fully-qualified, dotted Python class name of this newtype.
    const PY_CLASS: &'static ::core::primitive::str;
    ///Wrap a Python handle as this newtype without any type check.
    fn __from_obj(obj: ::pyo3::Py<::pyo3::types::PyAny>) -> Self;
    ///Unwrap this newtype back into its underlying Python handle.
    fn __into_obj(self) -> ::pyo3::Py<::pyo3::types::PyAny>;
    ///Clone this newtype, sharing the underlying Python object.
    #[inline]
    fn clone_ref(&self, py: ::pyo3::marker::Python<'_>) -> Self {
        Self::__from_obj(self.__pyo3_obj().clone_ref(py))
    }
}
#[allow(
    clippy::all,
    clippy::nursery,
    clippy::pedantic,
    clippy::restriction,
    missing_docs,
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    rustdoc::all,
    unused
)]
///Resolve a dotted Python class path to its runtime type object.
///
///Imports the module prefix (everything before the final `.`) and
///`getattr`s the final segment. Generic helper emitted once per
///generation; powers the checked downcasts on [`PyObjectBase`].
pub fn __pyo3_bindgen_resolve_py_type<'py>(
    py: ::pyo3::marker::Python<'py>,
    py_class: &::core::primitive::str,
) -> ::pyo3::PyResult<::pyo3::Bound<'py, ::pyo3::types::PyAny>> {
    match py_class.rsplit_once('.') {
        ::std::option::Option::Some((module_path, attr)) => {
            let module = py.import(module_path)?;
            ::std::result::Result::Ok(
                ::pyo3::types::PyAnyMethods::getattr(module.as_any(), attr)?,
            )
        }
        ::std::option::Option::None => {
            ::std::result::Result::Ok(py.import(py_class)?.into_any())
        }
    }
}
#[allow(
    clippy::all,
    clippy::nursery,
    clippy::pedantic,
    clippy::restriction,
    missing_docs,
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    rustdoc::all,
    unused
)]
pub mod compatibility {
    /// Embed the Python source code of the module into the Python interpreter
    /// in order to enable the use of the generated Rust bindings.
    ///
    /// The source runs in a fresh module registered in `sys.modules`. An existing
    /// entry is reused only when it is a module whose `__pyo3_bindgen_embedded__`
    /// attribute holds this source's hash; any other entry fails with `ImportError`
    /// and is left untouched. If the source raises, the
    /// inserted module is removed again.
    pub fn pyo3_embed_python_source_code(
        py: ::pyo3::marker::Python<'_>,
    ) -> ::pyo3::PyResult<()> {
        let __pyo3_bindgen_modules = ::pyo3::types::PyAnyMethods::getattr(
                py.import(::pyo3::intern!(py, "sys"))?.as_any(),
                ::pyo3::intern!(py, "modules"),
            )?
            .cast_into::<::pyo3::types::PyDict>()?;
        let __pyo3_bindgen_name = "compatibility";
        if let ::std::option::Option::Some(__pyo3_bindgen_existing) = ::pyo3::types::PyDictMethods::get_item(
            &__pyo3_bindgen_modules,
            __pyo3_bindgen_name,
        )? {
            let __pyo3_bindgen_marker = ::pyo3::types::PyAnyMethods::getattr(
                    &__pyo3_bindgen_existing,
                    ::pyo3::intern!(py, "__pyo3_bindgen_embedded__"),
                )
                .and_then(|__pyo3_bindgen_value| ::pyo3::types::PyAnyMethods::extract::<
                    ::std::string::String,
                >(&__pyo3_bindgen_value));
            if __pyo3_bindgen_existing.cast::<::pyo3::types::PyModule>().is_ok()
                && __pyo3_bindgen_marker
                    .is_ok_and(|__pyo3_bindgen_value| {
                        __pyo3_bindgen_value == "fnv1a64:e8058117cb0271bd"
                    })
            {
                return ::std::result::Result::Ok(());
            }
            return ::std::result::Result::Err(
                ::pyo3::exceptions::PyImportError::new_err(
                    ::std::format!(
                        "sys.modules already holds '{}', and it was not executed from this embedded source",
                        __pyo3_bindgen_name,
                    ),
                ),
            );
        }
        let __pyo3_bindgen_module = ::pyo3::types::PyModule::new(py, "compatibility")?;
        ::pyo3::types::PyAnyMethods::setattr(
            __pyo3_bindgen_module.as_any(),
            ::pyo3::intern!(py, "__file__"),
            "compatibility/__init__.py",
        )?;
        ::pyo3::types::PyDictMethods::set_item(
            &__pyo3_bindgen_modules,
            __pyo3_bindgen_name,
            &__pyo3_bindgen_module,
        )?;
        let __pyo3_bindgen_setup = (|| -> ::pyo3::PyResult<()> {
            let __pyo3_bindgen_builtins = py.import(::pyo3::intern!(py, "builtins"))?;
            let __pyo3_bindgen_code = ::pyo3::types::PyAnyMethods::call1(
                &::pyo3::types::PyAnyMethods::getattr(
                    __pyo3_bindgen_builtins.as_any(),
                    ::pyo3::intern!(py, "compile"),
                )?,
                (
                    "from __future__ import annotations\n\nfrom enum import Enum as _Enum\nimport typing\n\n\ndef absent(value):\n    return value\n\n\ndef choose(value: int | str) -> int | str:\n    return value\n\n\ndef configured(count: int = 1, *, label: str = \"default\") -> str:\n    return f\"{count}:{label}\"\n\n\nasync def fetch(value: int) -> str:\n    return str(value)\n\n\ndef gen(value: int) -> int:\n    return value + 1\n\n\ndef intentional(value: typing.Any) -> typing.Any:\n    return value\n\n\ndef kinds(first: int, second: int = 2, /, named: int = 3, *items: int,\n          required_label: str, label: str = \"default\", **extras: int) -> str:\n    return f\"{first}:{second}:{named}:{items}:{required_label}:{label}:{sorted(extras.items())}\"\n\n\ndef literal(value: typing.Literal[\"a\", \"b\"]) -> typing.Literal[\"a\", \"b\"]:\n    return value\n\n\ndef optional_value(value: str | None = None) -> None:\n    return None\n\n\ndef paint(value: Color) -> Color:\n    return value\n\n\ndef unresolved(value: MissingType) -> MissingType:\n    return value\n\n\nasync def values(value: int):\n    yield value\n\n\ncount = 7\n\n\nclass Base:\n    value: int\n\n    def __init__(self, value: int = 5):\n        self.value = value\n\n    def method(self, extra: int = 1) -> int:\n        return self.value + extra\n\n    @property\n    def text(self) -> str:\n        return str(self.value)\n\n    @text.setter\n    def text(self, value: int):\n        self.value = value\n\n    @property\n    def double(self) -> int:\n        return 2 * self.value\n\n\nclass Child(Base):\n    pass\n\n\nclass Color(_Enum):\n    \"\"\"Compatibility colors.\"\"\"\n\n    BLUE = \"blue\"\n    RED = \"red\"\n",
                    "compatibility/__init__.py",
                    "exec",
                ),
            )?;
            ::pyo3::types::PyAnyMethods::call1(
                &::pyo3::types::PyAnyMethods::getattr(
                    __pyo3_bindgen_builtins.as_any(),
                    ::pyo3::intern!(py, "exec"),
                )?,
                (
                    __pyo3_bindgen_code,
                    ::pyo3::types::PyModuleMethods::dict(&__pyo3_bindgen_module),
                ),
            )?;
            ::pyo3::types::PyAnyMethods::setattr(
                __pyo3_bindgen_module.as_any(),
                ::pyo3::intern!(py, "__pyo3_bindgen_embedded__"),
                "fnv1a64:e8058117cb0271bd",
            )?;
            ::std::result::Result::Ok(())
        })();
        if let ::std::result::Result::Err(__pyo3_bindgen_error) = __pyo3_bindgen_setup {
            if ::pyo3::types::PyDictMethods::get_item(
                    &__pyo3_bindgen_modules,
                    __pyo3_bindgen_name,
                )
                .ok()
                .flatten()
                .is_some_and(|__pyo3_bindgen_current| ::pyo3::types::PyAnyMethods::is(
                    &__pyo3_bindgen_current,
                    &__pyo3_bindgen_module,
                ))
            {
                let _ = ::pyo3::types::PyDictMethods::del_item(
                    &__pyo3_bindgen_modules,
                    __pyo3_bindgen_name,
                );
            }
            return ::std::result::Result::Err(__pyo3_bindgen_error);
        }
        ::std::result::Result::Ok(())
    }
    /// Python enum mirror for `compatibility.Color`.
    /// Compatibility colors.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum Color {
        /// Python enum member `compatibility.Color.BLUE` with value `'blue'`.
        #[doc(alias = "BLUE")]
        Blue,
        /// Python enum member `compatibility.Color.RED` with value `'red'`.
        #[doc(alias = "RED")]
        Red,
    }
    impl Color {
        #[must_use]
        pub fn as_py_name(self) -> &'static ::core::primitive::str {
            match self {
                Self::Blue => "BLUE",
                Self::Red => "RED",
            }
        }
        pub fn from_py_name(name: &::core::primitive::str) -> ::pyo3::PyResult<Self> {
            match name {
                "BLUE" => ::std::result::Result::Ok(Self::Blue),
                "RED" => ::std::result::Result::Ok(Self::Red),
                _ => {
                    ::std::result::Result::Err(
                        ::pyo3::exceptions::PyValueError::new_err(
                            ::std::format!(
                                "unknown Python enum member '{}.{}'", "compatibility.Color",
                                name
                            ),
                        ),
                    )
                }
            }
        }
        pub fn into_py_any<'py>(
            self,
            py: ::pyo3::marker::Python<'py>,
        ) -> ::pyo3::PyResult<::pyo3::Bound<'py, ::pyo3::types::PyAny>> {
            let enum_type = ::pyo3::types::PyAnyMethods::getattr(
                py.import(::pyo3::intern!(py, "compatibility"))?.as_any(),
                ::pyo3::intern!(py, "Color"),
            )?;
            ::pyo3::types::PyAnyMethods::getattr(enum_type.as_any(), self.as_py_name())
        }
    }
    #[automatically_derived]
    impl<'py> ::pyo3::FromPyObject<'_, 'py> for Color {
        type Error = ::pyo3::PyErr;
        fn extract(
            obj: ::pyo3::Borrowed<'_, 'py, ::pyo3::types::PyAny>,
        ) -> ::std::result::Result<Self, ::pyo3::PyErr> {
            let py = obj.py();
            let expected_type = ::pyo3::types::PyAnyMethods::getattr(
                py.import(::pyo3::intern!(py, "compatibility"))?.as_any(),
                ::pyo3::intern!(py, "Color"),
            )?;
            if !::pyo3::types::PyAnyMethods::is_instance(
                obj.as_any(),
                expected_type.as_any(),
            )? {
                return ::std::result::Result::Err(
                    ::pyo3::exceptions::PyTypeError::new_err(
                        ::std::format!(
                            "expected Python enum member of '{}'", "compatibility.Color"
                        ),
                    ),
                );
            }
            let name_attr = ::pyo3::types::PyAnyMethods::getattr(
                obj.as_any(),
                ::pyo3::intern!(py, "name"),
            )?;
            let member_name = ::pyo3::types::PyAnyMethods::extract::<
                ::std::string::String,
            >(&name_attr)?;
            Self::from_py_name(&member_name)
        }
    }
    #[automatically_derived]
    impl<'py> ::pyo3::IntoPyObject<'py> for Color {
        type Target = ::pyo3::types::PyAny;
        type Output = ::pyo3::Bound<'py, ::pyo3::types::PyAny>;
        type Error = ::pyo3::PyErr;
        fn into_pyobject(
            self,
            py: ::pyo3::marker::Python<'py>,
        ) -> ::std::result::Result<
            ::pyo3::Bound<'py, ::pyo3::types::PyAny>,
            ::pyo3::PyErr,
        > {
            self.into_py_any(py)
        }
    }
    #[automatically_derived]
    impl<'a, 'py> ::pyo3::IntoPyObject<'py> for &'a Color {
        type Target = ::pyo3::types::PyAny;
        type Output = ::pyo3::Bound<'py, ::pyo3::types::PyAny>;
        type Error = ::pyo3::PyErr;
        fn into_pyobject(
            self,
            py: ::pyo3::marker::Python<'py>,
        ) -> ::std::result::Result<
            ::pyo3::Bound<'py, ::pyo3::types::PyAny>,
            ::pyo3::PyErr,
        > {
            (*self).into_py_any(py)
        }
    }
    #[derive(Debug)]
    #[repr(transparent)]
    pub struct Base {
        obj: ::pyo3::Py<::pyo3::types::PyAny>,
    }
    impl Base {
        pub fn from_py_any(
            obj: ::pyo3::Bound<'_, ::pyo3::types::PyAny>,
        ) -> ::pyo3::PyResult<Self> {
            let py = obj.py();
            let expected_type = ::pyo3::types::PyAnyMethods::getattr(
                py.import(::pyo3::intern!(py, "compatibility"))?.as_any(),
                ::pyo3::intern!(py, "Base"),
            )?;
            if !::pyo3::types::PyAnyMethods::is_instance(
                obj.as_any(),
                expected_type.as_any(),
            )? {
                return ::std::result::Result::Err(
                    ::pyo3::exceptions::PyTypeError::new_err(
                        ::std::format!(
                            "expected Python instance of '{}'", "compatibility.Base"
                        ),
                    ),
                );
            }
            ::std::result::Result::Ok(Self { obj: obj.unbind() })
        }
        #[inline]
        pub fn into_py_any(self) -> ::pyo3::Py<::pyo3::types::PyAny> {
            self.obj
        }
    }
    #[automatically_derived]
    impl<'py> ::pyo3::FromPyObject<'_, 'py> for Base {
        type Error = ::pyo3::PyErr;
        fn extract(
            obj: ::pyo3::Borrowed<'_, 'py, ::pyo3::types::PyAny>,
        ) -> ::std::result::Result<Self, Self::Error> {
            Self::from_py_any(obj.to_owned())
        }
    }
    #[automatically_derived]
    impl<'py> ::pyo3::IntoPyObject<'py> for Base {
        type Target = ::pyo3::types::PyAny;
        type Output = ::pyo3::Bound<'py, Self::Target>;
        type Error = ::std::convert::Infallible;
        fn into_pyobject(
            self,
            py: ::pyo3::marker::Python<'py>,
        ) -> ::std::result::Result<Self::Output, Self::Error> {
            ::std::result::Result::Ok(self.obj.into_bound(py))
        }
    }
    #[automatically_derived]
    impl<'a, 'py> ::pyo3::IntoPyObject<'py> for &'a Base {
        type Target = ::pyo3::types::PyAny;
        type Output = ::pyo3::Borrowed<'a, 'py, Self::Target>;
        type Error = ::std::convert::Infallible;
        fn into_pyobject(
            self,
            py: ::pyo3::marker::Python<'py>,
        ) -> ::std::result::Result<Self::Output, Self::Error> {
            ::std::result::Result::Ok(self.obj.bind_borrowed(py))
        }
    }
    impl Base {
        pub fn new(
            py: ::pyo3::marker::Python<'_>,
            p_value: ::core::primitive::i64,
        ) -> ::pyo3::PyResult<Self> {
            ::std::result::Result::Ok(
                ::pyo3::types::PyAnyMethods::extract(
                    &::pyo3::types::PyAnyMethods::call1(
                        ::pyo3::types::PyAnyMethods::getattr(
                                py.import(::pyo3::intern!(py, "compatibility"))?.as_any(),
                                ::pyo3::intern!(py, "Base"),
                            )?
                            .as_any(),
                        ::pyo3::types::PyTuple::new(
                            py,
                            [::pyo3::IntoPyObjectExt::into_bound_py_any(p_value, py)?],
                        )?,
                    )?,
                )?,
            )
        }
    }
    /// These methods are defined on the owning Python object wrapper.
    #[doc(alias = "Base")]
    pub trait BaseMethods: super::PyObjectBase {
        fn method(
            &self,
            py: ::pyo3::marker::Python<'_>,
            p_extra: ::core::primitive::i64,
        ) -> ::pyo3::PyResult<::core::primitive::i64> {
            ::std::result::Result::Ok(
                ::pyo3::types::PyAnyMethods::extract(
                    &::pyo3::types::PyAnyMethods::call_method1(
                        self.__pyo3_obj().bind(py),
                        ::pyo3::intern!(py, "method"),
                        ::pyo3::types::PyTuple::new(
                            py,
                            [::pyo3::IntoPyObjectExt::into_bound_py_any(p_extra, py)?],
                        )?,
                    )?,
                )?,
            )
        }
        fn double(
            &self,
            py: ::pyo3::marker::Python<'_>,
        ) -> ::pyo3::PyResult<::core::primitive::i64> {
            ::std::result::Result::Ok(
                ::pyo3::types::PyAnyMethods::extract(
                    &::pyo3::types::PyAnyMethods::getattr(
                        self.__pyo3_obj().bind(py),
                        ::pyo3::intern!(py, "double"),
                    )?,
                )?,
            )
        }
        fn text(
            &self,
            py: ::pyo3::marker::Python<'_>,
        ) -> ::pyo3::PyResult<::std::string::String> {
            ::std::result::Result::Ok(
                ::pyo3::types::PyAnyMethods::extract(
                    &::pyo3::types::PyAnyMethods::getattr(
                        self.__pyo3_obj().bind(py),
                        ::pyo3::intern!(py, "text"),
                    )?,
                )?,
            )
        }
        fn set_text(
            &self,
            py: ::pyo3::marker::Python<'_>,
            p_value: ::core::primitive::i64,
        ) -> ::pyo3::PyResult<()> {
            ::pyo3::types::PyAnyMethods::setattr(
                self.__pyo3_obj().bind(py),
                ::pyo3::intern!(py, "text"),
                p_value,
            )
        }
        fn value(
            &self,
            py: ::pyo3::marker::Python<'_>,
        ) -> ::pyo3::PyResult<::core::primitive::i64> {
            ::std::result::Result::Ok(
                ::pyo3::types::PyAnyMethods::extract(
                    &::pyo3::types::PyAnyMethods::getattr(
                        self.__pyo3_obj().bind(py),
                        ::pyo3::intern!(py, "value"),
                    )?,
                )?,
            )
        }
        fn set_value(
            &self,
            py: ::pyo3::marker::Python<'_>,
            p_value: ::core::primitive::i64,
        ) -> ::pyo3::PyResult<()> {
            ::pyo3::types::PyAnyMethods::setattr(
                self.__pyo3_obj().bind(py),
                ::pyo3::intern!(py, "value"),
                p_value,
            )
        }
    }
    #[automatically_derived]
    impl super::PyObjectBase for Base {
        #[inline]
        fn __pyo3_obj(&self) -> &::pyo3::Py<::pyo3::types::PyAny> {
            &self.obj
        }
    }
    #[automatically_derived]
    impl BaseMethods for Base {}
    impl Base {
        #[inline]
        pub fn method(
            &self,
            py: ::pyo3::marker::Python<'_>,
            p_extra: ::core::primitive::i64,
        ) -> ::pyo3::PyResult<::core::primitive::i64> {
            <Self as BaseMethods>::method(self, py, p_extra)
        }
        #[inline]
        pub fn double(
            &self,
            py: ::pyo3::marker::Python<'_>,
        ) -> ::pyo3::PyResult<::core::primitive::i64> {
            <Self as BaseMethods>::double(self, py)
        }
        #[inline]
        pub fn text(
            &self,
            py: ::pyo3::marker::Python<'_>,
        ) -> ::pyo3::PyResult<::std::string::String> {
            <Self as BaseMethods>::text(self, py)
        }
        #[inline]
        pub fn set_text(
            &self,
            py: ::pyo3::marker::Python<'_>,
            p_value: ::core::primitive::i64,
        ) -> ::pyo3::PyResult<()> {
            <Self as BaseMethods>::set_text(self, py, p_value)
        }
        #[inline]
        pub fn value(
            &self,
            py: ::pyo3::marker::Python<'_>,
        ) -> ::pyo3::PyResult<::core::primitive::i64> {
            <Self as BaseMethods>::value(self, py)
        }
        #[inline]
        pub fn set_value(
            &self,
            py: ::pyo3::marker::Python<'_>,
            p_value: ::core::primitive::i64,
        ) -> ::pyo3::PyResult<()> {
            <Self as BaseMethods>::set_value(self, py, p_value)
        }
    }
    #[automatically_derived]
    impl super::PyTypeMarker for Base {
        const PY_CLASS: &'static ::core::primitive::str = "compatibility.Base";
        #[inline]
        fn __from_obj(obj: ::pyo3::Py<::pyo3::types::PyAny>) -> Self {
            Self { obj }
        }
        #[inline]
        fn __into_obj(self) -> ::pyo3::Py<::pyo3::types::PyAny> {
            self.obj
        }
    }
    #[derive(Debug)]
    #[repr(transparent)]
    pub struct Child {
        obj: ::pyo3::Py<::pyo3::types::PyAny>,
    }
    impl Child {
        pub fn from_py_any(
            obj: ::pyo3::Bound<'_, ::pyo3::types::PyAny>,
        ) -> ::pyo3::PyResult<Self> {
            let py = obj.py();
            let expected_type = ::pyo3::types::PyAnyMethods::getattr(
                py.import(::pyo3::intern!(py, "compatibility"))?.as_any(),
                ::pyo3::intern!(py, "Child"),
            )?;
            if !::pyo3::types::PyAnyMethods::is_instance(
                obj.as_any(),
                expected_type.as_any(),
            )? {
                return ::std::result::Result::Err(
                    ::pyo3::exceptions::PyTypeError::new_err(
                        ::std::format!(
                            "expected Python instance of '{}'", "compatibility.Child"
                        ),
                    ),
                );
            }
            ::std::result::Result::Ok(Self { obj: obj.unbind() })
        }
        #[inline]
        pub fn into_py_any(self) -> ::pyo3::Py<::pyo3::types::PyAny> {
            self.obj
        }
    }
    #[automatically_derived]
    impl<'py> ::pyo3::FromPyObject<'_, 'py> for Child {
        type Error = ::pyo3::PyErr;
        fn extract(
            obj: ::pyo3::Borrowed<'_, 'py, ::pyo3::types::PyAny>,
        ) -> ::std::result::Result<Self, Self::Error> {
            Self::from_py_any(obj.to_owned())
        }
    }
    #[automatically_derived]
    impl<'py> ::pyo3::IntoPyObject<'py> for Child {
        type Target = ::pyo3::types::PyAny;
        type Output = ::pyo3::Bound<'py, Self::Target>;
        type Error = ::std::convert::Infallible;
        fn into_pyobject(
            self,
            py: ::pyo3::marker::Python<'py>,
        ) -> ::std::result::Result<Self::Output, Self::Error> {
            ::std::result::Result::Ok(self.obj.into_bound(py))
        }
    }
    #[automatically_derived]
    impl<'a, 'py> ::pyo3::IntoPyObject<'py> for &'a Child {
        type Target = ::pyo3::types::PyAny;
        type Output = ::pyo3::Borrowed<'a, 'py, Self::Target>;
        type Error = ::std::convert::Infallible;
        fn into_pyobject(
            self,
            py: ::pyo3::marker::Python<'py>,
        ) -> ::std::result::Result<Self::Output, Self::Error> {
            ::std::result::Result::Ok(self.obj.bind_borrowed(py))
        }
    }
    impl Child {
        pub fn new(
            py: ::pyo3::marker::Python<'_>,
            p_value: ::core::primitive::i64,
        ) -> ::pyo3::PyResult<Self> {
            ::std::result::Result::Ok(
                ::pyo3::types::PyAnyMethods::extract(
                    &::pyo3::types::PyAnyMethods::call1(
                        ::pyo3::types::PyAnyMethods::getattr(
                                py.import(::pyo3::intern!(py, "compatibility"))?.as_any(),
                                ::pyo3::intern!(py, "Child"),
                            )?
                            .as_any(),
                        ::pyo3::types::PyTuple::new(
                            py,
                            [::pyo3::IntoPyObjectExt::into_bound_py_any(p_value, py)?],
                        )?,
                    )?,
                )?,
            )
        }
    }
    /// These methods are defined on the owning Python object wrapper.
    #[doc(alias = "Child")]
    pub trait ChildMethods: BaseMethods {}
    #[automatically_derived]
    impl super::PyObjectBase for Child {
        #[inline]
        fn __pyo3_obj(&self) -> &::pyo3::Py<::pyo3::types::PyAny> {
            &self.obj
        }
    }
    #[automatically_derived]
    impl ChildMethods for Child {}
    #[automatically_derived]
    impl BaseMethods for Child {}
    impl Child {}
    #[automatically_derived]
    impl super::PyTypeMarker for Child {
        const PY_CLASS: &'static ::core::primitive::str = "compatibility.Child";
        #[inline]
        fn __from_obj(obj: ::pyo3::Py<::pyo3::types::PyAny>) -> Self {
            Self { obj }
        }
        #[inline]
        fn __into_obj(self) -> ::pyo3::Py<::pyo3::types::PyAny> {
            self.obj
        }
    }
    #[automatically_derived]
    impl ::core::convert::AsRef<Base> for Child {
        #[inline]
        fn as_ref(&self) -> &Base {
            // SAFETY: both types are transparent wrappers around the same Py<PyAny>; the cast preserves layout and the borrow remains valid.
            unsafe { &*(self as *const Self as *const Base) }
        }
    }
    #[automatically_derived]
    impl ::core::convert::From<Child> for Base {
        #[inline]
        fn from(value: Child) -> Self {
            <Base as super::PyTypeMarker>::__from_obj(
                <Child as super::PyTypeMarker>::__into_obj(value),
            )
        }
    }
    pub fn absent<'py>(
        py: ::pyo3::marker::Python<'py>,
        p_value: impl ::pyo3::IntoPyObject<'py>,
    ) -> ::pyo3::PyResult<::pyo3::Bound<'py, ::pyo3::types::PyAny>> {
        ::std::result::Result::Ok(
            ::pyo3::types::PyAnyMethods::extract(
                &::pyo3::types::PyAnyMethods::call_method1(
                    py.import(::pyo3::intern!(py, "compatibility"))?.as_any(),
                    ::pyo3::intern!(py, "absent"),
                    ::pyo3::types::PyTuple::new(
                        py,
                        [::pyo3::IntoPyObjectExt::into_bound_py_any(p_value, py)?],
                    )?,
                )?,
            )?,
        )
    }
    pub fn choose<'py>(
        py: ::pyo3::marker::Python<'py>,
        p_value: impl ::pyo3::IntoPyObject<'py>,
    ) -> ::pyo3::PyResult<::pyo3::Bound<'py, ::pyo3::types::PyAny>> {
        ::std::result::Result::Ok(
            ::pyo3::types::PyAnyMethods::extract(
                &::pyo3::types::PyAnyMethods::call_method1(
                    py.import(::pyo3::intern!(py, "compatibility"))?.as_any(),
                    ::pyo3::intern!(py, "choose"),
                    ::pyo3::types::PyTuple::new(
                        py,
                        [::pyo3::IntoPyObjectExt::into_bound_py_any(p_value, py)?],
                    )?,
                )?,
            )?,
        )
    }
    pub fn configured(
        py: ::pyo3::marker::Python<'_>,
        p_count: ::core::primitive::i64,
        p_label: &::core::primitive::str,
    ) -> ::pyo3::PyResult<::std::string::String> {
        ::std::result::Result::Ok(
            ::pyo3::types::PyAnyMethods::extract(
                &::pyo3::types::PyAnyMethods::call_method(
                    py.import(::pyo3::intern!(py, "compatibility"))?.as_any(),
                    ::pyo3::intern!(py, "configured"),
                    ::pyo3::types::PyTuple::new(
                        py,
                        [::pyo3::IntoPyObjectExt::into_bound_py_any(p_count, py)?],
                    )?,
                    ::core::option::Option::Some(
                        &{
                            let __internal__kwargs = ::pyo3::types::PyDict::new(py);
                            ::pyo3::types::PyDictMethods::set_item(
                                &__internal__kwargs,
                                ::pyo3::intern!(py, "label"),
                                p_label,
                            )?;
                            __internal__kwargs
                        },
                    ),
                )?,
            )?,
        )
    }
    pub fn fetch<'py>(
        py: ::pyo3::marker::Python<'py>,
        p_value: ::core::primitive::i64,
    ) -> ::pyo3::PyResult<::pyo3::Bound<'py, ::pyo3::types::PyAny>> {
        ::std::result::Result::Ok(
            ::pyo3::types::PyAnyMethods::extract(
                &::pyo3::types::PyAnyMethods::call_method1(
                    py.import(::pyo3::intern!(py, "compatibility"))?.as_any(),
                    ::pyo3::intern!(py, "fetch"),
                    ::pyo3::types::PyTuple::new(
                        py,
                        [::pyo3::IntoPyObjectExt::into_bound_py_any(p_value, py)?],
                    )?,
                )?,
            )?,
        )
    }
    pub fn r#gen(
        py: ::pyo3::marker::Python<'_>,
        p_value: ::core::primitive::i64,
    ) -> ::pyo3::PyResult<::core::primitive::i64> {
        ::std::result::Result::Ok(
            ::pyo3::types::PyAnyMethods::extract(
                &::pyo3::types::PyAnyMethods::call_method1(
                    py.import(::pyo3::intern!(py, "compatibility"))?.as_any(),
                    ::pyo3::intern!(py, "gen"),
                    ::pyo3::types::PyTuple::new(
                        py,
                        [::pyo3::IntoPyObjectExt::into_bound_py_any(p_value, py)?],
                    )?,
                )?,
            )?,
        )
    }
    pub fn intentional<'py>(
        py: ::pyo3::marker::Python<'py>,
        p_value: impl ::pyo3::IntoPyObject<'py>,
    ) -> ::pyo3::PyResult<::pyo3::Bound<'py, ::pyo3::types::PyAny>> {
        ::std::result::Result::Ok(
            ::pyo3::types::PyAnyMethods::extract(
                &::pyo3::types::PyAnyMethods::call_method1(
                    py.import(::pyo3::intern!(py, "compatibility"))?.as_any(),
                    ::pyo3::intern!(py, "intentional"),
                    ::pyo3::types::PyTuple::new(
                        py,
                        [::pyo3::IntoPyObjectExt::into_bound_py_any(p_value, py)?],
                    )?,
                )?,
            )?,
        )
    }
    pub fn kinds<'py>(
        py: ::pyo3::marker::Python<'py>,
        p_first: ::core::primitive::i64,
        p_second: ::core::primitive::i64,
        p_named: ::core::primitive::i64,
        p_items: &::pyo3::Bound<'py, ::pyo3::types::PyTuple>,
        p_required_label: &::core::primitive::str,
        p_label: &::core::primitive::str,
        p_extras: ::std::option::Option<::pyo3::Bound<'py, ::pyo3::types::PyDict>>,
    ) -> ::pyo3::PyResult<::std::string::String> {
        let p_extras = if let ::core::option::Option::Some(p_extras) = p_extras {
            ::pyo3::types::IntoPyDict::into_py_dict(p_extras, py)?
        } else {
            ::pyo3::types::PyDict::new(py)
        };
        ::std::result::Result::Ok(
            ::pyo3::types::PyAnyMethods::extract(
                &::pyo3::types::PyAnyMethods::call_method(
                    py.import(::pyo3::intern!(py, "compatibility"))?.as_any(),
                    ::pyo3::intern!(py, "kinds"),
                    {
                        let mut __internal__args = ::std::vec::Vec::with_capacity(
                            3usize + ::pyo3::types::PyTupleMethods::len(p_items),
                        );
                        __internal__args
                            .extend([
                                ::pyo3::IntoPyObjectExt::into_bound_py_any(p_first, py)?,
                                ::pyo3::IntoPyObjectExt::into_bound_py_any(p_second, py)?,
                                ::pyo3::IntoPyObjectExt::into_bound_py_any(p_named, py)?,
                            ]);
                        __internal__args
                            .extend(
                                ::pyo3::types::PyTupleMethods::iter(p_items)
                                    .map(|__internal__arg| __internal__arg.into_any()),
                            );
                        ::pyo3::types::PyTuple::new(py, __internal__args)?
                    },
                    ::core::option::Option::Some(
                        &{
                            let __internal__kwargs = ::pyo3::types::PyDictMethods::copy(
                                &p_extras,
                            )?;
                            if ::pyo3::types::PyDictMethods::contains(
                                &__internal__kwargs,
                                ::pyo3::intern!(py, "required_label"),
                            )? {
                                return ::std::result::Result::Err(
                                    ::pyo3::exceptions::PyTypeError::new_err(
                                        ::std::format!(
                                            "got multiple values for keyword argument '{}'",
                                            "required_label",
                                        ),
                                    ),
                                );
                            }
                            ::pyo3::types::PyDictMethods::set_item(
                                &__internal__kwargs,
                                ::pyo3::intern!(py, "required_label"),
                                p_required_label,
                            )?;
                            if ::pyo3::types::PyDictMethods::contains(
                                &__internal__kwargs,
                                ::pyo3::intern!(py, "label"),
                            )? {
                                return ::std::result::Result::Err(
                                    ::pyo3::exceptions::PyTypeError::new_err(
                                        ::std::format!(
                                            "got multiple values for keyword argument '{}'", "label",
                                        ),
                                    ),
                                );
                            }
                            ::pyo3::types::PyDictMethods::set_item(
                                &__internal__kwargs,
                                ::pyo3::intern!(py, "label"),
                                p_label,
                            )?;
                            __internal__kwargs
                        },
                    ),
                )?,
            )?,
        )
    }
    pub fn literal<'py>(
        py: ::pyo3::marker::Python<'py>,
        p_value: impl ::pyo3::IntoPyObject<'py>,
    ) -> ::pyo3::PyResult<::pyo3::Bound<'py, ::pyo3::types::PyAny>> {
        ::std::result::Result::Ok(
            ::pyo3::types::PyAnyMethods::extract(
                &::pyo3::types::PyAnyMethods::call_method1(
                    py.import(::pyo3::intern!(py, "compatibility"))?.as_any(),
                    ::pyo3::intern!(py, "literal"),
                    ::pyo3::types::PyTuple::new(
                        py,
                        [::pyo3::IntoPyObjectExt::into_bound_py_any(p_value, py)?],
                    )?,
                )?,
            )?,
        )
    }
    pub fn optional_value<'py>(
        py: ::pyo3::marker::Python<'py>,
        p_value: ::std::option::Option<::std::string::String>,
    ) -> ::pyo3::PyResult<::pyo3::Bound<'py, ::pyo3::types::PyAny>> {
        ::std::result::Result::Ok(
            ::pyo3::types::PyAnyMethods::extract(
                &::pyo3::types::PyAnyMethods::call_method1(
                    py.import(::pyo3::intern!(py, "compatibility"))?.as_any(),
                    ::pyo3::intern!(py, "optional_value"),
                    ::pyo3::types::PyTuple::new(
                        py,
                        [::pyo3::IntoPyObjectExt::into_bound_py_any(p_value, py)?],
                    )?,
                )?,
            )?,
        )
    }
    pub fn paint(
        py: ::pyo3::marker::Python<'_>,
        p_value: &Color,
    ) -> ::pyo3::PyResult<Color> {
        ::std::result::Result::Ok(
            ::pyo3::types::PyAnyMethods::extract(
                &::pyo3::types::PyAnyMethods::call_method1(
                    py.import(::pyo3::intern!(py, "compatibility"))?.as_any(),
                    ::pyo3::intern!(py, "paint"),
                    ::pyo3::types::PyTuple::new(
                        py,
                        [::pyo3::IntoPyObjectExt::into_bound_py_any(p_value, py)?],
                    )?,
                )?,
            )?,
        )
    }
    pub fn unresolved<'py>(
        py: ::pyo3::marker::Python<'py>,
        p_value: impl ::pyo3::IntoPyObject<'py>,
    ) -> ::pyo3::PyResult<::pyo3::Bound<'py, ::pyo3::types::PyAny>> {
        ::std::result::Result::Ok(
            ::pyo3::types::PyAnyMethods::extract(
                &::pyo3::types::PyAnyMethods::call_method1(
                    py.import(::pyo3::intern!(py, "compatibility"))?.as_any(),
                    ::pyo3::intern!(py, "unresolved"),
                    ::pyo3::types::PyTuple::new(
                        py,
                        [::pyo3::IntoPyObjectExt::into_bound_py_any(p_value, py)?],
                    )?,
                )?,
            )?,
        )
    }
    pub fn values<'py>(
        py: ::pyo3::marker::Python<'py>,
        p_value: ::core::primitive::i64,
    ) -> ::pyo3::PyResult<::pyo3::Bound<'py, ::pyo3::types::PyAny>> {
        ::std::result::Result::Ok(
            ::pyo3::types::PyAnyMethods::extract(
                &::pyo3::types::PyAnyMethods::call_method1(
                    py.import(::pyo3::intern!(py, "compatibility"))?.as_any(),
                    ::pyo3::intern!(py, "values"),
                    ::pyo3::types::PyTuple::new(
                        py,
                        [::pyo3::IntoPyObjectExt::into_bound_py_any(p_value, py)?],
                    )?,
                )?,
            )?,
        )
    }
    pub fn count(
        py: ::pyo3::marker::Python<'_>,
    ) -> ::pyo3::PyResult<::core::primitive::i64> {
        ::std::result::Result::Ok(
            ::pyo3::types::PyAnyMethods::extract(
                &::pyo3::types::PyAnyMethods::getattr(
                    py.import(::pyo3::intern!(py, "compatibility"))?.as_any(),
                    ::pyo3::intern!(py, "count"),
                )?,
            )?,
        )
    }
    pub fn set_count(
        py: ::pyo3::marker::Python<'_>,
        p_value: ::core::primitive::i64,
    ) -> ::pyo3::PyResult<()> {
        ::pyo3::types::PyAnyMethods::setattr(
            py.import(::pyo3::intern!(py, "compatibility"))?.as_any(),
            ::pyo3::intern!(py, "count"),
            p_value,
        )
    }
}
#[allow(
    clippy::all,
    clippy::nursery,
    clippy::pedantic,
    clippy::restriction,
    missing_docs,
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    rustdoc::all,
    unused
)]
pub mod compatibility_alias {
    /// Embed the Python source code of the module into the Python interpreter
    /// in order to enable the use of the generated Rust bindings.
    ///
    /// The source runs in a fresh module registered in `sys.modules`. An existing
    /// entry is reused only when it is a module whose `__pyo3_bindgen_embedded__`
    /// attribute holds this source's hash; any other entry fails with `ImportError`
    /// and is left untouched. If the source raises, the
    /// inserted module is removed again.
    pub fn pyo3_embed_python_source_code(
        py: ::pyo3::marker::Python<'_>,
    ) -> ::pyo3::PyResult<()> {
        let __pyo3_bindgen_modules = ::pyo3::types::PyAnyMethods::getattr(
                py.import(::pyo3::intern!(py, "sys"))?.as_any(),
                ::pyo3::intern!(py, "modules"),
            )?
            .cast_into::<::pyo3::types::PyDict>()?;
        let __pyo3_bindgen_name = "compatibility_alias";
        if let ::std::option::Option::Some(__pyo3_bindgen_existing) = ::pyo3::types::PyDictMethods::get_item(
            &__pyo3_bindgen_modules,
            __pyo3_bindgen_name,
        )? {
            let __pyo3_bindgen_marker = ::pyo3::types::PyAnyMethods::getattr(
                    &__pyo3_bindgen_existing,
                    ::pyo3::intern!(py, "__pyo3_bindgen_embedded__"),
                )
                .and_then(|__pyo3_bindgen_value| ::pyo3::types::PyAnyMethods::extract::<
                    ::std::string::String,
                >(&__pyo3_bindgen_value));
            if __pyo3_bindgen_existing.cast::<::pyo3::types::PyModule>().is_ok()
                && __pyo3_bindgen_marker
                    .is_ok_and(|__pyo3_bindgen_value| {
                        __pyo3_bindgen_value == "fnv1a64:eeffd085267ebe93"
                    })
            {
                return ::std::result::Result::Ok(());
            }
            return ::std::result::Result::Err(
                ::pyo3::exceptions::PyImportError::new_err(
                    ::std::format!(
                        "sys.modules already holds '{}', and it was not executed from this embedded source",
                        __pyo3_bindgen_name,
                    ),
                ),
            );
        }
        let __pyo3_bindgen_module = ::pyo3::types::PyModule::new(
            py,
            "compatibility_alias",
        )?;
        ::pyo3::types::PyAnyMethods::setattr(
            __pyo3_bindgen_module.as_any(),
            ::pyo3::intern!(py, "__file__"),
            "compatibility_alias/__init__.py",
        )?;
        ::pyo3::types::PyDictMethods::set_item(
            &__pyo3_bindgen_modules,
            __pyo3_bindgen_name,
            &__pyo3_bindgen_module,
        )?;
        let __pyo3_bindgen_setup = (|| -> ::pyo3::PyResult<()> {
            let __pyo3_bindgen_builtins = py.import(::pyo3::intern!(py, "builtins"))?;
            let __pyo3_bindgen_code = ::pyo3::types::PyAnyMethods::call1(
                &::pyo3::types::PyAnyMethods::getattr(
                    __pyo3_bindgen_builtins.as_any(),
                    ::pyo3::intern!(py, "compile"),
                )?,
                (
                    "from compatibility import Base as Renamed\n\n\ndef roundtrip(value: Renamed) -> Renamed:\n    return value\n",
                    "compatibility_alias/__init__.py",
                    "exec",
                ),
            )?;
            ::pyo3::types::PyAnyMethods::call1(
                &::pyo3::types::PyAnyMethods::getattr(
                    __pyo3_bindgen_builtins.as_any(),
                    ::pyo3::intern!(py, "exec"),
                )?,
                (
                    __pyo3_bindgen_code,
                    ::pyo3::types::PyModuleMethods::dict(&__pyo3_bindgen_module),
                ),
            )?;
            ::pyo3::types::PyAnyMethods::setattr(
                __pyo3_bindgen_module.as_any(),
                ::pyo3::intern!(py, "__pyo3_bindgen_embedded__"),
                "fnv1a64:eeffd085267ebe93",
            )?;
            ::std::result::Result::Ok(())
        })();
        if let ::std::result::Result::Err(__pyo3_bindgen_error) = __pyo3_bindgen_setup {
            if ::pyo3::types::PyDictMethods::get_item(
                    &__pyo3_bindgen_modules,
                    __pyo3_bindgen_name,
                )
                .ok()
                .flatten()
                .is_some_and(|__pyo3_bindgen_current| ::pyo3::types::PyAnyMethods::is(
                    &__pyo3_bindgen_current,
                    &__pyo3_bindgen_module,
                ))
            {
                let _ = ::pyo3::types::PyDictMethods::del_item(
                    &__pyo3_bindgen_modules,
                    __pyo3_bindgen_name,
                );
            }
            return ::std::result::Result::Err(__pyo3_bindgen_error);
        }
        ::std::result::Result::Ok(())
    }
    pub fn roundtrip(
        py: ::pyo3::marker::Python<'_>,
        p_value: &super::compatibility::Base,
    ) -> ::pyo3::PyResult<super::compatibility::Base> {
        ::std::result::Result::Ok(
            ::pyo3::types::PyAnyMethods::extract(
                &::pyo3::types::PyAnyMethods::call_method1(
                    py.import(::pyo3::intern!(py, "compatibility_alias"))?.as_any(),
                    ::pyo3::intern!(py, "roundtrip"),
                    ::pyo3::types::PyTuple::new(
                        py,
                        [::pyo3::IntoPyObjectExt::into_bound_py_any(p_value, py)?],
                    )?,
                )?,
            )?,
        )
    }
}
