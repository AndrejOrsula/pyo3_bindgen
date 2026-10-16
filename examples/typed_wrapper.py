class Wallet:
    """Example wallet; Rust validates positive amounts and Python guards overdrafts."""

    def __init__(self, owner: str) -> None:
        self._owner = owner
        self._balance = 0

    def owner(self) -> str:
        return self._owner

    def balance(self) -> int:
        return self._balance

    def deposit(self, amount: int) -> int:
        self._balance += amount
        return self._balance

    def withdraw(self, amount: int) -> int:
        """Reject a withdrawal that exceeds the current balance."""
        if amount > self._balance:
            raise ValueError("insufficient funds")
        self._balance -= amount
        return self._balance


def deposit_and_return(wallet: Wallet, amount: int) -> Wallet:
    """Deposit into an existing wallet and return that same Python object."""
    wallet.deposit(amount)
    return wallet


def empty_owner_wallet() -> Wallet:
    """Return an invalid wallet to demonstrate application-side validation."""
    return Wallet("")
