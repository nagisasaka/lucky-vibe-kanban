//! Streamable HTTP adapter for the OpenAI webhook profile.
//! Keep all transport validation and dispatch in rmcp, including unknown methods.
use axum::{
    body::{Body, Bytes, to_bytes},
    response::Response,
};

use super::*;
use crate::outbound::mcp;

#[derive(Clone)]
pub(super) struct External {
    pub access: server_access::Access,
    pub verifier: Arc<mcp::Verifier>,
}

#[derive(Clone)]
struct Parameters(Value);

// rmcp traces raw request contents. Carry callback URLs and keys only in
// private HTTP extensions, which are never serialized or printed.
pub(super) fn protect(parts: &mut http::request::Parts, call: &mut Value) -> Option<Bytes> {
    if !call["method"].as_str()?.starts_with("events/") {
        return None;
    }
    parts.extensions.insert(Parameters(call["params"].take()));
    call["params"] = json!({});
    parts.headers.remove(http::header::CONTENT_LENGTH);
    Some(Bytes::from(call.to_string()))
}

// rmcp 1.8 ServerCapabilities has no direct events field. Only augment a
// successful JSON initialize response on the authenticated external route.
pub(super) async fn advertise(response: Response) -> Response {
    if !response
        .headers()
        .get(http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"))
    {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let Ok(bytes) = to_bytes(body, 1024 * 1024).await else {
        return http::StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    if let Ok(mut reply) = serde_json::from_slice::<Value>(&bytes)
        && let Some(caps) = reply
            .pointer_mut("/result/capabilities")
            .and_then(Value::as_object_mut)
    {
        caps.insert("events".into(), json!({}));
        parts.headers.remove(http::header::CONTENT_LENGTH);
        return Response::from_parts(parts, Body::from(reply.to_string()));
    }
    Response::from_parts(parts, Body::from(bytes))
}

pub(super) async fn dispatch(
    remote: &Remote,
    request: CustomRequest,
    context: RequestContext<RoleServer>,
) -> Result<CustomResult, ErrorData> {
    let unavailable = || ErrorData::new(ErrorCode::METHOD_NOT_FOUND, "Unknown method", None);
    let parts = context
        .extensions
        .get::<http::request::Parts>()
        .ok_or_else(unavailable)?;
    let external = parts.extensions.get::<External>().ok_or_else(unavailable)?;
    let actor = parts
        .extensions
        .get::<server_access::Principal>()
        .ok_or_else(unavailable)?;
    if actor.channel != "mcp" || !actor.scopes.contains("lvk:read") {
        return Err(unavailable());
    }
    let params = parts
        .extensions
        .get::<Parameters>()
        .ok_or_else(unavailable)?;
    mcp::handle(
        &external.access,
        &external.verifier,
        actor,
        &remote.config.project_ids,
        &request.method,
        &params.0,
    )
    .await
    .map(CustomResult::new)
}

#[cfg(test)]
mod tests;
