[CmdletBinding()]
param(
    [string]$Version = $(if ($env:SHIYI_VERSION) { $env:SHIYI_VERSION } else { '' }),
    [string]$BinDir = $(if ($env:SHIYI_BIN_DIR) { $env:SHIYI_BIN_DIR } else { Join-Path $HOME '.local\bin' }),
    [string]$ConfigDir = $(if ($env:SHIYI_CONFIG_DIR) { $env:SHIYI_CONFIG_DIR } else { Join-Path $HOME '.config\shiyi' }),
    [ValidateSet('', 'antigravity', 'codex')]
    [string]$Client = $(if ($env:SHIYI_CLIENT) { $env:SHIYI_CLIENT } else { '' }),
    [string]$Url = $(if ($env:SHIYI_URL) { $env:SHIYI_URL } else { '' }),
    [string]$Token = $(if ($env:SHIYI_TOKEN) { $env:SHIYI_TOKEN } else { '' }),
    [string]$Namespace = $(if ($env:SHIYI_NAMESPACE) { $env:SHIYI_NAMESPACE } else { 'default' }),
    [switch]$Local,
    [switch]$Server,
    [switch]$Force
)

$ErrorActionPreference = 'Stop'
$Repo = if ($env:SHIYI_REPO) { $env:SHIYI_REPO } else { 'abwuge/shiyi' }
$Utf8NoBom = [System.Text.UTF8Encoding]::new($false)

function Write-Utf8File {
    param([string]$Path, [string]$Content)
    $parent = Split-Path -Parent $Path
    if ($parent -and -not (Test-Path $parent)) {
        New-Item -ItemType Directory -Path $parent -Force | Out-Null
    }
    [System.IO.File]::WriteAllText($Path, $Content, $Utf8NoBom)
}

function Resolve-ShiyiVersion {
    if ($Version) {
        return $Version
    }
    $atom = (Invoke-WebRequest -Uri "https://github.com/$Repo/releases.atom" -UseBasicParsing).Content
    if ($atom -match '/releases/tag/([^"<?&]+)') {
        return [string]$Matches[1]
    }
    throw "No GitHub Release found for $Repo. Pass -Version <tag> or build from source."
}

function Verify-Checksum {
    param([string]$ArchiveName, [string]$ArchivePath, [string]$SumsPath)
    $expected = $null
    foreach ($line in Get-Content -Path $SumsPath) {
        if ($line -match '^\s*([0-9a-fA-F]{64})\s+\*?(.+?)\s*$') {
            if ($Matches[2] -eq $ArchiveName) {
                $expected = $Matches[1].ToLowerInvariant()
                break
            }
        }
    }
    if (-not $expected) {
        throw "Checksum entry for $ArchiveName missing in SHA256SUMS.txt"
    }
    $actual = (Get-FileHash -Path $ArchivePath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actual -ne $expected) {
        throw "Checksum mismatch for ${ArchiveName}: expected $expected, got $actual"
    }
}

function Ensure-UserPath {
    param([string]$Dir)
    $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    $parts = @()
    if ($userPath) {
        $parts = $userPath.Split(';') | Where-Object { $_ -ne '' }
    }
    if ($parts -notcontains $Dir) {
        $newPath = ($parts + $Dir) -join ';'
        [Environment]::SetEnvironmentVariable('Path', $newPath, 'User')
        Write-Host "Added $Dir to user PATH (open a new shell if not picked up immediately)."
    }
    if (($env:Path.Split(';')) -notcontains $Dir) {
        $env:Path = "$Dir;$env:Path"
    }
}

if ($Local -and $PSBoundParameters.ContainsKey('Url')) {
    throw 'Use either -Local or -Url, not both.'
}
if ($Local) {
    $Url = ''
    $Token = ''
}

$cfgPath = Join-Path $ConfigDir 'client.json'
$cfgExists = Test-Path $cfgPath
$savedUrl = ''
$savedToken = ''
$savedNamespace = ''
$savedTimeoutMs = $null
if ($cfgExists) {
    try {
        $savedCfg = Get-Content -Path $cfgPath -Raw | ConvertFrom-Json
        if ($savedCfg.url) { $savedUrl = [string]$savedCfg.url }
        if ($savedCfg.token) { $savedToken = [string]$savedCfg.token }
        if ($savedCfg.namespace) { $savedNamespace = [string]$savedCfg.namespace }
        if ($null -ne $savedCfg.resolve_timeout_ms) { $savedTimeoutMs = $savedCfg.resolve_timeout_ms }
    } catch {
        # Ignore malformed existing client.json
    }
}

$reusedUrl = $false
$reusedToken = $false
if (-not $Local) {
    if (-not $Url -and $savedUrl) {
        $Url = $savedUrl
        $reusedUrl = $true
    }
    $urlNorm = $Url.TrimEnd('/')
    $savedUrlNorm = $savedUrl.TrimEnd('/')
    if (-not $Token -and $savedToken -and $urlNorm) {
        if ($urlNorm -eq $savedUrlNorm) {
            $Token = $savedToken
            $reusedToken = $true
        } elseif ($savedUrlNorm) {
            Write-Host "Note: Saved token in $cfgPath belongs to $savedUrlNorm; pass -Token for $urlNorm if required."
        }
    }
    if (-not $PSBoundParameters.ContainsKey('Namespace') -and -not $env:SHIYI_NAMESPACE -and $savedNamespace) {
        $Namespace = $savedNamespace
    }
    if ($reusedToken) {
        Write-Host "Reusing saved token for $urlNorm from $cfgPath"
    } elseif ($reusedUrl) {
        Write-Host "Reusing saved server URL $urlNorm from $cfgPath"
    }
}

$target = 'x86_64-pc-windows-msvc'
$tag = Resolve-ShiyiVersion
$archiveName = "shiyi-$target.zip"
$baseUrl = "https://github.com/$Repo/releases/download/$tag"

$tmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("shiyi-install-" + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $tmpDir -Force | Out-Null

try {
    Write-Host "Downloading Shiyi $tag ($target)..."
    $archivePath = Join-Path $tmpDir $archiveName
    $sumsPath = Join-Path $tmpDir 'SHA256SUMS.txt'
    Invoke-WebRequest -Uri "$baseUrl/$archiveName" -OutFile $archivePath
    Invoke-WebRequest -Uri "$baseUrl/SHA256SUMS.txt" -OutFile $sumsPath
    Verify-Checksum -ArchiveName $archiveName -ArchivePath $archivePath -SumsPath $sumsPath

    $extractDir = Join-Path $tmpDir 'extract'
    Expand-Archive -Path $archivePath -DestinationPath $extractDir -Force

    New-Item -ItemType Directory -Path $BinDir -Force | Out-Null
    foreach ($bin in @('shiyi.exe', 'shiyi-hook.exe', 'shiyid.exe')) {
        $src = Join-Path $extractDir $bin
        if (-not (Test-Path $src)) {
            throw "Expected binary '$bin' missing from archive"
        }
        Copy-Item -Path $src -Destination (Join-Path $BinDir $bin) -Force
    }
    Write-Host "Installed shiyi.exe, shiyi-hook.exe, and shiyid.exe to $BinDir"
    Ensure-UserPath -Dir $BinDir

    if ($Url) {
        $cleanUrl = $Url.TrimEnd('/')
        $savedCleanUrl = $savedUrl.TrimEnd('/')
        $effectiveSavedNs = if ($savedNamespace) { $savedNamespace } else { 'default' }
        if (-not $cfgExists -or ($cleanUrl -ne $savedCleanUrl) -or ($Token -ne $savedToken) -or ($Namespace -ne $effectiveSavedNs)) {
            $cfg = [ordered]@{ url = $cleanUrl }
            if ($Token) {
                $cfg['token'] = $Token
            }
            $cfg['namespace'] = $Namespace
            if ($null -ne $savedTimeoutMs) {
                $cfg['resolve_timeout_ms'] = $savedTimeoutMs
            }
            Write-Utf8File -Path $cfgPath -Content (($cfg | ConvertTo-Json -Depth 4) + "`n")
            Write-Host "Wrote remote client config to $cfgPath"
        }
    } elseif ($Local) {
        $cfg = [ordered]@{
            db_path   = (Join-Path $ConfigDir 'shiyi.db')
            namespace = $Namespace
        }
        Write-Utf8File -Path $cfgPath -Content (($cfg | ConvertTo-Json -Depth 4) + "`n")
        Write-Host "Wrote local SQLite client config to $cfgPath"
    } elseif ($Token) {
        Write-Warning "Token was provided without -Url and no saved URL exists in $cfgPath; token was not written."
    }

    $hookBin = Join-Path $BinDir 'shiyi-hook.exe'

    if ($Client -eq 'antigravity') {
        $pluginDir = Join-Path $HOME '.gemini\config\plugins\shiyi'
        New-Item -ItemType Directory -Path $pluginDir -Force | Out-Null

        $pluginJson = [ordered]@{
            name   = 'shiyi'
            author = [ordered]@{ name = 'Hanxun Wu' }
        } | ConvertTo-Json -Depth 4
        Write-Utf8File -Path (Join-Path $pluginDir 'plugin.json') -Content ($pluginJson + "`n")

        $hooksJson = [ordered]@{
            'shiyi-memory' = [ordered]@{
                SessionStart  = @([ordered]@{ type = 'command'; command = "`"$hookBin`" SessionStart"; timeout = 5 })
                PreInvocation = @([ordered]@{ type = 'command'; command = "`"$hookBin`" PreInvocation"; timeout = 5 })
                PreToolUse    = @([ordered]@{ matcher = '*'; hooks = @([ordered]@{ type = 'command'; command = "`"$hookBin`" PreToolUse"; timeout = 5 }) })
                PostToolUse   = @([ordered]@{ matcher = '*'; hooks = @([ordered]@{ type = 'command'; command = "`"$hookBin`" PostToolUse"; timeout = 5 }) })
                Stop          = @([ordered]@{ type = 'command'; command = "`"$hookBin`" Stop"; timeout = 5 })
            }
        } | ConvertTo-Json -Depth 8
        Write-Utf8File -Path (Join-Path $pluginDir 'hooks.json') -Content ($hooksJson + "`n")

        $skillDir = Join-Path $pluginDir 'skills\shiyi-memory-organize'
        New-Item -ItemType Directory -Path $skillDir -Force | Out-Null
        $shiyiBin = Join-Path $BinDir 'shiyi.exe'
        $skillText = ((& $shiyiBin skill) -join "`n") + "`n"
        Write-Utf8File -Path (Join-Path $skillDir 'SKILL.md') -Content $skillText

        $serverCfg = [ordered]@{
            command = $shiyiBin
            args    = @('mcp')
        }
        $mcpJson = [ordered]@{ mcpServers = [ordered]@{ shiyi = $serverCfg } } | ConvertTo-Json -Depth 6
        Write-Utf8File -Path (Join-Path $pluginDir 'mcp_config.json') -Content ($mcpJson + "`n")
        Write-Host "Configured Antigravity plugin in $pluginDir"
    } elseif ($Client -eq 'codex') {
        $codexDir = Join-Path $HOME '.codex'
        New-Item -ItemType Directory -Path $codexDir -Force | Out-Null
        $hooksPath = Join-Path $codexDir 'hooks.json'

        if ((Test-Path $hooksPath) -and -not $Force -and -not (Select-String -Path $hooksPath -Pattern 'shiyi-hook' -Quiet)) {
            Write-Warning "Skipped $hooksPath because it already exists without Shiyi hooks (pass -Force to overwrite)."
        } else {
            $codexHooks = [ordered]@{
                description = 'Shiyi (拾遗) proactive memory hooks for OpenAI Codex'
                hooks       = [ordered]@{
                    SessionStart     = @([ordered]@{ hooks = @([ordered]@{ type = 'command'; command = "`"$hookBin`" --host codex SessionStart"; timeout = 5 }) })
                    UserPromptSubmit = @([ordered]@{ hooks = @([ordered]@{ type = 'command'; command = "`"$hookBin`" --host codex UserPromptSubmit"; timeout = 5 }) })
                    PreToolUse       = @([ordered]@{ hooks = @([ordered]@{ type = 'command'; command = "`"$hookBin`" --host codex PreToolUse"; timeout = 5; includeWorkspaceRoots = $true }) })
                    PostToolUse      = @([ordered]@{ hooks = @([ordered]@{ type = 'command'; command = "`"$hookBin`" --host codex PostToolUse"; timeout = 5; includeWorkspaceRoots = $true }) })
                    Stop             = @([ordered]@{ hooks = @([ordered]@{ type = 'command'; command = "`"$hookBin`" --host codex Stop"; timeout = 5 }) })
                }
            } | ConvertTo-Json -Depth 8
            Write-Utf8File -Path $hooksPath -Content ($codexHooks + "`n")
            Write-Host "Configured Codex hooks in $hooksPath"
        }

        $skillDir = Join-Path $codexDir 'skills\shiyi-memory-organize'
        New-Item -ItemType Directory -Path $skillDir -Force | Out-Null
        $shiyiBin = Join-Path $BinDir 'shiyi.exe'
        $skillText = ((& $shiyiBin skill) -join "`n") + "`n"
        Write-Utf8File -Path (Join-Path $skillDir 'SKILL.md') -Content $skillText
        Write-Host "Installed Codex memory-organize skill in $skillDir"

        $cfgToml = Join-Path $codexDir 'config.toml'
        if ((Test-Path $cfgToml) -and (Select-String -Path $cfgToml -Pattern '^\[mcp_servers\.shiyi\]' -Quiet)) {
            Write-Host "Codex MCP entry [mcp_servers.shiyi] already exists in $cfgToml; left unchanged."
        } else {
            $shiyiBinEsc = $shiyiBin.Replace('\', '\\').Replace('"', '\"')
            $block = "`n[mcp_servers.shiyi]`ncommand = `"$shiyiBinEsc`"`nargs = [`"mcp`"]`n"
            $existing = if (Test-Path $cfgToml) { [System.IO.File]::ReadAllText($cfgToml, $Utf8NoBom) } else { '' }
            Write-Utf8File -Path $cfgToml -Content ($existing + $block)
            Write-Host "Added [mcp_servers.shiyi] (stdio bridge via shiyi mcp) to $cfgToml"
        }
    }

    if ($Server) {
        $envPath = Join-Path $ConfigDir 'server.env'
        if (Test-Path $envPath) {
            Write-Host "Server env already exists at $envPath; left unchanged."
        } else {
            $initOut = (& (Join-Path $BinDir 'shiyid.exe') init) -join "`n"
            $template = @"
$initOut
# SHIYI_PUBLIC_BASE_URL=https://shiyi.example.com
# SHIYI_TRUST_PROXY=true
# SHIYI_EMBEDDING_URL=https://generativelanguage.googleapis.com/v1beta/openai/embeddings
# SHIYI_EMBEDDING_API_KEY=
# SHIYI_EMBEDDING_MODEL=gemini-embedding-2
"@
            Write-Utf8File -Path $envPath -Content ($template + "`n")
            Write-Host "Generated server credentials in $envPath"
        }
        Write-Host "Run Docker: docker run -d --name shiyid --env-file `"$envPath`" -p 7420:7420 -v shiyi-data:/var/lib/shiyi ghcr.io/$Repo"
    }
} finally {
    if (Test-Path $tmpDir) {
        Remove-Item -Path $tmpDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}
