use std::sync::Arc;

use super::{
    LogId,
    handle::{Request, RequestWithContext, Response},
    state_machine::{Store, Stores},
};
use crate::AppState;
use opentelemetry::propagation::TextMapPropagator;
use opentelemetry_sdk::propagation::TraceContextPropagator;
use tracing::{Instrument, info_span};
use tracing_opentelemetry::OpenTelemetrySpanExt;

/// The context for a single batch of apply operations.
///
/// Holds a (read) lock against the databases as long as it's live
pub(super) struct ApplyContext {
    pub stores: parking_lot::ArcRwLockReadGuard<parking_lot::RawRwLock, Stores>,
    pub state: AppState,
}

impl ApplyContext {
    pub(super) fn new(state: &Store) -> Self {
        let stores = state.db_handle();
        let state = state.state.clone();
        Self { stores, state }
    }
}

pub(super) async fn apply_request(
    state_context: &ApplyContext,
    request: Arc<RequestWithContext>,
    state_machine: &mut Store,
    log_id: LogId,
) -> anyhow::Result<Response> {
    let child_span = info_span!(
        "apply_request",
        module = request.module(),
        timestamp = %request.timestamp,
        log_index = log_id.index
    );
    let trace_ctx = request
        .context
        .as_ref()
        .and_then(|x| x.trace_context.as_ref());
    if let Some(ctx) = trace_ctx {
        let propagator = TraceContextPropagator::new();
        // This should only fail if OTEL is not enabled:
        let _ = child_span.set_parent(propagator.extract(ctx));
    }
    child_span.set_attribute("request", request.module());
    if let Some(hash) = request.hashed_key() {
        child_span.set_attribute("hashed_key", hash);
    }

    tracing::trace!(
        timestamp = %request.timestamp,
        last_timestamp = %state_machine.time.now_utm(),
        "applying request with new timestamp"
    );

    state_machine.time.update_from_other(request.timestamp);

    let context = diom_operations::OpContext {
        timestamp: request.timestamp,
        log_index: log_id.index,
        term: log_id.leader_id.term,
        feature_version: state_machine.feature_version(),
    };

    let request = Arc::unwrap_or_clone(request);

    apply_request_with_context(state_context, context, state_machine, request.inner)
        .instrument(child_span)
        .await
}

async fn apply_request_with_context(
    state_context: &ApplyContext,
    context: diom_operations::OpContext,
    state_machine: &mut Store,
    request: Request,
) -> anyhow::Result<Response> {
    Ok(match request {
        Request::ClusterInternal(req) => {
            Response::ClusterInternal(req.apply(state_machine, &context).await)
        }
        request => {
            apply_module_request(
                &state_context.stores,
                &state_context.state.namespace_state,
                &context,
                request,
            )
            .await
        }
    })
}

/// Apply a request that only touches module state (everything except `ClusterInternal`).
///
/// This is the deterministic core of the state machine, and is split out so tests can drive it
/// without a full raft `Store`.
///
/// # Panics
///
/// Panics if given a `Request::ClusterInternal`, which needs the raft `Store`.
pub(super) async fn apply_module_request(
    stores: &Stores,
    namespace_state: &diom_namespace::State,
    context: &diom_operations::OpContext,
    request: Request,
) -> Response {
    match request {
        Request::Kv(req) => {
            let state = diom_kv::operations::KvRaftState {
                state: &stores.kv_state,
                namespace: namespace_state,
            };
            Response::Kv(req.apply(state, context).await)
        }
        Request::RateLimit(req) => {
            let state = diom_rate_limit::operations::RateLimitRaftState {
                state: &stores.rate_limit_state,
                namespace: namespace_state,
            };
            Response::RateLimit(req.apply(state, context).await)
        }
        Request::Idempotency(req) => {
            let state = diom_idempotency::operations::IdempotencyRaftState {
                state: &stores.idempotency_state,
                namespace: namespace_state,
            };
            Response::Idempotency(req.apply(state, context).await)
        }
        Request::Cache(req) => {
            let state = diom_cache::operations::CacheRaftState {
                state: &stores.cache_state,
                namespace: namespace_state,
            };
            Response::Cache(req.apply(state, context).await)
        }
        Request::Msgs(req) => {
            let state = diom_msgs::operations::MsgsRaftState {
                msgs: &stores.msgs_state,
                namespace: namespace_state,
            };
            Response::Msgs(req.apply(state, context).await)
        }
        Request::AuthToken(req) => {
            let state = diom_auth_token::operations::AuthTokenRaftState {
                state: &stores.auth_token_state,
                namespace: namespace_state,
            };
            Response::AuthToken(req.apply(state, context).await)
        }
        Request::AdminAuth(req) => {
            let state = diom_admin_auth::operations::AdminAuthRaftState {
                state: &stores.admin_auth_state,
            };
            Response::AdminAuth(req.apply(state, context).await)
        }
        Request::ClusterInternal(_) => {
            unreachable!("cluster-internal requests must be applied against the raft Store")
        }
    }
}
