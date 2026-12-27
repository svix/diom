// this file is @generated
import {
    type SeekPosition,
    SeekPositionSerializer,
} from './seekPosition';
import { Temporal } from 'temporal-polyfill-lite';

export interface MsgStreamReceiveIn {
    namespace?: string | null;
    batchSize?: number;
    leaseDuration?: Temporal.Duration;
    defaultStartingPosition?: SeekPosition;
    /** Maximum time (in milliseconds) to wait for messages before returning. */
    batchWait?: Temporal.Duration | null;
    /**
     * Optional stable identifier for this consumer instance. When set, the partitions it reads
     * stay locked to it while it keeps polling (sticky consumption). When absent, consumers in
     * the group compete for partitions as before.
     */
    consumerInstance?: string | null;
    /**
     * How long a sticky consumer keeps owning its partitions after a poll. Only meaningful
     * alongside `consumer_instance`. Defaults to the lease duration, and is never shorter than it.
     */
    heldByConsumerTtl?: Temporal.Duration | null;
}

export interface MsgStreamReceiveIn_ {
    namespace?: string | null;
    topic: string;
    consumerGroup: string;
    batchSize?: number;
    leaseDuration?: Temporal.Duration;
    defaultStartingPosition?: SeekPosition;
    /** Maximum time (in milliseconds) to wait for messages before returning. */
    batchWait?: Temporal.Duration | null;
    /**
     * Optional stable identifier for this consumer instance. When set, the partitions it reads
     * stay locked to it while it keeps polling (sticky consumption). When absent, consumers in
     * the group compete for partitions as before.
     */
    consumerInstance?: string | null;
    /**
     * How long a sticky consumer keeps owning its partitions after a poll. Only meaningful
     * alongside `consumer_instance`. Defaults to the lease duration, and is never shorter than it.
     */
    heldByConsumerTtl?: Temporal.Duration | null;
}

export const MsgStreamReceiveInSerializer = {
    // biome-ignore lint/suspicious/noExplicitAny: intentional any
    _fromJsonObject(object: any): MsgStreamReceiveIn_ {
        return {
            namespace: object['namespace'],
            topic: object['topic'],
            consumerGroup: object['consumer_group'],
            batchSize: object['batch_size'],
            leaseDuration: object['lease_duration_ms'] != null ? Temporal.Duration.from({ milliseconds: object['lease_duration_ms'] }) : undefined,
            defaultStartingPosition: object['default_starting_position'] != null ? SeekPositionSerializer._fromJsonObject(object['default_starting_position']): undefined,
            batchWait: object['batch_wait_ms'] != null ? Temporal.Duration.from({ milliseconds: object['batch_wait_ms'] }) : undefined,
            consumerInstance: object['consumer_instance'],
            heldByConsumerTtl: object['held_by_consumer_ttl_ms'] != null ? Temporal.Duration.from({ milliseconds: object['held_by_consumer_ttl_ms'] }) : undefined,
        };
    },

    // biome-ignore lint/suspicious/noExplicitAny: intentional any
    _toJsonObject(self: MsgStreamReceiveIn_): any {
        return {
            'namespace': self.namespace,
            'topic': self.topic,
            'consumer_group': self.consumerGroup,
            'batch_size': self.batchSize,
            'lease_duration_ms': self.leaseDuration != null ? self.leaseDuration.total('millisecond') : undefined,
            'default_starting_position': self.defaultStartingPosition != null ? SeekPositionSerializer._toJsonObject(self.defaultStartingPosition) : undefined,
            'batch_wait_ms': self.batchWait != null ? self.batchWait.total('millisecond') : undefined,
            'consumer_instance': self.consumerInstance,
            'held_by_consumer_ttl_ms': self.heldByConsumerTtl != null ? self.heldByConsumerTtl.total('millisecond') : undefined,
        };
    }
}