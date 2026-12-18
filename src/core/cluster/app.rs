#![expect(clippy::disallowed_types)] // we can't use MsgPackOrJson because these endpoints are not OpenAPI-based

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Request, State},
    middleware::Next,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use axum_extra::TypedHeader;
use diom_proto::{MsgPack, MsgPackOrJson};
use headers::{Authorization, authorization::Bearer};
use http::StatusCode;
use openraft::{
    ChangeMembers,
    raft::{AppendEntriesRequest, AppendEntriesResponse, TransferLeaderRequest, VoteRequest},
};
use openraft_legacy::network_v1::InstallSnapshotRequest;
use serde::Serialize;
use tap::{Pipe, TapFallible};

use super::{Node, handle::RaftState, proto::*, raft::TypeConfig};
use crate::{AppState, Configuration};
use openraft_legacy::network_v1::ChunkedSnapshotReceiver as _;

#[derive(Clone)]
struct RaftSecret(Arc<Vec<u8>>);

impl RaftSecret {
    fn new(secret: &str) -> Self {
        Self(Arc::new(secret.as_bytes().to_owned()))
    }
}

async fn authenticate(
    bearer: Option<TypedHeader<Authorization<Bearer>>>,
    Extension(RaftSecret(secret)): Extension<RaftSecret>,
    request: Request,
    next: Next,
) -> Response {
    let Some(TypedHeader(Authorization(bearer))) = bearer else {
        tracing::error!("got request without bearer token; rejecting");
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if !constant_time_eq::constant_time_eq(&secret, bearer.token().as_bytes()) {
        tracing::error!("got invalid bearer token for raft operation");
        return StatusCode::UNAUTHORIZED.into_response();
    }
    next.run(request).await
}

pub fn router(cfg: &Configuration) -> axum::Router<AppState> {
    // TODO: there should be v2 versions of these APIs that have their own
    // openapi spec instead of just returning raw openraft data types
    let mut authenticated = axum::Router::new()
        .route("/repl/discover", get(discover))
        .route("/repl/raft/append_entries", post(append_entries))
        .route("/repl/raft/append-entries", post(append_entries))
        .route("/repl/raft/vote", post(vote))
        .route("/repl/raft/transfer_leader", post(transfer_leader))
        .route("/repl/raft/transfer-leader", post(transfer_leader))
        .route("/repl/raft/stream-snapshot", post(stream_snapshot))
        .route(
            "/repl/raft/handle-forwarded-write",
            post(handle_forwarded_write),
        )
        .route("/repl/raft/last-id", post(last_id))
        .route("/repl/raft/admin/add-learner", post(add_learner))
        .route("/repl/raft/admin/upgrade-learner", post(upgrade_learner))
        .route("/repl/raft/admin/downgrade-voter", post(downgrade_voter))
        .route("/repl/raft/admin/remove-node", post(remove_node))
        .route("/repl/raft/go-away", post(go_away))
        .route(
            "/repl/raft/admin/change-membership",
            post(change_membership),
        );

    if let Some(secret) = &cfg.cluster.secret {
        authenticated = authenticated
            .layer(axum::middleware::from_fn(authenticate))
            .layer(Extension(RaftSecret::new(secret)));
    }

    let unauthenticated = axum::Router::new()
        .route("/repl/node-id", get(get_node_id))
        .route("/repl/health", get(health));

    authenticated.merge(unauthenticated)
}

// Helpers

#[derive(Debug, Serialize)]
struct BasicError {
    error_message: String,
}

impl<T: ToString> From<T> for BasicError {
    fn from(value: T) -> Self {
        Self {
            error_message: value.to_string(),
        }
    }
}

fn internal_error(s: impl ToString) -> Response {
    let body = BasicError::from(s);
    (StatusCode::INTERNAL_SERVER_ERROR, Json(body)).into_response()
}

fn rpc_response<Ok, Err>(result: Result<Ok, Err>) -> Response
where
    Ok: Serialize,
    Err: Serialize + std::fmt::Debug,
{
    match result {
        Ok(ok) => (StatusCode::OK, MsgPack(ok)).into_response(),
        Err(e) => {
            tracing::error!(err=?e, "error in interserver RPC");
            (StatusCode::INTERNAL_SERVER_ERROR, MsgPack(e)).into_response()
        }
    }
}

fn admin_response<Ok, Err>(result: Result<Ok, Err>) -> Response
where
    Ok: Serialize,
    Err: ToString,
{
    match result {
        Ok(ok) => (StatusCode::OK, Json(ok)).into_response(),
        Err(e) => {
            let error = BasicError::from(e);
            (StatusCode::INTERNAL_SERVER_ERROR, Json(error)).into_response()
        }
    }
}

// Standard functions

#[tracing::instrument(skip_all)]
async fn append_entries(
    Extension(state): Extension<RaftState>,
    MsgPack(body): MsgPack<AppendEntriesRequest<TypeConfig>>,
) -> impl IntoResponse {
    tracing::trace!(
        num_entries = body.entries.len(),
        leader_commit = ?body.leader_commit,
        "appending some entries to the log",
    );
    state
        .raft
        .append_entries(body)
        .await
        .map(AppendEntriesResponse::from)
        .pipe(rpc_response)
}

#[tracing::instrument(skip_all)]
async fn vote(
    Extension(state): Extension<RaftState>,
    MsgPack(body): MsgPack<VoteRequest<TypeConfig>>,
) -> impl IntoResponse {
    tracing::trace!(
        vote = ?body.vote,
        "recording a vote",
    );
    state.raft.vote(body).await.pipe(rpc_response)
}

#[tracing::instrument(skip_all)]
async fn transfer_leader(
    Extension(state): Extension<RaftState>,
    MsgPack(body): MsgPack<TransferLeaderRequest<TypeConfig>>,
) -> impl IntoResponse {
    tracing::trace!("recording leadership-transfer request");
    state
        .raft
        .handle_transfer_leader(body)
        .await
        .pipe(rpc_response)
}

#[tracing::instrument(skip_all)]
async fn stream_snapshot(
    Extension(state): Extension<RaftState>,
    MsgPack(req): MsgPack<InstallSnapshotRequest<TypeConfig>>,
) -> impl IntoResponse {
    tracing::trace!(
        num_bytes = req.data.len(),
        vote = ?req.vote,
        done = req.done,
        "streaming part of a snapshot"
    );
    state.raft.install_snapshot(req).await.pipe(rpc_response)
}

#[tracing::instrument(skip_all)]
async fn handle_forwarded_write(
    Extension(state): Extension<RaftState>,
    MsgPack(mut req): MsgPack<ForwardedWriteRequest>,
) -> Result<MsgPack<ForwardedWriteResponse>, crate::Error> {
    // Stamp the write with the leader's current time, as local writes are. `now_utm` would be the
    // last applied time, which lags by hundreds of milliseconds between writes, so leases, TTLs and
    // delays created through a follower ended early.
    req.request.timestamp = state.time.update_now().into();

    let (response, log_id) = state
        .client_write_forward(req.request, req.hop_ttl)
        .await
        .map_err(|e| crate::Error::internal(format!("Unable to execute forwarded write: {e:?}")))?;
    let response = ForwardedWriteResponse { log_id, response };
    Ok(MsgPack(response))
}

// Administrative functions

async fn get_node_id(Extension(raft_state): Extension<RaftState>) -> MsgPack<GetNodeIdResponse> {
    MsgPack(GetNodeIdResponse {
        node_id: raft_state.node_id,
    })
}

async fn discover(
    State(app_state): State<AppState>,
    Extension(raft_state): Extension<RaftState>,
) -> MsgPackOrJson<DiscoverResponse> {
    let cluster_name = app_state.cfg.cluster.name.clone();
    let cluster_id = raft_state.state_machine.cluster_id().await;
    let feature_version = raft_state.state_machine.feature_version().await;
    let cluster = raft_state
        .raft
        .with_raft_state(move |state| DiscoverClusterResponse {
            last_committed_log_id: state.local_committed().copied(),
            cluster_name,
            state: state.server_state,
            cluster_id,
            known_peers: state
                .membership_state
                .committed()
                .nodes()
                .filter_map(|(nid, n)| {
                    if let Ok(peer) = n.clone().try_into() {
                        Some((*nid, peer))
                    } else {
                        tracing::warn!(
                            node_id = ?nid,
                            node = ?n,
                            "could not construct peer address for node",
                        );
                        None
                    }
                })
                .collect(),
            feature_version,
        })
        .await
        .tap_err(|err| tracing::warn!(?err, "failed to find local cluster state"))
        .ok();
    let response = DiscoverResponse {
        node_id: raft_state.node_id,
        cluster,
        supported_versions: app_state.cfg.cluster.supported_versions(),
    };
    MsgPackOrJson(response)
}

async fn add_learner(
    Extension(state): Extension<RaftState>,
    MsgPack(request): MsgPack<AddLearnerRequest>,
) -> Result<impl IntoResponse, crate::Error> {
    tracing::info!(node_id=?request.node_id, address=?request.address, "adding a learner");
    let feature_version = state.state_machine.feature_version().await;
    if !request.supported_versions.includes(feature_version) {
        return Err(crate::Error::bad_request(
            "incompatible-version",
            format!(
                "refusing learner {:?}: its supported versions {} do not include the cluster feature version {feature_version}",
                request.node_id, request.supported_versions
            ),
        ));
    }
    let node = Node::from(request.address);
    Ok(rpc_response(
        state.raft.add_learner(request.node_id, node, true).await,
    ))
}

async fn remove_node(
    Extension(raft_state): Extension<RaftState>,
    MsgPack(request): MsgPack<RemoveNodeRequest>,
) -> Result<MsgPack<RemoveNodeResponse>, crate::Error> {
    raft_state.remove_node(request.node_id).await?;
    Ok(MsgPack(RemoveNodeResponse {}))
}

async fn upgrade_learner(
    Extension(raft_state): Extension<RaftState>,
    MsgPack(request): MsgPack<UpgradeLearnerRequest>,
) -> Result<impl IntoResponse, crate::Error> {
    tracing::info!(node_id=?request.node_id, "upgrading learner to follower");
    // The cluster may have advanced its feature version while this node caught up as a learner, so
    // re-check compatibility before it becomes a voter (add_learner only checked at join time).
    let feature_version = raft_state.state_machine.feature_version().await;
    if !request.supported_versions.includes(feature_version) {
        return Err(crate::Error::bad_request(
            "incompatible-version",
            format!(
                "refusing to promote {:?}: its supported versions {} do not include the cluster feature version {feature_version}",
                request.node_id, request.supported_versions
            ),
        ));
    }
    let change = ChangeMembers::AddVoterIds([request.node_id].into_iter().collect());
    Ok(rpc_response(
        raft_state.raft.change_membership(change, true).await,
    ))
}

async fn downgrade_voter(
    Extension(raft_state): Extension<RaftState>,
    MsgPack(request): MsgPack<DowngradeVoterRequest>,
) -> impl IntoResponse {
    tracing::info!(node_id=?request.node_id, "downgrading voter to learner");
    let request = ChangeMembers::RemoveVoters([request.node_id].into_iter().collect());
    rpc_response(
        raft_state
            .raft
            .change_membership(request, true)
            .await
            .map(|response| {
                tracing::debug!(?response, "done running downgrade");
                DowngradeVoterResponse {}
            }),
    )
}

async fn go_away(
    Extension(raft_state): Extension<RaftState>,
    MsgPack(request): MsgPack<GoAwayRequest>,
) -> Result<MsgPack<GoAwayResponse>, crate::Error> {
    raft_state
        .handle_go_away(request.cluster_id, request.node_id)
        .await?;
    Ok(MsgPack(GoAwayResponse {}))
}

async fn change_membership(
    Extension(state): Extension<RaftState>,
    Json(request): Json<ChangeMembershipRequest>,
) -> impl IntoResponse {
    state
        .raft
        .change_membership(request.desired_node_ids.clone(), false)
        .await
        .pipe(admin_response)
}

async fn last_id(
    Extension(state): Extension<RaftState>,
    MsgPack(request): MsgPack<LastIdRequest>,
) -> Response {
    if request.read_index {
        // Same leadership check as linearizable reads on the leader itself
        return match state
            .raft
            .ensure_linearizable(openraft::ReadPolicy::LeaseRead)
            .await
        {
            Ok(read_log_id) => rpc_response(Ok::<_, openraft::errors::Fatal<TypeConfig>>(
                LastIdResponse {
                    last_committed_log_id: Some(*read_log_id.log_id()),
                },
            )),
            Err(err) => {
                tracing::debug!(?err, "cannot confirm leadership for a follower read");
                StatusCode::SERVICE_UNAVAILABLE.into_response()
            }
        };
    }
    state
        .raft
        .with_raft_state(move |s| LastIdResponse {
            last_committed_log_id: s.local_committed().copied(),
        })
        .await
        .pipe(rpc_response)
}

async fn health(Extension(state): Extension<RaftState>) -> impl IntoResponse {
    let leader = state.raft.current_leader().await;
    let me = state.node_id;
    let cluster_id = state.state_machine.cluster_id().await;
    #[allow(clippy::disallowed_methods)]
    let wall_time = jiff::Timestamp::now();
    let monotonic_time = state.state_machine.time.now();
    state
        .raft
        .with_raft_state(move |s| {
            let response = HealthResponse {
                node_id: me,
                last_committed_log_index: s.local_committed().map(|l| l.index),
                server_state: s.server_state,
                cluster_id,
                leader,
                wall_time: wall_time.into(),
                monotonic_time: monotonic_time.into(),
            };
            let status = if s.server_state.is_leader()
                || s.server_state.is_follower()
                || s.server_state.is_candidate()
            {
                StatusCode::OK
            } else {
                StatusCode::INTERNAL_SERVER_ERROR
            };
            (status, Json(response)).into_response()
        })
        .await
        .map_err(|e| internal_error(e).into_response())
}
