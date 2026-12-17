# Installs leaf on Windows from its GitHub releases:
#
#   irm https://leaf.dipxsy.app/install.ps1 | iex
#
# Settings, as environment variables:
#   $env:LEAF_VERSION = "0.22.0"        a release other than the newest
#   $env:LEAF_INSTALL_DIR = "C:\tools"  where leaf.exe goes (default %LOCALAPPDATA%\Programs\leaf)
#   $env:LEAF_PROFILE = "standard"      standard, reader or custom (no bundled extensions)
#
# The staged leaf checks its providers and replaces the host before it
# changes the active profile.
# Runs in Windows PowerShell 5.1 and PowerShell 7.
#
# Everything runs inside Install-Leaf, called on the last line, so a download
# cut short never runs half a script.

function Install-Leaf {
  $ErrorActionPreference = 'Stop'
  $ProgressPreference = 'SilentlyContinue'
  [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

  $repo = 'DeepanshuMishraa/leaf'
  $sourceInstall = "cargo install leaf-reader --locked --git https://github.com/$repo"
  $target = 'x86_64-pc-windows-msvc'

  function Fail($message) { throw "leaf install: $message" }

  $installProfile = $env:LEAF_PROFILE
  $provision = '--install'
  if (-not $installProfile) { $installProfile = 'standard' }
  if ($installProfile -cnotin 'standard', 'reader', 'custom') {
    Fail 'set $env:LEAF_PROFILE to standard, reader or custom.'
  }

  # Windows on ARM runs the x64 build under emulation.
  if ($env:PROCESSOR_ARCHITECTURE -ne 'AMD64' -and $env:PROCESSOR_ARCHITECTURE -ne 'ARM64') {
    Fail "there's no prebuilt leaf for $env:PROCESSOR_ARCHITECTURE Windows. Build it from source: $sourceInstall"
  }

  $version = $env:LEAF_VERSION
  if (-not $version) {
    # The newest release's version, from where /releases/latest redirects.
    try {
      $latest = Invoke-WebRequest -UseBasicParsing -Method Head "https://github.com/$repo/releases/latest"
    } catch {
      Fail "couldn't reach GitHub ($($_.Exception.Message)). Check the connection and run this again."
    }
    $url = $latest.BaseResponse.ResponseUri
    if (-not $url) { $url = $latest.BaseResponse.RequestMessage.RequestUri }
    if ("$url" -notmatch '/releases/tag/v(.+)$') {
      Fail "no leaf release is published yet ($url). Build it from source: $sourceInstall"
    }
    $version = $Matches[1]
  }
  $version = $version -replace '^v', ''

  $dir = $env:LEAF_INSTALL_DIR
  if (-not $dir) { $dir = Join-Path $env:LOCALAPPDATA 'Programs\leaf' }
  try {
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
    $dir = (Resolve-Path -LiteralPath $dir).ProviderPath
  } catch {
    Fail "couldn't create $dir. Pick another folder with `$env:LEAF_INSTALL_DIR."
  }
  $dest = Join-Path $dir 'leaf.exe'
  if (-not $env:LEAF_PROFILE -and (Test-Path -LiteralPath $dest -PathType Leaf)) {
    $provision = '--upgrade'
    # Older releases have no profile command. Keep their self-contained build.
    try {
      $installProfile = & $dest extension profile 2>$null
      if ($LASTEXITCODE -ne 0) { $installProfile = $null }
    } catch {
      $installProfile = $null
    }
    if (-not $installProfile) {
      $savedPreference = $ErrorActionPreference
      try {
        $ErrorActionPreference = 'Continue'
        $helpText = & $dest extension --help 2>$null
      } finally {
        $ErrorActionPreference = $savedPreference
      }
      if ($helpText -match 'Usage: leaf extension') {
        Fail "couldn't read the profile from $dest. Run 'leaf extension profile' and fix the error before updating."
      }
      $installProfile = 'linked'
    }
    if ($installProfile -cnotin 'standard', 'reader', 'custom', 'linked') {
      Fail "couldn't read the profile from $dest. Set `$env:LEAF_PROFILE to standard, reader or custom."
    }
  }

  # Only releases without profiles use the old archive. Do not retry a
  # broken or missing profile download as a different build.
  $release = "https://github.com/$repo/releases/download/v$version"
  try {
    $sums = (Invoke-WebRequest -UseBasicParsing "$release/SHA256SUMS").Content
  } catch {
    Fail "couldn't download the checksums for leaf $version. See https://github.com/$repo/releases"
  }
  if ($sums -is [byte[]]) { $sums = [Text.Encoding]::ASCII.GetString($sums) }
  if ($sums -notmatch '\s\*?leaf-(core|standard|reader|extension)-') {
    $installProfile = 'linked'
  }
  $name = switch ($installProfile) {
    'linked' { "leaf-$target.zip" }
    'custom' { "leaf-core-$target.zip" }
    default { "leaf-$installProfile-$target.zip" }
  }
  $lines = [regex]::Matches($sums, '(?m)^([0-9a-fA-F]{64})[ \t]+\*?' + [regex]::Escape($name) + '\r?$')
  if ($lines.Count -ne 1) { Fail "the release has no readable checksum for $name. Nothing was installed." }
  if ($installProfile -eq 'linked' -and $env:LEAF_PROFILE -in 'reader', 'custom') {
    Fail "leaf $version has no separate profiles. Unset `$env:LEAF_PROFILE to install it."
  }
  $expected = $lines[0].Groups[1].Value
  $archive = "$release/$name"
  $tmp = Join-Path $dir (".leaf-install-" + [Guid]::NewGuid())
  New-Item -ItemType Directory -Path $tmp | Out-Null
  try {
    Write-Host "Downloading leaf $version ($installProfile) for $target"
    $zip = Join-Path $tmp 'leaf.zip'
    try {
      Invoke-WebRequest -UseBasicParsing -OutFile $zip $archive
    } catch {
      Fail "couldn't download $archive. Is $version a leaf release? See https://github.com/$repo/releases"
    }
    $actual = (Get-FileHash -Algorithm SHA256 -LiteralPath $zip).Hash.ToLowerInvariant()
    if ($actual -ne $expected) {
      Fail "the download doesn't match its published checksum (expected $expected, got $actual). Nothing was installed; run this again."
    }

    try {
      Expand-Archive -LiteralPath $zip -DestinationPath $tmp -Force
    } catch {
      Fail "couldn't unpack the download."
    }
    $exe = Join-Path $tmp 'leaf.exe'
    if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) { Fail "the download has no leaf.exe in it." }
    try {
      $said = (& $exe version 2>&1 | Out-String).Trim()
    } catch {
      $said = $_.Exception.Message
    }
    if ($LASTEXITCODE -ne 0 -or $said -ne "leaf $version") {
      Fail "the downloaded leaf.exe reports `"$said`", not leaf $version. If it says a DLL is missing, install the Microsoft Visual C++ Redistributable (https://aka.ms/vs/17/release/vc_redist.x64.exe). Nothing was installed."
    }

    if ($installProfile -ne 'linked') {
      $extensions = Join-Path $tmp 'extensions'
      if ($installProfile -eq 'custom') { New-Item -ItemType Directory -Path $extensions | Out-Null }
      & $exe extension provision $extensions $installProfile $provision $dest
      if ($LASTEXITCODE -ne 0) {
        Fail "couldn't install the $installProfile profile at $dest. Check the error above and try again."
      }
    } else {
      try {
        if ([IO.File]::Exists($dest)) {
          [IO.File]::Replace($exe, $dest, [NullString]::Value)
        } else {
          [IO.File]::Move($exe, $dest)
        }
      } catch {
        Fail "couldn't put leaf.exe in place at $dest. Close any running leaf and run this again. The leaf there, if any, is unchanged."
      }
    }
  } finally {
    Remove-Item -Recurse -Force -LiteralPath $tmp -ErrorAction SilentlyContinue
  }
  Write-Host "Installed leaf $version to $dest"

  # Put the folder on the user's PATH, for new terminals and this one.
  $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
  $parts = @()
  if ($userPath) { $parts = $userPath -split ';' | Where-Object { $_ } }
  if ($parts -notcontains $dir) {
    [Environment]::SetEnvironmentVariable('Path', (($parts + $dir) -join ';'), 'User')
    Write-Host "Added $dir to your PATH. Open a new terminal to use it there."
  }
  if (($env:Path -split ';') -notcontains $dir) { $env:Path = "$env:Path;$dir" }

  Write-Host ""
  Write-Host "Run leaf --help to start. Run this command again to update."
}

Install-Leaf
