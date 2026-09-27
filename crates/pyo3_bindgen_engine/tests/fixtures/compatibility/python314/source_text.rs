#[allow(
    clippy::all,
    clippy::nursery,
    clippy::pedantic,
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    unused
)]
pub mod compatibility {
    /// Embed the Python source code of the module into the Python interpreter
    /// in order to enable the use of the generated Rust bindings.
    pub fn pyo3_embed_python_source_code<'py>(
        py: ::pyo3::marker::Python<'py>,
    ) -> ::pyo3::PyResult<()> {
        pyo3::types::PyAnyMethods::set_item(
            &pyo3::types::PyAnyMethods::getattr(
                py.import(pyo3::intern!(py, "sys"))?.as_any(),
                pyo3::intern!(py, "modules"),
            )?,
            "compatibility",
            pyo3::types::PyModule::from_code(
                py,
                ::pyo3::ffi::c_str!(
                    "from __future__ import annotations\n\nfrom enum import Enum as _Enum\nimport typing\n\n\ndef absent(value):\n    return value\n\n\ndef choose(value: int | str) -> int | str:\n    return value\n\n\ndef configured(count: int = 1, *, label: str = \"default\") -> str:\n    return f\"{count}:{label}\"\n\n\nasync def fetch(value: int) -> str:\n    return str(value)\n\n\ndef gen(value: int) -> int:\n    return value + 1\n\n\ndef intentional(value: typing.Any) -> typing.Any:\n    return value\n\n\ndef kinds(first: int, second: int = 2, /, named: int = 3, *items: int,\n          required_label: str, label: str = \"default\", **extras: int) -> str:\n    return f\"{first}:{second}:{named}:{items}:{required_label}:{label}:{sorted(extras.items())}\"\n\n\ndef literal(value: typing.Literal[\"a\", \"b\"]) -> typing.Literal[\"a\", \"b\"]:\n    return value\n\n\ndef optional_value(value: str | None = None) -> None:\n    return None\n\n\ndef paint(value: Color) -> Color:\n    return value\n\n\ndef unresolved(value: MissingType) -> MissingType:\n    return value\n\n\nasync def values(value: int):\n    yield value\n\n\ncount = 7\n\n\nclass Base:\n    value: int\n\n    def __init__(self, value: int = 5):\n        self.value = value\n\n    def method(self, extra: int = 1) -> int:\n        return self.value + extra\n\n    @property\n    def text(self) -> str:\n        return str(self.value)\n\n    @text.setter\n    def text(self, value: int):\n        self.value = value\n\n    @property\n    def double(self) -> int:\n        return 2 * self.value\n\n\nclass Child(Base):\n    pass\n\n\nclass Color(_Enum):\n    \"\"\"Compatibility colors.\"\"\"\n\n    BLUE = \"blue\"\n    RED = \"red\"\n"
                ),
                ::pyo3::ffi::c_str!("compatibility/__init__.py"),
                ::pyo3::ffi::c_str!("compatibility"),
            )?,
        )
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
    #[automatically_derived]
    impl Color {
        pub fn as_py_name(self) -> &'static str {
            match self {
                Self::Blue => "BLUE",
                Self::Red => "RED",
            }
        }
        pub fn from_py_name(name: &str) -> ::pyo3::PyResult<Self> {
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
    pub struct Base {
        obj: ::pyo3::Py<::pyo3::types::PyAny>,
    }
    #[automatically_derived]
    impl Base {
        pub fn from_py_any<'py>(
            obj: ::pyo3::Bound<'py, ::pyo3::types::PyAny>,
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
        pub fn bind<'py>(
            &self,
            py: ::pyo3::marker::Python<'py>,
        ) -> &::pyo3::Bound<'py, ::pyo3::types::PyAny> {
            self.obj.bind(py)
        }
        #[inline]
        pub fn as_any<'py>(
            &self,
            py: ::pyo3::marker::Python<'py>,
        ) -> &::pyo3::Bound<'py, ::pyo3::types::PyAny> {
            self.bind(py)
        }
        #[inline]
        pub fn clone_ref(&self, py: ::pyo3::marker::Python<'_>) -> Self {
            Self {
                obj: self.obj.clone_ref(py),
            }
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
    #[automatically_derived]
    impl Base {
        pub fn new<'py>(
            py: ::pyo3::marker::Python<'py>,
            p_value: i64,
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
    #[automatically_derived]
    pub trait BaseMethods {
        fn method<'py>(
            &self,
            py: ::pyo3::marker::Python<'py>,
            p_extra: i64,
        ) -> ::pyo3::PyResult<i64>;
        fn double<'py>(&self, py: ::pyo3::marker::Python<'py>) -> ::pyo3::PyResult<i64>;
        fn text<'py>(
            &self,
            py: ::pyo3::marker::Python<'py>,
        ) -> ::pyo3::PyResult<::std::string::String>;
        fn set_text<'py>(
            &self,
            py: ::pyo3::marker::Python<'py>,
            p_value: i64,
        ) -> ::pyo3::PyResult<()>;
        fn value<'py>(&self, py: ::pyo3::marker::Python<'py>) -> ::pyo3::PyResult<i64>;
        fn set_value<'py>(
            &self,
            py: ::pyo3::marker::Python<'py>,
            p_value: i64,
        ) -> ::pyo3::PyResult<()>;
    }
    #[automatically_derived]
    impl BaseMethods for Base {
        fn method<'py>(
            &self,
            py: ::pyo3::marker::Python<'py>,
            p_extra: i64,
        ) -> ::pyo3::PyResult<i64> {
            ::std::result::Result::Ok(
                ::pyo3::types::PyAnyMethods::extract(
                    &::pyo3::types::PyAnyMethods::call_method1(
                        self.bind(py),
                        ::pyo3::intern!(py, "method"),
                        ::pyo3::types::PyTuple::new(
                            py,
                            [::pyo3::IntoPyObjectExt::into_bound_py_any(p_extra, py)?],
                        )?,
                    )?,
                )?,
            )
        }
        fn double<'py>(&self, py: ::pyo3::marker::Python<'py>) -> ::pyo3::PyResult<i64> {
            ::std::result::Result::Ok(
                ::pyo3::types::PyAnyMethods::extract(
                    &::pyo3::types::PyAnyMethods::getattr(
                        self.bind(py),
                        ::pyo3::intern!(py, "double"),
                    )?,
                )?,
            )
        }
        fn text<'py>(
            &self,
            py: ::pyo3::marker::Python<'py>,
        ) -> ::pyo3::PyResult<::std::string::String> {
            ::std::result::Result::Ok(
                ::pyo3::types::PyAnyMethods::extract(
                    &::pyo3::types::PyAnyMethods::getattr(
                        self.bind(py),
                        ::pyo3::intern!(py, "text"),
                    )?,
                )?,
            )
        }
        fn set_text<'py>(
            &self,
            py: ::pyo3::marker::Python<'py>,
            p_value: i64,
        ) -> ::pyo3::PyResult<()> {
            ::pyo3::types::PyAnyMethods::setattr(
                self.bind(py),
                ::pyo3::intern!(py, "text"),
                p_value,
            )
        }
        fn value<'py>(&self, py: ::pyo3::marker::Python<'py>) -> ::pyo3::PyResult<i64> {
            ::std::result::Result::Ok(
                ::pyo3::types::PyAnyMethods::extract(
                    &::pyo3::types::PyAnyMethods::getattr(
                        self.bind(py),
                        ::pyo3::intern!(py, "value"),
                    )?,
                )?,
            )
        }
        fn set_value<'py>(
            &self,
            py: ::pyo3::marker::Python<'py>,
            p_value: i64,
        ) -> ::pyo3::PyResult<()> {
            ::pyo3::types::PyAnyMethods::setattr(
                self.bind(py),
                ::pyo3::intern!(py, "value"),
                p_value,
            )
        }
    }
    #[derive(Debug)]
    pub struct Child {
        obj: ::pyo3::Py<::pyo3::types::PyAny>,
    }
    #[automatically_derived]
    impl Child {
        pub fn from_py_any<'py>(
            obj: ::pyo3::Bound<'py, ::pyo3::types::PyAny>,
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
        pub fn bind<'py>(
            &self,
            py: ::pyo3::marker::Python<'py>,
        ) -> &::pyo3::Bound<'py, ::pyo3::types::PyAny> {
            self.obj.bind(py)
        }
        #[inline]
        pub fn as_any<'py>(
            &self,
            py: ::pyo3::marker::Python<'py>,
        ) -> &::pyo3::Bound<'py, ::pyo3::types::PyAny> {
            self.bind(py)
        }
        #[inline]
        pub fn clone_ref(&self, py: ::pyo3::marker::Python<'_>) -> Self {
            Self {
                obj: self.obj.clone_ref(py),
            }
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
    #[automatically_derived]
    impl Child {
        pub fn new<'py>(
            py: ::pyo3::marker::Python<'py>,
            p_value: i64,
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
    #[automatically_derived]
    pub trait ChildMethods {
        fn method<'py>(
            &self,
            py: ::pyo3::marker::Python<'py>,
            p_extra: i64,
        ) -> ::pyo3::PyResult<i64>;
        fn double<'py>(&self, py: ::pyo3::marker::Python<'py>) -> ::pyo3::PyResult<i64>;
        fn text<'py>(
            &self,
            py: ::pyo3::marker::Python<'py>,
        ) -> ::pyo3::PyResult<::std::string::String>;
        fn set_text<'py>(
            &self,
            py: ::pyo3::marker::Python<'py>,
            p_value: i64,
        ) -> ::pyo3::PyResult<()>;
        fn value<'py>(&self, py: ::pyo3::marker::Python<'py>) -> ::pyo3::PyResult<i64>;
        fn set_value<'py>(
            &self,
            py: ::pyo3::marker::Python<'py>,
            p_value: i64,
        ) -> ::pyo3::PyResult<()>;
    }
    #[automatically_derived]
    impl ChildMethods for Child {
        fn method<'py>(
            &self,
            py: ::pyo3::marker::Python<'py>,
            p_extra: i64,
        ) -> ::pyo3::PyResult<i64> {
            ::std::result::Result::Ok(
                ::pyo3::types::PyAnyMethods::extract(
                    &::pyo3::types::PyAnyMethods::call_method1(
                        self.bind(py),
                        ::pyo3::intern!(py, "method"),
                        ::pyo3::types::PyTuple::new(
                            py,
                            [::pyo3::IntoPyObjectExt::into_bound_py_any(p_extra, py)?],
                        )?,
                    )?,
                )?,
            )
        }
        fn double<'py>(&self, py: ::pyo3::marker::Python<'py>) -> ::pyo3::PyResult<i64> {
            ::std::result::Result::Ok(
                ::pyo3::types::PyAnyMethods::extract(
                    &::pyo3::types::PyAnyMethods::getattr(
                        self.bind(py),
                        ::pyo3::intern!(py, "double"),
                    )?,
                )?,
            )
        }
        fn text<'py>(
            &self,
            py: ::pyo3::marker::Python<'py>,
        ) -> ::pyo3::PyResult<::std::string::String> {
            ::std::result::Result::Ok(
                ::pyo3::types::PyAnyMethods::extract(
                    &::pyo3::types::PyAnyMethods::getattr(
                        self.bind(py),
                        ::pyo3::intern!(py, "text"),
                    )?,
                )?,
            )
        }
        fn set_text<'py>(
            &self,
            py: ::pyo3::marker::Python<'py>,
            p_value: i64,
        ) -> ::pyo3::PyResult<()> {
            ::pyo3::types::PyAnyMethods::setattr(
                self.bind(py),
                ::pyo3::intern!(py, "text"),
                p_value,
            )
        }
        fn value<'py>(&self, py: ::pyo3::marker::Python<'py>) -> ::pyo3::PyResult<i64> {
            ::std::result::Result::Ok(
                ::pyo3::types::PyAnyMethods::extract(
                    &::pyo3::types::PyAnyMethods::getattr(
                        self.bind(py),
                        ::pyo3::intern!(py, "value"),
                    )?,
                )?,
            )
        }
        fn set_value<'py>(
            &self,
            py: ::pyo3::marker::Python<'py>,
            p_value: i64,
        ) -> ::pyo3::PyResult<()> {
            ::pyo3::types::PyAnyMethods::setattr(
                self.bind(py),
                ::pyo3::intern!(py, "value"),
                p_value,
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
    pub fn configured<'py>(
        py: ::pyo3::marker::Python<'py>,
        p_count: i64,
        p_label: &str,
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
                    Some(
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
        p_value: i64,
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
    pub fn r#gen<'py>(
        py: ::pyo3::marker::Python<'py>,
        p_value: i64,
    ) -> ::pyo3::PyResult<i64> {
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
        p_first: i64,
        p_second: i64,
        p_named: i64,
        p_items: &::pyo3::Bound<'py, ::pyo3::types::PyTuple>,
        p_required_label: &str,
        p_label: &str,
        p_extras: ::std::option::Option<::pyo3::Bound<'py, ::pyo3::types::PyDict>>,
    ) -> ::pyo3::PyResult<::std::string::String> {
        let p_extras = if let Some(p_extras) = p_extras {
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
                        let mut __internal__args = Vec::with_capacity(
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
                    Some(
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
    pub fn paint<'py>(
        py: ::pyo3::marker::Python<'py>,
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
        p_value: i64,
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
    pub fn count<'py>(py: ::pyo3::marker::Python<'py>) -> ::pyo3::PyResult<i64> {
        ::std::result::Result::Ok(
            ::pyo3::types::PyAnyMethods::extract(
                &::pyo3::types::PyAnyMethods::getattr(
                    py.import(::pyo3::intern!(py, "compatibility"))?.as_any(),
                    ::pyo3::intern!(py, "count"),
                )?,
            )?,
        )
    }
    pub fn set_count<'py>(
        py: ::pyo3::marker::Python<'py>,
        p_value: i64,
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
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    unused
)]
pub mod compatibility_alias {
    /// Embed the Python source code of the module into the Python interpreter
    /// in order to enable the use of the generated Rust bindings.
    pub fn pyo3_embed_python_source_code<'py>(
        py: ::pyo3::marker::Python<'py>,
    ) -> ::pyo3::PyResult<()> {
        pyo3::types::PyAnyMethods::set_item(
            &pyo3::types::PyAnyMethods::getattr(
                py.import(pyo3::intern!(py, "sys"))?.as_any(),
                pyo3::intern!(py, "modules"),
            )?,
            "compatibility_alias",
            pyo3::types::PyModule::from_code(
                py,
                ::pyo3::ffi::c_str!(
                    "from compatibility import Base as Renamed\n\n\ndef roundtrip(value: Renamed) -> Renamed:\n    return value\n"
                ),
                ::pyo3::ffi::c_str!("compatibility_alias/__init__.py"),
                ::pyo3::ffi::c_str!("compatibility_alias"),
            )?,
        )
    }
    pub fn roundtrip<'py>(
        py: ::pyo3::marker::Python<'py>,
        p_value: impl ::pyo3::IntoPyObject<'py>,
    ) -> ::pyo3::PyResult<::pyo3::Bound<'py, ::pyo3::types::PyAny>> {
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
