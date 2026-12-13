//! BitChord host authentication contract tests.
//!
//! All cryptographic material is synthetic, deterministic, and ephemeral. No
//! live BitChord token, proof, or JWKS is used.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ed25519_dalek::Signer as _;
use ed25519_dalek::SigningKey as Ed25519SigningKey;
use p256::ecdsa::SigningKey as P256SigningKey;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use somov_core::{Clock, ManualClock, SharedClock};
use somov_http::{
    HeaderMap, HeaderName, HeaderValue, HttpFuture, HttpRequest, HttpResponse, HttpTransport,
    HttpTransportError, SharedHttpTransport, StatusCode, Url,
};
use somov_protocols::bitchord_auth::{
    BITCHORD_AUDIENCE, BitChordAuthConfig, BitChordAuthContext, BitChordAuthError,
    BitChordAuthVerifier, JWKS_CACHE_TTL_SECONDS, JWKS_MAX_BODY_BYTES, JWKS_REQUEST_TIMEOUT,
    JwksFetchError, JwksFetcher, MAX_JWKS_KEYS, PROOF_HEADER, PROOF_MAX_AGE_MILLIS,
    PROOF_MAX_FUTURE_MILLIS, TOKEN_HEADER,
};

const ISSUER: &str = "https://auth.example.test";
const HOST: &str = "somov.example.test";
const KID: &str = "test-key";
const NOW: i64 = 1_800_000_000;
const NOW_MS: i64 = NOW * 1_000;

fn jwt_key() -> Ed25519SigningKey {
    Ed25519SigningKey::from_bytes(&[7_u8; 32])
}

fn device_key() -> P256SigningKey {
    P256SigningKey::from_slice(&[9_u8; 32]).expect("p256 test key")
}

fn device_coordinates() -> (String, String) {
    let key = device_key();
    let verifying = key.verifying_key();
    let point = verifying.to_encoded_point(false);
    (
        URL_SAFE_NO_PAD.encode(point.x().expect("x").as_slice()),
        URL_SAFE_NO_PAD.encode(point.y().expect("y").as_slice()),
    )
}

fn claims() -> Value {
    let (x, y) = device_coordinates();
    json!({
        "iss": ISSUER,
        "aud": [BITCHORD_AUDIENCE, "other-audience"],
        "exp": NOW + 3_600,
        "iat": NOW - 10,
        "sub": "bit-chord-user",
        "cnf": {
            "jwk": {
                "kty": "EC",
                "crv": "P-256",
                "x": x,
                "y": y
            }
        }
    })
}

fn header(kid: &str) -> Value {
    json!({"alg": "EdDSA", "kid": kid, "typ": "JWT"})
}

fn sign_token(header: &Value, claims: &Value, key: &Ed25519SigningKey) -> String {
    let header = URL_SAFE_NO_PAD.encode(serde_json::to_vec(header).expect("header json"));
    let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(claims).expect("claims json"));
    let signing_input = format!("{header}.{payload}");
    let signature = key.sign(signing_input.as_bytes());
    format!(
        "{signing_input}.{}",
        URL_SAFE_NO_PAD.encode(signature.to_bytes())
    )
}

fn token() -> String {
    sign_token(&header(KID), &claims(), &jwt_key())
}

fn token_with_kid(kid: &str, claims: &Value) -> String {
    sign_token(&header(kid), claims, &jwt_key())
}

fn proof_for(token: &str, host: &str, timestamp_ms: i64, key: &P256SigningKey) -> String {
    let token_hash = URL_SAFE_NO_PAD.encode(Sha256::digest(token.as_bytes()));
    let message = format!("bitchord-addon-proof/v1\n{host}\n{timestamp_ms}\n{token_hash}");
    let signature: p256::ecdsa::Signature = key.sign(message.as_bytes());
    format!(
        "v1.{timestamp_ms}.{}",
        URL_SAFE_NO_PAD.encode(signature.to_bytes())
    )
}

fn jwks_document(kid: &str, key: &Ed25519SigningKey) -> Vec<u8> {
    let x = URL_SAFE_NO_PAD.encode(key.verifying_key().to_bytes());
    json!({
        "keys": [{
            "kty": "OKP",
            "crv": "Ed25519",
            "kid": kid,
            "x": x
        }]
    })
    .to_string()
    .into_bytes()
}

fn valid_jwks() -> Vec<u8> {
    jwks_document(KID, &jwt_key())
}

fn config() -> BitChordAuthConfig {
    BitChordAuthConfig::new(ISSUER, HOST).expect("config")
}

struct TestFetcher {
    responses: Mutex<Vec<Result<Vec<u8>, JwksFetchError>>>,
    calls: AtomicUsize,
    urls: Mutex<Vec<String>>,
}

impl TestFetcher {
    fn new(responses: Vec<Result<Vec<u8>, JwksFetchError>>) -> Arc<Self> {
        Arc::new(Self {
            responses: Mutex::new(responses),
            calls: AtomicUsize::new(0),
            urls: Mutex::new(Vec::new()),
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn urls(&self) -> Vec<String> {
        self.urls.lock().expect("urls").clone()
    }
}

#[async_trait]
impl JwksFetcher for TestFetcher {
    async fn fetch(&self, jwks_url: &Url) -> Result<Vec<u8>, JwksFetchError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.urls.lock().expect("urls").push(jwks_url.to_string());
        let mut responses = self.responses.lock().expect("responses");
        if responses.len() > 1 {
            responses.remove(0)
        } else if let Some(response) = responses.first() {
            response.clone()
        } else {
            Err(JwksFetchError::Unavailable)
        }
    }
}

fn build(
    responses: Vec<Result<Vec<u8>, JwksFetchError>>,
) -> (BitChordAuthVerifier, Arc<TestFetcher>, Arc<ManualClock>) {
    let fetcher = TestFetcher::new(responses);
    let clock = Arc::new(ManualClock::new(NOW));
    let shared_clock: SharedClock = clock.clone();
    let verifier = BitChordAuthVerifier::with_fetcher(config(), fetcher.clone(), shared_clock)
        .expect("verifier");
    (verifier, fetcher, clock)
}

async fn verify_with(
    verifier: &BitChordAuthVerifier,
    claims: &Value,
    timestamp_ms: i64,
) -> Result<BitChordAuthContext, BitChordAuthError> {
    let token = sign_token(&header(KID), claims, &jwt_key());
    let proof = proof_for(&token, HOST, timestamp_ms, &device_key());
    verifier.verify(Some(&token), Some(&proof)).await
}

fn now_ms(clock: &ManualClock) -> i64 {
    clock.now().expect("clock").get() * 1_000
}

#[tokio::test]
async fn valid_token_and_proof_are_accepted() {
    let (verifier, fetcher, _clock) = build(vec![Ok(valid_jwks())]);
    let token = token();
    let proof = proof_for(&token, HOST, NOW_MS, &device_key());

    let context = verifier
        .verify(Some(&token), Some(&proof))
        .await
        .expect("valid request");

    assert_eq!(context.issued_at.get(), NOW - 10);
    assert_eq!(context.expires_at.get(), NOW + 3_600);
    assert_eq!(context.subject.as_deref(), Some("bit-chord-user"));
    assert_eq!(fetcher.calls(), 1);
    assert_eq!(
        fetcher.urls(),
        vec![format!("{ISSUER}/.well-known/jwks.json")]
    );
}

#[tokio::test]
async fn verify_headers_extracts_both_headers() {
    let (verifier, _fetcher, _clock) = build(vec![Ok(valid_jwks())]);
    let token = token();
    let proof = proof_for(&token, HOST, NOW_MS, &device_key());
    let mut headers = HeaderMap::new();
    headers.insert(
        HeaderName::from_static("x-bitchord-token"),
        HeaderValue::from_str(&token).expect("token header"),
    );
    headers.insert(
        HeaderName::from_static("x-bitchord-proof"),
        HeaderValue::from_str(&proof).expect("proof header"),
    );

    verifier
        .verify_headers(&headers)
        .await
        .expect("valid headers");
}

#[tokio::test]
async fn wrong_signature_is_rejected() {
    let (verifier, _fetcher, _clock) = build(vec![Ok(valid_jwks())]);
    let wrong_jwt_key = Ed25519SigningKey::from_bytes(&[8_u8; 32]);
    let bad_token = sign_token(&header(KID), &claims(), &wrong_jwt_key);
    let proof = proof_for(&bad_token, HOST, NOW_MS, &device_key());
    assert_eq!(
        verifier.verify(Some(&bad_token), Some(&proof)).await,
        Err(BitChordAuthError::InvalidToken)
    );

    let token = token();
    let wrong_device_key = P256SigningKey::from_slice(&[10_u8; 32]).expect("p256 key");
    let proof = proof_for(&token, HOST, NOW_MS, &wrong_device_key);
    assert_eq!(
        verifier.verify(Some(&token), Some(&proof)).await,
        Err(BitChordAuthError::InvalidProof)
    );
}

#[tokio::test]
async fn issuer_and_audience_are_enforced() {
    let (verifier, _fetcher, _clock) = build(vec![Ok(valid_jwks())]);

    let mut wrong_issuer = claims();
    wrong_issuer["iss"] = json!("https://evil.example.test");
    assert_eq!(
        verify_with(&verifier, &wrong_issuer, NOW_MS).await,
        Err(BitChordAuthError::InvalidToken)
    );

    let mut wrong_audience = claims();
    wrong_audience["aud"] = json!("other-audience");
    assert_eq!(
        verify_with(&verifier, &wrong_audience, NOW_MS).await,
        Err(BitChordAuthError::InvalidToken)
    );

    let mut audience_list_without_match = claims();
    audience_list_without_match["aud"] = json!(["other-audience", "third"]);
    assert_eq!(
        verify_with(&verifier, &audience_list_without_match, NOW_MS).await,
        Err(BitChordAuthError::InvalidToken)
    );

    let mut string_audience = claims();
    string_audience["aud"] = json!(BITCHORD_AUDIENCE);
    verify_with(&verifier, &string_audience, NOW_MS)
        .await
        .expect("single string audience");
}

#[tokio::test]
async fn algorithm_claim_and_compact_shape_are_enforced() {
    let (verifier, _fetcher, _clock) = build(vec![Ok(valid_jwks())]);
    let proof = proof_for(&token(), HOST, NOW_MS, &device_key());

    let none_header = json!({"alg": "none", "kid": KID});
    let none_token = sign_token(&none_header, &claims(), &jwt_key());
    let none_proof = proof_for(&none_token, HOST, NOW_MS, &device_key());
    assert_eq!(
        verifier.verify(Some(&none_token), Some(&none_proof)).await,
        Err(BitChordAuthError::InvalidToken)
    );

    let token = token();
    let two_parts: String = token.rsplit_once('.').expect("three parts").0.to_owned();
    let two_part_proof = proof_for(&two_parts, HOST, NOW_MS, &device_key());
    assert_eq!(
        verifier
            .verify(Some(&two_parts), Some(&two_part_proof))
            .await,
        Err(BitChordAuthError::InvalidToken)
    );

    let four_parts = format!("{token}.extra");
    let four_part_proof = proof_for(&four_parts, HOST, NOW_MS, &device_key());
    assert_eq!(
        verifier
            .verify(Some(&four_parts), Some(&four_part_proof))
            .await,
        Err(BitChordAuthError::InvalidToken)
    );

    assert_eq!(
        verifier.verify(Some(&token), Some(&proof)).await,
        Ok(BitChordAuthContext {
            issued_at: somov_core::UnixTimestamp::new(NOW - 10).expect("timestamp"),
            expires_at: somov_core::UnixTimestamp::new(NOW + 3_600).expect("timestamp"),
            subject: Some("bit-chord-user".to_owned()),
        })
    );
}

#[tokio::test]
async fn expiry_uses_sixty_second_skew_and_iat_cannot_be_future() {
    let (verifier, _fetcher, _clock) = build(vec![Ok(valid_jwks())]);

    let mut expired_at_skew_boundary = claims();
    expired_at_skew_boundary["exp"] = json!(NOW - 60);
    expired_at_skew_boundary["iat"] = json!(NOW - 100);
    verify_with(&verifier, &expired_at_skew_boundary, NOW_MS)
        .await
        .expect("expired exactly 60 seconds ago is accepted by skew");

    let mut expired_beyond_skew = claims();
    expired_beyond_skew["exp"] = json!(NOW - 61);
    expired_beyond_skew["iat"] = json!(NOW - 100);
    assert_eq!(
        verify_with(&verifier, &expired_beyond_skew, NOW_MS).await,
        Err(BitChordAuthError::Expired)
    );

    let mut future_iat = claims();
    future_iat["iat"] = json!(NOW + 1);
    assert_eq!(
        verify_with(&verifier, &future_iat, NOW_MS).await,
        Err(BitChordAuthError::InvalidToken)
    );

    let mut current_iat = claims();
    current_iat["iat"] = json!(NOW);
    verify_with(&verifier, &current_iat, NOW_MS)
        .await
        .expect("iat equal to now is accepted");
}

#[tokio::test]
async fn unknown_kid_refresh_is_throttled_to_five_minutes() {
    let (verifier, fetcher, clock) = build(vec![Ok(valid_jwks())]);

    let token_a = token();
    let proof_a = proof_for(&token_a, HOST, NOW_MS, &device_key());
    verifier
        .verify(Some(&token_a), Some(&proof_a))
        .await
        .expect("known kid");
    assert_eq!(fetcher.calls(), 1);

    let unknown = token_with_kid("unknown-key", &claims());
    let unknown_proof = proof_for(&unknown, HOST, NOW_MS, &device_key());
    assert_eq!(
        verifier.verify(Some(&unknown), Some(&unknown_proof)).await,
        Err(BitChordAuthError::InvalidToken)
    );
    assert_eq!(fetcher.calls(), 2, "unknown kid triggers one refresh");

    assert_eq!(
        verifier.verify(Some(&unknown), Some(&unknown_proof)).await,
        Err(BitChordAuthError::InvalidToken)
    );
    assert_eq!(fetcher.calls(), 2, "refresh is throttled");

    clock.advance(299).expect("advance");
    assert_eq!(
        verifier.verify(Some(&unknown), Some(&unknown_proof)).await,
        Err(BitChordAuthError::InvalidToken)
    );
    assert_eq!(fetcher.calls(), 2, "still throttled before five minutes");

    clock.advance(1).expect("advance");
    assert_eq!(
        verifier.verify(Some(&unknown), Some(&unknown_proof)).await,
        Err(BitChordAuthError::InvalidToken)
    );
    assert_eq!(fetcher.calls(), 3, "refresh resumes at five minutes");
}

#[tokio::test]
async fn unknown_kid_refresh_can_resolve_a_rotated_key() {
    let rotated_jwt_key = Ed25519SigningKey::from_bytes(&[11_u8; 32]);
    let (verifier, fetcher, _clock) = build(vec![
        Ok(valid_jwks()),
        Ok(jwks_document("rotated-key", &rotated_jwt_key)),
    ]);

    let first = token();
    let first_proof = proof_for(&first, HOST, NOW_MS, &device_key());
    verifier
        .verify(Some(&first), Some(&first_proof))
        .await
        .expect("initial key");
    assert_eq!(fetcher.calls(), 1);

    let rotated = sign_token(&header("rotated-key"), &claims(), &rotated_jwt_key);
    let rotated_proof = proof_for(&rotated, HOST, NOW_MS, &device_key());
    verifier
        .verify(Some(&rotated), Some(&rotated_proof))
        .await
        .expect("refreshed key");
    assert_eq!(fetcher.calls(), 2);
}

#[tokio::test]
async fn proof_is_bound_to_the_token_hash() {
    let (verifier, _fetcher, _clock) = build(vec![Ok(valid_jwks())]);
    let token_a = token();
    let mut other_claims = claims();
    other_claims["sub"] = json!("another-subject");
    let token_b = sign_token(&header(KID), &other_claims, &jwt_key());
    let proof_for_b = proof_for(&token_b, HOST, NOW_MS, &device_key());

    assert_eq!(
        verifier.verify(Some(&token_a), Some(&proof_for_b)).await,
        Err(BitChordAuthError::InvalidProof)
    );
}

#[tokio::test]
async fn jwks_cache_is_fresh_for_one_hour() {
    let (verifier, fetcher, clock) = build(vec![Ok(valid_jwks())]);

    let token = token();
    let proof = proof_for(&token, HOST, now_ms(&clock), &device_key());
    verifier
        .verify(Some(&token), Some(&proof))
        .await
        .expect("initial fetch");
    assert_eq!(fetcher.calls(), 1);

    clock.advance(JWKS_CACHE_TTL_SECONDS - 1).expect("advance");
    let proof = proof_for(&token, HOST, now_ms(&clock), &device_key());
    verifier
        .verify(Some(&token), Some(&proof))
        .await
        .expect("cache hit");
    assert_eq!(fetcher.calls(), 1);

    clock.advance(1).expect("advance");
    let proof = proof_for(&token, HOST, now_ms(&clock), &device_key());
    verifier
        .verify(Some(&token), Some(&proof))
        .await
        .expect("cache refresh");
    assert_eq!(fetcher.calls(), 2);
}

#[tokio::test]
async fn unavailable_jwks_fails_closed_and_is_throttled() {
    let (verifier, fetcher, _clock) = build(vec![Err(JwksFetchError::Unavailable)]);
    let token = token();
    let proof = proof_for(&token, HOST, NOW_MS, &device_key());

    let error = verifier
        .verify(Some(&token), Some(&proof))
        .await
        .expect_err("jwks unavailable");
    assert_eq!(error, BitChordAuthError::Unavailable);
    assert_eq!(error.status_code(), 503);
    assert_eq!(error.code(), "unavailable");
    assert_eq!(fetcher.calls(), 1);

    assert_eq!(
        verifier.verify(Some(&token), Some(&proof)).await,
        Err(BitChordAuthError::Unavailable)
    );
    assert_eq!(fetcher.calls(), 1, "failure refresh is throttled");
}

#[tokio::test]
async fn malformed_jwks_and_missing_keys_fail_closed() {
    let malformed = [
        b"not-json".to_vec(),
        json!({"keys": []}).to_string().into_bytes(),
        json!({"keys": [{"kty": "OKP", "crv": "Ed25519", "kid": KID, "x": "%%%"}]})
            .to_string()
            .into_bytes(),
        json!({"keys": [{"kty": "OKP", "crv": "Ed25519", "x": "AAAA"}]})
            .to_string()
            .into_bytes(),
        json!({"keys": [{"kty": "EC", "crv": "P-256", "kid": KID, "x": "AAAA", "y": "AAAA"}]})
            .to_string()
            .into_bytes(),
    ];

    for body in malformed {
        let (verifier, fetcher, _clock) = build(vec![Ok(body)]);
        let token = token();
        let proof = proof_for(&token, HOST, NOW_MS, &device_key());
        assert_eq!(
            verifier.verify(Some(&token), Some(&proof)).await,
            Err(BitChordAuthError::Unavailable)
        );
        assert_eq!(fetcher.calls(), 1);
    }
}

#[tokio::test]
async fn too_many_jwks_keys_and_malformed_cnf_fail_closed() {
    let x = URL_SAFE_NO_PAD.encode(jwt_key().verifying_key().to_bytes());
    let keys: Vec<Value> = (0..=MAX_JWKS_KEYS)
        .map(|index| {
            json!({
                "kty": "OKP",
                "crv": "Ed25519",
                "kid": format!("key-{index}"),
                "x": x
            })
        })
        .collect();
    let body = json!({"keys": keys}).to_string().into_bytes();

    let (verifier, _fetcher, _clock) = build(vec![Ok(body)]);
    let token = token();
    let proof = proof_for(&token, HOST, NOW_MS, &device_key());
    assert_eq!(
        verifier.verify(Some(&token), Some(&proof)).await,
        Err(BitChordAuthError::Unavailable)
    );

    let (verifier, _fetcher, _clock) = build(vec![Ok(valid_jwks())]);
    let mut malformed_cnf = claims();
    malformed_cnf["cnf"]["jwk"]["x"] = json!("AAAA");
    assert_eq!(
        verify_with(&verifier, &malformed_cnf, NOW_MS).await,
        Err(BitChordAuthError::InvalidToken)
    );
}

#[tokio::test]
async fn proof_format_host_age_and_future_window_are_enforced() {
    let (verifier, _fetcher, _clock) = build(vec![Ok(valid_jwks())]);
    let token = token();

    for malformed in [
        "not-a-proof".to_owned(),
        format!("v2.{NOW_MS}.{}", "A".repeat(86)),
        format!("v1.{}.{}", "1".repeat(9), "A".repeat(86)),
        format!("v1.{}.{}", "1".repeat(17), "A".repeat(86)),
        format!("v1.{NOW_MS}.{}", "A".repeat(85)),
        format!("v1.{NOW_MS}.{}", "A".repeat(87)),
        format!("v1.{NOW_MS}.{}", "!".repeat(86)),
        format!("v1.12ab{NOW_MS}.{}", "A".repeat(86)),
    ] {
        assert_eq!(
            verifier.verify(Some(&token), Some(&malformed)).await,
            Err(BitChordAuthError::InvalidProof),
            "{malformed}"
        );
    }

    let stale = proof_for(
        &token,
        HOST,
        NOW_MS - PROOF_MAX_AGE_MILLIS - 1,
        &device_key(),
    );
    assert_eq!(
        verifier.verify(Some(&token), Some(&stale)).await,
        Err(BitChordAuthError::StaleProof)
    );

    let exact_age = proof_for(&token, HOST, NOW_MS - PROOF_MAX_AGE_MILLIS, &device_key());
    verifier
        .verify(Some(&token), Some(&exact_age))
        .await
        .expect("exact maximum age is accepted");

    let future = proof_for(
        &token,
        HOST,
        NOW_MS + PROOF_MAX_FUTURE_MILLIS + 1,
        &device_key(),
    );
    assert_eq!(
        verifier.verify(Some(&token), Some(&future)).await,
        Err(BitChordAuthError::InvalidProof)
    );

    let exact_future = proof_for(
        &token,
        HOST,
        NOW_MS + PROOF_MAX_FUTURE_MILLIS,
        &device_key(),
    );
    verifier
        .verify(Some(&token), Some(&exact_future))
        .await
        .expect("exact future allowance is accepted");

    let wrong_host = proof_for(&token, "evil.example.test", NOW_MS, &device_key());
    assert_eq!(
        verifier.verify(Some(&token), Some(&wrong_host)).await,
        Err(BitChordAuthError::InvalidProof)
    );
}

#[tokio::test]
async fn missing_or_empty_headers_are_reported_as_missing() {
    let (verifier, fetcher, _clock) = build(vec![Ok(valid_jwks())]);
    let token = token();
    let proof = proof_for(&token, HOST, NOW_MS, &device_key());

    let cases: [(Option<&str>, Option<&str>); 6] = [
        (None, None),
        (Some(""), None),
        (Some("   "), Some(proof.as_str())),
        (Some(token.as_str()), Some("")),
        (Some(token.as_str()), None),
        (None, Some(proof.as_str())),
    ];
    for (token, proof) in cases {
        assert_eq!(
            verifier.verify(token, proof).await,
            Err(BitChordAuthError::Missing)
        );
    }

    assert_eq!(
        verifier.verify_headers(&HeaderMap::new()).await,
        Err(BitChordAuthError::Missing)
    );
    assert_eq!(fetcher.calls(), 0, "missing headers do not fetch keys");
}

#[tokio::test]
async fn invalid_utf8_headers_are_rejected_without_fetching() {
    let (verifier, fetcher, _clock) = build(vec![Ok(valid_jwks())]);
    let mut headers = HeaderMap::new();
    headers.insert(
        HeaderName::from_static("x-bitchord-token"),
        HeaderValue::from_bytes(b"\xff").expect("header"),
    );
    assert_eq!(
        verifier.verify_headers(&headers).await,
        Err(BitChordAuthError::InvalidToken)
    );
    assert_eq!(fetcher.calls(), 0);
}

#[tokio::test]
async fn errors_and_challenges_do_not_leak_secrets() {
    let (verifier, _fetcher, _clock) = build(vec![Ok(valid_jwks())]);
    let secret_token = "secret-token-value-that-must-not-appear";
    let secret_proof = "v1.secret-proof-value-that-must-not-appear";

    let error = verifier
        .verify(Some(secret_token), Some(secret_proof))
        .await
        .expect_err("malformed token");
    let text = format!(
        "{error:?} {error} {} {}",
        error.json_body(),
        error.www_authenticate(BITCHORD_AUDIENCE)
    );
    assert!(!text.contains(secret_token));
    assert!(!text.contains(secret_proof));
    assert!(!text.contains("secret-token"));
    assert!(!text.contains("secret-proof"));
    assert!(text.contains("\"error\":\"bitchord_auth\""));
    assert!(text.contains("error=\"invalid_token\""));
    assert!(!text.contains("eyJ"));

    let verifier_debug = format!("{verifier:?}");
    let jwks_key = URL_SAFE_NO_PAD.encode(jwt_key().verifying_key().to_bytes());
    assert!(!verifier_debug.contains(&jwks_key));
    assert!(!verifier_debug.contains("proof"));
    assert!(!verifier_debug.contains("token"));
}

#[tokio::test]
async fn token_and_proof_together_handle_clock_failure_as_unavailable() {
    let (verifier, _fetcher, clock) = build(vec![Ok(valid_jwks())]);
    clock.fail_with(somov_core::ClockError::Unavailable);
    let token = token();
    let proof = proof_for(&token, HOST, NOW_MS, &device_key());
    assert_eq!(
        verifier.verify(Some(&token), Some(&proof)).await,
        Err(BitChordAuthError::Unavailable)
    );
}

#[test]
fn config_normalizes_host_and_requires_https_issuer() {
    assert!(BitChordAuthConfig::new("http://auth.example.test", HOST).is_err());
    assert!(BitChordAuthConfig::new("https://user@auth.example.test", HOST).is_err());
    assert!(BitChordAuthConfig::new("https://auth.example.test/path?x=1", HOST).is_err());
    assert!(BitChordAuthConfig::new(ISSUER, "").is_err());
    assert!(BitChordAuthConfig::new(ISSUER, "https://somov.example.test").is_err());
    assert!(BitChordAuthConfig::new(ISSUER, "somov.example.test/path").is_err());
    assert!(BitChordAuthConfig::new(ISSUER, "somov.example.test:0").is_err());
    assert!(BitChordAuthConfig::new(ISSUER, "somov.example.test:65536").is_err());
    assert_eq!(
        BitChordAuthConfig::new(ISSUER, "SoMov.Example.Test:8443")
            .expect("normalized")
            .host,
        "somov.example.test:8443"
    );
    assert_eq!(
        BitChordAuthConfig::new(ISSUER, "[::1]:8443")
            .expect("ipv6")
            .host,
        "[::1]:8443"
    );
    assert_eq!(
        BitChordAuthConfig::new("https://auth.example.test/", HOST)
            .expect("issuer")
            .issuer,
        "https://auth.example.test"
    );
}

enum TransportReply {
    Response(StatusCode, bool),
    Error(HttpTransportError),
}

struct RecordingTransport {
    reply: TransportReply,
    body: Vec<u8>,
    calls: AtomicUsize,
    last_url: Mutex<Option<Url>>,
    last_timeout: Mutex<Option<Duration>>,
    last_max_body: Mutex<Option<usize>>,
}

impl RecordingTransport {
    fn new(reply: TransportReply, body: Vec<u8>) -> Arc<Self> {
        Arc::new(Self {
            reply,
            body,
            calls: AtomicUsize::new(0),
            last_url: Mutex::new(None),
            last_timeout: Mutex::new(None),
            last_max_body: Mutex::new(None),
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl HttpTransport for RecordingTransport {
    fn execute(
        &self,
        request: HttpRequest,
    ) -> HttpFuture<'_, Result<HttpResponse, HttpTransportError>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        *self.last_url.lock().expect("url") = Some(request.url.clone());
        *self.last_timeout.lock().expect("timeout") = Some(request.timeout);
        *self.last_max_body.lock().expect("max body") = Some(request.max_response_body_bytes);
        let reply = match self.reply {
            TransportReply::Response(status, truncated) => Ok(HttpResponse::new(
                status,
                HeaderMap::new(),
                self.body.clone(),
                truncated,
            )),
            TransportReply::Error(error) => Err(error),
        };
        Box::pin(async move { reply })
    }
}

fn transport_verifier(transport: Arc<RecordingTransport>) -> BitChordAuthVerifier {
    let shared: SharedHttpTransport = transport;
    let clock: SharedClock = Arc::new(ManualClock::new(NOW));
    BitChordAuthVerifier::new(config(), shared, clock).expect("verifier")
}

#[tokio::test]
async fn http_fetcher_uses_injected_transport_and_bounded_request() {
    let transport = RecordingTransport::new(
        TransportReply::Response(StatusCode::OK, false),
        valid_jwks(),
    );
    let verifier = transport_verifier(transport.clone());
    let token = token();
    let proof = proof_for(&token, HOST, NOW_MS, &device_key());
    verifier
        .verify(Some(&token), Some(&proof))
        .await
        .expect("valid transport response");

    assert_eq!(transport.calls(), 1);
    assert_eq!(
        transport
            .last_url
            .lock()
            .expect("url")
            .as_ref()
            .map(Url::as_str),
        Some("https://auth.example.test/.well-known/jwks.json")
    );
    assert_eq!(
        *transport.last_timeout.lock().expect("timeout"),
        Some(JWKS_REQUEST_TIMEOUT)
    );
    assert_eq!(
        *transport.last_max_body.lock().expect("max body"),
        Some(JWKS_MAX_BODY_BYTES)
    );
}

#[tokio::test]
async fn non_success_transport_and_network_errors_are_unavailable() {
    for reply in [
        TransportReply::Response(StatusCode::BAD_GATEWAY, false),
        TransportReply::Error(HttpTransportError::Timeout),
        TransportReply::Error(HttpTransportError::Network),
    ] {
        let transport = RecordingTransport::new(reply, Vec::new());
        let verifier = transport_verifier(transport.clone());
        let token = token();
        let proof = proof_for(&token, HOST, NOW_MS, &device_key());
        assert_eq!(
            verifier.verify(Some(&token), Some(&proof)).await,
            Err(BitChordAuthError::Unavailable)
        );
        assert_eq!(transport.calls(), 1);
    }
}

#[tokio::test]
async fn oversized_or_truncated_jwks_is_unavailable() {
    for (truncated, body) in [
        (false, vec![b'x'; JWKS_MAX_BODY_BYTES + 1]),
        (true, valid_jwks()),
    ] {
        let transport =
            RecordingTransport::new(TransportReply::Response(StatusCode::OK, truncated), body);
        let verifier = transport_verifier(transport.clone());
        let token = token();
        let proof = proof_for(&token, HOST, NOW_MS, &device_key());
        assert_eq!(
            verifier.verify(Some(&token), Some(&proof)).await,
            Err(BitChordAuthError::Unavailable)
        );
        assert_eq!(transport.calls(), 1);
    }
}

#[tokio::test]
async fn error_helpers_produce_client_contract() {
    for (error, code, status) in [
        (BitChordAuthError::Missing, "missing", 401),
        (BitChordAuthError::Expired, "expired", 401),
        (BitChordAuthError::InvalidToken, "invalid_token", 401),
        (BitChordAuthError::InvalidProof, "invalid_proof", 401),
        (BitChordAuthError::StaleProof, "stale_proof", 401),
        (BitChordAuthError::Unavailable, "unavailable", 503),
    ] {
        assert_eq!(error.code(), code);
        assert_eq!(error.status_code(), status);
        assert_eq!(
            error.www_authenticate(BITCHORD_AUDIENCE),
            format!(
                "BitChord realm=\"bitchord-addons\", error=\"{code}\", error_description=\"{}\"",
                error.description()
            )
        );
        assert_eq!(
            error.json_body(),
            format!(
                "{{\"error\":\"bitchord_auth\",\"code\":\"{code}\",\"message\":\"{}\"}}",
                error.description()
            )
        );
    }
}

#[test]
fn header_constants_match_the_wire_contract() {
    assert_eq!(TOKEN_HEADER, "x-bitchord-token");
    assert_eq!(PROOF_HEADER, "x-bitchord-proof");
}
