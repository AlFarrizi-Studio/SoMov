//! Portable HTTP transport contract for SoMov.
//!
//! Provider and authentication code depends on this crate instead of Reqwest or
//! a hosting runtime. The contract contains only request/response models,
//! sanitized errors, and an object-safe transport trait.
//!
//! The native trait requires `Send + Sync` and returns a `Send` boxed future so
//! it can be shared across Tokio worker threads. On `wasm32-unknown-unknown`
//! the same contract drops the `Send` requirement to leave room for
//! single-threaded JavaScript-backed futures. No Cloudflare Fetch implementation
//! is provided in M3.2.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

pub use http::header;
pub use http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
pub use url::Url;

pub mod body;
pub mod error;
pub mod request;
pub mod response;

pub use body::{HttpBody, SensitiveBody};
pub use error::HttpTransportError;
pub use request::{
    DEFAULT_ERROR_BODY_PREFIX_BYTES, DEFAULT_MAX_RESPONSE_BODY_BYTES, DEFAULT_REQUEST_TIMEOUT,
    HttpMethod, HttpRequest, form_urlencoded_body,
};
pub use response::HttpResponse;

/// Boxed future returned by [`HttpTransport::execute`].
///
/// Native builds require `Send` because providers are used from a multi-threaded
/// Tokio runtime. WASM builds intentionally omit the bound for future
/// single-threaded adapters.
#[cfg(not(target_arch = "wasm32"))]
pub type HttpFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Boxed future returned by [`HttpTransport::execute`] on WASM targets.
#[cfg(target_arch = "wasm32")]
pub type HttpFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

/// Asynchronous HTTP transport.
///
/// Implementations isolate their runtime and client library. The trait is
/// object-safe, so callers can inject `Arc<dyn HttpTransport>`.
#[cfg(not(target_arch = "wasm32"))]
pub trait HttpTransport: Send + Sync {
    /// Executes one bounded request.
    fn execute(
        &self,
        request: HttpRequest,
    ) -> HttpFuture<'_, Result<HttpResponse, HttpTransportError>>;
}

/// Asynchronous HTTP transport for `wasm32-unknown-unknown`.
///
/// This variant omits `Send + Sync` and returns a non-`Send` future so a future
/// Cloudflare Fetch adapter can use single-threaded JavaScript promises.
#[cfg(target_arch = "wasm32")]
pub trait HttpTransport {
    /// Executes one bounded request.
    fn execute(
        &self,
        request: HttpRequest,
    ) -> HttpFuture<'_, Result<HttpResponse, HttpTransportError>>;
}

/// Shared transport handle used by authentication managers and provider adapters.
pub type SharedHttpTransport = Arc<dyn HttpTransport>;

#[cfg(test)]
mod tests {
    use super::*;

    struct FixedTransport;

    impl HttpTransport for FixedTransport {
        fn execute(
            &self,
            _request: HttpRequest,
        ) -> HttpFuture<'_, Result<HttpResponse, HttpTransportError>> {
            Box::pin(async {
                Ok(HttpResponse::new(
                    StatusCode::OK,
                    HeaderMap::new(),
                    b"{}".to_vec(),
                    false,
                ))
            })
        }
    }

    #[test]
    fn request_and_response_types_are_portable() {
        let url = Url::parse("https://example.test/path").expect("url");
        let request = HttpRequest::get(url);
        assert_eq!(request.method, HttpMethod::Get);
    }

    #[tokio::test]
    async fn transport_is_object_safe() {
        let transport: SharedHttpTransport = Arc::new(FixedTransport);
        let url = Url::parse("https://example.test/path").expect("url");
        let response = transport
            .execute(HttpRequest::get(url))
            .await
            .expect("response");
        assert_eq!(response.status, StatusCode::OK);
        assert_eq!(response.body, b"{}");
    }
}
