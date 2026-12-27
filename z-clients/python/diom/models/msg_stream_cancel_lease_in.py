# this file is @generated

from ..internal.base_model import BaseModel


class MsgStreamCancelLeaseIn(BaseModel):
    namespace: str | None = None

    consumer_instance: str | None = None
    """Consumer instance releasing the lease. When it matches the current sticky owner, ownership
    is dropped too, so another instance can take the partition immediately on clean shutdown."""


class _MsgStreamCancelLeaseIn(BaseModel):
    namespace: str | None = None

    topic: str

    consumer_group: str

    consumer_instance: str | None = None
    """Consumer instance releasing the lease. When it matches the current sticky owner, ownership
    is dropped too, so another instance can take the partition immediately on clean shutdown."""
