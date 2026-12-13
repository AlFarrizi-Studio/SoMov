//! PostgreSQL-backed refresh coordination through the real TIDAL auth manager.
//!
//! These tests require `SOMOV_TEST_DATABASE_URL`; a missing variable fails
//! explicitly. They use actual PostgreSQL token storage and leases plus a mock
//! upstream token endpoint, with a deterministic gate that holds the winning
//! refresh inside the HTTP request.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use secrecy::{ExposeSecret, SecretString};
use somov_auth::{
    QobuzAuthConfig, QobuzAuthManager, REFRESH_LEASE_TTL_SECONDS, TidalAuthConfig, TidalAuthManager,
};
use somov_core::{ManualClock, ProviderError, SharedClock};
use somov_http::{
    HttpFuture, HttpRequest, HttpResponse, HttpTransport, HttpTransportError, SharedHttpTransport,
};
use somov_storage::{
    DeleteCondition, EncryptedTokenStore, EncryptionKey, EncryptionKeyProvider, KeyId, NonceSource,
    RefreshCoordinator, SharedRefreshCoordinator, SharedTokenStore, StaticKeyProvider,
    StorageError,
};
use somov_storage_postgres::PostgresBackend;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn database_url() -> String {
    std::env::var("SOMOV_TEST_DATABASE_URL").unwrap_or_else(|_| {
        panic!(
            "SOMOV_TEST_DATABASE_URL is required for PostgreSQL integration tests; \
             provide a disposable PostgreSQL test database"
        )
    })
}

fn unique_client_id(label: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    format!("client-{label}-{}-{nanos}", std::process::id())
}

struct IncrementingNonce {
    next: AtomicU8,
}

impl IncrementingNonce {
    const fn new() -> Self {
        Self {
            next: AtomicU8::new(7),
        }
    }
}

impl NonceSource for IncrementingNonce {
    fn nonce(&self) -> Result<[u8; 24], StorageError> {
        Ok([self.next.fetch_add(1, Ordering::SeqCst); 24])
    }
}

struct GatedTransport {
    inner: SharedHttpTransport,
    gate: AtomicBool,
    started: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

impl GatedTransport {
    fn new(inner: SharedHttpTransport) -> Self {
        Self {
            inner,
            gate: AtomicBool::new(true),
            started: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        }
    }
}

impl HttpTransport for GatedTransport {
    fn execute(
        &self,
        request: HttpRequest,
    ) -> HttpFuture<'_, Result<HttpResponse, HttpTransportError>> {
        Box::pin(async move {
            if self.gate.swap(false, Ordering::SeqCst) {
                self.started.notify_one();
                self.release.notified().await;
            }
            self.inner.execute(request).await
        })
    }
}

fn config(server: &MockServer, client_id: &str) -> TidalAuthConfig {
    let mut config =
        TidalAuthConfig::new(client_id, SecretString::from("client-secret".to_owned()));
    config.auth_base_url = server.uri();
    config.api_base_url = server.uri();
    config.request_timeout = Duration::from_secs(5);
    config
}

async fn token_mock(server: &MockServer, token: &str) {
    Mock::given(method("POST"))
        .and(path("/oauth2/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": token,
            "expires_in": 3_600,
            "token_type": "Bearer",
            "scope": ""
        })))
        .mount(server)
        .await;
}

async fn qobuz_login_mock(server: &MockServer, token: &str) {
    Mock::given(method("GET"))
        .and(path("/user/login"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "user_auth_token": token,
            "user": {"id": "user-1"}
        })))
        .mount(server)
        .await;
}

async fn managers(
    client_id: &str,
    server: &MockServer,
    transport: SharedHttpTransport,
    backend: &PostgresBackend,
) -> (
    TidalAuthManager,
    TidalAuthManager,
    SharedTokenStore,
    SharedRefreshCoordinator,
) {
    let keys: Arc<dyn EncryptionKeyProvider> = Arc::new(StaticKeyProvider::new(
        EncryptionKey::new(KeyId::new("primary").expect("key id"), [9_u8; 32]),
    ));
    let store: SharedTokenStore = Arc::new(EncryptedTokenStore::new(
        backend.token_store(),
        keys,
        Arc::new(IncrementingNonce::new()),
        false,
    ));
    let coordinator: SharedRefreshCoordinator = Arc::new(backend.refresh_coordinator());
    let clock: SharedClock = Arc::new(ManualClock::new(1_000));
    let first = TidalAuthManager::new_with_coordinator(
        config(server, client_id),
        Arc::clone(&store),
        Arc::clone(&transport),
        Arc::clone(&clock),
        Arc::clone(&coordinator),
    )
    .await
    .expect("first manager");
    let second = TidalAuthManager::new_with_coordinator(
        config(server, client_id),
        Arc::clone(&store),
        transport,
        clock,
        Arc::clone(&coordinator),
    )
    .await
    .expect("second manager");
    (first, second, store, coordinator)
}

async fn qobuz_managers(
    app_id: &str,
    server: &MockServer,
    transport: SharedHttpTransport,
    backend: &PostgresBackend,
) -> (
    QobuzAuthManager,
    QobuzAuthManager,
    SharedTokenStore,
    SharedRefreshCoordinator,
) {
    fn config(app_id: &str, server: &MockServer) -> QobuzAuthConfig {
        let mut config = QobuzAuthConfig::new(
            app_id,
            SecretString::from("app-secret".to_owned()),
            Some("user-1".to_owned()),
            Some(SecretString::from("initial-token".to_owned())),
        );
        config.base_url = server.uri();
        config.request_timeout = Duration::from_secs(5);
        config
    }

    let keys: Arc<dyn EncryptionKeyProvider> = Arc::new(StaticKeyProvider::new(
        EncryptionKey::new(KeyId::new("primary").expect("key id"), [9_u8; 32]),
    ));
    let store: SharedTokenStore = Arc::new(EncryptedTokenStore::new(
        backend.token_store(),
        keys,
        Arc::new(IncrementingNonce::new()),
        false,
    ));
    let coordinator: SharedRefreshCoordinator = Arc::new(backend.refresh_coordinator());
    let clock: SharedClock = Arc::new(ManualClock::new(1_000));
    let first = QobuzAuthManager::new_with_coordinator(
        config(app_id, server),
        Arc::clone(&store),
        Arc::clone(&transport),
        Arc::clone(&clock),
        Arc::clone(&coordinator),
    )
    .await
    .expect("first qobuz manager");
    let second = QobuzAuthManager::new_with_coordinator(
        config(app_id, server),
        Arc::clone(&store),
        transport,
        clock,
        Arc::clone(&coordinator),
    )
    .await
    .expect("second qobuz manager");
    (first, second, store, coordinator)
}

#[tokio::test]
async fn postgres_lease_serializes_force_refresh_across_managers() {
    let server = MockServer::start().await;
    token_mock(&server, "postgres-token").await;
    let backend = PostgresBackend::connect(&database_url(), 3)
        .await
        .expect("postgres");
    let client_id = unique_client_id("refresh");
    let gate = Arc::new(GatedTransport::new(Arc::new(
        somov_http_reqwest::ReqwestTransport::new().expect("transport"),
    )));
    let (first, second, store, coordinator) =
        managers(&client_id, &server, gate.clone(), &backend).await;
    let token_key = first.token_key().clone();
    let first = Arc::new(first);

    let first_refresh = {
        let first = Arc::clone(&first);
        let started = tokio::spawn(async move { first.force_refresh().await });
        tokio::time::timeout(Duration::from_secs(10), gate.started.notified())
            .await
            .expect("winner did not start its token request");
        started
    };

    let losing = tokio::time::timeout(Duration::from_secs(10), second.force_refresh())
        .await
        .expect("losing refresh timed out")
        .expect_err("losing invocation must not acquire the lease");
    assert!(matches!(
        losing,
        ProviderError::Unavailable { ref detail, .. } if detail.contains("already in progress")
    ));

    gate.release.notify_one();
    tokio::time::timeout(Duration::from_secs(10), first_refresh)
        .await
        .expect("winner refresh timed out")
        .expect("winner task")
        .expect("winner refresh");
    assert_eq!(
        server.received_requests().await.expect("requests").len(),
        1,
        "only the lease owner may call the token endpoint"
    );

    second
        .force_refresh()
        .await
        .expect("losing invocation reloads the winner token");
    assert_eq!(
        server.received_requests().await.expect("requests").len(),
        1,
        "reload must not trigger a duplicate refresh"
    );
    let first_token = first
        .valid_token()
        .await
        .expect("first token")
        .expose_secret()
        .to_owned();
    let second_token = second
        .valid_token()
        .await
        .expect("second token")
        .expose_secret()
        .to_owned();
    assert_eq!(first_token, "postgres-token");
    assert_eq!(second_token, "postgres-token");

    let lease = backend
        .refresh_coordinator()
        .acquire(&token_key, REFRESH_LEASE_TTL_SECONDS)
        .await
        .expect("acquire probe")
        .expect("lease must be released after refresh");
    coordinator
        .release(&token_key, &lease.owner)
        .await
        .expect("release probe");
    store
        .delete(&token_key, DeleteCondition::Any)
        .await
        .expect("cleanup token");
}

#[tokio::test]
async fn postgres_lease_serializes_qobuz_force_refresh_across_managers() {
    let server = MockServer::start().await;
    qobuz_login_mock(&server, "qobuz-postgres-token").await;
    let backend = PostgresBackend::connect(&database_url(), 3)
        .await
        .expect("postgres");
    let app_id = unique_client_id("qobuz-refresh");
    let gate = Arc::new(GatedTransport::new(Arc::new(
        somov_http_reqwest::ReqwestTransport::new().expect("transport"),
    )));
    let (first, second, store, coordinator) =
        qobuz_managers(&app_id, &server, gate.clone(), &backend).await;
    let token_key = first.token_key().clone();
    let first = Arc::new(first);

    let first_refresh = {
        let first = Arc::clone(&first);
        let started = tokio::spawn(async move { first.force_refresh().await });
        tokio::time::timeout(Duration::from_secs(10), gate.started.notified())
            .await
            .expect("winner did not start its login request");
        started
    };

    let losing = tokio::time::timeout(Duration::from_secs(10), second.force_refresh())
        .await
        .expect("losing refresh timed out")
        .expect_err("losing invocation must not acquire the lease");
    assert!(matches!(
        losing,
        ProviderError::Unavailable { ref detail, .. } if detail.contains("already in progress")
    ));

    gate.release.notify_one();
    tokio::time::timeout(Duration::from_secs(10), first_refresh)
        .await
        .expect("winner refresh timed out")
        .expect("winner task")
        .expect("winner refresh");
    assert_eq!(
        server.received_requests().await.expect("requests").len(),
        1,
        "only the lease owner may call the Qobuz login endpoint"
    );

    second
        .force_refresh()
        .await
        .expect("losing invocation reloads the winner token");
    assert_eq!(
        server.received_requests().await.expect("requests").len(),
        1,
        "reload must not trigger a duplicate Qobuz login"
    );
    let first_token = first
        .valid_token()
        .await
        .expect("first token")
        .expose_secret()
        .to_owned();
    let second_token = second
        .valid_token()
        .await
        .expect("second token")
        .expose_secret()
        .to_owned();
    assert_eq!(first_token, "qobuz-postgres-token");
    assert_eq!(second_token, "qobuz-postgres-token");

    let lease = backend
        .refresh_coordinator()
        .acquire(&token_key, REFRESH_LEASE_TTL_SECONDS)
        .await
        .expect("acquire probe")
        .expect("lease must be released after refresh");
    coordinator
        .release(&token_key, &lease.owner)
        .await
        .expect("release probe");
    store
        .delete(&token_key, DeleteCondition::Any)
        .await
        .expect("cleanup token");
}

#[tokio::test]
async fn failed_postgres_refresh_releases_lease() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/oauth2/token"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    let backend = PostgresBackend::connect(&database_url(), 3)
        .await
        .expect("postgres");
    let client_id = unique_client_id("failure");
    let transport: SharedHttpTransport =
        Arc::new(somov_http_reqwest::ReqwestTransport::new().expect("transport"));
    let (first, _, store, _) = managers(&client_id, &server, transport, &backend).await;
    let token_key = first.token_key().clone();

    assert!(
        first.force_refresh().await.is_err(),
        "server failure must surface"
    );
    assert!(store.load(&token_key).await.expect("load").is_none());
    let lease = backend
        .refresh_coordinator()
        .acquire(&token_key, REFRESH_LEASE_TTL_SECONDS)
        .await
        .expect("acquire probe")
        .expect("failed refresh must release the lease");
    backend
        .refresh_coordinator()
        .release(&token_key, &lease.owner)
        .await
        .expect("release probe");
}
