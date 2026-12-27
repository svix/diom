// this file is @generated

export interface MsgStreamCancelLeaseIn {
    namespace?: string | null;
    /**
     * Consumer instance releasing the lease. When it matches the current sticky owner, ownership
     * is dropped too, so another instance can take the partition immediately on clean shutdown.
     */
    consumerInstance?: string | null;
}

export interface MsgStreamCancelLeaseIn_ {
    namespace?: string | null;
    topic: string;
    consumerGroup: string;
    /**
     * Consumer instance releasing the lease. When it matches the current sticky owner, ownership
     * is dropped too, so another instance can take the partition immediately on clean shutdown.
     */
    consumerInstance?: string | null;
}

export const MsgStreamCancelLeaseInSerializer = {
    // biome-ignore lint/suspicious/noExplicitAny: intentional any
    _fromJsonObject(object: any): MsgStreamCancelLeaseIn_ {
        return {
            namespace: object['namespace'],
            topic: object['topic'],
            consumerGroup: object['consumer_group'],
            consumerInstance: object['consumer_instance'],
        };
    },

    // biome-ignore lint/suspicious/noExplicitAny: intentional any
    _toJsonObject(self: MsgStreamCancelLeaseIn_): any {
        return {
            'namespace': self.namespace,
            'topic': self.topic,
            'consumer_group': self.consumerGroup,
            'consumer_instance': self.consumerInstance,
        };
    }
}