# Installs leaf on Windows from its GitHub releases:
#
#   irm https://leaf.dipxsy.app/install.ps1 | iex
#
# Settings, as environment variables:
#   $env:LEAF_VERSION = "0.22.0"        a release other than the newest
#   $env:LEAF_INSTALL_DIR = "C:\tools"  where leaf.exe goes (default %LOCALAPPDATA%\Programs\leaf)
#
# The archive is checked against its published SHA-256 and leaf.exe is run
# once before it replaces anything, so a failed install leaves things as they
# were. Runs in Windows PowerShell 5.1 and PowerShell 7.
#
# Everything runs inside Install-Leaf, called on the last line, so a download
# cut short never runs half a script.

function Install-Leaf {
  $ErrorActionPreference = 'Stop'
  $ProgressPreference = 'SilentlyContinue'
  [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

  $repo = 'DeepanshuMishraa/leaf'
  $target = 'x86_64-pc-windows-msvc'

  function Fail($message) { throw "leaf install: $message" }

  # Windows on ARM runs the x64 build under emulation.
  if ($env:PROCESSOR_ARCHITECTURE -ne 'AMD64' -and $env:PROCESSOR_ARCHITECTURE -ne 'ARM64') {
    Fail "there's no prebuilt leaf for $env:PROCESSOR_ARCHITECTURE Windows. Build it from source: cargo install leaf-reader"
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
      Fail "no leaf release is published yet ($url). Build it from source: cargo install leaf-reader"
    }
    $version = $Matches[1]
  }

  $dir = $env:LEAF_INSTALL_DIR
  if (-not $dir) { $dir = Join-Path $env:LOCALAPPDATA 'Programs\leaf' }
  $dest = Join-Path $dir 'leaf.exe'
  try {
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
  } catch {
    Fail "couldn't create $dir. Pick another folder with `$env:LEAF_INSTALL_DIR."
  }

  $archive = "https://github.com/$repo/releases/download/v$version/leaf-$target.zip"
  $tmp = Join-Path ([IO.Path]::GetTempPath()) ("leaf-install-" + [Guid]::NewGuid())
  New-Item -ItemType Directory -Path $tmp | Out-Null
  try {
    Write-Host "Downloading leaf $version for $target"
    $zip = Join-Path $tmp 'leaf.zip'
    try {
      Invoke-WebRequest -UseBasicParsing -OutFile $zip $archive
    } catch {
      Fail "couldn't download $archive. Is $version a leaf release? See https://github.com/$repo/releases"
    }
    try {
      $sum = Invoke-WebRequest -UseBasicParsing "$archive.sha256"
    } catch {
      Fail "couldn't download the checksum for $archive."
    }
    $content = $sum.Content
    if ($content -is [byte[]]) { $content = [Text.Encoding]::ASCII.GetString($content) }
    $expected = ("$content".Trim() -split '\s+')[0].ToLowerInvariant()
    if ($expected.Length -ne 64) { Fail "the published checksum for $archive is unreadable." }
    $actual = (Get-FileHash -Algorithm SHA256 $zip).Hash.ToLowerInvariant()
    if ($actual -ne $expected) {
      Fail "the download doesn't match its published checksum (expected $expected, got $actual). Nothing was installed; run this again."
    }

    try {
      Expand-Archive -Path $zip -DestinationPath $tmp -Force
    } catch {
      Fail "couldn't unpack the download."
    }
    $exe = Join-Path $tmp 'leaf.exe'
    if (-not (Test-Path $exe)) { Fail "the download has no leaf.exe in it." }
    try {
      $said = (& $exe version 2>&1 | Out-String).Trim()
    } catch {
      $said = $_.Exception.Message
    }
    if ($said -ne "leaf $version") {
      Fail "the downloaded leaf.exe reports `"$said`", not leaf $version. If it says a DLL is missing, install the Microsoft Visual C++ Redistributable (https://aka.ms/vs/17/release/vc_redist.x64.exe). Nothing was installed."
    }

    try {
      Move-Item -Force -Path $exe -Destination $dest
    } catch {
      Fail "couldn't put leaf.exe in place at $dest. Close any running leaf and run this again. The leaf there, if any, is unchanged."
    }
  } finally {
    Remove-Item -Recurse -Force -Path $tmp -ErrorAction SilentlyContinue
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
