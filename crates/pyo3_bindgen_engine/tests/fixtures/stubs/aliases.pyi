from typing import Optional as Maybe, Sequence as Seq

from models import Record as PublicRecord

def accept(value: Maybe[PublicRecord]) -> Seq[PublicRecord]: ...
