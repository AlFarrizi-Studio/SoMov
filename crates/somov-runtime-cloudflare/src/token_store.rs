//! Durable Object-backed token storage and refresh coordination.

use js_sys::Uint8Array;
use serde::Serialize;
use serde::de::DeserializeOwned;
use somov_storage::{
    DeleteCondition, RecordRevision, RefreshCoordinator, RefreshLease, StorageError, StorageFuture,
    StoredRecord, TokenKey, TokenStore, WriteCondition,
};
use worker::durable::{ObjectNamespace, Stub};
use worker::{Headers, Method, Request, RequestInit};

use crate::protocol::{
    ConditionDto, DeleteConditionDto, DeleteRequest, DeleteResponse, LeaseAcquireRequest,
    LeaseAcquireResponse, LeaseReleaseRequest, LoadRequest, LoadResponse, MAX_REQUEST_BODY_BYTES,
    SaveRequest, SaveResponse, decode_payload, encode_payload, revision_from_i64, scope_hash,
};

struct DoClient {
    stub: Stub,
    scope_hash: String,
}

impl DoClient {
    fn new(namespace: &ObjectNamespace, key: &TokenKey) -> Result<Self, StorageError> {
        let hash = scope_hash(key);
        let stub = namespace
            .get_by_name(&hash)
            .map_err(|_| StorageError::Unavailable)?;
        Ok(Self {
            stub,
            scope_hash: hash,
        })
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
        let body = serde_json::to_vec(request).map_err(|_| StorageError::Corrupt)?;
        if body.len() > MAX_REQUEST_BODY_BYTES {
            return Err(StorageError::InvalidRecord);
        }
        let mut init = RequestInit::new();
        init.with_method(Method::Post);
        let headers = Headers::new();
        headers
            .set("content-type", "application/json")
            .map_err(|_| StorageError::Unavailable)?;
        init.with_headers(headers);
        init.with_body(Some(Uint8Array::from(body.as_slice()).into()));
        let url = format!("https://token-store.internal{path}");
        let request =
            Request::new_with_init(&url, &init).map_err(|_| StorageError::InvalidRecord)?;
        let mut response = self
            .stub
            .fetch_with_request(request)
            .await
            .map_err(|_| StorageError::Unavailable)?;
        let status = response.status_code();
        let body = response
            .text()
            .await
            .map_err(|_| StorageError::Unavailable)?;
        if status == 200 {
            return serde_json::from_str(&body).map_err(|_| StorageError::Corrupt);
        }
        let parsed: crate::protocol::ErrorResponse =
            serde_json::from_str(&body).unwrap_or(crate::protocol::ErrorResponse {
                error: "storage_error".to_owned(),
                current: None,
            });
        match status {
            409 => Err(StorageError::Conflict {
                current: parsed.current.and_then(RecordRevision::new),
            }),
            400 => Err(StorageError::InvalidRecord),
            401 | 403 => Err(StorageError::Permission),
            _ => Err(StorageError::Unavailable),
        }
    }
}

/// TokenStore backed by a SQLite Durable Object.
pub struct DurableObjectTokenStore {
    client: DoClient,
}

impl DurableObjectTokenStore {
    /// Creates a store for `key` in the TOKEN_STORE namespace.
    pub fn new(namespace: &ObjectNamespace, key: &TokenKey) -> Result<Self, StorageError> {
        Ok(Self {
            client: DoClient::new(namespace, key)?,
        })
    }
}

impl TokenStore for DurableObjectTokenStore {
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
            if payload.len() > crate::protocol::MAX_PAYLOAD_BYTES {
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

/// Refresh coordinator backed by the same Durable Object key.
pub struct DurableObjectRefreshCoordinator {
    client: DoClient,
}

impl DurableObjectRefreshCoordinator {
    /// Creates a coordinator for `key`.
    pub fn new(namespace: &ObjectNamespace, key: &TokenKey) -> Result<Self, StorageError> {
        Ok(Self {
            client: DoClient::new(namespace, key)?,
        })
    }
}

impl RefreshCoordinator for DurableObjectRefreshCoordinator {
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
