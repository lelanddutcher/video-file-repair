# Installs a FootageFix Windows release and checks that it works. The release workflow runs it on
# a clean GitHub machine; it also runs on any Windows PC that has no FootageFix installed.
#
#   powershell -NoProfile -ExecutionPolicy Bypass -File windows-smoke.ps1 -Dist <dir> -Version <v>
#
# Needs a full ffmpeg on PATH: it makes the test clips and checks the repaired file. FootageFix
# itself runs with only its bundled ffmpeg.
param([Parameter(Mandatory = $true)][string]$Dist, [Parameter(Mandatory = $true)][string]$Version)
$ErrorActionPreference = 'Stop'
function Step($t) { Write-Output ''; Write-Output "== $t" }
function Check($ok, $t) { if (-not $ok) { throw "FAILED: $t" }; Write-Output "ok: $t" }
$Dist = (Resolve-Path $Dist).Path
$work = Join-Path ([IO.Path]::GetTempPath()) ("footagefix-smoke-" + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory $work | Out-Null
$ffmpeg = (Get-Command ffmpeg).Source
$ffprobe = (Get-Command ffprobe).Source
# A dry run (0.0.0-dev+sha) names the files only; the app keeps the version in package.json.
$appVersion = (Get-Content (Join-Path $PSScriptRoot '..\app\package.json') -Raw | ConvertFrom-Json).version

Step 'Make a healthy clip and a copy cut off before its index'
$ref = Join-Path $work 'healthy.mp4'; $src = Join-Path $work 'source.mp4'; $cut = Join-Path $work 'cut.mp4'
foreach ($c in @(@($ref, 4), @($src, 12))) {
  & $ffmpeg -v error -y -f lavfi -i "testsrc2=s=640x360:r=25:d=$($c[1])" -f lavfi -i "sine=440:r=48000:d=$($c[1])" `
    -c:v libx264 -g 25 -pix_fmt yuv420p -c:a aac -ac 2 $c[0]
  Check ($LASTEXITCODE -eq 0) "made $(Split-Path -Leaf $c[0])"
}
$bytes = [IO.File]::ReadAllBytes($src)
$part = New-Object byte[] ([int]($bytes.Length * 0.8))
[Array]::Copy($bytes, $part, $part.Length)
[IO.File]::WriteAllBytes($cut, $part)
$cutHash = (Get-FileHash $cut).Hash

Step 'Install the setup .exe silently'
$setup = Join-Path $Dist "FootageFix_${Version}_windows_x64-setup.exe"
$p = Start-Process -Wait -PassThru $setup -ArgumentList '/S'
Check ($p.ExitCode -eq 0) 'setup exit code 0'
$dir = Join-Path $env:LOCALAPPDATA 'FootageFix'
foreach ($f in 'footagefix-app.exe', 'ffmpeg.exe', 'ffprobe.exe', 'WinSparkle.dll', 'uninstall.exe') { Check (Test-Path "$dir\$f") "installed $f" }
$app = Get-Item "$dir\footagefix-app.exe"
Check ($app.VersionInfo.ProductVersion -like "$appVersion*") "app version $($app.VersionInfo.ProductVersion)"
& "$dir\ffmpeg.exe" -hide_banner -version | Select-Object -First 1
Check ($LASTEXITCODE -eq 0) 'the bundled ffmpeg runs'

Step 'Start the app'
$a = Start-Process -PassThru $app.FullName
Start-Sleep 15
$a.Refresh()
Check (-not $a.HasExited) 'the app is still running after 15 seconds'
Check ($a.MainWindowTitle -like '*FootageFix*') "the window is open (title '$($a.MainWindowTitle)')"
Stop-Process -Id $a.Id -Force
Start-Sleep 2

Step 'Repair the cut file with only the bundled ffmpeg'
$cli = Join-Path $work 'cli'
Expand-Archive (Join-Path $Dist "footagefix-cli-${Version}-x86_64-pc-windows-msvc.zip") $cli
$out = Join-Path $work 'out'; New-Item -ItemType Directory $out | Out-Null
$oldPath = $env:Path
$env:FOOTAGEFIX_FFMPEG = "$dir\ffmpeg.exe"; $env:FOOTAGEFIX_FFPROBE = "$dir\ffprobe.exe"
$env:Path = 'C:\Windows\System32'
& "$cli\footagefix.exe" fix $cut --reference $ref --out-dir $out
$rc = $LASTEXITCODE
$env:Path = $oldPath
Check ($rc -eq 0) 'footagefix fix exit code 0'
$fixed = @(Get-ChildItem $out -Filter '*_repaired*')
Check ($fixed.Count -eq 1) 'one repaired file'
$ErrorActionPreference = 'Continue'  # PowerShell 5.1 turns stderr lines into errors
$errors = & $ffmpeg -v error -i $fixed[0].FullName -f null - 2>&1
$ErrorActionPreference = 'Stop'
Check (-not $errors) "ffmpeg decodes it without a message $errors"
$frames = [int](& $ffprobe -v error -count_frames -select_streams v:0 -show_entries stream=nb_read_frames -of csv=p=0 $fixed[0].FullName).Trim(',')
Check ($frames -ge 200 -and $frames -lt 300) "$frames of 300 frames recovered from 80 % of the file"
$v = [double](& $ffprobe -v error -select_streams v:0 -show_entries stream=duration -of csv=p=0 $fixed[0].FullName).Trim(',')
$s = [double](& $ffprobe -v error -select_streams a:0 -show_entries stream=duration -of csv=p=0 $fixed[0].FullName).Trim(',')
Check ([Math]::Abs($v - $s) -le 0.04) "sound ($s s) and picture ($v s) agree within one frame"
Check ((Get-FileHash $cut).Hash -eq $cutHash) 'the broken file was not changed'

Step 'Uninstall'
Start-Process -Wait "$dir\uninstall.exe" -ArgumentList '/S'
for ($i = 0; $i -lt 30 -and (Test-Path $app.FullName); $i++) { Start-Sleep 1 }
Check (-not (Test-Path $app.FullName)) 'the app is gone'

Step 'Install and remove the .msi'
$msi = Join-Path $Dist "FootageFix_${Version}_windows_x64_en-US.msi"
foreach ($mode in '/i', '/x') {
  $p = Start-Process msiexec.exe -Wait -PassThru -ArgumentList @($mode, "`"$msi`"", '/qn', '/norestart')
  Check ($p.ExitCode -eq 0) "msiexec $mode exit code 0"
  # The .msi reuses the folder of an earlier setup .exe install when the registry still names it.
  $found = @("$env:ProgramFiles\FootageFix", $dir | Where-Object { Test-Path "$_\footagefix-app.exe" })
  Check (($found.Count -eq 1) -eq ($mode -eq '/i')) "app folder after ${mode}: '$found'"
}
Remove-Item -Recurse -Force $work
Write-Output ''; Write-Output 'windows smoke test passed'
