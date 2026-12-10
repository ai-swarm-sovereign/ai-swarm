//! One-time credential reveal, acknowledgement, and bearer-token rotation
//! HTTP endpoints (`/v1/swarm/credentials/reveal`, `/v1/swarm/credentials/ack`,
//! `/v1/swarm/token/rotate`).

use super::auth::{authorize_and_rate_limit, error_response, openai_error_response};
use super::HttpApiState;
use crate::cli::launch::build_http_base_url;
use crate::orchestrator::scanner::{
    mark_credentials_revealed, mask_secret_last4, rotate_api_token,
};
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;
use std::sync::atomic::Ordering;

fn no_store(mut resp: Response) -> Response {
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, no-cache, must-revalidate"),
    );
    resp.headers_mut()
        .insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    resp
}

/// `POST /v1/swarm/credentials/reveal` — returns generated credentials once per
/// creation/rotation window (`Cache-Control: no-store`), or `410 Gone` once acked.
pub(super) async fn post_credentials_reveal(
    State(state): State<HttpApiState>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = authorize_and_rate_limit(&state, &headers, false).await {
        return no_store(*resp);
    }
    if !state.pending_ui_reveal.load(Ordering::SeqCst) {
        return no_store(openai_error_response(
            StatusCode::GONE,
            "Credentials have already been acknowledged. Rotate keys to view new credentials."
                .to_string(),
            "invalid_request_error",
            Some("credentials_already_revealed"),
        ));
    }
    let Some(api_key) = state.current_api_key() else {
        return no_store(openai_error_response(
            StatusCode::GONE,
            "Bearer token authentication is not enabled on this gateway.".to_string(),
            "invalid_request_error",
            Some("api_auth_disabled"),
        ));
    };
    let (masked_token, token_last4) = mask_secret_last4(&api_key);
    let cluster_secret = state.current_cluster_secret();
    let join_uri = state.build_join_uri();
    let gateway_url = build_http_base_url(&state.http_listen_addr);
    no_store(
        (
            StatusCode::OK,
            Json(json!({
                "api_key": api_key,
                "masked_token": masked_token,
                "token_last4": token_last4,
                "cluster_secret": cluster_secret,
                "join_uri": join_uri,
                "peer_id": state.local_peer_id,
                "gateway_url": gateway_url,
                "pending_ui_reveal": true,
            })),
        )
            .into_response(),
    )
}

/// `POST /v1/swarm/credentials/ack` — marks the one-time reveal acknowledged and
/// clears `pending_ui_reveal` permanently for the current token.
pub(super) async fn post_credentials_ack(
    State(state): State<HttpApiState>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = authorize_and_rate_limit(&state, &headers, false).await {
        return no_store(*resp);
    }
    state.pending_ui_reveal.store(false, Ordering::SeqCst);
    if state.has_api_key() {
        if let Err(err) = mark_credentials_revealed(&state.data_dir) {
            return no_store(error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Failed to mark credentials revealed: {err:#}"),
            ));
        }
    }
    no_store(
        (
            StatusCode::OK,
            Json(json!({
                "acknowledged": true,
                "credentials_revealed": true,
                "pending_ui_reveal": false,
            })),
        )
            .into_response(),
    )
}

/// `POST /v1/swarm/token/rotate` — rotates the 256-bit CSPRNG bearer token in
/// `<data_dir>/node-profile.json`, immediately invalidating the previous token,
/// and opens the one-time UI reveal window (`Cache-Control: no-store`).
pub(super) async fn post_token_rotate(
    State(state): State<HttpApiState>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = authorize_and_rate_limit(&state, &headers, false).await {
        return no_store(*resp);
    }
    let new_token = match rotate_api_token(&state.data_dir) {
        Ok((_, token)) => token,
        Err(err) => {
            return no_store(error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Failed to rotate API token: {err:#}"),
            ));
        }
    };
    if let Err(err) = mark_credentials_revealed(&state.data_dir) {
        return no_store(error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to persist credentials reveal state: {err:#}"),
        ));
    }
    state.set_api_key(new_token.clone());
    state.pending_ui_reveal.store(true, Ordering::SeqCst);

    let (masked_token, token_last4) = mask_secret_last4(&new_token);
    let cluster_secret = state.current_cluster_secret();
    let join_uri = state.build_join_uri();
    let gateway_url = build_http_base_url(&state.http_listen_addr);

    no_store(
        (
            StatusCode::OK,
            Json(json!({
                "api_key": new_token,
                "masked_token": masked_token,
                "token_last4": token_last4,
                "cluster_secret": cluster_secret,
                "join_uri": join_uri,
                "peer_id": state.local_peer_id,
                "gateway_url": gateway_url,
                "credentials_revealed": true,
                "pending_ui_reveal": true,
            })),
        )
            .into_response(),
    )
}
