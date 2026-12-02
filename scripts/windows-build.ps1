# The Windows half of a local FootageFix build. scripts/release-local.sh and
# scripts/check-local.sh copy this file to a Windows build host over ssh and run it there.
# You do not normally run it by hand. See docs/dev/releasing.md.
#
# Usage (on the Windows host, Windows PowerShell 5.1 or later):
#   powershell -NoProfile -ExecutionPolicy Bypass -File windows-build.ps1 `
#     -Mode release|test -Work <dir> -Archive <src.tar> [-Sidecars <dir>] [-Version <v>]
#
#   -Mode release  Build the NSIS setup .exe, the .msi and the CLI zip, check that both
#                  installers carry ffmpeg.exe and ffprobe.exe, and put the renamed assets in
#                  <Work>\out.
#   -Mode test     Run `cargo test --workspace`.
#   -Work          A work folder. <Work>\src is replaced on every run; <Work>\target keeps
#                  compiled code between runs.
#   -Archive       A `git archive --format=tar` of the commit to build.
#   -Sidecars      A folder with ffmpeg-x86_64-pc-windows-msvc.exe,
#                  ffprobe-x86_64-pc-windows-msvc.exe and WinSparkle.dll (the updater, from
#                  scripts/fetch-updater.sh) (release only).
#   -ExtraConfig   Optional. One more Tauri config file to merge, for example a version
#                  override for an update test (docs/dev/releasing.md, "Testing an update").
#   -Version       The version in the asset names (release only).
#
# Needs: Rust (MSVC toolchain), Visual Studio Build Tools with the C++ workload, Node.js,
# 7-Zip. Tauri downloads NSIS and WiX itself on the first bundle build.
param(
  [Parameter(Mandatory = $true)][ValidateSet('release', 'test')][string]$Mode,
  [Parameter(Mandatory = $true)][string]$Work,
  [Parameter(Mandatory = $true)][string]$Archive,
  [string]$Sidecars,
  [string]$Version,
  [string]$ExtraConfig
)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

# An ssh session may start with the PATH it had before the tools were installed.
foreach ($p in @("$env:USERPROFILE\.cargo\bin", "$env:ProgramFiles\nodejs", "$env:ProgramFiles\7-Zip", "$env:ProgramFiles\Git\cmd")) {
  if ((Test-Path $p) -and (($env:Path -split ';') -notcontains $p)) { $env:Path = "$p;$env:Path" }
}

function Step($text) { Write-Output ''; Write-Output "== $text" }
# Run a native command and stop on a non-zero exit code. PowerShell 5.1 does not do this itself.
function Run {
  param([Parameter(Mandatory = $true)][string]$Exe, [Parameter(ValueFromRemainingArguments = $true)][string[]]$Rest)
  & $Exe @Rest
  if ($LASTEXITCODE -ne 0) { throw "$Exe $($Rest -join ' ') failed with exit code $LASTEXITCODE" }
}

# Relative paths are taken from the folder the ssh session starts in (the user's home).
$Work = [IO.Path]::GetFullPath([IO.Path]::Combine((Get-Location).Path, $Work))
$Archive = [IO.Path]::GetFullPath([IO.Path]::Combine((Get-Location).Path, $Archive))
if ($Sidecars) { $Sidecars = [IO.Path]::GetFullPath([IO.Path]::Combine((Get-Location).Path, $Sidecars)) }
if ($ExtraConfig) { $ExtraConfig = [IO.Path]::GetFullPath([IO.Path]::Combine((Get-Location).Path, $ExtraConfig)) }
$src = Join-Path $Work 'src'
$env:CARGO_TARGET_DIR = Join-Path $Work 'target'
$env:CARGO_TERM_COLOR = 'never'

Step "Unpack the source into $src"
if (Test-Path $src) { Remove-Item -Recurse -Force $src }
New-Item -ItemType Directory -Force -Path $src | Out-Null
Run tar.exe -xf $Archive -C $src
Set-Location $src

Step 'Toolchain'
Run rustc --version
Run cargo --version
Run node --version

if ($Mode -eq 'test') {
  Step 'cargo test --workspace'
  # The app crate's build step needs the built page (app/dist). It is built on the Mac with
  # Trunk (WebAssembly is the same on every system) and comes inside the archive.
  if (-not (Test-Path 'app\dist\index.html')) { throw 'app\dist is missing from the archive' }
  Run cargo test --workspace --locked
  Write-Output 'windows tests passed'
  exit 0
}

if (-not $Sidecars -or -not $Version) { throw '-Sidecars and -Version are required for -Mode release' }
$triple = 'x86_64-pc-windows-msvc'
$out = Join-Path $Work 'out'
if (Test-Path $out) { Remove-Item -Recurse -Force $out }
New-Item -ItemType Directory -Force -Path $out | Out-Null

Step 'Copy the ffmpeg sidecars'
$bin = Join-Path $src 'app\src-tauri\binaries'
New-Item -ItemType Directory -Force -Path $bin | Out-Null
foreach ($b in 'ffmpeg', 'ffprobe') {
  $f = Join-Path $Sidecars "$b-$triple.exe"
  if (-not (Test-Path $f)) { throw "missing sidecar $f" }
  Copy-Item $f $bin
}
Get-ChildItem $bin | Format-Table Name, Length -AutoSize | Out-String | Write-Output

Step 'Copy the updater (WinSparkle.dll)'
$dll = Join-Path $Sidecars 'WinSparkle.dll'
if (-not (Test-Path $dll)) { throw "missing $dll" }
$vendor = Join-Path $src 'app\src-tauri\vendor'
New-Item -ItemType Directory -Force -Path $vendor | Out-Null
Copy-Item $dll $vendor
$extra = @()
if ($ExtraConfig) { $extra = @('--config', $ExtraConfig) }

Step 'npm ci (the Tauri command-line tool)'
if (-not (Test-Path 'app\dist\index.html')) { throw 'app\dist is missing from the archive' }
Push-Location app
Run npm.cmd ci --no-audit --no-fund

# The bundle step can fail on a bad download of the NSIS or WiX tools. Compiled code is kept,
# so a retry costs only the bundling.
# Installers of an earlier version would make the checks below find two files.
foreach ($d in 'nsis', 'msi') {
  $old = Join-Path $env:CARGO_TARGET_DIR "$triple\release\bundle\$d"
  if (Test-Path $old) { Remove-Item -Recurse -Force $old }
}
Step "tauri build --target $triple"
$built = $false
for ($attempt = 1; $attempt -le 3 -and -not $built; $attempt++) {
  # tauri.prebuilt.conf.json skips beforeBuildCommand: app\dist came built from the Mac.
  & npx.cmd tauri build --target $triple --config src-tauri/tauri.ffmpeg.conf.json --config src-tauri/tauri.prebuilt.conf.json --config src-tauri/tauri.winsparkle.conf.json @extra
  if ($LASTEXITCODE -eq 0) { $built = $true } else { Write-Output "tauri build failed (attempt $attempt of 3)"; Start-Sleep 20 }
}
if (-not $built) { throw 'tauri build failed 3 times' }
Pop-Location

$bundle = Join-Path $env:CARGO_TARGET_DIR "$triple\release\bundle"
function One($pattern) {
  $m = @(Get-ChildItem $pattern -ErrorAction SilentlyContinue)
  if ($m.Count -ne 1) { throw "expected one file for $pattern, found $($m.Count)" }
  return $m[0]
}
$setup = One "$bundle\nsis\FootageFix_*_x64-setup.exe"
$msi = One "$bundle\msi\FootageFix_*_x64_en-US.msi"

# NSIS: 7-Zip lists the files inside the setup .exe.
# MSI: an administrative install unpacks the files without installing anything.
Step 'Check that the installers carry ffmpeg, ffprobe and WinSparkle'
$listing = & 7z.exe l -ba $setup.FullName
if ($LASTEXITCODE -ne 0) { throw "7z could not read $($setup.Name)" }
foreach ($b in 'ffmpeg.exe', 'ffprobe.exe', 'WinSparkle.dll') {
  if (-not ($listing | Select-String -SimpleMatch -Quiet $b)) { throw "$b is missing from $($setup.Name)" }
}
$listing | Select-String -SimpleMatch '.exe' | Out-String | Write-Output
$unpack = Join-Path $Work 'msi-unpack'
if (Test-Path $unpack) { Remove-Item -Recurse -Force $unpack }
$p = Start-Process msiexec.exe -Wait -PassThru -ArgumentList @('/a', "`"$($msi.FullName)`"", '/qn', "TARGETDIR=`"$unpack`"")
if ($p.ExitCode -ne 0) { throw "msiexec /a failed with exit code $($p.ExitCode)" }
foreach ($b in 'ffmpeg.exe', 'ffprobe.exe', 'WinSparkle.dll', 'THIRD_PARTY_NOTICES.md') {
  $f = Get-ChildItem -Recurse -File -Path $unpack -Filter $b | Select-Object -First 1
  if (-not $f) { throw "$b is missing from $($msi.Name)" }
  if ($b -like '*.exe' -and $f.Length -lt 1MB) { throw "$b in $($msi.Name) is too small ($($f.Length) bytes)" }
  "$($msi.Name): $($f.FullName.Substring($unpack.Length)) $($f.Length) bytes"
}
if (-not ($listing | Select-String -SimpleMatch -Quiet 'THIRD_PARTY_NOTICES.md')) { throw "THIRD_PARTY_NOTICES.md is missing from $($setup.Name)" }
Remove-Item -Recurse -Force $unpack

Step 'Build the command-line tool'
Run cargo build --release --locked -p footagefix --target $triple

Step "Collect the assets in $out"
Copy-Item $setup.FullName (Join-Path $out "FootageFix_${Version}_windows_x64-setup.exe")
Copy-Item $msi.FullName (Join-Path $out "FootageFix_${Version}_windows_x64_en-US.msi")
$stage = Join-Path $Work 'cli-stage'
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
New-Item -ItemType Directory -Force -Path $stage | Out-Null
Copy-Item (Join-Path $env:CARGO_TARGET_DIR "$triple\release\footagefix.exe"), README.md, LICENSE $stage
Push-Location $stage
Run 7z.exe a -tzip -bd (Join-Path $out "footagefix-cli-$Version-$triple.zip") footagefix.exe README.md LICENSE
Pop-Location
Remove-Item -Recurse -Force $stage
Get-ChildItem $out | Format-Table Name, Length -AutoSize | Out-String | Write-Output
Write-Output 'windows release build done'
