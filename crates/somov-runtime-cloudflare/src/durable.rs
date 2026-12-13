//! SQLite Durable Object implementation of the token-store protocol.

use serde::Serialize;
use serde::de::DeserializeOwned;
use somov_storage::StorageError;
use worker::{Date, Method, Request, Response, Result, SqlStorage, SqlStorageValue, State};

use crate::protocol::{
    ConditionDto, DeleteConditionDto, DeleteRequest, DeleteResponse, ErrorResponse,
    LeaseAcquireRequest, LeaseAcquireResponse, LeaseDto, LeaseReleaseRequest, LoadRequest,
    LoadResponse, MAX_PAYLOAD_BYTES, MAX_REQUEST_BODY_BYTES, RecordDto, SaveRequest, SaveResponse,
    decode_payload, encode_payload, validate_scope_hash,
};

#[derive(Debug)]
struct CurrentRecord {
    revision: i64,
    payload: Vec<u8>,
    scope_hash: String,
}

pub async fn handle(state: &State, mut request: Request) -> Result<Response> {
    if request.method() != Method::Post {
        return Ok(error_response(405, "method_not_allowed", None));
    }
    let sql = state.storage().sql();
    if let Err(error) = ensure_schema(&sql) {
        return Ok(storage_error_response(&error, None));
    }
    let path = request.path();
    let Ok(body) = request.text().await else {
        return Ok(error_response(400, "invalid_request", None));
    };
    if body.len() > MAX_REQUEST_BODY_BYTES {
        return Ok(error_response(413, "request_too_large", None));
    }
    let result = match path.as_str() {
        "/token/load" => handle_load(&sql, &body),
        "/token/save" => handle_save(&sql, &body),
        "/token/delete" => handle_delete(&sql, &body),
        "/lease/acquire" => handle_lease_acquire(&sql, &body),
        "/lease/release" => handle_lease_release(&sql, &body),
        _ => Err(error_response(404, "not_found", None)),
    };
    Ok(result.unwrap_or_else(|response| response))
}

fn ensure_schema(sql: &SqlStorage) -> std::result::Result<(), StorageError> {
    sql.exec(
        "CREATE TABLE IF NOT EXISTS token_records (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            scope_hash TEXT NOT NULL,
            revision INTEGER NOT NULL,
            payload BLOB NOT NULL
        )",
        None,
    )
    .map_err(|_| StorageError::Unavailable)?;
    sql.exec(
        "CREATE TABLE IF NOT EXISTS refresh_leases (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            scope_hash TEXT NOT NULL,
            owner TEXT NOT NULL,
            expires_at INTEGER NOT NULL
        )",
        None,
    )
    .map_err(|_| StorageError::Unavailable)?;
    Ok(())
}

fn parse<T: DeserializeOwned>(body: &str) -> std::result::Result<T, Response> {
    serde_json::from_str(body).map_err(|_| error_response(400, "invalid_request", None))
}

fn validate_scope(scope: &str) -> std::result::Result<(), Response> {
    validate_scope_hash(scope).map_err(|_| error_response(400, "invalid_scope", None))
}

fn current_record(
    sql: &SqlStorage,
    scope: &str,
) -> std::result::Result<Option<CurrentRecord>, StorageError> {
    let cursor = sql
        .exec(
            "SELECT revision, payload, scope_hash FROM token_records WHERE id = 1",
            None,
        )
        .map_err(|_| StorageError::Unavailable)?;
    let Some(row) = cursor.raw().next() else {
        return Ok(None);
    };
    let row = row.map_err(|_| StorageError::Corrupt)?;
    match row.as_slice() {
        [
            SqlStorageValue::Integer(revision),
            SqlStorageValue::Blob(payload),
            SqlStorageValue::String(stored_scope),
        ] => {
            if stored_scope != scope {
                return Err(StorageError::InvalidRecord);
            }
            Ok(Some(CurrentRecord {
                revision: *revision,
                payload: payload.clone(),
                scope_hash: stored_scope.clone(),
            }))
        }
        _ => Err(StorageError::Corrupt),
    }
}

fn handle_load(sql: &SqlStorage, body: &str) -> std::result::Result<Response, Response> {
    let request: LoadRequest = parse(body)?;
    validate_scope(&request.scope_hash)?;
    let record = match current_record(sql, &request.scope_hash) {
        Ok(record) => record,
        Err(error) => return Ok(storage_error_response(&error, None)),
    };
    let response = LoadResponse {
        record: record.map(|record| RecordDto {
            revision: u64::try_from(record.revision).unwrap_or(0),
            payload: encode_payload(&record.payload),
        }),
    };
    json_response(200, &response)
}

#[allow(clippy::too_many_lines)]
fn handle_save(sql: &SqlStorage, body: &str) -> std::result::Result<Response, Response> {
    let request: SaveRequest = parse(body)?;
    validate_scope(&request.scope_hash)?;
    let payload = match decode_payload(&request.payload) {
        Ok(payload) => payload,
        Err(error) => return Ok(storage_error_response(&error, None)),
    };
    if payload.len() > MAX_PAYLOAD_BYTES {
        return Ok(error_response(413, "payload_too_large", None));
    }
    let current = match current_record(sql, &request.scope_hash) {
        Ok(current) => current,
        Err(error) => return Ok(storage_error_response(&error, None)),
    };
    let current_revision = current.as_ref().map(|record| record.revision);
    let response = match request.condition {
        ConditionDto::InsertOnly => {
            let cursor = sql.exec(
                "INSERT OR IGNORE INTO token_records (id, scope_hash, revision, payload)
                 VALUES (1, ?1, 1, ?2)",
                Some(vec![
                    SqlStorageValue::String(request.scope_hash.clone()),
                    SqlStorageValue::Blob(payload),
                ]),
            );
            match cursor {
                Ok(cursor) if cursor.rows_written() == 1 => SaveResponse { revision: 1 },
                Ok(_) => {
                    return Ok(conflict_response(
                        current_revision.and_then(|value| u64::try_from(value).ok()),
                    ));
                }
                Err(_) => return Ok(error_response(500, "storage_error", None)),
            }
        }
        ConditionDto::ReplaceIfRevision { revision } => {
            let Some(current) = current else {
                return Ok(conflict_response(None));
            };
            if current.revision != i64::try_from(revision).unwrap_or(i64::MAX)
                || current.scope_hash != request.scope_hash
            {
                return Ok(conflict_response(u64::try_from(current.revision).ok()));
            }
            let Some(next) = revision.checked_add(1) else {
                return Ok(error_response(
                    409,
                    "revision_overflow",
                    u64::try_from(current.revision).ok(),
                ));
            };
            let Ok(next_i64) = i64::try_from(next) else {
                return Ok(error_response(
                    409,
                    "revision_overflow",
                    u64::try_from(current.revision).ok(),
                ));
            };
            let cursor = sql.exec(
                "UPDATE token_records SET revision = ?1, payload = ?2
                 WHERE id = 1 AND revision = ?3 AND scope_hash = ?4",
                Some(vec![
                    SqlStorageValue::Integer(next_i64),
                    SqlStorageValue::Blob(payload),
                    SqlStorageValue::Integer(current.revision),
                    SqlStorageValue::String(request.scope_hash.clone()),
                ]),
            );
            match cursor {
                Ok(cursor) if cursor.rows_written() == 1 => SaveResponse { revision: next },
                Ok(_) => return Ok(conflict_response(u64::try_from(current.revision).ok())),
                Err(_) => return Ok(error_response(500, "storage_error", None)),
            }
        }
        ConditionDto::Unconditional => {
            let next = match current_revision {
                Some(revision) => {
                    let Some(next) = revision.checked_add(1) else {
                        return Ok(error_response(
                            409,
                            "revision_overflow",
                            u64::try_from(revision).ok(),
                        ));
                    };
                    next
                }
                None => 1,
            };
            let cursor = sql.exec(
                "INSERT INTO token_records (id, scope_hash, revision, payload)
                 VALUES (1, ?1, ?2, ?3)
                 ON CONFLICT(id) DO UPDATE SET
                    scope_hash = excluded.scope_hash,
                    revision = excluded.revision,
                    payload = excluded.payload",
                Some(vec![
                    SqlStorageValue::String(request.scope_hash.clone()),
                    SqlStorageValue::Integer(next),
                    SqlStorageValue::Blob(payload),
                ]),
            );
            match cursor {
                Ok(_) => SaveResponse {
                    revision: u64::try_from(next).unwrap_or(0),
                },
                Err(_) => return Ok(error_response(500, "storage_error", None)),
            }
        }
    };
    json_response(200, &response)
}

fn handle_delete(sql: &SqlStorage, body: &str) -> std::result::Result<Response, Response> {
    let request: DeleteRequest = parse(body)?;
    validate_scope(&request.scope_hash)?;
    let current = match current_record(sql, &request.scope_hash) {
        Ok(current) => current,
        Err(error) => return Ok(storage_error_response(&error, None)),
    };
    let deleted = match request.condition {
        DeleteConditionDto::Any => match sql.exec("DELETE FROM token_records WHERE id = 1", None) {
            Ok(cursor) => cursor.rows_written() > 0,
            Err(_) => return Ok(error_response(500, "storage_error", None)),
        },
        DeleteConditionDto::IfRevision { revision } => {
            let expected = i64::try_from(revision).unwrap_or(i64::MAX);
            let Some(current) = current else {
                return Ok(conflict_response(None));
            };
            if current.revision != expected {
                return Ok(conflict_response(u64::try_from(current.revision).ok()));
            }
            match sql.exec(
                "DELETE FROM token_records WHERE id = 1 AND revision = ?1 AND scope_hash = ?2",
                Some(vec![
                    SqlStorageValue::Integer(expected),
                    SqlStorageValue::String(request.scope_hash.clone()),
                ]),
            ) {
                Ok(cursor) => cursor.rows_written() > 0,
                Err(_) => return Ok(error_response(500, "storage_error", None)),
            }
        }
    };
    json_response(200, &DeleteResponse { deleted })
}

fn handle_lease_acquire(sql: &SqlStorage, body: &str) -> std::result::Result<Response, Response> {
    let request: LeaseAcquireRequest = parse(body)?;
    validate_scope(&request.scope_hash)?;
    if request.ttl_seconds == 0 || request.ttl_seconds > 300 {
        return Ok(error_response(400, "invalid_ttl", None));
    }
    let now = Date::now().as_millis() / 1_000;
    let Ok(now) = i64::try_from(now) else {
        return Ok(error_response(500, "clock_error", None));
    };
    let Some(expires_at) = i64::try_from(request.ttl_seconds)
        .ok()
        .and_then(|ttl| now.checked_add(ttl))
    else {
        return Ok(error_response(500, "clock_error", None));
    };

    let existing = sql
        .exec(
            "SELECT scope_hash, owner, expires_at FROM refresh_leases WHERE id = 1",
            None,
        )
        .map_err(|_| error_response(500, "storage_error", None))?;
    let mut active: Option<(String, String, i64)> = None;
    for row in existing.raw() {
        let row = row.map_err(|_| error_response(500, "storage_error", None))?;
        if let [
            SqlStorageValue::String(scope),
            SqlStorageValue::String(owner),
            SqlStorageValue::Integer(expiry),
        ] = row.as_slice()
        {
            if scope != &request.scope_hash {
                return Ok(conflict_response(None));
            }
            active = Some((scope.clone(), owner.clone(), *expiry));
        }
    }
    if active.as_ref().is_some_and(|(_, _, expiry)| *expiry > now) {
        return json_response(200, &LeaseAcquireResponse { lease: None });
    }

    let cursor = if active.is_some() {
        sql.exec(
            "UPDATE refresh_leases
             SET scope_hash = ?1,
                 owner = lower(hex(randomblob(16))),
                 expires_at = ?2
             WHERE id = 1 AND expires_at <= ?3",
            Some(vec![
                SqlStorageValue::String(request.scope_hash.clone()),
                SqlStorageValue::Integer(expires_at),
                SqlStorageValue::Integer(now),
            ]),
        )
    } else {
        sql.exec(
            "INSERT INTO refresh_leases (id, scope_hash, owner, expires_at)
             VALUES (1, ?1, lower(hex(randomblob(16))), ?2)",
            Some(vec![
                SqlStorageValue::String(request.scope_hash.clone()),
                SqlStorageValue::Integer(expires_at),
            ]),
        )
    };
    let Ok(cursor) = cursor else {
        return Ok(error_response(500, "storage_error", None));
    };
    if cursor.rows_written() == 0 {
        return json_response(200, &LeaseAcquireResponse { lease: None });
    }
    let selected = sql
        .exec(
            "SELECT owner, expires_at FROM refresh_leases WHERE id = 1 AND scope_hash = ?1",
            Some(vec![SqlStorageValue::String(request.scope_hash.clone())]),
        )
        .map_err(|_| error_response(500, "storage_error", None))?;
    for row in selected.raw() {
        let row = row.map_err(|_| error_response(500, "storage_error", None))?;
        if let [
            SqlStorageValue::String(owner),
            SqlStorageValue::Integer(expiry),
        ] = row.as_slice()
        {
            return json_response(
                200,
                &LeaseAcquireResponse {
                    lease: Some(LeaseDto {
                        owner: owner.clone(),
                        expires_at: u64::try_from(*expiry).unwrap_or(0),
                    }),
                },
            );
        }
    }
    Ok(error_response(500, "storage_error", None))
}

fn handle_lease_release(sql: &SqlStorage, body: &str) -> std::result::Result<Response, Response> {
    let request: LeaseReleaseRequest = parse(body)?;
    validate_scope(&request.scope_hash)?;
    let cursor = sql
        .exec(
            "DELETE FROM refresh_leases WHERE id = 1 AND owner = ?1 AND scope_hash = ?2",
            Some(vec![
                SqlStorageValue::String(request.owner),
                SqlStorageValue::String(request.scope_hash),
            ]),
        )
        .map_err(|_| error_response(500, "storage_error", None))?;
    json_response(
        200,
        &serde_json::json!({ "released": cursor.rows_written() > 0 }),
    )
}

fn conflict_response(current: Option<u64>) -> Response {
    error_response(409, "revision_conflict", current)
}

fn storage_error_response(error: &StorageError, current: Option<i64>) -> Response {
    let current = current.and_then(|value| u64::try_from(value).ok());
    let status = match error {
        StorageError::Conflict { .. } => 409,
        StorageError::InvalidKey
        | StorageError::InvalidRecord
        | StorageError::Corrupt
        | StorageError::UnsupportedAlgorithm
        | StorageError::UnsupportedVersion => 400,
        _ => 500,
    };
    error_response(status, "storage_error", current)
}

fn error_response(status: u16, error: &str, current: Option<u64>) -> Response {
    Response::from_json(&ErrorResponse {
        error: error.to_owned(),
        current,
    })
    .unwrap_or_else(|_| Response::error("storage_error", 500).expect("response"))
    .with_status(status)
}

fn json_response<T: Serialize>(status: u16, value: &T) -> std::result::Result<Response, Response> {
    Response::from_json(value)
        .map(|response| response.with_status(status))
        .map_err(|_| error_response(500, "storage_error", None))
}
