//! HTTP calls with outcomes classified the way the checkers need them.

use std::{
    net::SocketAddr,
    sync::OnceLock,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde_json::Value;

use crate::cluster::ADMIN_TOKEN;

pub(crate) const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);

// the payloads are only read through Debug, in failure messages
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub(crate) enum Reply {
    /// 2xx
    Ok(Value),
    /// The request definitely had no effect, or was applied as a rejection. That is a 4xx answer, or a
    /// connection that was refused before anything was sent.
    Fail(u16, String),
    /// Anything else, such as timeouts, dropped connections and 5xx answers. The operation may or may
    /// not have been applied, now or later.
    Unknown(String),
}

pub(crate) async fn call(
    http: &reqwest::Client,
    node: SocketAddr,
    endpoint: &str,
    body: Value,
) -> Reply {
    let resp = http
        .post(format!("http://{node}/api/{endpoint}"))
        .bearer_auth(ADMIN_TOKEN)
        .json(&body)
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await;
    let resp = match resp {
        Ok(resp) => resp,
        Err(e) if e.is_connect() => return Reply::Fail(0, format!("connect: {e}")),
        Err(e) => return Reply::Unknown(format!("{e}")),
    };
    let status = resp.status();
    let text = match resp.text().await {
        Ok(text) => text,
        Err(e) => return Reply::Unknown(format!("{status}: reading body: {e}")),
    };
    if status.is_success() {
        match serde_json::from_str(&text) {
            Ok(v) => Reply::Ok(v),
            Err(e) => Reply::Unknown(format!("{status}: bad body {e}: {text}")),
        }
    } else if (status.is_client_error() && status.as_u16() != 408) || never_logged(&text) {
        Reply::Fail(status.as_u16(), text)
    } else {
        Reply::Unknown(format!("{status}: {text}"))
    }
}

/// Microseconds on the wall clock. Servers stamp operations with the wall clock too, which the
/// queue checker relies on (all processes share this machine's clock).
pub(crate) fn now_us() -> u64 {
    // keep a monotonic floor so a clock step back cannot reorder history entries
    static START: OnceLock<(Instant, u64)> = OnceLock::new();
    let (instant, wall) = START.get_or_init(|| {
        (
            Instant::now(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_micros() as u64,
        )
    });
    wall + instant.elapsed().as_micros() as u64
}

pub(crate) fn bytes(s: &str) -> Value {
    s.as_bytes().iter().copied().collect()
}

pub(crate) fn from_bytes(v: &Value) -> Option<String> {
    let bytes: Option<Vec<u8>> = v
        .as_array()?
        .iter()
        .map(|b| b.as_u64().and_then(|b| u8::try_from(b).ok()))
        .collect();
    String::from_utf8(bytes?).ok()
}

/// Server errors that mean the request never got into the raft log, because no node knew of a
/// leader to send it to.
fn never_logged(error: &str) -> bool {
    error.contains("no leader") || error.contains("has to forward request to: None")
}
