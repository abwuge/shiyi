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
$codexDir = if ($env:CODEX_HOME) { $env:CODEX_HOME } else { Join-Path $HOME '.codex' }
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

function Write-Utf8FileIfChanged {
    param([string]$Path, [string]$Content)
    if (Test-Path $Path) {
        try {
            $existing = [System.IO.File]::ReadAllText($Path, $Utf8NoBom)
            if ($existing -ceq $Content) {
                return $false
            }
        } catch {
            # Overwrite unreadable file
        }
    }
    Write-Utf8File -Path $Path -Content $Content
    return $true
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

function Normalize-Version {
    param([string]$Ver)
    $v = ($Ver -replace '^v', '')
    $v = ($v -split '-', 2)[0]
    return $v.Trim()
}

function Compare-SemVer {
    param([string]$A, [string]$B)
    $pa = (Normalize-Version $A).Split('.')
    $pb = (Normalize-Version $B).Split('.')
    $n = [Math]::Max($pa.Length, $pb.Length)
    for ($i = 0; $i -lt $n; $i++) {
        $va = if ($i -lt $pa.Length -and $pa[$i] -match '^\d+$') { [int]$pa[$i] } else { 0 }
        $vb = if ($i -lt $pb.Length -and $pb[$i] -match '^\d+$') { [int]$pb[$i] } else { 0 }
        if ($va -lt $vb) { return -1 }
        if ($va -gt $vb) { return 1 }
    }
    return 0
}

function Test-VersionUpToDate {
    param([string]$InstalledVer, [string]$TargetTagVer, [bool]$ExplicitVersion)
    if (-not $InstalledVer) { return $false }
    if ($InstalledVer -eq $TargetTagVer) { return $true }
    if (-not $ExplicitVersion -and (Compare-SemVer $TargetTagVer $InstalledVer) -lt 0) {
        return $true
    }
    return $false
}

function Detect-BinaryVersion {
    param([string]$ExePath)
    if (Test-Path $ExePath) {
        try {
            $out = (& $ExePath --version 2>$null | Select-Object -First 1)
            if ($out -and ($out -match '^\S+\s+v?(\S+)')) {
                $v = $Matches[1]
                if ($v -and $v -ne '0.0.0-dev') { return $v }
            }
        } catch {}
    }
    return ''
}

function Detect-BinaryMode {
    param([string]$ExePath)
    if (Test-Path $ExePath) {
        try {
            $out = (& $ExePath --version 2>$null | Select-Object -First 1)
            if ($out -match '\(local\)') { return 'local' }
            if ($out -match '\(remote\)') { return 'remote' }
        } catch {}
    }
    return ''
}

function Get-BlockedExecutionReason {
    param([System.Exception]$Exception)
    $ex = $Exception
    while ($null -ne $ex) {
        if ($ex -is [System.ComponentModel.Win32Exception]) {
            switch ($ex.NativeErrorCode) {
                4551 { return 'app_control' }
                1260 { return 'group_policy' }
                225  { return 'antivirus' }
            }
        }
        $msg = [string]$ex.Message
        if ($msg -match 'Application Control|Code Integrity') { return 'app_control' }
        if ($msg -match 'blocked by group policy') { return 'group_policy' }
        if ($msg -match 'virus or potentially unwanted') { return 'antivirus' }
        $ex = $ex.InnerException
    }
    return ''
}

function Invoke-Shiyi {
    param(
        [string]$ExePath,
        [string[]]$Arguments
    )
    try {
        & $ExePath @Arguments
    } catch {
        $reason = Get-BlockedExecutionReason -Exception $_.Exception
        if ($reason) {
            $detail = switch ($reason) {
                'app_control' {
                    @(
                        "Windows Application Control blocked '$ExePath' (prebuilt Shiyi Windows binaries are currently unsigned; no code-signing certificate has been obtained yet).",
                        "On Windows 11, Smart App Control blocks unsigned executables and does not support per-app or Defender exclusions.",
                        "Options:",
                        "  - Personal PC: open Windows Security -> App & browser control -> Smart App Control settings and turn it Off, then re-run this installer to complete setup.",
                        "  - Managed/work PC: ask your IT administrator to allowlist '$ExePath' in App Control / WDAC policy, then re-run this installer.",
                        "  - Alternative: build from source locally or run the Linux client inside WSL."
                    ) -join "`n"
                }
                'group_policy' {
                    @(
                        "Windows Group Policy / AppLocker blocked '$ExePath' (prebuilt Shiyi Windows binaries are currently unsigned; no code-signing certificate has been obtained yet).",
                        "Ask your system administrator to allowlist '$ExePath' (or build from source / run the Linux client inside WSL), then re-run this installer to complete setup."
                    ) -join "`n"
                }
                'antivirus' {
                    @(
                        "Windows security / antivirus blocked '$ExePath' (prebuilt Shiyi Windows binaries are currently unsigned; no code-signing certificate has been obtained yet).",
                        "Allow '$ExePath' in your security settings (the archive SHA-256 checksum was already verified against SHA256SUMS.txt), then re-run this installer to complete setup."
                    ) -join "`n"
                }
            }
            throw $detail
        }
        throw
    }
}

function Detect-InstalledVersion {
    $v = Detect-BinaryVersion -ExePath (Join-Path $BinDir 'shiyi.exe')
    if ($v) { return $v }
    $verFile = Join-Path $ConfigDir 'installed-version'
    if (Test-Path $verFile) {
        $v = (Get-Content -Path $verFile -Raw).Trim() -replace '^v', ''
        if ($v) { return $v }
    }
    return ''
}

function Record-InstalledVersion {
    param([string]$Ver)
    $clean = ($Ver -replace '^v', '').Trim()
    if ($clean) {
        Write-Utf8File -Path (Join-Path $ConfigDir 'installed-version') -Content ($clean + "`n")
    }
}

function Test-AntigravityInstalled {
    $pluginDir = Join-Path $HOME '.gemini\config\plugins\shiyi'
    return (
        (Test-Path (Join-Path $pluginDir 'plugin.json')) -or
        (Test-Path (Join-Path $pluginDir 'hooks.json')) -or
        (Test-Path (Join-Path $pluginDir 'mcp_config.json')) -or
        (Test-Path (Join-Path $pluginDir 'skills\shiyi-memory-organize\SKILL.md'))
    )
}

function Test-CodexInstalled {
    $hooksPath = Join-Path $codexDir 'hooks.json'
    if ((Test-Path $hooksPath) -and (Select-String -Path $hooksPath -Pattern 'shiyi(?:\.exe)?(?:\\")? hook' -Quiet)) {
        return $true
    }
    if (Test-Path (Join-Path $codexDir 'skills\shiyi-memory-organize\SKILL.md')) {
        return $true
    }
    $cfgToml = Join-Path $codexDir 'config.toml'
    if ((Test-Path $cfgToml) -and (Select-String -Path $cfgToml -Pattern '^\[mcp_servers\.shiyi\]' -Quiet)) {
        return $true
    }
    return $false
}

function Configure-Antigravity {
    param([string]$ShiyiBin, [switch]$AutoUpdate)
    $pluginDir = Join-Path $HOME '.gemini\config\plugins\shiyi'
    $changed = $false

    $pluginJson = ([ordered]@{
        name   = 'shiyi'
        author = [ordered]@{ name = 'Hanxun Wu' }
    } | ConvertTo-Json -Depth 4) + "`n"
    if (Write-Utf8FileIfChanged -Path (Join-Path $pluginDir 'plugin.json') -Content $pluginJson) { $changed = $true }

    $hooksJson = ([ordered]@{
        'shiyi-memory' = [ordered]@{
            SessionStart  = @([ordered]@{ type = 'command'; command = "`"$ShiyiBin`" hook SessionStart"; timeout = 5 })
            PreInvocation = @([ordered]@{ type = 'command'; command = "`"$ShiyiBin`" hook PreInvocation"; timeout = 5 })
            PreToolUse    = @([ordered]@{ matcher = '*'; hooks = @([ordered]@{ type = 'command'; command = "`"$ShiyiBin`" hook PreToolUse"; timeout = 5 }) })
            PostToolUse   = @([ordered]@{ matcher = '*'; hooks = @([ordered]@{ type = 'command'; command = "`"$ShiyiBin`" hook PostToolUse"; timeout = 5 }) })
        }
    } | ConvertTo-Json -Depth 8) + "`n"
    if (Write-Utf8FileIfChanged -Path (Join-Path $pluginDir 'hooks.json') -Content $hooksJson) { $changed = $true }

    $skillLines = Invoke-Shiyi -ExePath $ShiyiBin -Arguments @('skill')
    if ($LASTEXITCODE -ne 0) { throw "'$ShiyiBin skill' exited with code $LASTEXITCODE" }
    $skillText = ($skillLines -join "`n") + "`n"
    if (Write-Utf8FileIfChanged -Path (Join-Path $pluginDir 'skills\shiyi-memory-organize\SKILL.md') -Content $skillText) { $changed = $true }

    $serverCfg = [ordered]@{
        command = $ShiyiBin
        args    = @('mcp')
    }
    $mcpJson = ([ordered]@{ mcpServers = [ordered]@{ shiyi = $serverCfg } } | ConvertTo-Json -Depth 6) + "`n"
    if (Write-Utf8FileIfChanged -Path (Join-Path $pluginDir 'mcp_config.json') -Content $mcpJson) { $changed = $true }

    if ($changed) {
        if ($AutoUpdate) {
            Write-Host "Updated Antigravity plugin in $pluginDir"
        } else {
            Write-Host "Configured Antigravity plugin in $pluginDir"
        }
    } else {
        Write-Host "Antigravity plugin in $pluginDir is already up to date."
    }
}

function Configure-Codex {
    param([string]$ShiyiBin, [switch]$AutoUpdate)
    New-Item -ItemType Directory -Path $codexDir -Force | Out-Null
    $hooksPath = Join-Path $codexDir 'hooks.json'
    $changed = $false

    if ((Test-Path $hooksPath) -and -not $Force -and -not (Select-String -Path $hooksPath -Pattern 'shiyi(?:\.exe)?(?:\\")? hook' -Quiet)) {
        if (-not $AutoUpdate) {
            Write-Warning "Skipped $hooksPath because it already exists without Shiyi hooks (pass -Force to overwrite)."
        }
    } else {
        $codexHooks = ([ordered]@{
            description = 'Shiyi proactive memory hooks for OpenAI Codex'
            hooks       = [ordered]@{
                SessionStart     = @([ordered]@{ hooks = @([ordered]@{ type = 'command'; command = "`"$ShiyiBin`" hook --host codex SessionStart"; timeout = 5 }) })
                UserPromptSubmit = @([ordered]@{ hooks = @([ordered]@{ type = 'command'; command = "`"$ShiyiBin`" hook --host codex UserPromptSubmit"; timeout = 5 }) })
                PreToolUse       = @([ordered]@{ hooks = @([ordered]@{ type = 'command'; command = "`"$ShiyiBin`" hook --host codex PreToolUse"; timeout = 5; includeWorkspaceRoots = $true }) })
                PostToolUse      = @([ordered]@{ hooks = @([ordered]@{ type = 'command'; command = "`"$ShiyiBin`" hook --host codex PostToolUse"; timeout = 5; includeWorkspaceRoots = $true }) })
            }
        } | ConvertTo-Json -Depth 8) + "`n"
        if (Write-Utf8FileIfChanged -Path $hooksPath -Content $codexHooks) {
            $changed = $true
            if (-not $AutoUpdate) {
                Write-Host "Configured Codex hooks in $hooksPath"
            }
        }
    }

    $skillDir = Join-Path $codexDir 'skills\shiyi-memory-organize'
    $skillLines = Invoke-Shiyi -ExePath $ShiyiBin -Arguments @('skill')
    if ($LASTEXITCODE -ne 0) { throw "'$ShiyiBin skill' exited with code $LASTEXITCODE" }
    $skillText = ($skillLines -join "`n") + "`n"
    if (Write-Utf8FileIfChanged -Path (Join-Path $skillDir 'SKILL.md') -Content $skillText) {
        $changed = $true
        if (-not $AutoUpdate) {
            Write-Host "Installed Codex memory-organize skill in $skillDir"
        }
    }

    $cfgToml = Join-Path $codexDir 'config.toml'
    if ((Test-Path $cfgToml) -and (Select-String -Path $cfgToml -Pattern '^\[mcp_servers\.shiyi\]' -Quiet)) {
        if (-not $AutoUpdate) {
            Write-Host "Codex MCP entry [mcp_servers.shiyi] already exists in $cfgToml; left unchanged."
        }
    } else {
        $shiyiBinEsc = $ShiyiBin.Replace('\', '\\').Replace('"', '\"')
        $block = "`n[mcp_servers.shiyi]`ncommand = `"$shiyiBinEsc`"`nargs = [`"mcp`"]`n"
        $existing = if (Test-Path $cfgToml) { [System.IO.File]::ReadAllText($cfgToml, $Utf8NoBom) } else { '' }
        Write-Utf8File -Path $cfgToml -Content ($existing + $block)
        $changed = $true
        if (-not $AutoUpdate) {
            Write-Host "Added [mcp_servers.shiyi] (stdio bridge via shiyi mcp) to $cfgToml"
        }
    }

    if ($AutoUpdate) {
        if ($changed) {
            Write-Host "Updated Codex integration in $codexDir"
        } else {
            Write-Host "Codex integration in $codexDir is already up to date."
        }
    } elseif (-not $changed) {
        Write-Host "Codex integration in $codexDir is already up to date."
    }
}

function Confirm-CodexHooks {
    param([string]$ShiyiBin)
    Invoke-Shiyi -ExePath $ShiyiBin -Arguments @('hooks', 'check')
    if ($LASTEXITCODE -ne 1) { return }
    if ($env:CI -or [Console]::IsInputRedirected -or [Console]::IsOutputRedirected) {
        Write-Host 'Run shiyi hooks trust to approve the installed Shiyi commands.'
        return
    }
    if ((Read-Host "Trust Codex hooks for ${ShiyiBin}? [y/N]") -in 'y', 'yes') {
        Invoke-Shiyi -ExePath $ShiyiBin -Arguments @('hooks', 'trust')
    }
}

function Update-InstalledClients {
    param([string]$ShiyiBin)
    if (-not (Test-Path $ShiyiBin)) { return }
    if ($Client -ne 'antigravity' -and (Test-AntigravityInstalled)) {
        Configure-Antigravity -ShiyiBin $ShiyiBin -AutoUpdate
    }
    if ($Client -ne 'codex' -and (Test-CodexInstalled)) {
        Configure-Codex -ShiyiBin $ShiyiBin -AutoUpdate
    }
}

function Fetch-MigrationFile {
    param([string]$Tag, [string]$RelPath, [string]$Dest)
    $localDir = ''
    if ($env:SHIYI_MIGRATIONS_DIR -and (Test-Path (Join-Path $env:SHIYI_MIGRATIONS_DIR 'manifest.txt'))) {
        $localDir = $env:SHIYI_MIGRATIONS_DIR
    } elseif ($PSScriptRoot) {
        $cand = Join-Path (Split-Path -Parent $PSScriptRoot) 'migrations'
        if (Test-Path (Join-Path $cand 'manifest.txt')) { $localDir = $cand }
    }
    if ($localDir) {
        $src = Join-Path $localDir $RelPath
        if (Test-Path $src) {
            Copy-Item -Path $src -Destination $Dest -Force
            return $true
        }
    }
    $ref = if ($env:SHIYI_REF) { $env:SHIYI_REF } else { $Tag }
    try {
        Invoke-WebRequest -Uri "https://raw.githubusercontent.com/$Repo/$ref/migrations/$RelPath" -OutFile $Dest -UseBasicParsing
        return $true
    } catch {
        return $false
    }
}

function Invoke-UpgradeStop {
    param([string]$StopTag, [string]$TmpDir)
    $hopDepth = if ($env:SHIYI_HOP_DEPTH -match '^\d+$') { [int]$env:SHIYI_HOP_DEPTH } else { 0 }
    if ($hopDepth -ge 10) {
        throw "Upgrade stop hop limit exceeded while relaying to $StopTag"
    }
    Write-Host "Upgrading through required stop $StopTag before continuing..."
    $stopScript = if ($env:SHIYI_RELAY_SCRIPT) {
        $env:SHIYI_RELAY_SCRIPT
    } else {
        $dest = Join-Path $TmpDir "install-$StopTag.ps1"
        Invoke-WebRequest -Uri "https://raw.githubusercontent.com/$Repo/$StopTag/scripts/install.ps1" -OutFile $dest -UseBasicParsing
        $dest
    }
    $prevDepth = $env:SHIYI_HOP_DEPTH
    $prevBin = $env:SHIYI_BIN_DIR
    $prevCfg = $env:SHIYI_CONFIG_DIR
    try {
        $env:SHIYI_HOP_DEPTH = [string]($hopDepth + 1)
        $env:SHIYI_BIN_DIR = $BinDir
        $env:SHIYI_CONFIG_DIR = $ConfigDir
        & ([scriptblock]::Create([System.IO.File]::ReadAllText((Resolve-Path $stopScript).ProviderPath))) -Version $StopTag
    } finally {
        $env:SHIYI_HOP_DEPTH = $prevDepth
        $env:SHIYI_BIN_DIR = $prevBin
        $env:SHIYI_CONFIG_DIR = $prevCfg
    }
}

function Invoke-UpgradeStops {
    param([string]$ManifestPath, [string]$FromVer, [string]$ToVer, [string]$TmpDir)
    if (-not (Test-Path $ManifestPath)) { return }
    foreach ($line in Get-Content -Path $ManifestPath) {
        $t = $line.Trim()
        if (-not $t -or $t.StartsWith('#')) { continue }
        $parts = $t -split '\s+'
        if ($parts[0] -eq 'stop' -and $parts.Length -ge 3) {
            $epochVer = $parts[1]
            $stopTag = $parts[2]
            $stopVer = Normalize-Version $stopTag
            if ((Compare-SemVer $FromVer $stopVer) -lt 0 -and (Compare-SemVer $ToVer $epochVer) -ge 0) {
                Invoke-UpgradeStop -StopTag $stopTag -TmpDir $TmpDir
                $FromVer = Detect-InstalledVersion
                if (-not $FromVer -or (Compare-SemVer $FromVer $stopVer) -lt 0) {
                    throw "Upgrade stop $stopTag did not advance installed version (current: $FromVer)"
                }
            }
        }
    }
}

function Invoke-Migrations {
    param([string]$ManifestPath, [string]$Tag, [string]$FromVer, [string]$ToVer, [string]$TmpDir)
    if (-not (Test-Path $ManifestPath)) { return }
    foreach ($line in Get-Content -Path $ManifestPath) {
        $t = $line.Trim()
        if (-not $t -or $t.StartsWith('#')) { continue }
        $parts = $t -split '\s+'
        if ($parts[0] -eq 'migrate' -and $parts.Length -ge 2) {
            $migVer = $parts[1]
            if ((Compare-SemVer $FromVer $migVer) -lt 0 -and (Compare-SemVer $ToVer $migVer) -ge 0) {
                $migScript = Join-Path $TmpDir "migrate-$migVer.ps1"
                if (-not (Fetch-MigrationFile -Tag $Tag -RelPath "$migVer/migrate.ps1" -Dest $migScript)) {
                    throw "Migration script migrations/$migVer/migrate.ps1 not found for $Tag"
                }
                Write-Host "Running compatibility migration $migVer ($FromVer -> $ToVer)..."
                $env:SHIYI_BIN_DIR = $BinDir
                $env:SHIYI_CONFIG_DIR = $ConfigDir
                $env:SHIYI_FROM_VERSION = $FromVer
                $env:SHIYI_TO_VERSION = $ToVer
                & ([scriptblock]::Create([System.IO.File]::ReadAllText((Resolve-Path $migScript).ProviderPath)))
            }
        }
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

$updateBin = $env:SHIYI_UPDATE_EXE
if ($updateBin) {
    $Version = ''
    $BinDir = Split-Path -Parent $updateBin
    $mode = Detect-BinaryMode -ExePath $updateBin
    if (-not $mode) { throw "Cannot determine the client mode of $updateBin" }
    $Local = $mode -eq 'local'
}

$localExplicit = [bool]$Local
$urlSet = $PSBoundParameters.ContainsKey('Url')
$tokenSet = $PSBoundParameters.ContainsKey('Token')
$namespaceSet = $PSBoundParameters.ContainsKey('Namespace') -or [bool]$env:SHIYI_NAMESPACE
$explicitVersion = [bool]$Version

if ($Local -and $urlSet) {
    throw 'Use either -Local or -Url, not both.'
}
if ($Local) {
    $Url = ''
    $Token = ''
}

if ($Server) {
    throw "Prebuilt shiyid server binaries are only published for Linux (x86_64/aarch64). On Windows, set SHIYI_API_TOKEN and run Docker: docker run -d --name shiyid -e SHIYI_API_TOKEN -p 7420:7420 -v shiyi-data:/var/lib/shiyi ghcr.io/$Repo"
}

if (-not $updateBin -and -not $Local -and -not $Url) {
    $preCfgPath = Join-Path $ConfigDir 'client.json'
    if (Test-Path $preCfgPath) {
        try {
            $preCfg = Get-Content -Path $preCfgPath -Raw | ConvertFrom-Json
            if (-not $preCfg.url -and $preCfg.db_path) { $Local = $true }
        } catch {}
    }
    if (-not $Local) {
        if ((Detect-BinaryMode -ExePath (Join-Path $BinDir 'shiyi.exe')) -eq 'local') {
            $Local = $true
        }
    }
}

$target = 'x86_64-pc-windows-msvc'
$tag = Resolve-ShiyiVersion
$tagVer = ($tag -replace '^v', '').Trim()
$targetVer = Normalize-Version $tag
$installedVer = if (-not $updateBin) { Detect-InstalledVersion }
$archiveName = if ($Local) { "shiyi-local-$target.zip" } else { "shiyi-$target.zip" }
$baseUrl = "https://github.com/$Repo/releases/download/$tag"
$shiyiBin = if ($updateBin) { $updateBin } else { Join-Path $BinDir 'shiyi.exe' }
$clientBinUpdated = $false

$tmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("shiyi-install-" + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $tmpDir -Force | Out-Null

try {
    $manifestPath = ''
    if ($installedVer -and (Compare-SemVer $installedVer $targetVer) -lt 0) {
        $candManifest = Join-Path $tmpDir 'manifest.txt'
        if (Fetch-MigrationFile -Tag $tag -RelPath 'manifest.txt' -Dest $candManifest) {
            $manifestPath = $candManifest
            Invoke-UpgradeStops -ManifestPath $manifestPath -FromVer $installedVer -ToVer $targetVer -TmpDir $tmpDir
            $installedVer = Detect-InstalledVersion
        }
    }

    $wantMode = if ($Local) { 'local' } else { 'remote' }
    $curBinVer = Detect-BinaryVersion -ExePath $shiyiBin
    $curBinMode = Detect-BinaryMode -ExePath $shiyiBin

    if (-not $Force -and ($curBinMode -eq $wantMode) -and (Test-VersionUpToDate -InstalledVer $curBinVer -TargetTagVer $tagVer -ExplicitVersion $explicitVersion)) {
        Write-Host "shiyi.exe is already up to date ($curBinVer, $curBinMode); skipping download."
    } else {
        Write-Host "Downloading Shiyi $tag ($target)..."
        $archivePath = Join-Path $tmpDir $archiveName
        $sumsPath = Join-Path $tmpDir 'SHA256SUMS.txt'
        Invoke-WebRequest -Uri "$baseUrl/$archiveName" -OutFile $archivePath -UseBasicParsing
        Invoke-WebRequest -Uri "$baseUrl/SHA256SUMS.txt" -OutFile $sumsPath -UseBasicParsing
        Verify-Checksum -ArchiveName $archiveName -ArchivePath $archivePath -SumsPath $sumsPath

        $extractDir = Join-Path $tmpDir 'extract'
        Expand-Archive -Path $archivePath -DestinationPath $extractDir -Force

        New-Item -ItemType Directory -Path $BinDir -Force | Out-Null
        $src = Join-Path $extractDir 'shiyi.exe'
        if (-not (Test-Path $src)) {
            throw "Expected binary 'shiyi.exe' missing from archive"
        }
        if ($updateBin) {
            # Windows locks a running executable. Rename it before installing the new file.
            $stage = "$shiyiBin.$([Guid]::NewGuid()).tmp"
            $old = "$stage.old"
            try {
                [IO.File]::Copy($src, $stage)
                [IO.File]::Move($shiyiBin, $old)
                try { [IO.File]::Move($stage, $shiyiBin) }
                catch {
                    [IO.File]::Move($old, $shiyiBin)
                    throw
                }
                # The updater still has the old image open until this script returns.
                try { [IO.File]::Delete($old) }
                catch {
                    $env:SHIYI_OLD_IMAGE = $old
                    $cleanup = 'for ($i=0; $i -lt 30; $i++) { Start-Sleep 1; try { [IO.File]::Delete($env:SHIYI_OLD_IMAGE); break } catch {} }'
                    Start-Process powershell.exe -WindowStyle Hidden -ArgumentList '-NoProfile', '-NonInteractive', '-Command', $cleanup
                }
            } finally {
                Remove-Item -LiteralPath $stage -Force -ErrorAction SilentlyContinue
            }
            Invoke-Shiyi -ExePath $shiyiBin -Arguments @('--version') | Out-Null
            if ($LASTEXITCODE -ne 0) {
                throw "'$shiyiBin --version' exited with code $LASTEXITCODE"
            }
            Write-Host "Updated $shiyiBin to $tag. Restart running processes to use it."
            return
        }
        Copy-Item -Path $src -Destination $shiyiBin -Force
        if ($Local) {
            Write-Host "Installed standalone local shiyi.exe to $BinDir"
        } else {
            Write-Host "Installed remote client shiyi.exe to $BinDir"
        }
        $clientBinUpdated = $true
        Ensure-UserPath -Dir $BinDir
    }

    if ($updateBin) { return }

    if ($manifestPath -and $installedVer -and (Compare-SemVer $installedVer $targetVer) -lt 0) {
        Invoke-Migrations -ManifestPath $manifestPath -Tag $tag -FromVer $installedVer -ToVer $targetVer -TmpDir $tmpDir
    }

    if ($clientBinUpdated -or $Client -or $urlSet -or $tokenSet -or $namespaceSet -or $localExplicit -or $Url -or $Token) {
        $cfgPath = Join-Path $ConfigDir 'client.json'
        $cfgExists = Test-Path $cfgPath
        $savedUrl = ''
        $savedToken = ''
        $savedNamespace = ''
        $savedDb = ''
        $savedTimeoutMs = $null
        if ($cfgExists) {
            try {
                $savedCfg = Get-Content -Path $cfgPath -Raw | ConvertFrom-Json
                if ($savedCfg.url) { $savedUrl = [string]$savedCfg.url }
                if ($savedCfg.token) { $savedToken = [string]$savedCfg.token }
                if ($savedCfg.namespace) { $savedNamespace = [string]$savedCfg.namespace }
                if ($savedCfg.db_path) { $savedDb = [string]$savedCfg.db_path }
                if ($null -ne $savedCfg.resolve_timeout_ms) { $savedTimeoutMs = $savedCfg.resolve_timeout_ms }
            } catch {
                # Ignore malformed existing client.json
            }
        }

        if (-not $namespaceSet -and $savedNamespace) {
            $Namespace = $savedNamespace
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
            if ($reusedToken) {
                Write-Host "Reusing saved token for $urlNorm from $cfgPath"
            } elseif ($reusedUrl) {
                Write-Host "Reusing saved server URL $urlNorm from $cfgPath"
            }
        }

        $effectiveSavedNs = if ($savedNamespace) { $savedNamespace } else { 'default' }
        if ($Url) {
            $cleanUrl = $Url.TrimEnd('/')
            $savedCleanUrl = $savedUrl.TrimEnd('/')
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
            if (-not $cfgExists -or $savedUrl -or -not $savedDb -or ($Namespace -ne $effectiveSavedNs)) {
                $dbPathVal = if ($savedDb) { $savedDb } else { Join-Path $ConfigDir 'shiyi.db' }
                $cfg = [ordered]@{
                    db_path   = $dbPathVal
                    namespace = $Namespace
                }
                Write-Utf8File -Path $cfgPath -Content (($cfg | ConvertTo-Json -Depth 4) + "`n")
                Write-Host "Wrote local SQLite client config to $cfgPath"
            }
        } elseif ($Token) {
            Write-Warning "Token was provided without -Url and no saved URL exists in $cfgPath; token was not written."
        }
    }

    Invoke-Shiyi -ExePath $shiyiBin -Arguments @('--version') | Out-Null
    if ($LASTEXITCODE -ne 0) {
        throw "'$shiyiBin --version' exited with code $LASTEXITCODE"
    }

    if ($Client -eq 'antigravity') {
        Configure-Antigravity -ShiyiBin $shiyiBin
    } elseif ($Client -eq 'codex') {
        Configure-Codex -ShiyiBin $shiyiBin
    }

    $hopDepth = if ($env:SHIYI_HOP_DEPTH -match '^\d+$') { [int]$env:SHIYI_HOP_DEPTH } else { 0 }
    if ($clientBinUpdated -and $hopDepth -eq 0) {
        Update-InstalledClients -ShiyiBin $shiyiBin
    }

    if ($clientBinUpdated) {
        Record-InstalledVersion -Ver $tagVer
    }
    if ($hopDepth -eq 0 -and ($Client -ne 'antigravity' -or $clientBinUpdated) -and (Test-CodexInstalled)) {
        Confirm-CodexHooks -ShiyiBin $shiyiBin
    }
} finally {
    if (Test-Path $tmpDir) {
        Remove-Item -Path $tmpDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}
