package diom_models

// This file is @generated DO NOT EDIT

type MsgStreamCommitIn struct {
	Namespace *string `msgpack:"namespace,omitempty"`
	Offset    uint64  `msgpack:"offset"`
	// Consumer instance committing the offset. When set, the commit is rejected if the partition
	// has since been reassigned to a different live instance. Required for sticky consumers.
	ConsumerInstance *string `msgpack:"consumer_instance,omitempty"`
}

type MsgStreamCommitIn_ struct {
	Namespace     *string `msgpack:"namespace,omitempty"`
	Topic         string  `msgpack:"topic"`
	ConsumerGroup string  `msgpack:"consumer_group"`
	Offset        uint64  `msgpack:"offset"`
	// Consumer instance committing the offset. When set, the commit is rejected if the partition
	// has since been reassigned to a different live instance. Required for sticky consumers.
	ConsumerInstance *string `msgpack:"consumer_instance,omitempty"`
}
