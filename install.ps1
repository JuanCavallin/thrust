# Installs the `tide` binary from a GitHub release, after checking its SHA-256 against the
# release's SHA256SUMS. Fails closed: a mismatch or a missing entry installs nothing.
# Release assets carry a copy of this file with $Tag set to the release tag.
# Override for testing: $env:TIDE_TAG, $env:TIDE_INSTALL_DIR.
$ErrorActionPreference = 'Stop'

$Tag = 'v0.0.1'
$Repo = 'JuanCavallin/thrust'

if ($env:TIDE_TAG) { $Tag = $env:TIDE_TAG }
if ($Tag -notmatch '^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$') { throw "invalid release tag: $Tag" }
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
$Dest = if ($env:TIDE_INSTALL_DIR) { $env:TIDE_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA 'tide\bin' }
$Base = "https://github.com/$Repo/releases/download/$Tag"

$arch = $env:PROCESSOR_ARCHITEW6432
if (-not $arch) { $arch = $env:PROCESSOR_ARCHITECTURE }
switch ($arch) {
  'AMD64' { $target = 'x86_64-pc-windows-msvc' }
  'ARM64' { $target = 'aarch64-pc-windows-msvc' }
  default { throw "unsupported CPU $arch" }
}
$asset = "tide-board-$target.zip"

$tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("tide-install-" + [System.Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $tmp | Out-Null
try {
  Write-Host "Downloading $asset ($Tag)"
  Invoke-WebRequest -UseBasicParsing -Uri "$Base/SHA256SUMS" -OutFile (Join-Path $tmp 'SHA256SUMS')
  Invoke-WebRequest -UseBasicParsing -Uri "$Base/$asset" -OutFile (Join-Path $tmp $asset)

  $expected = $null
  foreach ($line in Get-Content (Join-Path $tmp 'SHA256SUMS')) {
    $parts = $line.Trim() -split '\s+', 2
    if ($parts.Count -eq 2 -and $parts[1].TrimStart('*') -eq $asset) { $expected = $parts[0]; break }
  }
  if (-not $expected) { throw "$asset is not listed in SHA256SUMS; refusing to install" }
  $actual = (Get-FileHash -Algorithm SHA256 -Path (Join-Path $tmp $asset)).Hash
  if ($expected.ToLowerInvariant() -ne $actual.ToLowerInvariant()) {
    throw "SHA-256 mismatch for $asset (expected $expected, got $actual); refusing to install"
  }
  Write-Host 'SHA-256 verified'

  Expand-Archive -Path (Join-Path $tmp $asset) -DestinationPath $tmp -Force
  $bin = Join-Path $tmp "tide-board-$target\tide.exe"
  if (-not (Test-Path $bin)) { throw 'archive did not contain tide.exe' }

  New-Item -ItemType Directory -Path $Dest -Force | Out-Null
  Copy-Item -Path $bin -Destination (Join-Path $Dest 'tide.exe') -Force
  Write-Host "Installed $(Join-Path $Dest 'tide.exe')"

  $onPath = ($env:PATH -split ';') | Where-Object { $_.TrimEnd('\') -eq $Dest.TrimEnd('\') }
  if (-not $onPath) {
    Write-Host 'Add it to your PATH (new terminals pick it up):'
    Write-Host "  [Environment]::SetEnvironmentVariable('Path', `"$Dest;`" + [Environment]::GetEnvironmentVariable('Path','User'), 'User')"
  }
} finally {
  Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
}
