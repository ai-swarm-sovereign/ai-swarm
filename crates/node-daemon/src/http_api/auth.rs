//! Bearer-token authentication, per-client sliding-window RPM rate limiting,
//! and OpenAI-formatted error responses for the HTTP gateway.

use super::scheduler::QueueTier;
use super::HttpApiState;
use crate::client::SwarmClient;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;
use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;

pub(super) fn error_response(status: StatusCode, message: String) -> Response {
    openai_error_response(status, message, "invalid_request_error", None)
}

pub(super) fn openai_error_response(
    status: StatusCode,
    message: String,
    error_type: &str,
    code: Option<&str>,
) -> Response {
    (
        status,
        Json(json!({
            "error": {
                "message": message,
                "type": error_type,
                "code": code,
            }
        })),
    )
        .into_response()
}

pub(super) fn target_unavailable_response(client: &SwarmClient, err: anyhow::Error) -> Response {
    let missing_desc = match client.missing_layer_ranges() {
        Ok(ranges) if !ranges.is_empty() => {
            let formatted: Vec<String> = ranges
                .iter()
                .map(|r| format!("{}..{}", r.start, r.end))
                .collect();
            format!(
                "Incomplete swarm layer coverage: missing layer slice(s) [{}]. Start worker(s) with `--layers auto` or explicit slice ranges.",
                formatted.join(", ")
            )
        }
        _ => format!("No ready target in the swarm: {err:#}"),
    };
    openai_error_response(
        StatusCode::SERVICE_UNAVAILABLE,
        missing_desc,
        "service_unavailable_error",
        Some("incomplete_layer_coverage"),
    )
}

fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let value = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())?;
    value.strip_prefix("Bearer ")
}

/// Compare two bearer tokens in constant time using `subtle::ConstantTimeEq`.
pub(super) fn constant_time_token_eq(provided: &str, expected: &str) -> bool {
    bool::from(provided.as_bytes().ct_eq(expected.as_bytes()))
}

pub(super) async fn authorize_and_rate_limit(
    state: &HttpApiState,
    headers: &HeaderMap,
    count_request: bool,
) -> std::result::Result<(), Box<Response>> {
    if let Some(expected) = state.current_api_key() {
        let Some(got) = bearer_token(headers) else {
            return Err(Box::new(openai_error_response(
                StatusCode::UNAUTHORIZED,
                "Missing bearer token".to_string(),
                "invalid_request_error",
                Some("invalid_api_key"),
            )));
        };
        if !constant_time_token_eq(got, &expected) {
            return Err(Box::new(openai_error_response(
                StatusCode::UNAUTHORIZED,
                "Incorrect API key provided".to_string(),
                "invalid_request_error",
                Some("invalid_api_key"),
            )));
        }
    }

    let client_key = headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned)
        .or_else(|| bearer_token(headers).map(ToOwned::to_owned))
        .unwrap_or_else(|| "anonymous".to_string());

    if let Some(limit) = state.rate_limit_rpm {
        let mut limiter = state.rate_limiter.lock().await;
        let window = Duration::from_secs(60);
        let now = Instant::now();
        let queue = limiter
            .entry(client_key.clone())
            .or_insert_with(VecDeque::new);
        while queue
            .front()
            .is_some_and(|seen| now.duration_since(*seen) > window)
        {
            let _ = queue.pop_front();
        }
        if queue.len() >= limit as usize {
            return Err(Box::new(openai_error_response(
                StatusCode::TOO_MANY_REQUESTS,
                format!("Rate limit exceeded: max {limit} requests per minute"),
                "rate_limit_error",
                Some("rate_limit_exceeded"),
            )));
        }
        queue.push_back(now);
    }

    if count_request {
        state.requests_total.fetch_add(1, Ordering::Relaxed);
    }

    Ok(())
}

/// Authenticate `X-Swarm-Peer-Id` against `PeerRegistry::is_verified_contributor`
/// to prevent unverified header spoofing of contributor queue priority.
pub(super) fn resolve_caller_queue_tier(state: &HttpApiState, headers: &HeaderMap) -> QueueTier {
    let maybe_peer = headers
        .get("x-swarm-peer-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if maybe_peer.is_some_and(|peer_id| state.net.registry().is_verified_contributor(peer_id)) {
        QueueTier::Contributor
    } else {
        QueueTier::Consumer
    }
}
