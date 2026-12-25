#!/usr/bin/env sh
# Migrate from Shiyi <= 0.3.x (shiyi-hook binary + HTTP MCP tokens in agent configs)
# to Shiyi >= 0.4.0 (unified `shiyi hook` + secret-free `shiyi mcp` stdio bridge).
set -eu

BIN_DIR="${SHIYI_BIN_DIR:-$HOME/.local/bin}"
CONFIG_DIR="${SHIYI_CONFIG_DIR:-$HOME/.config/shiyi}"
SHIYI_BIN="${BIN_DIR}/shiyi"

json_escape() {
  printf '%s' "$1" | sed 's/\\/\\\\/g; s/"/\\"/g'
}

sed_escape() {
  printf '%s' "$1" | sed 's/[&|\\]/\\&/g'
}

persist_client_json_if_missing() {
  url_val="$1"
  tok_val="$2"
  [ -n "$url_val" ] || return 0
  cfg_path="${CONFIG_DIR}/client.json"
  if [ -f "$cfg_path" ] && grep -q '"url"' "$cfg_path"; then
    return 0
  fi
  mkdir -p "$CONFIG_DIR"
  url_clean="$(printf '%s' "$url_val" | sed 's:/mcp/*$::; s:/*$::')"
  url_esc="$(json_escape "$url_clean")"
  (
    umask 077
    {
      printf '{\n'
      printf '  "url": "%s",\n' "$url_esc"
      if [ -n "$tok_val" ]; then
        tok_esc="$(json_escape "$tok_val")"
        printf '  "token": "%s",\n' "$tok_esc"
      fi
      printf '  "namespace": "default"\n'
      printf '}\n'
    } > "$cfg_path"
    chmod 600 "$cfg_path"
  )
  printf 'Migration 0.4.0: preserved remote credentials in %s\n' "$cfg_path"
}

migrate_legacy_binary() {
  old_hook="${BIN_DIR}/shiyi-hook"
  if [ -f "$old_hook" ] || [ -L "$old_hook" ]; then
    rm -f "$old_hook"
    printf 'Migration 0.4.0: removed obsolete binary %s\n' "$old_hook"
  fi
}

migrate_antigravity() {
  plugin_dir="${HOME}/.gemini/config/plugins/shiyi"
  [ -d "$plugin_dir" ] || return 0

  shiyi_bin_esc="$(json_escape "$SHIYI_BIN")"
  shiyi_sed="$(sed_escape "$shiyi_bin_esc")"

  hooks_path="${plugin_dir}/hooks.json"
  if [ -f "$hooks_path" ] && grep -q 'shiyi-hook' "$hooks_path"; then
    tmp="${hooks_path}.migrate.tmp"
    sed "s|\"[^\"]*shiyi-hook|\"${shiyi_sed} hook|g" "$hooks_path" > "$tmp"
    mv "$tmp" "$hooks_path"
    printf 'Migration 0.4.0: updated %s to use shiyi hook\n' "$hooks_path"
  fi

  mcp_path="${plugin_dir}/mcp_config.json"
  if [ -f "$mcp_path" ] && grep -q '"url"' "$mcp_path" && ! grep -q '"command"' "$mcp_path"; then
    old_url="$(sed -n 's/.*"url"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$mcp_path" | head -n 1)"
    old_tok="$(sed -n 's/.*"Authorization"[[:space:]]*:[[:space:]]*"Bearer \([^"]*\)".*/\1/p' "$mcp_path" | head -n 1)"
    persist_client_json_if_missing "$old_url" "$old_tok"
    cat > "$mcp_path" <<EOF
{
  "mcpServers": {
    "shiyi": {
      "command": "${shiyi_bin_esc}",
      "args": [
        "mcp"
      ]
    }
  }
}
EOF
    printf 'Migration 0.4.0: switched %s from HTTP MCP to shiyi mcp stdio\n' "$mcp_path"
  fi
}

migrate_codex() {
  codex_dir="${HOME}/.codex"
  [ -d "$codex_dir" ] || return 0

  shiyi_bin_esc="$(json_escape "$SHIYI_BIN")"
  shiyi_sed="$(sed_escape "$shiyi_bin_esc")"

  hooks_path="${codex_dir}/hooks.json"
  if [ -f "$hooks_path" ] && grep -q 'shiyi-hook' "$hooks_path"; then
    tmp="${hooks_path}.migrate.tmp"
    sed "s|\"[^\"]*shiyi-hook|\"${shiyi_sed} hook|g" "$hooks_path" > "$tmp"
    mv "$tmp" "$hooks_path"
    printf 'Migration 0.4.0: updated %s to use shiyi hook\n' "$hooks_path"
  fi

  cfg_toml="${codex_dir}/config.toml"
  if [ -f "$cfg_toml" ] && grep -q '^\[mcp_servers\.shiyi\]' "$cfg_toml"; then
    has_legacy_url="$(awk '
      /^\[mcp_servers\.shiyi\]/ { in_s = 1; next }
      /^\[/ { in_s = 0 }
      in_s && /^[[:space:]]*url[[:space:]]*=/ { print "yes"; exit }
    ' "$cfg_toml")"
    if [ "$has_legacy_url" = "yes" ]; then
      old_url="$(awk '
        /^\[mcp_servers\.shiyi\]/ { in_s = 1; next }
        /^\[/ { in_s = 0 }
        in_s && /^[[:space:]]*url[[:space:]]*=/ {
          sub(/^[^"]*"/, ""); sub(/".*$/, ""); print; exit
        }
      ' "$cfg_toml")"
      old_tok="$(awk '
        /^\[mcp_servers\.shiyi\.http_headers\]/ { in_h = 1; next }
        /^\[/ { in_h = 0 }
        in_h && /^[[:space:]]*Authorization[[:space:]]*=/ {
          sub(/^[^"]*"Bearer /, ""); sub(/".*$/, ""); print; exit
        }
      ' "$cfg_toml")"
      persist_client_json_if_missing "$old_url" "$old_tok"

      tmp="${cfg_toml}.migrate.tmp"
      awk -v bin="$shiyi_bin_esc" '
        /^\[mcp_servers\.shiyi\]/ {
          print "[mcp_servers.shiyi]"
          print "command = \"" bin "\""
          print "args = [\"mcp\"]"
          skip = 1
          next
        }
        /^\[mcp_servers\.shiyi\.http_headers\]/ {
          skip = 1
          next
        }
        /^\[/ {
          skip = 0
        }
        !skip { print }
      ' "$cfg_toml" > "$tmp"
      mv "$tmp" "$cfg_toml"
      printf 'Migration 0.4.0: switched [mcp_servers.shiyi] in %s to shiyi mcp stdio\n' "$cfg_toml"
    fi
  fi
}

migrate_sqlite_db() {
  db_path="$1"
  [ -f "$db_path" ] || return 0
  if command -v python3 >/dev/null 2>&1; then
    python3 - "$db_path" <<'PY'
import json, sqlite3, sys
path = sys.argv[1]
try:
    conn = sqlite3.connect(path)
    cols = {r[1] for r in conn.execute("PRAGMA table_info(claims)")}
    tables = {r[0] for r in conn.execute("SELECT name FROM sqlite_master WHERE type='table'")}
except sqlite3.DatabaseError as exc:
    print(f"Migration 0.4.0: skipped SQLite migration for {path} ({exc})", file=sys.stderr)
    sys.exit(0)
legacy_cols = {"scope_user", "scope_task", "valid_from_ms"}
if not (cols & legacy_cols) and "evidences" not in tables:
    sys.exit(0)
if (cols & legacy_cols) and "key" not in cols:
    print(f"Migration 0.4.0: skipped pre-0.3 SQLite schema in {path} (missing 'key' column)", file=sys.stderr)
    sys.exit(0)
try:
    conn.execute("PRAGMA foreign_keys = OFF")
    conn.execute("BEGIN IMMEDIATE")
    conn.execute("DROP TABLE IF EXISTS evidences")
    if cols & legacy_cols:
        conn.executescript("""
            DROP TRIGGER IF EXISTS claims_ai;
            DROP TRIGGER IF EXISTS claims_ad;
            DROP TRIGGER IF EXISTS claims_au;
            DROP TABLE IF EXISTS claims_fts;
            CREATE TABLE claims_new (
                id TEXT PRIMARY KEY, namespace TEXT NOT NULL, key TEXT NOT NULL, scope_json TEXT NOT NULL,
                scope_project TEXT, scope_workspace TEXT, scope_agent TEXT,
                kind TEXT NOT NULL, status TEXT NOT NULL, source_kind TEXT NOT NULL, directive_level TEXT NOT NULL,
                title TEXT NOT NULL, cue TEXT NOT NULL, body TEXT NOT NULL, conditions_json TEXT NOT NULL,
                always_boot INTEGER NOT NULL DEFAULT 0, content_hash TEXT NOT NULL,
                priority INTEGER NOT NULL DEFAULT 50, valid_until_ms INTEGER,
                rev INTEGER NOT NULL DEFAULT 1, created_at_ms INTEGER NOT NULL, updated_at_ms INTEGER NOT NULL,
                created_by TEXT NOT NULL, updated_by TEXT NOT NULL, fts_text TEXT NOT NULL
            );
        """)
        rows = conn.execute("""
            SELECT id, namespace, key, scope_json, scope_project, scope_workspace, scope_agent,
                   kind, status, source_kind, directive_level, title, cue, body, conditions_json,
                   always_boot, content_hash, priority, valid_until_ms, rev,
                   created_at_ms, updated_at_ms, created_by, updated_by, fts_text
            FROM claims
        """).fetchall()
        cleaned = []
        for row in rows:
            r = list(row)
            try:
                s = json.loads(r[3])
                if isinstance(s, dict):
                    s.pop("user", None)
                    s.pop("task", None)
                    r[3] = json.dumps(s, separators=(",", ":"))
            except Exception:
                pass
            cleaned.append(tuple(r))
        conn.executemany(
            "INSERT INTO claims_new VALUES (" + ",".join(["?"] * 25) + ")",
            cleaned,
        )
        conn.executescript("""
            DROP TABLE claims;
            ALTER TABLE claims_new RENAME TO claims;
            CREATE INDEX IF NOT EXISTS idx_claims_ns_status ON claims(namespace, status);
            CREATE INDEX IF NOT EXISTS idx_claims_ns_key ON claims(namespace, key);
            CREATE INDEX IF NOT EXISTS idx_claims_ns_hash ON claims(namespace, content_hash);
            CREATE INDEX IF NOT EXISTS idx_claims_boot ON claims(namespace, priority, id)
                WHERE always_boot = 1 AND status = 'active';
            CREATE VIRTUAL TABLE claims_fts USING fts5(
                fts_text, content='claims', content_rowid='rowid', tokenize='unicode61 remove_diacritics 2'
            );
            CREATE TRIGGER claims_ai AFTER INSERT ON claims BEGIN
                INSERT INTO claims_fts(rowid, fts_text) VALUES (new.rowid, new.fts_text);
            END;
            CREATE TRIGGER claims_ad AFTER DELETE ON claims BEGIN
                INSERT INTO claims_fts(claims_fts, rowid, fts_text) VALUES('delete', old.rowid, old.fts_text);
            END;
            CREATE TRIGGER claims_au AFTER UPDATE OF fts_text ON claims BEGIN
                INSERT INTO claims_fts(claims_fts, rowid, fts_text) VALUES('delete', old.rowid, old.fts_text);
                INSERT INTO claims_fts(rowid, fts_text) VALUES (new.rowid, new.fts_text);
            END;
            INSERT INTO claims_fts(claims_fts) VALUES('rebuild');
        """)
    if "audit_log" in tables:
        conn.execute("UPDATE audit_log SET actor_role = 'agent' WHERE actor_role = 'extractor'")
    conn.commit()
    conn.execute("PRAGMA foreign_keys = ON")
    print(f"Migration 0.4.0: upgraded SQLite schema in {path}")
except sqlite3.DatabaseError as exc:
    try:
        conn.rollback()
    except Exception:
        pass
    print(f"Migration 0.4.0: skipped SQLite migration for {path} ({exc})", file=sys.stderr)
PY
  elif command -v sqlite3 >/dev/null 2>&1; then
    sqlite3 "$db_path" "DROP TABLE IF EXISTS evidences; UPDATE audit_log SET actor_role = 'agent' WHERE actor_role = 'extractor';" >/dev/null 2>&1 || true
  fi
}

migrate_databases() {
  cfg_path="${CONFIG_DIR}/client.json"
  remote_only=0
  if [ -f "$cfg_path" ] && grep -q '"url"' "$cfg_path" && ! grep -q '"db_path"' "$cfg_path"; then
    remote_only=1
  fi
  if [ "$remote_only" -eq 0 ]; then
    migrate_sqlite_db "${CONFIG_DIR}/shiyi.db"
  fi
  if [ -n "${SHIYI_DATA_DIR:-}" ]; then
    migrate_sqlite_db "${SHIYI_DATA_DIR}/shiyi.db"
  fi
  if [ -f "$cfg_path" ]; then
    custom_db="$(sed -n 's/.*"db_path"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$cfg_path" | head -n 1)"
    if [ -n "$custom_db" ] && [ "$custom_db" != "${CONFIG_DIR}/shiyi.db" ]; then
      migrate_sqlite_db "$custom_db"
    fi
  fi
}

migrate_legacy_binary
migrate_antigravity
migrate_codex
migrate_databases
