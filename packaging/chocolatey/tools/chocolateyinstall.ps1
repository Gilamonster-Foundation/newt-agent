$ErrorActionPreference = 'Stop'

# The release workflow substitutes @VERSION@ and @SHA256_WINDOWS_X64@ at pack time.
$toolsDir = Split-Path -Parent $MyInvocation.MyCommand.Definition

$packageArgs = @{
  packageName    = 'newt'
  unzipLocation  = $toolsDir
  url64bit       = 'https://github.com/Gilamonster-Foundation/newt-agent/releases/download/v@VERSION@/newt-agent-v@VERSION@-windows-x86_64.zip'
  checksum64     = '@SHA256_WINDOWS_X64@'
  checksumType64 = 'sha256'
}

Install-ChocolateyZipPackage @packageArgs

# The ZIP keeps the release directory. Only its CLI and MCP server belong on PATH.
$releaseDir = Join-Path $toolsDir 'newt-agent-v@VERSION@-windows-x86_64'
foreach ($name in @('newt.exe','newt-mcp-server.exe','tools/brush.exe','tools/newt-ambient-brush.exe')) {
  if (!(Test-Path -LiteralPath (Join-Path $releaseDir $name) -PathType Leaf)) {
    throw "Windows release is missing $name"
  }
}

# Chocolatey discovers executables recursively, including every hardlink alias.
# Each marker must sit beside the exact file and retain its .exe suffix.
$privateDir = Join-Path $releaseDir 'tools'
Get-ChildItem -LiteralPath $privateDir -Filter '*.exe' -File -Force -Recurse | ForEach-Object {
  [IO.File]::WriteAllText("$($_.FullName).ignore", '')
}

# Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 14:43 EST | Date: 2026-12-28
