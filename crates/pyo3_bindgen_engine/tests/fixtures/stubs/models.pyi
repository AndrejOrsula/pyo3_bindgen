class Kind:
    pass


class Record:
    name: str
    kind: Kind

    def __init__(self, name: str, kind: Kind) -> None: ...
