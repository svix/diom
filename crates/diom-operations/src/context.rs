use diom_core::types::UnixTimestampMs;

/// Monotonically increasing version flag, as recognized by the node and cluster. Used for gating
/// the writing of certain data across nodes that may have a different version during an upgrade.
pub type FeatureVersion = u32;

/// Feature version that introduces stream consumer stickiness (sticky partition ownership). When
/// the committed cluster feature version is at least this, stream receive/commit operations may
/// read and write the sticky ownership fields on the lease row. The build's
/// `SUPPORTED_VERSION_RANGE.max` must stay at least this value.
pub const STREAM_STICKINESS_FEATURE_VERSION: FeatureVersion = 1;

#[derive(Debug, Clone)]
pub struct OpContext {
    /// The (monotonic) timestamp at which this object was enqueued for application.
    pub timestamp: UnixTimestampMs,
    /// The Raft log index. This is monotonically-increasing with every commit.
    pub log_index: u64,
    /// The raft term. This is monotonically-increasing with every leadership change.
    pub term: u64,
    /// The cluster feature version in effect when this operation is applied. Read this for
    /// deterministic apply-time gating of new behavior.
    pub feature_version: FeatureVersion,
}
