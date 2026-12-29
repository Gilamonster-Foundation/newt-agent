# Offline regressions for the Windows download policy and Chocolatey shim layout.
# Run with pwsh on any build host. No installed Chocolatey or command pack needed.
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot/Get-PinnedArtifact.ps1"
$work = Join-Path ([IO.Path]::GetTempPath()) ('carried packaging ' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $work | Out-Null

# Model a transport failure separately from a successful download of wrong bytes.
function curl.exe {
    $script:requests += $args[-1]
    $content = $replies[$args[-1]]
    [IO.File]::WriteAllText($args[-2], $content)
    Set-Variable -Scope 1 -Name LASTEXITCODE -Value ([int]($content -eq 'unavailable'))
}

function Test-Download([string]$Primary, [string]$Mirror, [string]$ExpectedRequests,
                       [string]$ExpectedError = '^$', [string]$Archive) {
    $replies = @{ primary = $Primary; mirror = $Mirror }
    $script:requests = @()
    $failure = ''
    try {
        Get-PinnedArtifact -Uri primary -FallbackUri mirror -Destination $download -Sha256 $pin -Archive $Archive
    } catch { $failure = $_.Exception.Message }
    if (($script:requests -join ',') -ne $ExpectedRequests -or $failure -notmatch $ExpectedError) {
        throw "Unexpected download result for $Primary / $Mirror / $Archive. Requests [$script:requests], failure [$failure]"
    }
    if (!$failure -and [IO.File]::ReadAllText($download) -ne 'pinned') { throw 'wrong installed bytes' }
}

# Exercise the rendered installer against a real ZIP without installing shims.
function Install-ChocolateyZipPackage($packageName, $unzipLocation, $url64bit, $checksum64, $checksumType64) {
    if ($packageName -ne 'newt' -or $url64bit -notlike "*/$release.zip" -or
        $checksumType64 -ne 'sha256' -or $checksum64 -ne $zipHash) { throw 'incorrect Chocolatey package arguments' }
    Expand-Archive -LiteralPath $zip -DestinationPath $unzipLocation
}

try {
    $download = Join-Path $work 'download'
    $offline = Join-Path $work 'local copy'
    [IO.File]::WriteAllText($offline, 'pinned')
    $pin = (Get-FileHash -LiteralPath $offline -Algorithm SHA256).Hash
    Test-Download pinned unused 'primary'
    Test-Download unavailable pinned 'primary,mirror'
    Test-Download unavailable unavailable 'primary,mirror' 'download failed'
    Test-Download corrupt pinned 'primary' 'SHA256 mismatch'
    Test-Download unavailable corrupt 'primary,mirror' 'SHA256 mismatch'
    Test-Download unused unused '' -Archive $offline
    [IO.File]::WriteAllText($offline, 'corrupt')
    Test-Download pinned pinned '' 'SHA256 mismatch' -Archive $offline
    Write-Output 'PASS: transport failures, pinned bytes and offline installs'

    $release = 'newt-agent-v1.2.3-windows-x86_64'
    $source = Join-Path $work $release
    $private = @('brush.exe','newt-ambient-brush.exe','newt-carried-tools.exe','grep.exe','sed.exe','rg.exe','a new alias.exe')
    New-Item -ItemType Directory -Path (Join-Path $source 'tools') -Force | Out-Null
    foreach ($name in @('newt.exe','newt-mcp-server.exe')) { [IO.File]::WriteAllText((Join-Path $source $name), $name) }
    foreach ($name in $private + 'LICENSE') { [IO.File]::WriteAllText((Join-Path $source "tools/$name"), $name) }
    $zip = "$source.zip"
    Compress-Archive -LiteralPath $source -DestinationPath $zip
    $zipHash = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash
    $packageTools = Join-Path $work 'package tools'
    New-Item -ItemType Directory -Path $packageTools | Out-Null
    $installer = Join-Path $packageTools 'chocolateyinstall.ps1'
    $template = Get-Content -Raw -LiteralPath "$PSScriptRoot/../../packaging/chocolatey/tools/chocolateyinstall.ps1"
    $template.Replace('@VERSION@', '1.2.3').Replace('@SHA256_WINDOWS_X64@', $zipHash) | Set-Content -LiteralPath $installer
    & $installer
    $installed = Join-Path $packageTools $release
    foreach ($name in $private) {
        if (!(Test-Path -LiteralPath (Join-Path $installed "tools/$name.ignore") -PathType Leaf)) {
            throw "missing Chocolatey marker for $name"
        }
    }
    $markers = @(Get-ChildItem -LiteralPath $packageTools -File -Recurse -Force -Filter '*.ignore')
    if ($markers.Count -ne $private.Count) { throw 'only private executables should have markers' }
    foreach ($name in @('newt.exe','newt-mcp-server.exe')) {
        if ([IO.File]::ReadAllText((Join-Path $installed $name)) -ne $name) { throw "changed public command $name" }
    }
    Write-Output 'PASS: only private executables carry Chocolatey ignore markers'
} finally {
    Remove-Item -LiteralPath $work -Recurse -Force
}

# Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 14:43 EST | Date: 2026-12-28
