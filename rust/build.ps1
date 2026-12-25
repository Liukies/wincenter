$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$localEnv = Join-Path $root '.tools\env.ps1'
if (Test-Path -LiteralPath $localEnv) {
    . $localEnv
}
$output = Join-Path $PSScriptRoot 'target\cpui'
cargo build --locked --release --manifest-path (Join-Path $PSScriptRoot 'Cargo.toml') --target-dir $output
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
Get-Item -LiteralPath (Join-Path $output 'release\WinCenter-CPUI.exe') |
    Select-Object FullName, Length, LastWriteTime
