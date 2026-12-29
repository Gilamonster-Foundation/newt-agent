# Shared pinned-byte acquisition for Windows installers. Cache/offline bytes
# get the same check as fresh downloads; callers extract only after return.
function Get-PinnedArtifact {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][string]$Uri,
        [Parameter(Mandatory)][string]$Destination,
        [Parameter(Mandatory)][string]$Sha256,
        [string]$Archive,
        [string]$FallbackUri
    )
    if ($Archive) { Copy-Item -LiteralPath $Archive -Destination $Destination }
    else {
        # Handle curl's status here even when the caller stops on native failures.
        $PSNativeCommandUseErrorActionPreference = $false
        $sources = @($Uri)
        if ($FallbackUri) { $sources += $FallbackUri }
        foreach ($source in $sources) {
            curl.exe --fail --location --retry 4 --retry-all-errors --retry-max-time 180 --connect-timeout 20 --max-time 60 --output $Destination $source
            if ($LASTEXITCODE -eq 0) { break }
        }
        if ($LASTEXITCODE -ne 0) { throw 'Pinned artifact download failed after bounded retries.' }
    }
    # A completed download with mismatched bytes stops the install immediately.
    if ((Get-FileHash -LiteralPath $Destination -Algorithm SHA256).Hash.ToLowerInvariant() -ne $Sha256) {
        throw "Pinned artifact SHA256 mismatch; refusing installation: $Uri"
    }
}

# Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 14:43 EST | Date: 2026-12-28
