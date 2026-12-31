package diom_models

// This file is @generated DO NOT EDIT

type MsgStreamCancelLeaseIn struct {
	Namespace *string `msgpack:"namespace,omitempty"`
	// Consumer instance releasing the lease. When it matches the current sticky owner, ownership
	// is dropped too, so another instance can take the partition immediately on clean shutdown.
	ConsumerInstance *string `msgpack:"consumer_instance,omitempty"`
}

type MsgStreamCancelLeaseIn_ struct {
	Namespace     *string `msgpack:"namespace,omitempty"`
	Topic         string  `msgpack:"topic"`
	ConsumerGroup string  `msgpack:"consumer_group"`
	// Consumer instance releasing the lease. When it matches the current sticky owner, ownership
	// is dropped too, so another instance can take the partition immediately on clean shutdown.
	ConsumerInstance *string `msgpack:"consumer_instance,omitempty"`
}
