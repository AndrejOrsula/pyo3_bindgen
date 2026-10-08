from .models import Record as PublicRecord
import import_graph.models as model_module
from . import models

__all__ = ("PublicRecord", "single", "dotted")


def single(value: PublicRecord) -> model_module.Record: ...


def dotted(value: models.Record) -> Record: ...
