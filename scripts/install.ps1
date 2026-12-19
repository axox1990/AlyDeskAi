$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

# AlyDeskAi has no published releases yet, and this installer must never
# silently fetch the upstream DeskDive binary (security audit H7).
# Until fork releases exist, build from this fork:
#   cargo build --release --locked
#   .\target\release\alydeskai.exe doctor
# Once AlyDeskAi releases exist, point ALYDESKAI_BASE_URL at the HTTPS base
# URL of a AlyDeskAi release you trust, e.g.
#   $env:ALYDESKAI_BASE_URL = 'https://github.com/axox1990/AlyDeskAi/releases/download/v0.1.0'
if (-not $env:ALYDESKAI_BASE_URL -and $env:MUSADESK_BASE_URL) { $env:ALYDESKAI_BASE_URL = $env:MUSADESK_BASE_URL }
if (-not $env:ALYDESKAI_BASE_URL) {
    throw 'ALYDESKAI_BASE_URL is not set. AlyDeskAi has no published releases yet; build from this fork with: cargo build --release --locked'
}
$base = $env:ALYDESKAI_BASE_URL.TrimEnd('/')
if ($base -notmatch '^https://') {
    throw "ALYDESKAI_BASE_URL must be an https:// URL (got a non-HTTPS base URL); refusing to download over plaintext."
}
$bin = if ($env:ALYDESKAI_INSTALL_DIR) {
    $env:ALYDESKAI_INSTALL_DIR
} else {
    Join-Path $env:LOCALAPPDATA 'AlyDeskAi\bin'
}
$asset = 'alydeskai-x86_64-pc-windows-msvc.zip'
$bin = [IO.Directory]::CreateDirectory($bin).FullName
$stage = [IO.Directory]::CreateDirectory((Join-Path $bin ([IO.Path]::GetRandomFileName()))).FullName
try {
    $archive = Join-Path $stage $asset
    $manifest = Join-Path $stage 'SHA256SUMS'
    Invoke-WebRequest -UseBasicParsing -Uri "$base/$asset" -OutFile $archive
    Invoke-WebRequest -UseBasicParsing -Uri "$base/SHA256SUMS" -OutFile $manifest
    $pattern = '^([0-9a-fA-F]{64})\s+\*?(?:\./)?' + [regex]::Escape($asset) + '$'
    $expected = @(foreach ($line in Get-Content -LiteralPath $manifest) {
        if ($line -cmatch $pattern) { $Matches[1] }
    })
    if ($expected.Count -ne 1) { throw "Missing or invalid SHA256SUMS entry for $asset." }
    $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $archive).Hash
    if ($hash -ne $expected[0]) { throw "SHA256 mismatch for $asset." }
    Write-Output "SHA256 verified: $asset"

    $unpacked = Join-Path $stage 'unpacked'
    Expand-Archive -LiteralPath $archive -DestinationPath $unpacked
    $files = @(Get-ChildItem -LiteralPath $unpacked -Recurse -File -Filter 'alydeskai.exe')
    if ($files.Count -ne 1 -or $files[0].Length -eq 0) {
        throw "Expected one alydeskai.exe in $asset."
    }
    $destination = Join-Path $bin 'alydeskai.exe'
    if ([IO.File]::Exists($destination)) {
        [IO.File]::Replace($files[0].FullName, $destination, (Join-Path $stage 'previous.exe'))
    } else {
        [IO.File]::Move($files[0].FullName, $destination)
    }
    Write-Output "Installed $destination"
} finally {
    Remove-Item -LiteralPath $stage -Recurse -Force
}
$userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
if (($userPath -split ';') -notcontains $bin) {
    Write-Warning 'The install directory is not on your user PATH. For this session, run:'
    Write-Output ('$env:Path = ''' + $bin.Replace("'", "''") + ';'' + $env:Path')
}
Write-Output 'Next step: alydeskai doctor'
