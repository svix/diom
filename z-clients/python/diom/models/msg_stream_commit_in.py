# this file is @generated

from ..internal.base_model import BaseModel


class MsgStreamCommitIn(BaseModel):
    namespace: str | None = None

    offset: int

    consumer_instance: str | None = None
    """Consumer instance committing the offset. When set, the commit is rejected if the partition
    has since been reassigned to a different live instance. Required for sticky consumers."""


class _MsgStreamCommitIn(BaseModel):
    namespace: str | None = None

    topic: str

    consumer_group: str

    offset: int

    consumer_instance: str | None = None
    """Consumer instance committing the offset. When set, the commit is rejected if the partition
    has since been reassigned to a different live instance. Required for sticky consumers."""
