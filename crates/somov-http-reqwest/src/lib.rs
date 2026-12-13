//! Native Reqwest implementation of [`somov_http::HttpTransport`].
//!
//! The client uses rustls TLS verification, never follows redirects
//! automatically, applies an explicit per-request timeout, reuses pooled
//! connections, and reads response bodies with hard size bounds. Dropping an
//! `execute` future cancels the underlying Reqwest request.
//!
//! This adapter is intended for native servers, Vercel Rust Functions, Linux,
//! Windows, Docker, and conventional Rust hosting. It must not be linked into
//! Cloudflare Workers.

use reqwest::Client;

use somov_http::{
    HttpFuture, HttpMethod, HttpRequest, HttpResponse, HttpTransport, HttpTransportError, Url,
};

/// Reqwest-backed native transport.
pub struct ReqwestTransport {
    client: Client,
}

impl ReqwestTransport {
    /// Builds a client with TLS verification, connection pooling, and no
    /// automatic redirect following.
    pub fn new() -> Result<Self, HttpTransportError> {
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| HttpTransportError::Configuration)?;
        Ok(Self { client })
    }

    async fn execute_inner(
        &self,
        request: HttpRequest,
    ) -> Result<HttpResponse, HttpTransportError> {
        validate_url(&request.url)?;
        if request.timeout.is_zero() {
            return Err(HttpTransportError::InvalidRequest);
        }

        let final_url = request.final_url();
        let HttpRequest {
            method,
            headers,
            query,
            body,
            timeout,
            max_response_body_bytes,
            error_body_prefix_bytes,
            ..
        } = request;
        // Drop request-owned sensitive query values before awaiting the network.
        drop(query);

        let method = match method {
            HttpMethod::Get => reqwest::Method::GET,
            HttpMethod::Post => reqwest::Method::POST,
        };
        let mut builder = self
            .client
            .request(method, final_url)
            .timeout(timeout)
            .headers(headers);
        if let Some(body) = body {
            // Transfers ownership; the request buffer is not copied. Reqwest
            // and its networking stack own the allocation after this point.
            builder = builder.body(body.into_vec());
        }

        let response = builder
            .send()
            .await
            .map_err(|error| map_reqwest_error(&error))?;
        let status = response.status();
        let content_length = response.content_length();
        let headers = response.headers().clone();
        let success = status.is_success();
        let limit = if success {
            max_response_body_bytes
        } else {
            error_body_prefix_bytes
        };
        let (body, truncated) = read_body(response, success, limit, content_length).await?;
        Ok(HttpResponse::new(status, headers, body, truncated))
    }
}

impl HttpTransport for ReqwestTransport {
    fn execute(
        &self,
        request: HttpRequest,
    ) -> HttpFuture<'_, Result<HttpResponse, HttpTransportError>> {
        Box::pin(self.execute_inner(request))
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

fn map_reqwest_error(error: &reqwest::Error) -> HttpTransportError {
    if error.is_timeout() {
        HttpTransportError::Timeout
    } else if error.is_builder() {
        HttpTransportError::InvalidRequest
    } else {
        HttpTransportError::Network
    }
}

async fn read_body(
    mut response: reqwest::Response,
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

    // Preallocate up to the auth-body cap so token responses (64 KiB limit) do
    // not reallocate while being read. Larger provider bodies may grow normally.
    let capacity = declared.map_or(limit.min(64 * 1024), |length| length.min(limit));
    let mut body = Vec::with_capacity(capacity);
    let mut truncated = declared.is_some_and(|length| length > limit);

    while body.len() < limit {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                let remaining = limit - body.len();
                if chunk.len() > remaining {
                    body.extend_from_slice(&chunk[..remaining]);
                    truncated = true;
                    break;
                }
                body.extend_from_slice(&chunk);
            }
            Ok(None) => break,
            Err(_) if success => return Err(HttpTransportError::Network),
            Err(_) => {
                truncated = true;
                break;
            }
        }
    }

    if !truncated && body.len() == limit && declared != Some(limit) {
        // The body may have ended exactly at the limit or may continue. Read
        // one more chunk to distinguish; any extra bytes are discarded after
        // explicitly marking the response truncated.
        match response.chunk().await {
            Ok(Some(chunk)) => truncated = !chunk.is_empty(),
            Ok(None) => {}
            Err(_) if success => return Err(HttpTransportError::Network),
            Err(_) => truncated = true,
        }
    }

    Ok((body, truncated))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use somov_http::SensitiveBody;
    use somov_http::StatusCode;
    use somov_http::header;
    use wiremock::matchers::{body_string, header as header_matcher, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    fn transport() -> ReqwestTransport {
        ReqwestTransport::new().expect("transport")
    }

    fn url(server: &MockServer, path: &str) -> Url {
        Url::parse(&format!("{}{}", server.uri(), path)).expect("url")
    }

    #[tokio::test]
    async fn get_request_uses_url_query_and_headers() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/items"))
            .and(query_param("q", "Example Artist"))
            .and(header_matcher("accept", "application/json"))
            .and(header_matcher("authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"ok":true}"#))
            .mount(&server)
            .await;

        let request = HttpRequest::get(url(&server, "/items"))
            .with_query("q", "Example Artist")
            .try_header(header::ACCEPT, "application/json")
            .expect("header")
            .try_sensitive_bearer_auth("test-token")
            .expect("bearer");
        let response = transport().execute(request).await.expect("response");

        assert_eq!(response.status, StatusCode::OK);
        assert_eq!(response.body, br#"{"ok":true}"#);
        assert!(!response.truncated);
    }

    #[tokio::test]
    async fn post_request_sends_body_and_method() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth2/token"))
            .and(body_string("grant_type=client_credentials&client_id=id"))
            .respond_with(ResponseTemplate::new(200).set_body_string("{}"))
            .mount(&server)
            .await;

        let request = HttpRequest::post(url(&server, "/oauth2/token"))
            .try_header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .expect("header")
            .with_body(b"grant_type=client_credentials&client_id=id".to_vec());
        let response = transport().execute(request).await.expect("response");
        assert_eq!(response.status, StatusCode::OK);
    }

    #[tokio::test]
    async fn sensitive_body_is_sent_unchanged() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .and(body_string(
                "client_id=id&client_secret=s3cr3t%26value&grant_type=client_credentials",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_string("{}"))
            .mount(&server)
            .await;

        let body = SensitiveBody::from_form_urlencoded(&[
            ("client_id", "id"),
            ("client_secret", "s3cr3t&value"),
            ("grant_type", "client_credentials"),
        ]);
        let request = HttpRequest::post(url(&server, "/token"))
            .try_header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .expect("header")
            .with_sensitive_body(body);
        let response = transport().execute(request).await.expect("response");
        assert_eq!(response.status, StatusCode::OK);
    }

    #[tokio::test]
    async fn status_codes_are_preserved() {
        let server = MockServer::start().await;
        for status in [400_u16, 401, 403, 404, 429, 500] {
            Mock::given(method("GET"))
                .and(path(format!("/status/{status}")))
                .respond_with(ResponseTemplate::new(status))
                .mount(&server)
                .await;
            let response = transport()
                .execute(HttpRequest::get(url(&server, &format!("/status/{status}"))))
                .await
                .expect("response");
            assert_eq!(response.status.as_u16(), status);
            assert_eq!(
                response.status,
                StatusCode::from_u16(status).expect("status")
            );
        }
    }

    #[tokio::test]
    async fn redirects_are_not_followed() {
        let target = MockServer::start().await;
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/redirect"))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("Location", format!("{}/steal", target.uri())),
            )
            .mount(&server)
            .await;

        let response = transport()
            .execute(HttpRequest::get(url(&server, "/redirect")))
            .await
            .expect("response");
        assert_eq!(response.status, StatusCode::FOUND);
        assert!(
            target
                .received_requests()
                .await
                .expect("requests")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn timeout_is_classified() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/slow"))
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_millis(500)))
            .mount(&server)
            .await;

        let request =
            HttpRequest::get(url(&server, "/slow")).with_timeout(Duration::from_millis(50));
        let error = transport().execute(request).await.expect_err("timeout");
        assert_eq!(error, HttpTransportError::Timeout);
    }

    #[tokio::test]
    async fn connection_failure_is_classified() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let address = listener.local_addr().expect("address");
        tokio::spawn(async move {
            if let Ok((socket, _)) = listener.accept().await {
                drop(socket);
            }
        });

        let address_url = Url::parse(&format!("http://{address}/")).expect("url");
        let request = HttpRequest::get(address_url)
            .with_timeout(Duration::from_secs(2))
            .try_sensitive_bearer_auth("super-secret-token")
            .expect("bearer")
            .with_sensitive_body(SensitiveBody::new(
                b"client_secret=super-secret-token".to_vec(),
            ));
        let error = transport().execute(request).await.expect_err("network");
        assert_eq!(error, HttpTransportError::Network);
        let rendered = format!("{error:?} {error}");
        assert!(!rendered.contains("super-secret-token"));
        assert!(!rendered.contains("client_secret"));
    }

    #[tokio::test]
    async fn retry_after_header_is_preserved() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/limited"))
            .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "7"))
            .mount(&server)
            .await;

        let response = transport()
            .execute(HttpRequest::get(url(&server, "/limited")))
            .await
            .expect("response");
        assert_eq!(response.status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            response
                .headers
                .get(header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok()),
            Some("7")
        );
        assert_eq!(response.retry_after_seconds(), 7);
    }

    #[tokio::test]
    async fn non_json_and_empty_bodies_are_preserved() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/not-json"))
            .respond_with(ResponseTemplate::new(200).set_body_string("not json"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/empty"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;

        let not_json = transport()
            .execute(HttpRequest::get(url(&server, "/not-json")))
            .await
            .expect("response");
        assert_eq!(not_json.body.as_slice(), b"not json");

        let empty = transport()
            .execute(HttpRequest::get(url(&server, "/empty")))
            .await
            .expect("response");
        assert_eq!(empty.body.len(), 0);
    }

    #[tokio::test]
    async fn oversized_success_response_is_rejected() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/large"))
            .respond_with(ResponseTemplate::new(200).set_body_string("x".repeat(64)))
            .mount(&server)
            .await;

        let request = HttpRequest::get(url(&server, "/large")).with_max_response_body_bytes(16);
        let error = transport().execute(request).await.expect_err("too large");
        assert_eq!(error, HttpTransportError::ResponseTooLarge);
    }

    #[tokio::test]
    async fn oversized_error_body_keeps_bounded_prefix() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/large-error"))
            .respond_with(ResponseTemplate::new(500).set_body_string("x".repeat(64)))
            .mount(&server)
            .await;

        let request = HttpRequest::get(url(&server, "/large-error"))
            .with_max_response_body_bytes(32)
            .with_error_body_prefix_bytes(8);
        let response = transport().execute(request).await.expect("response");
        assert_eq!(response.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(response.body.as_slice(), b"xxxxxxxx");
        assert!(response.truncated);
    }

    #[tokio::test]
    async fn dropping_the_future_cancels_without_corrupting_the_client() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/slow"))
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_millis(500)))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/fast"))
            .respond_with(ResponseTemplate::new(200).set_body_string("fast"))
            .mount(&server)
            .await;

        let client = transport();
        let slow = HttpRequest::get(url(&server, "/slow"))
            .with_timeout(Duration::from_secs(5))
            .try_sensitive_bearer_auth("super-secret-token")
            .expect("bearer")
            .with_sensitive_body(SensitiveBody::new(
                b"client_secret=super-secret-token".to_vec(),
            ));
        let cancelled = tokio::time::timeout(Duration::from_millis(50), client.execute(slow)).await;
        assert!(cancelled.is_err());

        let fast = client
            .execute(HttpRequest::get(url(&server, "/fast")))
            .await
            .expect("response after cancellation");
        assert_eq!(fast.body.as_slice(), b"fast");
    }

    #[tokio::test]
    async fn invalid_url_is_rejected() {
        let url = Url::parse("ftp://example.test/resource").expect("url");
        let error = transport()
            .execute(HttpRequest::get(url))
            .await
            .expect_err("invalid url");
        assert_eq!(error, HttpTransportError::InvalidUrl);
    }
}
