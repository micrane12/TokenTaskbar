$ErrorActionPreference = 'Stop'
$sourceRoot = $PSScriptRoot
$outputRoot = Split-Path $sourceRoot -Parent
$framework = 'C:\Windows\Microsoft.NET\Framework64\v4.0.30319'
$scratchRoot = Join-Path $outputRoot 'build'
New-Item -ItemType Directory -Force -Path $scratchRoot | Out-Null
& "$framework\csc.exe" /nologo /target:winexe /platform:x64 /optimize+ "/win32manifest:$sourceRoot\app.manifest" "/win32icon:$outputRoot\assets\TokenTaskbar.ico" "/out:$outputRoot\TokenTaskbar.exe" "/resource:$outputRoot\assets\TokenTaskbar.ico,TokenTaskbar.App.ico" "/resource:$outputRoot\assets\claude.png,TokenTaskbar.Claude.png" "/resource:$outputRoot\assets\codex.png,TokenTaskbar.Codex.png" /reference:System.Windows.Forms.dll /reference:System.Drawing.dll /reference:System.Web.Extensions.dll /reference:System.Core.dll "/reference:$framework\WPF\UIAutomationClient.dll" "/reference:$framework\WPF\UIAutomationTypes.dll" "/reference:$framework\WPF\WindowsBase.dll" "$sourceRoot\TokenTaskbar.cs"
if ($LASTEXITCODE -ne 0) { throw 'C# compilation failed' }

# The collector is a single native executable built from source\collector (Rust).
$env:CARGO_TARGET_DIR = Join-Path $scratchRoot 'cargo'
# Link the C runtime into the exe so it does not need the Visual C++ Redistributable.
$env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS = '-C target-feature=+crt-static'
$cargo = (Get-Command cargo -ErrorAction SilentlyContinue).Source
if (-not $cargo) { $cargo = Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe' }
if (-not (Test-Path -LiteralPath $cargo)) { throw 'Rust is not installed. Install it from https://rustup.rs and run this again.' }
# Cargo reports progress on stderr; Windows PowerShell must not treat that as failure.
$ErrorActionPreference = 'Continue'
& $cargo build --release --locked --manifest-path "$sourceRoot\collector\Cargo.toml"
$cargoExit = $LASTEXITCODE
$ErrorActionPreference = 'Stop'
if ($cargoExit -ne 0) { throw 'Collector build failed' }
Copy-Item (Join-Path $env:CARGO_TARGET_DIR 'release\tokentaskbar-collector.exe') (Join-Path $outputRoot 'TokenTaskbar.Collector.exe') -Force

# Releases up to v0.1.14 carried the collector's Python runtime in _internal, and
# their updater requires that folder in every package. Ship it as a placeholder.
$internal = Join-Path $outputRoot '_internal'
if (Test-Path -LiteralPath $internal) { Remove-Item -LiteralPath $internal -Recurse -Force }
New-Item -ItemType Directory -Path $internal | Out-Null
Set-Content -LiteralPath (Join-Path $internal 'README.txt') -Encoding ascii -Value 'Not used since v0.2.0. Kept so that the updater in older versions accepts the package. Safe to delete.'
