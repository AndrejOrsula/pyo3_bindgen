//! A handwritten application API around an owning generated Python class.

use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::types::PyAny;
use pyo3::{Bound, IntoPyObject, PyErr, Python};
use std::error::Error;
use std::fmt;
use typed_wrapper::WalletMethods;

include!(concat!(env!("OUT_DIR"), "/bindings.rs"));

#[derive(Debug)]
pub struct Wallet {
    inner: typed_wrapper::Wallet,
}

#[derive(Debug)]
/// Errors returned by the typed wallet wrapper.
pub enum WalletError {
    /// The wallet owner is empty or contains only whitespace.
    EmptyOwner,
    /// An operation received an amount that is zero or negative.
    InvalidAmount,
    /// A Python operation failed.
    Python {
        /// The wallet operation that failed.
        operation: &'static str,
        /// The underlying Python exception.
        source: PyErr,
    },
}

impl fmt::Display for WalletError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyOwner => f.write_str("wallet owner must not be empty"),
            Self::InvalidAmount => f.write_str("amount must be positive"),
            Self::Python { operation, source } => {
                write!(f, "Python wallet {operation} failed: {source}")
            }
        }
    }
}

impl Error for WalletError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Python { source, .. } => Some(source),
            Self::EmptyOwner | Self::InvalidAmount => None,
        }
    }
}

pub trait WalletAccount {
    /// # Errors
    ///
    /// Returns a Python error if reading the owner fails.
    fn owner(&self, py: Python<'_>) -> Result<String, WalletError>;
    /// # Errors
    ///
    /// Returns a Python error if reading the balance fails.
    fn balance(&self, py: Python<'_>) -> Result<i64, WalletError>;
    /// # Errors
    ///
    /// Returns `InvalidAmount` for non-positive amounts or a Python error if depositing fails.
    fn deposit(&self, py: Python<'_>, amount: i64) -> Result<i64, WalletError>;
    /// # Errors
    ///
    /// Returns `InvalidAmount` for non-positive amounts or a Python error if withdrawing fails.
    fn withdraw(&self, py: Python<'_>, amount: i64) -> Result<i64, WalletError>;
}

impl Wallet {
    /// # Errors
    ///
    /// Returns `EmptyOwner` for a blank owner or a Python error if constructing the wrapped wallet
    /// or validating its owner fails.
    pub fn new(py: Python<'_>, owner: &str) -> Result<Self, WalletError> {
        let owner = owner.trim();
        if owner.is_empty() {
            return Err(WalletError::EmptyOwner);
        }

        typed_wrapper::Wallet::new(py, owner)
            .map_err(|source| WalletError::Python {
                operation: "construction",
                source,
            })
            .and_then(|inner| Self::from_inner(py, inner, "construction"))
    }

    /// # Errors
    ///
    /// Returns a Python error if the object is not a compatible wallet or its owner cannot be
    /// validated; returns `EmptyOwner` if the owner is blank.
    pub fn from_py_any(py: Python<'_>, object: Bound<'_, PyAny>) -> Result<Self, WalletError> {
        typed_wrapper::Wallet::from_py_any(object)
            .map_err(|source| WalletError::Python {
                operation: "wrapping",
                source,
            })
            .and_then(|inner| Self::from_inner(py, inner, "owner validation"))
    }

    fn from_inner(
        py: Python<'_>,
        inner: typed_wrapper::Wallet,
        operation: &'static str,
    ) -> Result<Self, WalletError> {
        let owner = inner
            .owner(py)
            .map_err(|source| WalletError::Python { operation, source })?;
        if owner.trim().is_empty() {
            return Err(WalletError::EmptyOwner);
        }
        Ok(Self { inner })
    }

    /// # Errors
    ///
    /// Returns `InvalidAmount` for non-positive amounts or a Python error if the composition or
    /// returned wallet validation fails.
    pub fn deposit_and_return(
        wallet: &Self,
        py: Python<'_>,
        amount: i64,
    ) -> Result<Self, WalletError> {
        if amount <= 0 {
            return Err(WalletError::InvalidAmount);
        }
        let inner =
            typed_wrapper::deposit_and_return(py, &wallet.inner, amount).map_err(|source| {
                WalletError::Python {
                    operation: "deposit composition",
                    source,
                }
            })?;
        Self::from_inner(py, inner, "returned wallet validation")
    }
}

impl WalletAccount for Wallet {
    fn owner(&self, py: Python<'_>) -> Result<String, WalletError> {
        self.inner.owner(py).map_err(|source| WalletError::Python {
            operation: "owner lookup",
            source,
        })
    }

    fn balance(&self, py: Python<'_>) -> Result<i64, WalletError> {
        self.inner
            .balance(py)
            .map_err(|source| WalletError::Python {
                operation: "balance lookup",
                source,
            })
    }

    fn deposit(&self, py: Python<'_>, amount: i64) -> Result<i64, WalletError> {
        if amount <= 0 {
            return Err(WalletError::InvalidAmount);
        }
        self.inner
            .deposit(py, amount)
            .map_err(|source| WalletError::Python {
                operation: "deposit",
                source,
            })
    }

    fn withdraw(&self, py: Python<'_>, amount: i64) -> Result<i64, WalletError> {
        if amount <= 0 {
            return Err(WalletError::InvalidAmount);
        }
        self.inner
            .withdraw(py, amount)
            .map_err(|source| WalletError::Python {
                operation: "withdrawal",
                source,
            })
    }
}

fn balance_after_deposit<A: WalletAccount + ?Sized>(
    account: &A,
    py: Python<'_>,
    amount: i64,
) -> Result<i64, WalletError> {
    account.deposit(py, amount)
}

fn main() -> Result<(), Box<dyn Error>> {
    use pyo3::types::PyAnyMethods;

    let wallet = Python::attach(|py| -> Result<Wallet, WalletError> {
        typed_wrapper::pyo3_embed_python_source_code(py).map_err(|source| WalletError::Python {
            operation: "fixture registration",
            source,
        })?;
        let wallet = Wallet::new(py, "  Ada  ").expect("valid owner");
        assert_eq!(
            wallet.owner(py).expect("owner lookup"),
            "Ada",
            "wallet owner should be trimmed on construction"
        );
        assert_eq!(
            wallet.balance(py).expect("initial balance"),
            0,
            "new wallet balance should start at zero"
        );

        let existing = wallet.inner.as_any(py).clone();
        let wrapped = Wallet::from_py_any(py, existing.clone()).expect("wrap existing wallet");
        let wrapped_again = Wallet::from_py_any(py, existing).expect("reuse existing wallet");
        assert!(
            wrapped.inner.as_any(py).is(wallet.inner.as_any(py)),
            "wrapped wallet must alias the underlying Python object"
        );
        assert!(
            wrapped_again.inner.as_any(py).is(wrapped.inner.as_any(py)),
            "re-wrapped wallet must alias the same underlying Python object"
        );

        let wrong_type = 42_i64
            .into_pyobject(py)
            .expect("convert integer")
            .into_any();
        let Err(error) = Wallet::from_py_any(py, wrong_type) else {
            panic!("expected wrong Python type to be rejected")
        };
        match &error {
            WalletError::Python { operation, source } => {
                assert_eq!(
                    *operation, "wrapping",
                    "wrong-type wrapping error should record the wrapping operation"
                );
                assert!(
                    source.is_instance_of::<PyTypeError>(py),
                    "wrong-type wrapping error must wrap a Python TypeError, got {source}"
                );
                assert_eq!(
                    source.to_string(),
                    "TypeError: expected Python instance of 'typed_wrapper.Wallet'",
                    "wrong-type wrapping error should report the expected Python type"
                );
            }
            other => panic!("expected contextual Python type error, got {other}"),
        }
        assert!(
            Error::source(&error).is_some(),
            "Python wrapping error must expose an underlying Error::source, got {error}"
        );

        let empty_owner = typed_wrapper::Wallet::new(py, "")
            .expect("fixture permits an empty owner")
            .into_py_any()
            .into_bound(py);
        assert!(
            matches!(
                Wallet::from_py_any(py, empty_owner),
                Err(WalletError::EmptyOwner)
            ),
            "wrapping a Python wallet with an empty owner must fail with EmptyOwner"
        );

        let invalid_return =
            typed_wrapper::empty_owner_wallet(py).expect("fixture returns an empty-owner wallet");
        assert!(
            matches!(
                Wallet::from_inner(py, invalid_return, "returned wallet validation"),
                Err(WalletError::EmptyOwner)
            ),
            "validating a returned Python wallet with an empty owner must fail with EmptyOwner"
        );
        Ok(wallet)
    })?;

    Python::attach(|py| -> Result<(), WalletError> {
        let account: &dyn WalletAccount = &wallet;
        assert_eq!(
            balance_after_deposit(account, py, 25)?,
            25,
            "deposit through trait object should return updated balance"
        );
        let returned = Wallet::deposit_and_return(&wallet, py, 5)?;
        assert!(
            returned.inner.as_any(py).is(wallet.inner.as_any(py)),
            "deposit_and_return must return the same underlying Python wallet object"
        );
        assert_eq!(
            returned.balance(py)?,
            30,
            "returned wallet should reflect the deposited balance"
        );
        assert_eq!(
            wallet.withdraw(py, 10)?,
            20,
            "withdrawal should return the remaining balance"
        );
        assert!(
            matches!(Wallet::new(py, "  "), Err(WalletError::EmptyOwner)),
            "constructing a wallet with a blank owner must fail with EmptyOwner"
        );
        assert!(
            matches!(wallet.deposit(py, 0), Err(WalletError::InvalidAmount)),
            "depositing a non-positive amount must fail with InvalidAmount"
        );
        assert_eq!(
            wallet.balance(py)?,
            20,
            "rejected zero deposit should leave balance unchanged"
        );

        let error = wallet
            .withdraw(py, 100)
            .expect_err("Python rejects overdraft");
        match &error {
            WalletError::Python { operation, source } => {
                assert_eq!(
                    *operation, "withdrawal",
                    "overdraft error should record the withdrawal operation"
                );
                assert!(
                    source.is_instance_of::<PyValueError>(py),
                    "overdraft error must wrap a Python ValueError, got {source}"
                );
                assert_eq!(
                    source.to_string(),
                    "ValueError: insufficient funds",
                    "overdraft error should report Python insufficient funds message"
                );
            }
            other => panic!("expected contextual Python error, got {other}"),
        }
        assert!(
            Error::source(&error).is_some(),
            "Python withdrawal error must expose an underlying Error::source, got {error}"
        );
        assert_eq!(
            wallet.balance(py)?,
            20,
            "rejected overdraft withdrawal should leave balance unchanged"
        );
        Ok(())
    })?;

    println!("typed wrapper example passed");
    Ok(())
}
