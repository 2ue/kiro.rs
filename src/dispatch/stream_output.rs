use std::convert::Infallible;
use std::sync::Arc;

use axum::{body::Body, response::Response};
use bytes::Bytes;
use futures::{StreamExt, stream::BoxStream};
use parking_lot::Mutex;

use crate::common::contracts::{
    errors::PublicError, facts::RequestFacts, stream::DownstreamStreamEncoder,
};
use crate::platform::PlatformAdapter;

use super::{capture::ExternalUsageCapture, chunk_facts::DownstreamChunkFacts};

pub(super) fn encode_response(
    response: Response,
    adapter: &'static dyn PlatformAdapter,
    facts: &RequestFacts,
    capture: Arc<Mutex<ExternalUsageCapture>>,
    request_id: &str,
    error_id: &str,
) -> Response {
    let Some(encoder) = adapter.stream_semantics().downstream_encoder(facts) else {
        return response;
    };
    let renderer = adapter.error_renderer();
    let error = renderer.prepare_public_error(
        PublicError {
            status: renderer.stream_public_status(),
            error_type: "overloaded_error".into(),
            message: crate::common::public_error::PUBLIC_TEMPORARY_FAILURE_MESSAGE.into(),
            headers: Vec::new(),
        },
        error_id,
        request_id,
    );
    let public_error = renderer.stream_error_value(&error, Some(request_id));
    let (mut parts, body) = response.into_parts();
    parts.headers.insert(
        axum::http::header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static(encoder.content_type()),
    );
    parts.headers.remove(axum::http::header::CONTENT_LENGTH);
    parts.headers.remove(axum::http::header::CONTENT_ENCODING);
    let stream = futures::stream::unfold(
        OutputState {
            source: Some(body.into_data_stream().boxed()),
            encoder,
            capture,
            pending: DownstreamChunkFacts::default(),
            public_error,
            done: false,
        },
        |mut state| async move {
            if state.done {
                return None;
            }
            loop {
                let next = state.source.as_mut().expect("active source").next().await;
                let encoded = match next {
                    Some(Ok(chunk)) => {
                        let facts = state.capture.lock().downstream_chunks.take(chunk.len());
                        state.pending.append_complete(facts);
                        state.encoder.push(&chunk)
                    }
                    Some(Err(_)) => {
                        state
                            .capture
                            .lock()
                            .stream_error_message
                            .get_or_insert_with(|| "stream_output_read_error".into());
                        let bytes = state.encoder.finish_error(&state.public_error);
                        state.source.take();
                        state.done = true;
                        Ok(bytes)
                    }
                    None => {
                        state.source.take();
                        state.done = true;
                        state.encoder.finish()
                    }
                };
                let bytes = match encoded {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        state
                            .capture
                            .lock()
                            .stream_error_message
                            .get_or_insert_with(|| error.reason.into());
                        let mut bytes = error.encoded_prefix;
                        bytes.extend(state.encoder.finish_error(&state.public_error));
                        state.source.take();
                        state.done = true;
                        bytes
                    }
                };
                if state.encoder.is_closed() {
                    state.source.take();
                    state.done = true;
                }
                if bytes.is_empty() {
                    if state.done {
                        return None;
                    }
                    continue;
                }
                let mut facts = std::mem::take(&mut state.pending);
                facts.byte_len = bytes.len() as u64;
                state.capture.lock().downstream_chunks.publish(facts);
                return Some((Ok::<Bytes, Infallible>(Bytes::from(bytes)), state));
            }
        },
    );
    Response::from_parts(parts, Body::from_stream(stream))
}

struct OutputState {
    source: Option<BoxStream<'static, Result<Bytes, axum::Error>>>,
    encoder: Box<dyn DownstreamStreamEncoder>,
    capture: Arc<Mutex<ExternalUsageCapture>>,
    pending: DownstreamChunkFacts,
    public_error: serde_json::Value,
    done: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::{Platform, adapter};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct SourceDrop(Arc<AtomicBool>);

    impl Drop for SourceDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn closed_encoder_drops_pending_source_before_yielding_public_error_array() {
        let capture = Arc::new(Mutex::new(ExternalUsageCapture {
            platform: Platform::Gemini,
            ..Default::default()
        }));
        let dropped = Arc::new(AtomicBool::new(false));
        let polls = Arc::new(AtomicUsize::new(0));
        let source = futures::stream::unfold(
            (
                false,
                SourceDrop(dropped.clone()),
                capture.clone(),
                polls.clone(),
            ),
            |(sent, guard, capture, polls)| async move {
                polls.fetch_add(1, Ordering::SeqCst);
                if sent {
                    return std::future::pending().await;
                }
                let bytes = Bytes::from_static(b"data: {\"error\":{\"code\":503,\"message\":\"fixed public\",\"status\":\"UNAVAILABLE\"}}\n\n");
                capture
                    .lock()
                    .downstream_chunks
                    .publish(DownstreamChunkFacts {
                        byte_len: bytes.len() as u64,
                        complete_events: 1,
                        ..Default::default()
                    });
                Some((
                    Ok::<Bytes, Infallible>(bytes),
                    (true, guard, capture, polls),
                ))
            },
        );
        let uri = "/gemini/cc/v1beta/models/gemini-test:streamGenerateContent"
            .parse()
            .unwrap();
        let facts = Arc::new(
            crate::platform::gemini::request_cache::from_body_and_uri(
                &Bytes::from_static(br#"{"contents":[{"parts":[{"text":"hello"}]}]}"#),
                &axum::http::Method::POST,
                &uri,
            )
            .unwrap(),
        )
        .facts();
        let response = encode_response(
            Response::new(Body::from_stream(source)),
            adapter(Platform::Gemini),
            &facts,
            capture.clone(),
            "p1-request",
            "p1-error",
        );
        let mut body = response.into_body().into_data_stream();
        let bytes = tokio::time::timeout(std::time::Duration::from_millis(200), body.next())
            .await
            .expect("first encoded body item deadline")
            .unwrap()
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
            serde_json::json!([
                {"error":{"code":503,"message":"fixed public","status":"UNAVAILABLE"}}
            ])
        );
        assert!(
            dropped.load(Ordering::SeqCst),
            "source must drop before encoded bytes are yielded"
        );
        assert_eq!(polls.load(Ordering::SeqCst), 1);
        assert_eq!(
            capture
                .lock()
                .downstream_chunks
                .take(bytes.len())
                .complete_events,
            1
        );
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(200), body.next())
                .await
                .expect("closed encoder body deadline")
                .is_none()
        );
    }
}
