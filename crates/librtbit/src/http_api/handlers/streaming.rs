use std::{io::SeekFrom, sync::Arc};

use anyhow::Context;
use axum::{
    Extension, Json,
    extract::{Path, State},
    response::IntoResponse,
};
use bytes::Bytes;
use http::{HeaderMap, HeaderValue, StatusCode};
use serde::Deserialize;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeekExt};
use tracing::{debug, trace};

use super::ApiState;
use crate::{
    WithStatus,
    api::{Result, TorrentIdOrHash},
    http_api::auth,
};

/// `GET /torrents/{id}/stream_ticket/{file_id}` — mints a short-lived ticket for streaming a single
/// torrent file from a browser tab or media player without a Bearer header.
pub async fn h_torrent_stream_ticket(
    State(state): State<ApiState>,
    Path((id, file_id)): Path<(TorrentIdOrHash, usize)>,
    caller: Option<Extension<auth::Caller>>,
    binding: Option<Extension<auth::CallerBinding>>,
) -> impl IntoResponse {
    let auth_enabled = state.opts.basic_auth.is_some()
        || state
            .opts
            .credential_store
            .as_ref()
            .is_some_and(|cs| cs.has_credentials());
    let (Some(Extension(auth::Caller(role))), Some(Extension(auth::CallerBinding(binding)))) =
        (caller, binding)
    else {
        if auth_enabled {
            return (
                StatusCode::UNAUTHORIZED,
                [(http::header::CACHE_CONTROL, "no-store")],
                "authentication required",
            )
                .into_response();
        }
        return (
            [(http::header::CACHE_CONTROL, "no-store")],
            Json(auth::StreamTicketResponse {
                ticket: String::new(),
                expires_in: 0,
            }),
        )
            .into_response();
    };
    let resp = state
        .stream_tickets
        .issue(id.to_string(), file_id, role, binding);
    ([(http::header::CACHE_CONTROL, "no-store")], Json(resp)).into_response()
}

/// MIME types safe to render inline in a sandboxed browser tab (passive media/text only).
/// Active document types (`text/html`, `image/svg+xml`, `application/xhtml+xml`, XML, scripts)
/// and unknown types are forced to download via `Content-Disposition: attachment`.
fn is_safe_inline_mime(mime: &str) -> bool {
    let media_type = mime.split(';').next().unwrap_or(mime).trim();
    if media_type.starts_with("video/") || media_type.starts_with("audio/") {
        return true;
    }
    matches!(
        media_type,
        "image/png"
            | "image/jpeg"
            | "image/gif"
            | "image/webp"
            | "image/bmp"
            | "image/avif"
            | "image/x-icon"
            | "text/plain"
            | "text/vtt"
    )
}

/// Applies defense-in-depth security headers to torrent file stream responses so untrusted
/// torrent content (e.g. HTML or SVG files) cannot execute scripts or access the Web UI's origin.
fn apply_stream_security_headers(headers: &mut HeaderMap, mime: Option<&'static str>) {
    let effective_mime = mime.unwrap_or("application/octet-stream");
    headers.insert(
        http::header::CONTENT_TYPE,
        HeaderValue::from_static(effective_mime),
    );
    headers.insert(
        http::header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        http::header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("sandbox"),
    );
    headers.insert(
        http::header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    if !is_safe_inline_mime(effective_mime) {
        headers.insert(
            http::header::CONTENT_DISPOSITION,
            HeaderValue::from_static("attachment"),
        );
    }
}

#[derive(Deserialize)]
pub struct StreamPathParams {
    id: TorrentIdOrHash,
    file_id: usize,
    #[serde(rename = "filename")]
    _filename: Option<Arc<str>>,
}

#[cfg_attr(feature = "swagger", utoipa::path(
    get,
    path = "/torrents/{id}/stream/{file_id}",
    params(
        ("id" = String, Path, description = "Torrent ID or info hash"),
        ("file_id" = usize, Path, description = "File index")
    ),
    responses(
        (status = 200, description = "File stream with Range header support"),
        (status = 206, description = "Partial content (range request)")
    )
))]
pub async fn h_torrent_stream_file(
    State(state): State<ApiState>,
    Path(StreamPathParams { id, file_id, .. }): Path<StreamPathParams>,
    headers: http::HeaderMap,
) -> Result<impl IntoResponse> {
    trace!(?id, ?file_id, "acquiring stream");
    let mut stream = state.api.api_stream(id, file_id).await?;
    let mut status = StatusCode::OK;
    let mut output_headers = HeaderMap::new();
    output_headers.insert("Accept-Ranges", HeaderValue::from_static("bytes"));

    const DLNA_TRANSFER_MODE: &str = "transferMode.dlna.org";
    const DLNA_GET_CONTENT_FEATURES: &str = "getcontentFeatures.dlna.org";
    const DLNA_CONTENT_FEATURES: &str = "contentFeatures.dlna.org";

    if headers
        .get(DLNA_TRANSFER_MODE)
        .map(|v| matches!(v.as_bytes(), b"Streaming" | b"streaming"))
        .unwrap_or(false)
    {
        output_headers.insert(DLNA_TRANSFER_MODE, HeaderValue::from_static("Streaming"));
    }

    if headers
        .get(DLNA_GET_CONTENT_FEATURES)
        .map(|v| v.as_bytes() == b"1")
        .unwrap_or(false)
    {
        output_headers.insert(
            DLNA_CONTENT_FEATURES,
            HeaderValue::from_static("DLNA.ORG_OP=01"),
        );
    }

    let mime = state.api.torrent_file_mime_type(id, file_id).ok();
    apply_stream_security_headers(&mut output_headers, mime);

    let range_header = headers.get(http::header::RANGE);
    debug!(torrent_id=%id, file_id=file_id, range=?range_header, "request for HTTP stream");

    let range = range_header
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("bytes="))
        .and_then(|v| v.split_once('-'))
        .and_then(|(start, end)| {
            let start = start.parse::<u64>().ok()?;
            let end = if end.is_empty() {
                None
            } else {
                Some(end.parse::<u64>().ok()?.saturating_add(1))
            };
            Some((start, end))
        });

    let stream: Box<dyn AsyncRead + Send + Unpin> = if let Some((start, end)) = range {
        status = StatusCode::PARTIAL_CONTENT;

        if start >= stream.len() || end.is_some_and(|end| end <= start || end > stream.len()) {
            return Err(anyhow::anyhow!("bad range"))
                .with_status(StatusCode::RANGE_NOT_SATISFIABLE);
        }

        let end = end.unwrap_or(stream.len());

        stream
            .seek(SeekFrom::Start(start))
            .await
            .context("error seeking")?;

        let to_take = end - start;

        output_headers.insert(
            http::header::CONTENT_LENGTH,
            HeaderValue::from_maybe_shared(Bytes::from(to_take.to_string())).unwrap(),
        );
        output_headers.insert(
            http::header::CONTENT_RANGE,
            HeaderValue::from_maybe_shared(Bytes::from(format!(
                "bytes {}-{}/{}",
                start,
                end.saturating_sub(1),
                stream.len()
            )))
            .unwrap(),
        );
        Box::new(stream.take(to_take))
    } else {
        output_headers.insert(
            http::header::CONTENT_LENGTH,
            HeaderValue::from_maybe_shared(Bytes::from(stream.len().to_string())).unwrap(),
        );
        Box::new(stream)
    };

    let s = tokio_util::io::ReaderStream::with_capacity(stream, 65536);
    Ok((status, (output_headers, axum::body::Body::from_stream(s))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_web_content_is_sandboxed_and_forced_to_attachment() {
        for mime in [
            Some("text/html"),
            Some("application/xhtml+xml"),
            Some("image/svg+xml"),
            Some("text/xml"),
            Some("application/xml"),
            Some("application/javascript"),
            Some("application/octet-stream"),
            None,
        ] {
            let mut headers = HeaderMap::new();
            apply_stream_security_headers(&mut headers, mime);
            assert_eq!(
                headers.get(http::header::X_CONTENT_TYPE_OPTIONS).unwrap(),
                "nosniff",
                "mime={mime:?}"
            );
            assert_eq!(
                headers.get(http::header::CONTENT_SECURITY_POLICY).unwrap(),
                "sandbox",
                "mime={mime:?}"
            );
            assert_eq!(
                headers.get(http::header::CONTENT_DISPOSITION).unwrap(),
                "attachment",
                "mime={mime:?}"
            );
            assert!(
                headers.get(http::header::CONTENT_TYPE).is_some(),
                "mime={mime:?}"
            );
        }
    }

    #[test]
    fn passive_media_stays_inline_with_sandbox_and_nosniff() {
        for mime in [
            "video/mp4",
            "audio/mpeg",
            "image/png",
            "image/jpeg",
            "text/plain",
        ] {
            let mut headers = HeaderMap::new();
            apply_stream_security_headers(&mut headers, Some(mime));
            assert_eq!(headers.get(http::header::CONTENT_TYPE).unwrap(), mime);
            assert_eq!(
                headers.get(http::header::X_CONTENT_TYPE_OPTIONS).unwrap(),
                "nosniff"
            );
            assert_eq!(
                headers.get(http::header::CONTENT_SECURITY_POLICY).unwrap(),
                "sandbox"
            );
            assert!(
                headers.get(http::header::CONTENT_DISPOSITION).is_none(),
                "mime={mime}"
            );
        }
    }
}
