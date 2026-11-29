# One-liner installer for arks (Windows PowerShell).
# Downloads the release archive from GitHub Releases, verifies its SHA-256
# checksum against SHA256SUMS, and installs to $HOME\.local\bin\arks.exe.
#
# Environment overrides:
#   ARKS_VERSION        Release tag to install (default: latest)
#   ARKS_INSTALL_DIR    Destination directory (default: $HOME\.local\bin)
#   ARKS_ARCH           x64 or arm64 (default: auto-detect)
#   ARKS_SKIP_CHECKSUM  Set to 1 to skip SHA256SUMS verification (not recommended)
$ErrorActionPreference = "Stop"
$Repo = "modootoday/arks"
$InstallDir = if ($env:ARKS_INSTALL_DIR) { $env:ARKS_INSTALL_DIR } else { Join-Path $HOME ".local\bin" }
$Tag = if ($env:ARKS_VERSION) { $env:ARKS_VERSION } else { "latest" }
$IsArm64 = $false
if ($env:ARKS_ARCH -eq "arm64") {
    $IsArm64 = $true
} elseif ($env:ARKS_ARCH -eq "x64") {
    $IsArm64 = $false
} else {
    try {
        $IsArm64 = ([System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString() -eq "Arm64")
    } catch {
        $IsArm64 = ($env:PROCESSOR_ARCHITECTURE -eq "ARM64")
    }
}
$Triple = if ($IsArm64) { "aarch64-pc-windows-msvc" } else { "x86_64-pc-windows-msvc" }
$Archive = "arks-$Triple.zip"

if ($Tag -eq "latest") {
    $BaseUrl = "https://github.com/$Repo/releases/latest/download"
} else {
    $BaseUrl = "https://github.com/$Repo/releases/download/$Tag"
}
$Url = "$BaseUrl/$Archive"

$Tmp = Join-Path $env:TEMP ("arks-install-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $Tmp -Force | Out-Null
try {
    $Zip = Join-Path $Tmp $Archive
    Write-Host "Downloading arks ($Triple) from $Url..."
    Invoke-WebRequest -Uri $Url -OutFile $Zip

    if ($env:ARKS_SKIP_CHECKSUM -ne "1") {
        Write-Host "Verifying SHA-256 checksum..."
        $SumsPath = Join-Path $Tmp "SHA256SUMS"
        Invoke-WebRequest -Uri "$BaseUrl/SHA256SUMS" -OutFile $SumsPath
        $Expected = $null
        foreach ($Line in Get-Content -Path $SumsPath) {
            if ($Line -match '^\s*([0-9a-fA-F]{64})\s+\*?(.+?)\s*$') {
                if ($Matches[2] -eq $Archive) {
                    $Expected = $Matches[1].ToLowerInvariant()
                    break
                }
            }
        }
        if (-not $Expected) {
            throw "Entry for $Archive not found in SHA256SUMS"
        }
        $Actual = (Get-FileHash -Algorithm SHA256 -Path $Zip).Hash.ToLowerInvariant()
        if ($Actual -ne $Expected) {
            throw "SHA-256 mismatch for $Archive (expected $Expected, actual $Actual)"
        }
    }

    Expand-Archive -Path $Zip -DestinationPath $Tmp -Force

    $NestedBin = Join-Path $Tmp "arks-$Triple\arks.exe"
    $FlatBin = Join-Path $Tmp "arks.exe"
    if (Test-Path $NestedBin) {
        $BinSrc = $NestedBin
    } elseif (Test-Path $FlatBin) {
        $BinSrc = $FlatBin
    } else {
        throw "arks.exe not found inside $Archive"
    }

    New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
    $Dest = Join-Path $InstallDir "arks.exe"
    Copy-Item $BinSrc $Dest -Force
    Write-Host "Installed: $Dest"
    Write-Host "Run 'arks doctor' to verify your environment, or 'arks shim install' to link git/gh."
} finally {
    Remove-Item -Recurse -Force $Tmp -ErrorAction SilentlyContinue
}
