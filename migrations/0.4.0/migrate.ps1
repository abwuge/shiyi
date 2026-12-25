# Migrate from Shiyi <= 0.3.x (shiyi-hook.exe + HTTP MCP tokens in agent configs)
# to Shiyi >= 0.4.0 (unified `shiyi hook` + secret-free `shiyi mcp` stdio bridge).
$ErrorActionPreference = 'Stop'

$BinDir = if ($env:SHIYI_BIN_DIR) { $env:SHIYI_BIN_DIR } else { Join-Path $HOME '.local\bin' }
$ConfigDir = if ($env:SHIYI_CONFIG_DIR) { $env:SHIYI_CONFIG_DIR } else { Join-Path $HOME '.config\shiyi' }
$ShiyiBin = Join-Path $BinDir 'shiyi.exe'
$Utf8NoBom = [System.Text.UTF8Encoding]::new($false)

function Write-Utf8File {
    param([string]$Path, [string]$Content)
    $parent = Split-Path -Parent $Path
    if ($parent -and -not (Test-Path $parent)) {
        New-Item -ItemType Directory -Path $parent -Force | Out-Null
    }
    [System.IO.File]::WriteAllText($Path, $Content, $Utf8NoBom)
}

function Persist-ClientJsonIfMissing {
    param([string]$UrlVal, [string]$TokVal)
    if (-not $UrlVal) { return }
    $cfgPath = Join-Path $ConfigDir 'client.json'
    if (Test-Path $cfgPath) {
        try {
            $existing = Get-Content -Path $cfgPath -Raw | ConvertFrom-Json
            if ($existing.url) { return }
        } catch {
            # Overwrite malformed config
        }
    }
    $cleanUrl = ($UrlVal -replace '/mcp/*$', '').TrimEnd('/')
    $cfg = [ordered]@{ url = $cleanUrl }
    if ($TokVal) { $cfg['token'] = $TokVal }
    $cfg['namespace'] = 'default'
    Write-Utf8File -Path $cfgPath -Content (($cfg | ConvertTo-Json -Depth 4) + "`n")
    Write-Host "Migration 0.4.0: preserved remote credentials in $cfgPath"
}

$oldHook = Join-Path $BinDir 'shiyi-hook.exe'
if (Test-Path $oldHook) {
    Remove-Item -Path $oldHook -Force
    Write-Host "Migration 0.4.0: removed obsolete binary $oldHook"
}

# Migrate Antigravity plugin
$pluginDir = Join-Path $HOME '.gemini\config\plugins\shiyi'
if (Test-Path $pluginDir) {
    $hooksPath = Join-Path $pluginDir 'hooks.json'
    if (Test-Path $hooksPath) {
        $raw = [System.IO.File]::ReadAllText($hooksPath, $Utf8NoBom)
        if ($raw -match 'shiyi-hook') {
            $shiyiEsc = $ShiyiBin.Replace('\', '\\')
            $replacement = '\"' + $shiyiEsc + '\" hook'
            $updated = [regex]::Replace($raw, '(\\"[^"]*shiyi-hook(\.exe)?\\"|[^" ]*shiyi-hook(\.exe)?)', $replacement)
            Write-Utf8File -Path $hooksPath -Content $updated
            Write-Host "Migration 0.4.0: updated $hooksPath to use shiyi hook"
        }
    }

    $mcpPath = Join-Path $pluginDir 'mcp_config.json'
    if (Test-Path $mcpPath) {
        try {
            $mcp = Get-Content -Path $mcpPath -Raw | ConvertFrom-Json
            $srv = $mcp.mcpServers.shiyi
            if ($srv -and $srv.url -and -not $srv.command) {
                $oldTok = ''
                if ($srv.headers -and $srv.headers.Authorization -and ($srv.headers.Authorization -match '^Bearer\s+(.+)$')) {
                    $oldTok = $Matches[1]
                }
                Persist-ClientJsonIfMissing -UrlVal ([string]$srv.url) -TokVal $oldTok
                $newMcp = [ordered]@{
                    mcpServers = [ordered]@{
                        shiyi = [ordered]@{
                            command = $ShiyiBin
                            args    = @('mcp')
                        }
                    }
                } | ConvertTo-Json -Depth 6
                Write-Utf8File -Path $mcpPath -Content ($newMcp + "`n")
                Write-Host "Migration 0.4.0: switched $mcpPath from HTTP MCP to shiyi mcp stdio"
            }
        } catch {
            # Ignore unparseable mcp_config.json
        }
    }
}

# Migrate Codex hooks and config.toml
$codexDir = Join-Path $HOME '.codex'
if (Test-Path $codexDir) {
    $hooksPath = Join-Path $codexDir 'hooks.json'
    if (Test-Path $hooksPath) {
        $raw = [System.IO.File]::ReadAllText($hooksPath, $Utf8NoBom)
        if ($raw -match 'shiyi-hook') {
            $shiyiEsc = $ShiyiBin.Replace('\', '\\')
            $replacement = '\"' + $shiyiEsc + '\" hook'
            $updated = [regex]::Replace($raw, '(\\"[^"]*shiyi-hook(\.exe)?\\"|[^" ]*shiyi-hook(\.exe)?)', $replacement)
            Write-Utf8File -Path $hooksPath -Content $updated
            Write-Host "Migration 0.4.0: updated $hooksPath to use shiyi hook"
        }
    }

    $cfgToml = Join-Path $codexDir 'config.toml'
    if (Test-Path $cfgToml) {
        $lines = Get-Content -Path $cfgToml
        $inShiyi = $false
        $inHeaders = $false
        $oldUrl = ''
        $oldTok = ''
        foreach ($line in $lines) {
            if ($line -match '^\[mcp_servers\.shiyi\]') { $inShiyi = $true; $inHeaders = $false; continue }
            if ($line -match '^\[mcp_servers\.shiyi\.http_headers\]') { $inShiyi = $false; $inHeaders = $true; continue }
            if ($line -match '^\[') { $inShiyi = $false; $inHeaders = $false; continue }
            if ($inShiyi -and ($line -match '^\s*url\s*=\s*"([^"]*)"')) { $oldUrl = $Matches[1] }
            if ($inHeaders -and ($line -match '^\s*Authorization\s*=\s*"Bearer\s+([^"]*)"')) { $oldTok = $Matches[1] }
        }
        if ($oldUrl) {
            Persist-ClientJsonIfMissing -UrlVal $oldUrl -TokVal $oldTok
            $shiyiEsc = $ShiyiBin.Replace('\', '\\').Replace('"', '\"')
            $outLines = [System.Collections.Generic.List[string]]::new()
            $skip = $false
            foreach ($line in $lines) {
                if ($line -match '^\[mcp_servers\.shiyi\]') {
                    $outLines.Add('[mcp_servers.shiyi]')
                    $outLines.Add("command = `"$shiyiEsc`"")
                    $outLines.Add('args = ["mcp"]')
                    $skip = $true
                    continue
                }
                if ($line -match '^\[mcp_servers\.shiyi\.http_headers\]') {
                    $skip = $true
                    continue
                }
                if ($line -match '^\[') { $skip = $false }
                if (-not $skip) { $outLines.Add($line) }
            }
            Write-Utf8File -Path $cfgToml -Content (($outLines -join "`n") + "`n")
            Write-Host "Migration 0.4.0: switched [mcp_servers.shiyi] in $cfgToml to shiyi mcp stdio"
        }
    }
}

function Migrate-SqliteDb {
    param([string]$DbPath)
    if (-not $DbPath -or -not (Test-Path $DbPath)) { return }
    $py = Get-Command python3 -ErrorAction SilentlyContinue
    if (-not $py) { $py = Get-Command python -ErrorAction SilentlyContinue }
    if (-not $py) { return }
    $script = @'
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
        conn.executemany("INSERT INTO claims_new VALUES (" + ",".join(["?"] * 25) + ")", cleaned)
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
'@
    & $py.Source -c $script $DbPath
}

$clientCfg = Join-Path $ConfigDir 'client.json'
$remoteOnly = $false
$customDb = ''
if (Test-Path $clientCfg) {
    try {
        $parsedCfg = Get-Content -Path $clientCfg -Raw | ConvertFrom-Json
        if ($parsedCfg.url -and -not $parsedCfg.db_path) {
            $remoteOnly = $true
        }
        if ($parsedCfg.db_path) {
            $customDb = [string]$parsedCfg.db_path
        }
    } catch {
        # Ignore malformed client.json
    }
}
if (-not $remoteOnly) {
    Migrate-SqliteDb -DbPath (Join-Path $ConfigDir 'shiyi.db')
}
if ($env:SHIYI_DATA_DIR) {
    Migrate-SqliteDb -DbPath (Join-Path $env:SHIYI_DATA_DIR 'shiyi.db')
}
if ($customDb -and $customDb -ne (Join-Path $ConfigDir 'shiyi.db')) {
    Migrate-SqliteDb -DbPath $customDb
}

