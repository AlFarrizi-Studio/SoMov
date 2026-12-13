//! Vercel state integration. These tests are mandatory and must be run with a
//! real PostgreSQL database plus the loopback mock provider used by CI.

use somov_application::{ApplicationError, SearchParams};
use somov_core::{AuthenticationState, ProviderId};

fn require_env(name: &str) {
    assert!(
        std::env::var(name).is_ok(),
        "{name} is required for Vercel state integration tests; \
         run the Vercel test environment documented in docs/deployment/VERCEL.md"
    );
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn postgres_backed_state_searches_tracks_and_reloads_cold() {
    for name in [
        "SOMOV_TEST_DATABASE_URL",
        "SOMOV_DATABASE_URL",
        "SOMOV_TOKEN_ENCRYPTION_KEY",
        "QOBUZ_APP_ID",
        "QOBUZ_APP_SECRET",
        "QOBUZ_USER_ID",
        "QOBUZ_BASE_URL",
        "TIDAL_CLIENT_ID",
        "TIDAL_CLIENT_SECRET",
        "TIDAL_AUTH_URL",
        "TIDAL_API_URL",
    ] {
        require_env(name);
    }
    let state = somov_runtime_vercel::state().await.expect("state");
    assert!(state.qobuz.is_some());
    assert!(state.tidal.is_some());
    let app = state.application();

    let ready = app.ready_view();
    assert!(ready.ready);
    assert!(ready.providers.qobuz);
    assert!(ready.providers.tidal);

    let views = app.provider_views().await.expect("provider views");
    assert_eq!(views.len(), 2);
    for id in [ProviderId::Qobuz, ProviderId::Tidal] {
        let view = views
            .iter()
            .find(|view| view.id == id)
            .expect("provider view");
        assert!(view.configured, "{id:?} must be configured");
        assert!(
            view.capabilities.is_some(),
            "{id:?} capabilities must be reported"
        );
    }

    let default = app
        .search(SearchParams {
            q: "test".to_owned(),
            artist: None,
            album: None,
            duration_ms: None,
            isrc: None,
            provider: None,
        })
        .await
        .expect("default provider search");
    assert_eq!(default.provider, ProviderId::Qobuz);

    let qobuz = app
        .search(SearchParams {
            q: "test".to_owned(),
            artist: None,
            album: None,
            duration_ms: None,
            isrc: None,
            provider: Some("qobuz".to_owned()),
        })
        .await
        .expect("qobuz search");
    assert_eq!(qobuz.provider, ProviderId::Qobuz);
    assert_eq!(qobuz.tracks.len(), 1);
    let track = app.track("qobuz", "42").await.expect("qobuz track");
    assert_eq!(track["title"], "Worker Track");

    let tidal = app
        .search(SearchParams {
            q: "Midnight".to_owned(),
            artist: None,
            album: None,
            duration_ms: None,
            isrc: None,
            provider: Some("tidal".to_owned()),
        })
        .await
        .expect("tidal search");
    assert_eq!(tidal.provider, ProviderId::Tidal);
    assert_eq!(tidal.tracks.len(), 1);
    let track = app.track("tidal", "123").await.expect("tidal track");
    assert_eq!(track["title"], "Midnight Signal");

    let views = app
        .provider_views()
        .await
        .expect("provider views after catalogue calls");
    for id in [ProviderId::Qobuz, ProviderId::Tidal] {
        let view = views
            .iter()
            .find(|view| view.id == id)
            .expect("provider view");
        assert!(
            matches!(
                view.authentication,
                AuthenticationState::Authenticated { .. }
                    | AuthenticationState::ExpiringSoon { .. }
            ),
            "{id:?} must be authenticated after a catalogue call"
        );
    }

    let invalid = app
        .track("deezer", "1")
        .await
        .expect_err("unknown provider must be rejected");
    assert!(matches!(
        invalid,
        ApplicationError::BadRequest { code, .. } if code == "invalid_provider"
    ));

    // Simulate a cold start with a fresh state/pool; Tidal token should load from Postgres.
    let cold = somov_runtime_vercel::state().await.expect("cold state");
    let tidal_again = cold
        .application()
        .search(SearchParams {
            q: "Midnight".to_owned(),
            artist: None,
            album: None,
            duration_ms: None,
            isrc: None,
            provider: Some("tidal".to_owned()),
        })
        .await
        .expect("cold tidal search");
    assert_eq!(tidal_again.tracks.len(), 1);
}
