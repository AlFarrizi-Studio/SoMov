//! Pages Durable Object-backed token storage and refresh coordination.

use js_sys::Reflect;
use serde::Serialize;
use serde::de::DeserializeOwned;
use somov_cloudflare_protocol::{
    ConditionDto, DeleteConditionDto, DeleteRequest, DeleteResponse, LeaseAcquireRequest,
    LeaseAcquireResponse, LeaseReleaseRequest, LoadRequest, LoadResponse, MAX_PAYLOAD_BYTES,
    MAX_REQUEST_BODY_BYTES, SaveRequest, SaveResponse, decode_payload, encode_payload,
    revision_from_i64, scope_hash,
};
use somov_storage::{
    DeleteCondition, RecordRevision, RefreshCoordinator, RefreshLease, StorageError, StorageFuture,
    StoredRecord, TokenKey, TokenStore, WriteCondition,
};
use wasm_bindgen::JsValue;

use crate::host::PagesHost;

const MAX_DO_RESPONSE_BYTES: usize = 512 * 1024;

struct DoClient {
    host: PagesHost,
    scope_hash: String,
}

impl DoClient {
    fn new(host: PagesHost, key: &TokenKey) -> Self {
        Self {
            host,
            scope_hash: scope_hash(key),
        }
    }

    fn ensure_key(&self, key: &TokenKey) -> Result<(), StorageError> {
        if scope_hash(key) == self.scope_hash {
            Ok(())
        } else {
            Err(StorageError::InvalidKey)
        }
    }

    async fn call<Req: Serialize, Res: DeserializeOwned>(
        &self,
        path: &str,
        request: &Req,
    ) -> Result<Res, StorageError> {
        let body = serde_json::to_string(request).map_err(|_| StorageError::Corrupt)?;
        if body.len() > MAX_REQUEST_BODY_BYTES {
            return Err(StorageError::InvalidRecord);
        }
        let value = self
            .host
            .do_fetch(&self.scope_hash, path, &body)
            .await
            .map_err(|_| StorageError::Unavailable)?;
        if let Ok(error) = Reflect::get(&value, &JsValue::from_str("error"))
            && error.as_string().is_some()
        {
            return Err(StorageError::Unavailable);
        }
        let status = status_code(&value)?;
        let body = Reflect::get(&value, &JsValue::from_str("body"))
            .ok()
            .and_then(|value| value.as_string())
            .ok_or(StorageError::Unavailable)?;
        if body.len() > MAX_DO_RESPONSE_BYTES {
            return Err(StorageError::Corrupt);
        }
        if status == 200 {
            return serde_json::from_str(&body).map_err(|_| StorageError::Corrupt);
        }
        let parsed: somov_cloudflare_protocol::ErrorResponse = serde_json::from_str(&body)
            .unwrap_or(somov_cloudflare_protocol::ErrorResponse {
                error: "storage_error".to_owned(),
                current: None,
            });
        match status {
            409 => Err(StorageError::Conflict {
                current: parsed.current.and_then(RecordRevision::new),
            }),
            400 | 413 => Err(StorageError::InvalidRecord),
            401 | 403 => Err(StorageError::Permission),
            _ => Err(StorageError::Unavailable),
        }
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn status_code(value: &JsValue) -> Result<u16, StorageError> {
    let status = Reflect::get(value, &JsValue::from_str("status"))
        .ok()
        .and_then(|value| value.as_f64())
        .ok_or(StorageError::Unavailable)?;
    if !(100.0..=599.0).contains(&status) || status.fract() != 0.0 {
        return Err(StorageError::Unavailable);
    }
    Ok(status as u16)
}

/// TokenStore backed by the external M3.5 Durable Object.
pub struct PagesTokenStore {
    client: DoClient,
}

impl PagesTokenStore {
    /// Creates a store for `key` in the external TOKEN_STORE namespace.
    #[must_use]
    pub fn new(host: PagesHost, key: &TokenKey) -> Self {
        Self {
            client: DoClient::new(host, key),
        }
    }
}

impl TokenStore for PagesTokenStore {
    fn load<'a>(
        &'a self,
        key: &'a TokenKey,
    ) -> StorageFuture<'a, Result<Option<StoredRecord>, StorageError>> {
        Box::pin(async move {
            self.client.ensure_key(key)?;
            let response: LoadResponse = self
                .client
                .call(
                    "/token/load",
                    &LoadRequest {
                        scope_hash: self.client.scope_hash.clone(),
                    },
                )
                .await?;
            let Some(record) = response.record else {
                return Ok(None);
            };
            let revision = RecordRevision::new(record.revision).ok_or(StorageError::Corrupt)?;
            let payload = decode_payload(&record.payload)?;
            Ok(Some(StoredRecord {
                revision,
                payload: zeroize::Zeroizing::new(payload),
                legacy_plaintext: false,
            }))
        })
    }

    fn save<'a>(
        &'a self,
        key: &'a TokenKey,
        payload: zeroize::Zeroizing<Vec<u8>>,
        condition: WriteCondition,
    ) -> StorageFuture<'a, Result<RecordRevision, StorageError>> {
        Box::pin(async move {
            self.client.ensure_key(key)?;
            if payload.len() > MAX_PAYLOAD_BYTES {
                return Err(StorageError::InvalidRecord);
            }
            let condition = match condition {
                WriteCondition::InsertOnly => ConditionDto::InsertOnly,
                WriteCondition::ReplaceIfRevision(revision) => ConditionDto::ReplaceIfRevision {
                    revision: revision.get(),
                },
                WriteCondition::Unconditional => ConditionDto::Unconditional,
            };
            let response: SaveResponse = self
                .client
                .call(
                    "/token/save",
                    &SaveRequest {
                        scope_hash: self.client.scope_hash.clone(),
                        payload: encode_payload(payload.as_slice()),
                        condition,
                    },
                )
                .await?;
            let revision =
                i64::try_from(response.revision).map_err(|_| StorageError::RevisionOverflow)?;
            revision_from_i64(revision)
        })
    }

    fn delete<'a>(
        &'a self,
        key: &'a TokenKey,
        condition: DeleteCondition,
    ) -> StorageFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            self.client.ensure_key(key)?;
            let condition = match condition {
                DeleteCondition::Any => DeleteConditionDto::Any,
                DeleteCondition::IfRevision(revision) => DeleteConditionDto::IfRevision {
                    revision: revision.get(),
                },
            };
            let _: DeleteResponse = self
                .client
                .call(
                    "/token/delete",
                    &DeleteRequest {
                        scope_hash: self.client.scope_hash.clone(),
                        condition,
                    },
                )
                .await?;
            Ok(())
        })
    }
}

/// Refresh coordinator backed by the same external Durable Object key.
pub struct PagesRefreshCoordinator {
    client: DoClient,
}

impl PagesRefreshCoordinator {
    /// Creates a coordinator for `key`.
    #[must_use]
    pub fn new(host: PagesHost, key: &TokenKey) -> Self {
        Self {
            client: DoClient::new(host, key),
        }
    }
}

impl RefreshCoordinator for PagesRefreshCoordinator {
    fn acquire<'a>(
        &'a self,
        key: &'a TokenKey,
        ttl_seconds: u64,
    ) -> StorageFuture<'a, Result<Option<RefreshLease>, StorageError>> {
        Box::pin(async move {
            self.client.ensure_key(key)?;
            let response: LeaseAcquireResponse = self
                .client
                .call(
                    "/lease/acquire",
                    &LeaseAcquireRequest {
                        scope_hash: self.client.scope_hash.clone(),
                        ttl_seconds,
                    },
                )
                .await?;
            Ok(response.lease.map(|lease| RefreshLease {
                owner: lease.owner,
                expires_at: lease.expires_at,
            }))
        })
    }

    fn release<'a>(
        &'a self,
        key: &'a TokenKey,
        owner: &'a str,
    ) -> StorageFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            self.client.ensure_key(key)?;
            let _: serde_json::Value = self
                .client
                .call(
                    "/lease/release",
                    &LeaseReleaseRequest {
                        scope_hash: self.client.scope_hash.clone(),
                        owner: owner.to_owned(),
                    },
                )
                .await?;
            Ok(())
        })
    }
}
