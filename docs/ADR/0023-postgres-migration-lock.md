# ADR 0023 — PostgreSQL Migration Transaction Lock (M3.6.1)

- Status: Accepted (M3.6.1)
- Date: 2026-12-11
- Related: ADR 0022

## Context

M3.6 ran `migrate()` as several separate statements: create
`schema_migrations`, read the version, create tables, then record the version. Multiple
Vercel Functions cold-starting at the same time can read the same state and execute
migrations in parallel. `CREATE TABLE IF NOT EXISTS` masks some of the effects but does
not make the version check, DDL, and version recording atomic. Two migrators can race
on `INSERT schema_migrations` and one of them fails, or future migrations can run
new-version DDL twice.

The existing M3.6 schema must remain compatible; there must be no destructive migrations.

## Decision

- All initialization runs in a single PostgreSQL transaction.
- The transaction takes `pg_advisory_xact_lock` with a stable BIGINT key representing
  the ASCII `SOMOVMIG` before creating or reading `schema_migrations`.
- The check of already-applied versions, the DDL for each unapplied version, and the
  `INSERT schema_migrations` occur within the same transaction and lock.
- The lock is transaction-scoped: PostgreSQL releases it automatically on commit,
  rollback, statement error, or connection loss. No manual lock can be left behind.
- Subsequent migrations must follow the same pattern: add a version entry to the
  migration list; selection and application remain under the same lock.
- No destructive `DROP`, `ALTER`, or M3.6 table-shape changes in M3.6.1.
  `CREATE TABLE IF NOT EXISTS` is retained for existing databases.

## Consequences

- Positive: concurrent cold starts are serialized; only one version value is recorded.
- Positive: a DDL failure rolls back the new table and the version row together.
- Positive: PostgreSQL releases the lock without an application cleanup path.
- Positive: the next version cannot start its check/DDL concurrently.
- Negative: the second migrator waits while the first holds the lock; a long migration
  lengthens cold start.
- Negative: the advisory lock key must be stable. Changing it means old and new
  instances do not wait for each other during a deployment rollover.
- Negative: DDL can still take PostgreSQL table locks; this lock only coordinates
  SoMov migrators, not all schema writers.
- Neutral: the serverless pool remains bounded; one connection is used during migration.

## Verification

- Integration test runs eight `PostgresBackend::connect()` calls concurrently against an
  empty database; all succeed, only one version is recorded, and all tables exist.
- Integration test creates a version `INSERT` failure after the DDL succeeds; the
  transaction rollback removes the table and version, then a clean retry succeeds.
