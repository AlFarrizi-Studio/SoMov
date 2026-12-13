//! Cloudflare Fetch implementation of the shared HTTP transport.

use futures_util::StreamExt;
use futures_util::future::{self, Either};
use js_sys::Uint8Array;
use somov_http::{
    HeaderMap, HeaderValue, HttpFuture, HttpMethod, HttpRequest, HttpResponse, HttpTransport,
    HttpTransportError, StatusCode, Url,
};
use worker::{
    AbortController, Delay, Fetch, Headers, Method, Request, RequestInit, RequestRedirect,
    Response, ResponseBody,
};

/// Worker runtime Fetch transport.
#[derive(Debug, Clone, Copy, Default)]
pub struct CloudflareFetchTransport;

impl CloudflareFetchTransport {
    /// Creates a Fetch transport.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

struct AbortOnDrop(Option<AbortController>);

impl AbortOnDrop {
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        if let Some(controller) = self.0.take() {
            controller.abort();
        }
    }
}

fn validate_url(url: &Url) -> Result<(), HttpTransportError> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(HttpTransportError::InvalidUrl);
    }
    if url.host_str().is_none() || !url.username().is_empty() || url.password().is_some() {
        return Err(HttpTransportError::InvalidUrl);
    }
    Ok(())
}

fn to_worker_headers(headers: &HeaderMap) -> Headers {
    let output = Headers::new();
    for (name, value) in headers {
        if let Ok(value) = value.to_str() {
            let _ = output.set(name.as_str(), value);
        }
    }
    output
}

fn from_worker_headers(headers: &Headers) -> HeaderMap {
    let mut output = HeaderMap::new();
    for (name, value) in headers {
        if let (Ok(name), Ok(value)) = (
            somov_http::HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(&value),
        ) {
            output.append(name, value);
        }
    }
    output
}

impl HttpTransport for CloudflareFetchTransport {
    fn execute(
        &self,
        request: HttpRequest,
    ) -> HttpFuture<'_, Result<HttpResponse, HttpTransportError>> {
        Box::pin(async move { execute(request).await })
    }
}

async fn execute(request: HttpRequest) -> Result<HttpResponse, HttpTransportError> {
    validate_url(&request.url)?;
    if request.timeout.is_zero() {
        return Err(HttpTransportError::InvalidRequest);
    }
    let final_url = request.final_url();
    let method = match request.method {
        HttpMethod::Get => Method::Get,
        HttpMethod::Post => Method::Post,
    };
    let headers = to_worker_headers(&request.headers);
    let mut init = RequestInit::new();
    init.with_method(method)
        .with_redirect(RequestRedirect::Manual)
        .with_headers(headers);
    if let Some(body) = request.body {
        let bytes = body.into_vec();
        let array = Uint8Array::from(bytes.as_slice());
        init.with_body(Some(array.into()));
    }
    let worker_request = Request::new_with_init(final_url.as_str(), &init)
        .map_err(|_| HttpTransportError::InvalidRequest)?;

    let controller = AbortController::default();
    let signal = controller.signal();
    let mut guard = AbortOnDrop(Some(controller));
    let fetch_request = Fetch::Request(worker_request);
    let fetch = Box::pin(fetch_request.send_with_signal(&signal));
    let delay = Box::pin(Delay::from(request.timeout));
    let response = match future::select(fetch, delay).await {
        Either::Left((result, _)) => {
            guard.disarm();
            result.map_err(|_| HttpTransportError::Network)?
        }
        Either::Right(((), _)) => {
            drop(guard);
            return Err(HttpTransportError::Timeout);
        }
    };
    drop(guard);

    let status =
        StatusCode::from_u16(response.status_code()).map_err(|_| HttpTransportError::Network)?;
    let response_headers = from_worker_headers(response.headers());
    let content_length = response_headers
        .get("content-length")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok());
    let success = status.is_success();
    let limit = if success {
        request.max_response_body_bytes
    } else {
        request.error_body_prefix_bytes
    };
    let (body, truncated) = read_body(response, success, limit, content_length).await?;
    if success && truncated {
        return Err(HttpTransportError::ResponseTooLarge);
    }
    Ok(HttpResponse::new(status, response_headers, body, truncated))
}

async fn read_body(
    mut response: Response,
    success: bool,
    limit: usize,
    content_length: Option<u64>,
) -> Result<(Vec<u8>, bool), HttpTransportError> {
    let declared = content_length.and_then(|length| usize::try_from(length).ok());
    if success && declared.is_some_and(|length| length > limit) {
        return Err(HttpTransportError::ResponseTooLarge);
    }
    if limit == 0 {
        return Ok((Vec::new(), declared.is_some_and(|length| length > 0)));
    }
    let mut body = Vec::with_capacity(declared.map_or(0, |length| length.min(limit)));
    let mut truncated = declared.is_some_and(|length| length > limit);

    match response.body() {
        ResponseBody::Empty => return Ok((body, false)),
        ResponseBody::Body(bytes) => {
            let bytes = bytes.clone();
            if success && bytes.len() > limit {
                return Err(HttpTransportError::ResponseTooLarge);
            }
            if bytes.len() > limit {
                body.extend_from_slice(&bytes[..limit]);
                truncated = true;
            } else {
                body.extend_from_slice(&bytes);
            }
            return Ok((body, truncated));
        }
        ResponseBody::Stream(_) => {}
    }

    let mut stream = response.stream().map_err(|_| HttpTransportError::Network)?;
    while let Some(chunk) = stream.next().await {
        let chunk = match chunk {
            Ok(chunk) => chunk,
            Err(_) if success => return Err(HttpTransportError::Network),
            Err(_) => {
                truncated = true;
                break;
            }
        };
        let remaining = limit.saturating_sub(body.len());
        if chunk.len() > remaining {
            body.extend_from_slice(&chunk[..remaining]);
            truncated = true;
            break;
        }
        body.extend_from_slice(&chunk);
    }
    Ok((body, truncated))
}
