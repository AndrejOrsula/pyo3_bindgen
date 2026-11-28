class Wallet:
    """Wallet used by the Rust wrapper example."""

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
        """Withdraw funds or reject an overdraft."""
        if amount > self._balance:
            raise ValueError("insufficient funds")
        self._balance -= amount
        return self._balance


def deposit_and_return(wallet: Wallet, amount: int) -> Wallet:
    """Deposit funds and return the same wallet."""
    wallet.deposit(amount)
    return wallet


def empty_owner_wallet() -> Wallet:
    """Return a wallet with a blank owner."""
    return Wallet("")
