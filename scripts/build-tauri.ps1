param(
  [switch]$Unsigned,
  [switch]$Clean
)

$ErrorActionPreference = 'Stop'
# Bun can inherit PowerShell 7's module path while launching Windows PowerShell.
Import-Module (Join-Path $PSHOME 'Modules\Microsoft.PowerShell.Utility\Microsoft.PowerShell.Utility.psd1') -ErrorAction Stop
Add-Type -AssemblyName System.Security

$root = Split-Path -Parent $PSScriptRoot
$defaultSigningDirectory = Join-Path $env:LOCALAPPDATA 'Stremiro\signing'
$defaultPrivateKeyPath = Join-Path $defaultSigningDirectory 'tauri-updater.key'
$defaultPasswordPath = Join-Path $defaultSigningDirectory 'tauri-updater-password.txt'
$defaultPasswordDpapiPath = Join-Path $defaultSigningDirectory 'tauri-updater-password.dpapi'
$injectedPrivateKey = $false
$injectedPrivateKeyPassword = $false

function Resolve-SigningPath {
  param(
    [string]$OverridePath,
    [string]$DefaultPath
  )

  # An explicit env override is a promise: it must name an existing file.
  # Falling back to a different file would silently sign with the wrong
  # key material, so a missing override fails instead.
  if (-not [string]::IsNullOrWhiteSpace($OverridePath)) {
    if (Test-Path -LiteralPath $OverridePath -PathType Leaf) {
      return $OverridePath
    }
    throw "Explicit signing path does not exist or is not a file: $OverridePath"
  }

  if (-not [string]::IsNullOrWhiteSpace($DefaultPath) -and (Test-Path -LiteralPath $DefaultPath -PathType Leaf)) {
    return $DefaultPath
  }

  return $null
}

function Read-SigningKeyText {
  param(
    [Parameter(Mandatory = $true)]
    [string]$Path
  )

  # Trim like the password path, then validate: a truncated or wrong-format
  # key file should fail here, not mid-build inside the signer.
  $content = (Get-Content -Raw $Path).Trim()
  if ([string]::IsNullOrWhiteSpace($content)) {
    throw "Updater signing key file is empty: $Path"
  }

  try {
    [void][Convert]::FromBase64String($content)
  } catch {
    throw "Updater signing key file is not valid base64 (expected a 'tauri signer generate' key): $Path"
  }

  return $content
}

function Read-DpapiProtectedText {
  param(
    [Parameter(Mandatory = $true)]
    [string]$Path
  )

  $encoded = (Get-Content -Raw $Path).Trim()
  if ([string]::IsNullOrWhiteSpace($encoded)) {
    return $null
  }

  $protectedBytes = [Convert]::FromBase64String($encoded)
  $plainBytes = [System.Security.Cryptography.ProtectedData]::Unprotect(
    $protectedBytes,
    $null,
    [System.Security.Cryptography.DataProtectionScope]::CurrentUser
  )

  return [System.Text.Encoding]::UTF8.GetString($plainBytes)
}

function Assert-NativeRuntimePair {
  # Single verified libmpv/wrapper pair: lib/ is the packaged set
  # (tauri.conf resources ship lib/*.dll). A dev-time root copy may exist,
  # but a hash mismatch means one side is stale and packaging must fail
  # rather than ship or test against mixed natives.
  $stagedDir = Join-Path $root 'src-tauri\lib'
  $stagedMpv = Join-Path $stagedDir 'libmpv-2.dll'
  $stagedWrapper = Join-Path $stagedDir 'libmpv-wrapper.dll'
  $devMpv = Join-Path $root 'src-tauri\libmpv-2.dll'
  $devWrapper = Join-Path $root 'src-tauri\libmpv-wrapper.dll'

  foreach ($required in @($stagedMpv, $stagedWrapper)) {
    if (-not (Test-Path -LiteralPath $required)) {
      throw "Missing native runtime file: $required. Restore the verified libmpv/wrapper pair before packaging."
    }
  }

  $stagedDlls = @(Get-ChildItem -LiteralPath $stagedDir -Filter '*.dll' -ErrorAction Stop)
  if ($stagedDlls.Count -ne 2) {
    throw "Expected exactly one libmpv-2.dll plus one libmpv-wrapper.dll in $stagedDir, found $($stagedDlls.Count). Remove stale duplicates before packaging."
  }

  # Hash each file once to keep the large native runtime preflight cheap.
  $hashes = @{}
  foreach ($candidate in @($stagedMpv, $stagedWrapper, $devMpv, $devWrapper)) {
    if (-not (Test-Path -LiteralPath $candidate)) {
      continue
    }
    try {
      $stream = [System.IO.File]::Open($candidate, [System.IO.FileMode]::Open, [System.IO.FileAccess]::Read, [System.IO.FileShare]::None)
      $stream.Close()
    } catch {
      throw "Native runtime file is locked (close the running app/dev server first): $candidate"
    }
    $hashes[$candidate] = (Get-FileHash -LiteralPath $candidate -Algorithm SHA256).Hash
  }

  foreach ($pair in @(@($stagedMpv, $devMpv), @($stagedWrapper, $devWrapper))) {
    if (-not $hashes.ContainsKey($pair[1])) {
      continue
    }
    if ($hashes[$pair[0]] -ne $hashes[$pair[1]]) {
      throw "Stale duplicate native pair: $($pair[1]) hash $($hashes[$pair[1]]) does not match staged $($pair[0]) hash $($hashes[$pair[0]]). Record provenance, sync the verified pair to both locations, then rebuild."
    }
  }

  $provenancePath = Join-Path $stagedDir 'PROVENANCE.txt'
  if (-not (Test-Path -LiteralPath $provenancePath -PathType Leaf)) {
    throw "Missing native provenance manifest: $provenancePath"
  }
  $expectedHashes = @{}
  $seenSections = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
  $currentBinary = $null
  foreach ($line in (Get-Content -LiteralPath $provenancePath)) {
    if ($line -match '^(libmpv-2\.dll|libmpv-wrapper\.dll)\s*$') {
      $currentBinary = $Matches[1]
      if (-not $seenSections.Add($currentBinary)) {
        throw "Duplicate provenance section for $currentBinary in $provenancePath"
      }
    } elseif ($line -match '^\S') {
      $currentBinary = $null
    } elseif ($null -ne $currentBinary -and $line -match '^\s*SHA-256\s*:\s*([0-9A-Fa-f]{64})\s*$') {
      if ($expectedHashes.ContainsKey($currentBinary)) {
        throw "Duplicate SHA-256 record for $currentBinary in $provenancePath"
      }
      $expectedHashes[$currentBinary] = $Matches[1].ToUpperInvariant()
    }
  }
  foreach ($entry in @(@('libmpv-2.dll', $stagedMpv), @('libmpv-wrapper.dll', $stagedWrapper))) {
    $name = $entry[0]
    $path = $entry[1]
    if (-not $expectedHashes.ContainsKey($name)) {
      throw "Missing SHA-256 record for $name in $provenancePath"
    }
    if ($hashes[$path].ToUpperInvariant() -ne $expectedHashes[$name]) {
      throw "Provenance hash mismatch for $($name): staged $($hashes[$path]) does not match PROVENANCE.txt $($expectedHashes[$name])."
    }
  }

  Write-Host "Native runtime pair matches PROVENANCE.txt: libmpv-2.dll $($hashes[$stagedMpv]), libmpv-wrapper.dll $($hashes[$stagedWrapper])"
}

Push-Location $root

try {
  $seenPathEntries = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
  $env:Path = (($env:Path -split ';') | Where-Object {
    -not [string]::IsNullOrWhiteSpace($_) -and $seenPathEntries.Add($_.TrimEnd('\'))
  }) -join ';'

  if ($Clean) {
    & (Join-Path $PSScriptRoot 'clean-tauri.ps1')
  }

  Assert-NativeRuntimePair

  if ($Unsigned) {
    $buildTarget = $env:CARGO_TARGET_DIR
    if ([string]::IsNullOrWhiteSpace($buildTarget)) {
      $buildTarget = Join-Path $root 'src-tauri\target'
    }
    # A same-version smoke build must not replace a signed installer and leave its old .sig.
    $env:CARGO_TARGET_DIR = Join-Path $buildTarget 'unsigned'
    # PowerShell 5.1 strips literal quotes from native-command arguments —
    # \" survives CommandLineToArgvW and reaches cargo as real JSON quotes.
    & bun tauri build --ci --bundles nsis --config '{\"bundle\":{\"createUpdaterArtifacts\":false}}' -- --locked
    exit $LASTEXITCODE
  }

  if ([string]::IsNullOrWhiteSpace($env:TAURI_SIGNING_PRIVATE_KEY)) {
    $resolvedPrivateKeyPath = Resolve-SigningPath -OverridePath $env:TAURI_SIGNING_PRIVATE_KEY_PATH -DefaultPath $defaultPrivateKeyPath

    if ([string]::IsNullOrWhiteSpace($resolvedPrivateKeyPath)) {
      throw "Signed builds require TAURI_SIGNING_PRIVATE_KEY, TAURI_SIGNING_PRIVATE_KEY_PATH, or a local key at $defaultPrivateKeyPath."
    }

    $env:TAURI_SIGNING_PRIVATE_KEY = Read-SigningKeyText -Path $resolvedPrivateKeyPath
    $injectedPrivateKey = $true
    Write-Host "Updater signing key loaded from $resolvedPrivateKeyPath"
  }

  if ([string]::IsNullOrWhiteSpace($env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD)) {
    # Resolve only the selected branch: an explicit plaintext path wins, then
    # an explicit DPAPI path, then the default plaintext/DPAPI pair. Resolving
    # an unselected override would fail on a file this run never uses.
    $resolvedPasswordPath = $null
    $resolvedDpapiPasswordPath = $null
    if (-not [string]::IsNullOrWhiteSpace($env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD_PATH)) {
      $resolvedPasswordPath = Resolve-SigningPath -OverridePath $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD_PATH
    }
    elseif (-not [string]::IsNullOrWhiteSpace($env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD_DPAPI_PATH)) {
      $resolvedDpapiPasswordPath = Resolve-SigningPath -OverridePath $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD_DPAPI_PATH
    }
    else {
      $resolvedPasswordPath = Resolve-SigningPath -DefaultPath $defaultPasswordPath
      if ([string]::IsNullOrWhiteSpace($resolvedPasswordPath)) {
        $resolvedDpapiPasswordPath = Resolve-SigningPath -DefaultPath $defaultPasswordDpapiPath
      }
    }

    if (-not [string]::IsNullOrWhiteSpace($resolvedPasswordPath)) {
      $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = (Get-Content -Raw $resolvedPasswordPath).Trim()
      $injectedPrivateKeyPassword = $true
      Write-Host "Updater signing password loaded from $resolvedPasswordPath"
    }
    elseif (-not [string]::IsNullOrWhiteSpace($resolvedDpapiPasswordPath)) {
      $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = Read-DpapiProtectedText -Path $resolvedDpapiPasswordPath
      $injectedPrivateKeyPassword = $true
      Write-Host "Updater signing password loaded from DPAPI file $resolvedDpapiPasswordPath"
    }

    if ([string]::IsNullOrWhiteSpace($env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD)) {
      throw 'Signed builds require TAURI_SIGNING_PRIVATE_KEY_PASSWORD, TAURI_SIGNING_PRIVATE_KEY_PASSWORD_PATH, or TAURI_SIGNING_PRIVATE_KEY_PASSWORD_DPAPI_PATH.'
    }
  }

  & bun tauri build --ci --bundles nsis -- --locked
  exit $LASTEXITCODE
}
finally {
  if ($injectedPrivateKey) {
    Remove-Item Env:TAURI_SIGNING_PRIVATE_KEY -ErrorAction SilentlyContinue
  }

  if ($injectedPrivateKeyPassword) {
    Remove-Item Env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD -ErrorAction SilentlyContinue
  }

  Pop-Location
}
