# Builds rehear.exe for x64 and ARM64 and (optionally) signs it.
#
#   .\scripts\build-release.ps1
#   .\scripts\build-release.ps1 -CertThumbprint 0123ABCD...   # sign with a certificate from the store
#
# Output: dist\rehear-<version>-x64\rehear.exe and dist\rehear-<version>-arm64\rehear.exe

param(
    [string]$CertThumbprint = $env:REHEAR_SIGN_THUMBPRINT,
    [string]$TimestampUrl = "http://timestamp.digicert.com",
    [switch]$SkipTests
)

$ErrorActionPreference = "Stop"
Set-Location (Join-Path $PSScriptRoot "..")

# Static C runtime: rehear.exe then runs without the Visual C++ Redistributable.
$env:RUSTFLAGS = "-C target-feature=+crt-static"

$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value
$targets = @(
    @{ Triple = "x86_64-pc-windows-msvc"; Name = "x64" },
    @{ Triple = "aarch64-pc-windows-msvc"; Name = "arm64" }
)

if (-not $SkipTests) {
    cargo test --workspace
    if ($LASTEXITCODE -ne 0) { throw "tests failed" }
}

foreach ($t in $targets) {
    rustup target add $t.Triple | Out-Null
    cargo build --release -p rehear-windows --target $t.Triple
    if ($LASTEXITCODE -ne 0) { throw "build failed for $($t.Triple)" }

    $dir = "dist\rehear-$version-$($t.Name)"
    New-Item -ItemType Directory -Force $dir | Out-Null
    Copy-Item "target\$($t.Triple)\release\rehear.exe" $dir -Force

    if ($CertThumbprint) {
        # signtool ships with the Windows SDK.
        $signtool = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\signtool.exe" |
            Sort-Object FullName -Descending | Select-Object -First 1
        if (-not $signtool) { throw "signtool.exe not found (install the Windows SDK)" }
        & $signtool.FullName sign /sha1 $CertThumbprint /fd SHA256 /tr $TimestampUrl /td SHA256 "$dir\rehear.exe"
        if ($LASTEXITCODE -ne 0) { throw "signing failed" }
    }

    Compress-Archive -Path "$dir\*" -DestinationPath "dist\rehear-$version-$($t.Name).zip" -Force
    Write-Host "OK: $dir\rehear.exe"
}
