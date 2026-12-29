# Installs Codeg with its Windows installer, starts it, and waits until it can
# be used: codeg-cli reaches it, its window is there, and it keeps running.
# Fails otherwise. The same as check-desktop-package.sh for the other systems.
#
#   scripts/check-desktop-package.ps1 -Package codeg-setup.exe -Out FOLDER
#
# FOLDER takes what codeg-cli said and, after a failure, Codeg's logs, the
# processes and a picture of the screen. Codeg stays installed, so this is for
# machines that are thrown away. Needs PowerShell 7.
param(
  [Parameter(Mandatory)][string]$Package,
  [Parameter(Mandatory)][string]$Out
)
$ErrorActionPreference = 'Stop'
# What codeg-cli exits with is an answer, not an error of this script.
$PSNativeCommandUseErrorActionPreference = $false

if (-not $env:CI) { throw 'this installs Codeg on this machine; it is for CI' }
$Package = (Resolve-Path -LiteralPath $Package).Path
$Out = (New-Item -ItemType Directory -Force -Path $Out).FullName
$installed = Join-Path $env:LOCALAPPDATA 'codeg'
$cli = Join-Path $installed 'bin\codeg-cli.exe'
$said = Join-Path $Out 'status.txt'
$app = $null
$setup = $null

function Test-Answer {
  & $cli --runtime desktop status *> $said
  $LASTEXITCODE -eq 0
}

function Test-Window {
  $app.Refresh()
  $app.MainWindowTitle -eq 'Codeg'
}

# Waits so many seconds for a check to hold, as long as Codeg runs.
function Wait-Until([int]$Seconds, [string]$What, [scriptblock]$Check) {
  $end = (Get-Date).AddSeconds($Seconds)
  while (-not (& $Check)) {
    if ($app.HasExited) { throw "Codeg ended (exit $($app.ExitCode)) before this: $What" }
    if ((Get-Date) -gt $end) { throw "this didn't happen: $What" }
    Start-Sleep -Seconds 2
  }
  Write-Host "ok: $What"
}

function Save-Screen {
  Add-Type -AssemblyName System.Windows.Forms, System.Drawing
  $area = [System.Windows.Forms.SystemInformation]::VirtualScreen
  $picture = [System.Drawing.Bitmap]::new($area.Width, $area.Height)
  $graphics = [System.Drawing.Graphics]::FromImage($picture)
  $graphics.CopyFromScreen($area.Location, [System.Drawing.Point]::Empty, $area.Size)
  $picture.Save((Join-Path $Out 'screen.png'), [System.Drawing.Imaging.ImageFormat]::Png)
}

try {
  # Not -Wait, which also waits for what the installer leaves running. A
  # process whose handle was never asked for doesn't tell its exit code.
  $setup = Start-Process -FilePath $Package -ArgumentList '/S' -PassThru
  $null = $setup.Handle
  if (-not $setup.WaitForExit(600000)) { throw 'the installer did not finish in 10 minutes' }
  if ($setup.ExitCode -ne 0) { throw "the installer failed (exit $($setup.ExitCode))" }

  $app = Start-Process -FilePath (Join-Path $installed 'codeg.exe') -PassThru
  $null = $app.Handle
  Wait-Until 180 'codeg-cli reaches Codeg' { Test-Answer }
  Wait-Until 60 'its window is there' { Test-Window }
  Start-Sleep -Seconds 20
  Wait-Until 10 'it still answers after 20 seconds' { Test-Answer }
  if ($app.HasExited) { throw "Codeg ended by itself (exit $($app.ExitCode))" }
  Write-Host "$(Split-Path -Leaf $Package) installs and starts"
} catch {
  # What there is to see. None of it may hide why the check failed.
  try { Save-Screen } catch { Write-Warning "no picture of the screen: $_" }
  try {
    if (Test-Path $said) { Get-Content $said | Write-Host }
    Get-Process | Format-Table Id, ProcessName, MainWindowTitle, Path -AutoSize |
      Out-File -Width 300 (Join-Path $Out 'processes.txt')
    Copy-Item -Recurse (Join-Path $env:APPDATA 'app.codeg\logs') (Join-Path $Out 'logs')
  } catch { Write-Warning "$_" }
  throw
} finally {
  # With all it started; one that is ending just then is no failure.
  foreach ($process in $app, $setup) {
    if ($process -and -not $process.HasExited) {
      try { $process.Kill($true) } catch { Write-Warning "$_" }
    }
  }
}
