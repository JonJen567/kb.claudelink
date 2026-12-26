# Builds Claude Link for this computer.
#
#   .\build.ps1                          build the app
#   .\build.ps1 -SignWith <key-file>     build it and prepare a signed release in dist\
param([string]$SignWith)
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot
if (-not $env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR = Join-Path $PSScriptRoot 'target' }

# The windows-gnu version of Rust comes without a working dlltool, and its GNU
# linker makes programs that crash at start. LLVM's versions of both come with
# Rust, under other names.
$hostName = (rustc -vV | Select-String '^host: (.+)$').Matches.Groups[1].Value
if ($hostName -like '*-windows-gnu') {
    rustup component add llvm-tools
    if ($LASTEXITCODE) { exit $LASTEXITCODE }
    $llvm = Join-Path (rustc --print sysroot) "lib\rustlib\$hostName\bin"
    $tools = Join-Path $env:CARGO_TARGET_DIR 'tools'
    New-Item -ItemType Directory -Force $tools | Out-Null
    Copy-Item "$llvm\llvm-ar.exe" "$tools\dlltool.exe"
    Copy-Item "$llvm\rust-lld.exe" "$tools\ld.exe"
    Copy-Item "$llvm\*.dll" $tools
    $env:PATH = "$tools;$env:PATH"
    $env:COMPILER_PATH = $tools
}

# Without this, the program contains the folder names of whoever built it.
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $HOME '.cargo' }
$env:CARGO_ENCODED_RUSTFLAGS = @(
    "--remap-path-prefix=$HOME=home"
    "--remap-path-prefix=$cargoHome=cargo"
    "--remap-path-prefix=$PSScriptRoot=claude-link"
) -join [char]0x1f

cargo build --release --bin claude-link --example release
if ($LASTEXITCODE) { exit $LASTEXITCODE }
$program = Join-Path $env:CARGO_TARGET_DIR 'release\claude-link.exe'
if ($SignWith) {
    & (Join-Path $env:CARGO_TARGET_DIR 'release\examples\release.exe') sign $SignWith $program dist
    exit $LASTEXITCODE
}
Write-Output "Built $program"
