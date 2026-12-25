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
