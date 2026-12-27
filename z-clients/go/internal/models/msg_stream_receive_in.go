package diom_models

// This file is @generated DO NOT EDIT

import (
	diom_types "diom.com/go/diom/internal/types"
)

type MsgStreamReceiveIn struct {
	Namespace               *string                `msgpack:"namespace,omitempty"`
	BatchSize               *uint16                `msgpack:"batch_size,omitempty"`
	LeaseDuration           *diom_types.DurationMs `msgpack:"lease_duration_ms,omitempty"`
	DefaultStartingPosition *SeekPosition          `msgpack:"default_starting_position,omitempty"`
	BatchWait               *diom_types.DurationMs `msgpack:"batch_wait_ms,omitempty"` // Maximum time (in milliseconds) to wait for messages before returning.
	// Optional stable identifier for this consumer instance. When set, the partitions it reads
	// stay locked to it while it keeps polling (sticky consumption). When absent, consumers in
	// the group compete for partitions as before.
	ConsumerInstance *string `msgpack:"consumer_instance,omitempty"`
	// How long a sticky consumer keeps owning its partitions after a poll. Only meaningful
	// alongside `consumer_instance`. Defaults to the lease duration, and is never shorter than it.
	HeldByConsumerTtl *diom_types.DurationMs `msgpack:"held_by_consumer_ttl_ms,omitempty"`
}

type MsgStreamReceiveIn_ struct {
	Namespace               *string                `msgpack:"namespace,omitempty"`
	Topic                   string                 `msgpack:"topic"`
	ConsumerGroup           string                 `msgpack:"consumer_group"`
	BatchSize               *uint16                `msgpack:"batch_size,omitempty"`
	LeaseDuration           *diom_types.DurationMs `msgpack:"lease_duration_ms,omitempty"`
	DefaultStartingPosition *SeekPosition          `msgpack:"default_starting_position,omitempty"`
	BatchWait               *diom_types.DurationMs `msgpack:"batch_wait_ms,omitempty"` // Maximum time (in milliseconds) to wait for messages before returning.
	// Optional stable identifier for this consumer instance. When set, the partitions it reads
	// stay locked to it while it keeps polling (sticky consumption). When absent, consumers in
	// the group compete for partitions as before.
	ConsumerInstance *string `msgpack:"consumer_instance,omitempty"`
	// How long a sticky consumer keeps owning its partitions after a poll. Only meaningful
	// alongside `consumer_instance`. Defaults to the lease duration, and is never shorter than it.
	HeldByConsumerTtl *diom_types.DurationMs `msgpack:"held_by_consumer_ttl_ms,omitempty"`
}
