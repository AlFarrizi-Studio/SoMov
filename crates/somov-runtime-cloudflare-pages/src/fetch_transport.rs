//! Cloudflare Pages Fetch transport backed by the JavaScript host.

use js_sys::{Array, Object, Reflect, Uint8Array};
use somov_http::{
    HeaderMap, HeaderName, HeaderValue, HttpFuture, HttpMethod, HttpRequest, HttpResponse,
    HttpTransport, HttpTransportError, StatusCode,
};
use wasm_bindgen::{JsCast, JsValue};

use crate::host::PagesHost;

const MAX_REQUEST_BODY_BYTES: usize = 256 * 1024;
const MAX_RESPONSE_LIMIT: usize = 8 * 1024 * 1024;

/// Pages Fetch transport. Actual network access is performed by the JS host.
#[derive(Clone)]
pub struct PagesFetchTransport {
    host: PagesHost,
}

impl PagesFetchTransport {
    /// Creates a transport using the host bridge.
    #[must_use]
    pub const fn new(host: PagesHost) -> Self {
        Self { host }
    }
}

impl HttpTransport for PagesFetchTransport {
    fn execute(
        &self,
        request: HttpRequest,
    ) -> HttpFuture<'_, Result<HttpResponse, HttpTransportError>> {
        Box::pin(async move { self.execute_inner(request).await })
    }
}

impl PagesFetchTransport {
    async fn execute_inner(
        &self,
        request: HttpRequest,
    ) -> Result<HttpResponse, HttpTransportError> {
        validate_url(&request.url)?;
        if request.timeout.is_zero()
            || request.max_response_body_bytes > MAX_RESPONSE_LIMIT
            || request.error_body_prefix_bytes > MAX_RESPONSE_LIMIT
        {
            return Err(HttpTransportError::InvalidRequest);
        }
        let spec = build_spec(&request)?;
        let max_success_bytes = request.max_response_body_bytes;
        let max_error_bytes = request.error_body_prefix_bytes;
        let body = match request.body {
            Some(body) => {
                let bytes = body.into_vec();
                if bytes.len() > MAX_REQUEST_BODY_BYTES {
                    return Err(HttpTransportError::InvalidRequest);
                }
                Some(bytes)
            }
            None => None,
        };
        if let Some(body) = body {
            Reflect::set(
                &spec,
                &JsValue::from_str("body"),
                &Uint8Array::from(body.as_slice()),
            )
            .map_err(|_| HttpTransportError::InvalidRequest)?;
        }

        let value = self
            .host
            .fetch(spec)
            .await
            .map_err(|_| HttpTransportError::Network)?;
        parse_response(&value, max_success_bytes, max_error_bytes)
    }
}

fn validate_url(url: &somov_http::Url) -> Result<(), HttpTransportError> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(HttpTransportError::InvalidUrl);
    }
    if url.host_str().is_none() || !url.username().is_empty() || url.password().is_some() {
        return Err(HttpTransportError::InvalidUrl);
    }
    Ok(())
}

fn build_spec(request: &HttpRequest) -> Result<JsValue, HttpTransportError> {
    let spec = Object::new();
    let method = match request.method {
        HttpMethod::Get => "GET",
        HttpMethod::Post => "POST",
    };
    Reflect::set(
        &spec,
        &JsValue::from_str("method"),
        &JsValue::from_str(method),
    )
    .map_err(|_| HttpTransportError::InvalidRequest)?;
    Reflect::set(
        &spec,
        &JsValue::from_str("url"),
        &JsValue::from_str(request.final_url().as_str()),
    )
    .map_err(|_| HttpTransportError::InvalidRequest)?;
    let headers = Array::new();
    for (name, value) in &request.headers {
        let pair = Array::new();
        pair.push(&JsValue::from_str(name.as_str()));
        if let Ok(value) = value.to_str() {
            pair.push(&JsValue::from_str(value));
            headers.push(&pair);
        }
    }
    Reflect::set(&spec, &JsValue::from_str("headers"), &headers)
        .map_err(|_| HttpTransportError::InvalidRequest)?;
    let timeout_ms = u64::try_from(request.timeout.as_millis())
        .map_err(|_| HttpTransportError::InvalidRequest)?;
    if timeout_ms == 0 || timeout_ms > 60_000 {
        return Err(HttpTransportError::InvalidRequest);
    }
    Reflect::set(
        &spec,
        &JsValue::from_str("timeoutMs"),
        &JsValue::from_f64(f64::from(
            u32::try_from(timeout_ms).map_err(|_| HttpTransportError::InvalidRequest)?,
        )),
    )
    .map_err(|_| HttpTransportError::InvalidRequest)?;
    Reflect::set(
        &spec,
        &JsValue::from_str("maxSuccessBytes"),
        &JsValue::from_f64(js_limit(request.max_response_body_bytes)?),
    )
    .map_err(|_| HttpTransportError::InvalidRequest)?;
    Reflect::set(
        &spec,
        &JsValue::from_str("maxErrorBytes"),
        &JsValue::from_f64(js_limit(request.error_body_prefix_bytes)?),
    )
    .map_err(|_| HttpTransportError::InvalidRequest)?;
    Ok(spec.into())
}

fn js_limit(value: usize) -> Result<f64, HttpTransportError> {
    u32::try_from(value)
        .map(f64::from)
        .map_err(|_| HttpTransportError::InvalidRequest)
}

fn parse_response(
    value: &JsValue,
    max_success_bytes: usize,
    max_error_bytes: usize,
) -> Result<HttpResponse, HttpTransportError> {
    if let Ok(error) = Reflect::get(value, &JsValue::from_str("error"))
        && let Some(error) = error.as_string()
    {
        return Err(match error.as_str() {
            "timeout" => HttpTransportError::Timeout,
            "network" => HttpTransportError::Network,
            "response_too_large" => HttpTransportError::ResponseTooLarge,
            _ => HttpTransportError::InvalidRequest,
        });
    }
    let status = Reflect::get(value, &JsValue::from_str("status"))
        .ok()
        .and_then(|value| value.as_f64())
        .ok_or(HttpTransportError::Network)?;
    let status = status_code(status)?;
    let headers = parse_headers(
        Reflect::get(value, &JsValue::from_str("headers"))
            .map_err(|_| HttpTransportError::Network)?,
    )?;
    let mut body = Reflect::get(value, &JsValue::from_str("body"))
        .ok()
        .and_then(|value| value.dyn_into::<Uint8Array>().ok())
        .map_or_else(Vec::new, |value| value.to_vec());
    let truncated = Reflect::get(value, &JsValue::from_str("truncated"))
        .ok()
        .and_then(|value| value.as_bool())
        .unwrap_or(false);
    let limit = if status.is_success() {
        max_success_bytes
    } else {
        max_error_bytes
    };
    let mut truncated = truncated;
    if body.len() > limit {
        body.truncate(limit);
        truncated = true;
    }
    if status.is_success() && truncated {
        return Err(HttpTransportError::ResponseTooLarge);
    }
    Ok(HttpResponse::new(status, headers, body, truncated))
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn status_code(status: f64) -> Result<StatusCode, HttpTransportError> {
    if !(100.0..=599.0).contains(&status) || status.fract() != 0.0 {
        return Err(HttpTransportError::Network);
    }
    StatusCode::from_u16(status as u16).map_err(|_| HttpTransportError::Network)
}

fn parse_headers(value: JsValue) -> Result<HeaderMap, HttpTransportError> {
    let entries = value
        .dyn_into::<Array>()
        .map_err(|_| HttpTransportError::Network)?;
    let mut headers = HeaderMap::new();
    for entry in entries.iter() {
        let pair = entry
            .dyn_into::<Array>()
            .map_err(|_| HttpTransportError::Network)?;
        let name = pair.get(0).as_string().ok_or(HttpTransportError::Network)?;
        let value = pair.get(1).as_string().ok_or(HttpTransportError::Network)?;
        let name =
            HeaderName::from_bytes(name.as_bytes()).map_err(|_| HttpTransportError::Network)?;
        let value = HeaderValue::from_str(&value).map_err(|_| HttpTransportError::Network)?;
        headers.append(name, value);
    }
    Ok(headers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use somov_http::Url;

    #[test]
    fn url_validation_rejects_credentials_and_non_http_schemes() {
        let valid = Url::parse("https://example.test/path").expect("url");
        assert_eq!(validate_url(&valid), Ok(()));
        let credentials = Url::parse("https://user:pass@example.test/path").expect("url");
        assert_eq!(
            validate_url(&credentials),
            Err(HttpTransportError::InvalidUrl)
        );
        let file = Url::parse("file:///tmp/token").expect("url");
        assert_eq!(validate_url(&file), Err(HttpTransportError::InvalidUrl));
    }
}
