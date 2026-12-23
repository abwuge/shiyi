use rusqlite::Connection;

use crate::types::Result;

pub const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS claims (
    id              TEXT PRIMARY KEY,
    namespace       TEXT NOT NULL,
    uri             TEXT NOT NULL,
    scope_json      TEXT NOT NULL,
    scope_user      TEXT,
    scope_project   TEXT,
    scope_workspace TEXT,
    scope_agent     TEXT,
    scope_task      TEXT,
    kind            TEXT NOT NULL,
    status          TEXT NOT NULL,
    source_kind     TEXT NOT NULL,
    directive_level TEXT NOT NULL,
    title           TEXT NOT NULL,
    cue             TEXT NOT NULL,
    body            TEXT NOT NULL,
    conditions_json TEXT NOT NULL,
    always_boot     INTEGER NOT NULL DEFAULT 0,
    logical_key     TEXT,
    content_hash    TEXT NOT NULL,
    priority        INTEGER NOT NULL DEFAULT 50,
    valid_from_ms   INTEGER,
    valid_until_ms  INTEGER,
    rev             INTEGER NOT NULL DEFAULT 1,
    created_at_ms   INTEGER NOT NULL,
    updated_at_ms   INTEGER NOT NULL,
    created_by      TEXT NOT NULL,
    updated_by      TEXT NOT NULL,
    fts_text        TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_claims_ns_status ON claims(namespace, status);
CREATE INDEX IF NOT EXISTS idx_claims_ns_uri ON claims(namespace, uri);
CREATE INDEX IF NOT EXISTS idx_claims_ns_hash ON claims(namespace, content_hash);
CREATE INDEX IF NOT EXISTS idx_claims_ns_lkey ON claims(namespace, scope_project, logical_key)
    WHERE logical_key IS NOT NULL AND status = 'active';
CREATE INDEX IF NOT EXISTS idx_claims_boot ON claims(namespace, priority, id)
    WHERE always_boot = 1 AND status = 'active';

CREATE TABLE IF NOT EXISTS claim_aliases (
    namespace   TEXT NOT NULL,
    alias_uri   TEXT NOT NULL,
    claim_id    TEXT NOT NULL REFERENCES claims(id) ON DELETE CASCADE,
    PRIMARY KEY (namespace, alias_uri)
);

CREATE TABLE IF NOT EXISTS project_aliases (
    namespace   TEXT NOT NULL,
    alias       TEXT NOT NULL,
    project_id  TEXT NOT NULL,
    PRIMARY KEY (namespace, alias)
);

CREATE TABLE IF NOT EXISTS evidences (
    id              TEXT PRIMARY KEY,
    namespace       TEXT NOT NULL,
    claim_id        TEXT REFERENCES claims(id) ON DELETE SET NULL,
    source_kind     TEXT NOT NULL,
    origin_id       TEXT NOT NULL,
    derived_from_id TEXT,
    summary         TEXT NOT NULL,
    observed_at_ms  INTEGER NOT NULL,
    created_by      TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_evidences_claim ON evidences(claim_id);

CREATE TABLE IF NOT EXISTS proposals (
    id              TEXT PRIMARY KEY,
    batch_id        TEXT NOT NULL,
    namespace       TEXT NOT NULL,
    actor_role      TEXT NOT NULL,
    actor_id        TEXT NOT NULL,
    op_json         TEXT NOT NULL,
    verdict         TEXT NOT NULL,
    reason          TEXT NOT NULL,
    claim_id        TEXT,
    expires_at_ms   INTEGER,
    created_at_ms   INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_proposals_verdict ON proposals(namespace, verdict, expires_at_ms);

CREATE TABLE IF NOT EXISTS claim_edges (
    src_id          TEXT NOT NULL REFERENCES claims(id) ON DELETE CASCADE,
    dst_id          TEXT NOT NULL REFERENCES claims(id) ON DELETE CASCADE,
    relation        TEXT NOT NULL,
    created_at_ms   INTEGER NOT NULL,
    PRIMARY KEY (src_id, dst_id, relation)
);
CREATE INDEX IF NOT EXISTS idx_edges_dst ON claim_edges(dst_id, relation);

CREATE TABLE IF NOT EXISTS claim_embeddings (
    claim_id        TEXT PRIMARY KEY REFERENCES claims(id) ON DELETE CASCADE,
    model_id        TEXT NOT NULL,
    dims            INTEGER NOT NULL,
    scale           REAL NOT NULL,
    vec_i8          BLOB NOT NULL
);

CREATE TABLE IF NOT EXISTS audit_log (
    seq             INTEGER PRIMARY KEY AUTOINCREMENT,
    batch_id        TEXT NOT NULL,
    op_kind         TEXT NOT NULL,
    claim_id        TEXT NOT NULL,
    actor_role      TEXT NOT NULL,
    actor_id        TEXT NOT NULL,
    reason          TEXT NOT NULL,
    before_rev      INTEGER,
    after_rev       INTEGER NOT NULL,
    before_json     TEXT,
    after_json      TEXT,
    created_at_ms   INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_audit_batch ON audit_log(batch_id, seq);
CREATE INDEX IF NOT EXISTS idx_audit_claim ON audit_log(claim_id, seq);

CREATE TABLE IF NOT EXISTS change_log (
    change_seq      INTEGER PRIMARY KEY AUTOINCREMENT,
    namespace       TEXT NOT NULL,
    claim_id        TEXT NOT NULL,
    uri             TEXT NOT NULL,
    rev             INTEGER NOT NULL,
    kind            TEXT NOT NULL,
    directive_level TEXT NOT NULL,
    created_at_ms   INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_change_ns_seq ON change_log(namespace, change_seq);

CREATE TABLE IF NOT EXISTS idempotency_keys (
    idem_key        TEXT PRIMARY KEY,
    response_json   TEXT NOT NULL,
    expires_at_ms   INTEGER NOT NULL
);

CREATE VIRTUAL TABLE IF NOT EXISTS claims_fts USING fts5(
    fts_text,
    content='claims',
    content_rowid='rowid',
    tokenize='unicode61 remove_diacritics 2'
);

CREATE TRIGGER IF NOT EXISTS claims_ai AFTER INSERT ON claims BEGIN
    INSERT INTO claims_fts(rowid, fts_text) VALUES (new.rowid, new.fts_text);
END;

CREATE TRIGGER IF NOT EXISTS claims_ad AFTER DELETE ON claims BEGIN
    INSERT INTO claims_fts(claims_fts, rowid, fts_text) VALUES('delete', old.rowid, old.fts_text);
END;

CREATE TRIGGER IF NOT EXISTS claims_au AFTER UPDATE OF fts_text ON claims BEGIN
    INSERT INTO claims_fts(claims_fts, rowid, fts_text) VALUES('delete', old.rowid, old.fts_text);
    INSERT INTO claims_fts(rowid, fts_text) VALUES (new.rowid, new.fts_text);
END;
"#;

pub fn configure_connection(conn: &Connection, read_only: bool) -> Result<()> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA busy_timeout = 5000;
         PRAGMA foreign_keys = ON;
         PRAGMA cache_size = -16000;",
    )?;
    if read_only {
        conn.execute_batch("PRAGMA query_only = ON;")?;
    }
    Ok(())
}

pub fn init_schema(conn: &Connection) -> Result<()> {
    configure_connection(conn, false)?;
    conn.execute_batch(SCHEMA_SQL)?;
    Ok(())
}
