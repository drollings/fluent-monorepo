# fluent-db — Canonical Database-Access Layer

`fluent-db` (`src/db/`) is the workspace's single database-access crate:
connection lifecycle, statement execution, schema lifecycle, reusable
store shapes, embedding vector math, and the capability-gated async
surface. Raw SQLite mechanics (`open_wal`, `quote_ident`, `in_clause_or_null`,
`is_unique_violation`, embedding-cache DDL) are canonically owned by
`fluent_db :: sqlite`. Contract: `doc/db/VISION.md`.

## The DB principle (R12)

Any code that opens a `Connection`, prepares a statement, builds a SQL
`IN` clause, evicts a TTL cache, or blocks on a `rusqlite` call belongs
in `fluent-db` (or `common-core::sqlite` for raw mechanics) — not in a
domain crate.

## Import boundary (D2)

`fluent-db` may import `common-core`, `fluent-wvr`, `tokio`, `rusqlite`,
`serde`, `thiserror`, `tracing`, `bon`, `internment`, `fluent-types`. It
must NOT import `fluent-concurrency`, `guidance`, `coral`,
`fluent-router`, `vector-search`, `knowledge`, `fluent-concept`, `rdf`,
`fluent-wasm-plugin`, or `wasm-llm-tools`. Capability gating
(`CURRENT_CAPS`, `check_capability`, `CapabilityError`) lives in
`fluent-wvr`; `fluent-concurrency` re-exports `DbCapability` behind its
`db` feature (never the reverse).

## API surface

- `error`: `DbError` — the single database error taxonomy (`Sqlite|NotFound|DuplicateEntry|PermissionDenied|Busy|PoolExhausted|InvalidSchemaVersion|InvalidIdentifier|UnstampedContent|Io|Config|Spawn|Internal|Data|Serialization`; no `Other` catch-all) + the one `From<rusqlite::Error>` centralizing `is_unique_violation` → `DuplicateEntry` and `SQLITE_BUSY` → `Busy` (`From<IoError>` yields `Io`). `src/db/src/error.rs`.
- `sqlite`: raw mechanics — `open_wal`/`open_in_memory`/`open_shared_in_memory`/`quote_ident`/`run_batch`/`is_unique_violation`/`in_clause_or_null` (canonical home, moved from `common-core`; HNSW construction lives in `vector-search::hnsw::make_hnsw`). `src/db/src/sqlite.rs`.
- `outbox`: crash-redelivery outbox (`init_schema`/`append`/`claim_batch`/`ack`/`pending_count` with lease expiry + `attempts` bump; retry policy `is_claim_retryable` + `OUTBOX_CLAIM_MAX_ATTEMPTS`/`OUTBOX_CLAIM_RETRY_DELAY_MS`, plus the pool's async `outbox_*` wrappers). `src/db/src/outbox.rs`.
- `embedding_cache`: `EMBEDDING_CACHE_SCHEMA` + `init_embedding_cache` DDL. `src/db/src/embedding_cache.rs`.
- `store`: `SqliteStore` — single-connection store (`Mutex<Connection>`, WAL, schema-init, migrations, typed helpers), poison-safe via `common_core::sync::lock`. `src/db/src/store.rs`.
- `pool`: `SqlitePool` — pooled async store (`Semaphore` + `spawn_blocking` + RAII `PooledConnection`, `PoolConfig { size, busy_timeout }`, `with_busy_timeout`) with typed async helpers. `acquire()` is **capability-gated** like every effect entry point (`check_db_capability` → `DbError::PermissionDenied`); internal pre-gated callers use the private `acquire_ungated`. Also owns an async `transaction<T>(&self, f)` (API parity with `SqliteStore::transaction`). `src/db/src/pool.rs`.
- `query`: free typed statement helpers shared by store and pool: `query_row`/`query_rows`/`execute`/`execute_batch`/`query_rows_from_iter` (the `in_clause_or_null` + `params_from_iter` combo)/`query_rows_in_chunks` (chunked `IN` fetch shared by `vector-search` HNSW name resolution and coral `hnsw_search`, preserving probe order via caller re-map)/`last_insert_rowid`/`transaction` (rollback-on-Err). rusqlite `QueryReturnedNoRows` → `None` on `query_row`, `vec![]` on `query_rows`. `src/db/src/query.rs`.
- `migrate`: `Migration` trait + `migrate()` via `PRAGMA user_version`, `ensure_column` (idempotent `ALTER TABLE`), `schema_version`. `src/db/src/migrate.rs`.
- `cache`: `SqliteTtlCache` — generic TTL/FIFO key-value store (`open`/`open_in_memory(default_ttl: Duration)`/`with_key`/`with_cap`, `get`/`put`/`evict_expired`/`evict_fifo`/`clear`/`stats() -> (usize, Duration, usize)`; row `Entry.ttl: Duration`, SQL column stays `ttl_seconds`), `hash_key: fn(&str) -> String` parameterized; schema stays `query_cache`. `src/db/src/cache.rs`.
- No `db::hnsw` module ships: the HNSW-backed index store lives in `vector-search::hnsw`; `fluent-db` owns SQL only.
- No `db::vector` module ships: embedding math lives in `vector-search::math` and the `vector-math` leaf; consumers import those homes directly.
- `capability`: `DbCapability` — a `fluent_wvr::WvrCapability` token over an `Arc<SqlitePool>`, exposing exactly `open` / `open_with_config` / `pool`. Statement execution goes only through the typed helpers (`query::query_row` / `query_rows` / `execute`, `pool::SqlitePool` borrowed helpers, `store::SqliteStore`); the lossy string-map spelling is gone and must not be reintroduced (pinned by `db/tests/capability_surface.rs`). `src/db/src/capability.rs`.
- No `DbWorkUnit<F>` / `store_unit` adapters ship (pruned, no production caller); offload via `common_core::runtime::block_on_shared` or scoped threads.

## Usage rules

- Compose `fluent_db :: sqlite` mechanics; do not re-implement them.
- Keep `fluent-db` domain-free: parameterize new stores on plain data (`i64` ids, `&[f32]` embeddings, `ToSql`/`FromRow` row mappers).
- Use only the typed helpers (`query_rows`/`query_row`/`execute` and the `SqlitePool`/`SqliteStore` typed methods).
- New code must not introduce `unsafe`.
- When a blocking offload needs timing, use `common_core::metrics::LatencyHistogram` + `Instrumented::with_metrics`.
- Zero-cost optionality: `cargo build -p fluent-db --no-default-features` pulls no `rusqlite`.
