// this file is @generated

export interface MsgStreamCommitIn {
    namespace?: string | null;
    offset: number;
    /**
     * Consumer instance committing the offset. When set, the commit is rejected if the partition
     * has since been reassigned to a different live instance. Required for sticky consumers.
     */
    consumerInstance?: string | null;
}

export interface MsgStreamCommitIn_ {
    namespace?: string | null;
    topic: string;
    consumerGroup: string;
    offset: number;
    /**
     * Consumer instance committing the offset. When set, the commit is rejected if the partition
     * has since been reassigned to a different live instance. Required for sticky consumers.
     */
    consumerInstance?: string | null;
}

export const MsgStreamCommitInSerializer = {
    // biome-ignore lint/suspicious/noExplicitAny: intentional any
    _fromJsonObject(object: any): MsgStreamCommitIn_ {
        return {
            namespace: object['namespace'],
            topic: object['topic'],
            consumerGroup: object['consumer_group'],
            offset: object['offset'],
            consumerInstance: object['consumer_instance'],
        };
    },

    // biome-ignore lint/suspicious/noExplicitAny: intentional any
    _toJsonObject(self: MsgStreamCommitIn_): any {
        return {
            'namespace': self.namespace,
            'topic': self.topic,
            'consumer_group': self.consumerGroup,
            'offset': self.offset,
            'consumer_instance': self.consumerInstance,
        };
    }
}