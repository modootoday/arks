# One-liner installer for arks (Windows PowerShell).
$ErrorActionPreference = "Stop"
$Repo = "modootoday/arks"
$InstallDir = if ($env:ARKS_INSTALL_DIR) { $env:ARKS_INSTALL_DIR } else { Join-Path $HOME ".local\bin" }
$Tag = if ($env:ARKS_VERSION) { $env:ARKS_VERSION } else { "latest" }
$Triple = "x86_64-pc-windows-msvc"

if ($Tag -eq "latest") {
    $Url = "https://github.com/$Repo/releases/latest/download/arks-$Triple.zip"
} else {
    $Url = "https://github.com/$Repo/releases/download/$Tag/arks-$Triple.zip"
}

$Tmp = Join-Path $env:TEMP ("arks-install-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $Tmp -Force | Out-Null
try {
    $Zip = Join-Path $Tmp "arks.zip"
    Write-Host "Downloading arks ($Triple) from $Url..."
    Invoke-WebRequest -Uri $Url -OutFile $Zip
    Expand-Archive -Path $Zip -DestinationPath $Tmp -Force
    New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
    Copy-Item (Join-Path $Tmp "arks.exe") (Join-Path $InstallDir "arks.exe") -Force
    Write-Host "Installed: $(Join-Path $InstallDir 'arks.exe')"
    Write-Host "Run 'arks doctor' to verify your environment, or 'arks shim install' to link git/gh."
} finally {
    Remove-Item -Recurse -Force $Tmp -ErrorAction SilentlyContinue
}
