# Benchmark: Rust rewrite vs Electron original (packaged build).
# Measures, per app: startup-to-window, idle RAM/CPU (settled tree), and
# peak RAM/CPU under sustained download traffic (3x parallel 100 MB downloads).
# Results are printed as JSON lines; see docs/RUST-BENCHMARK.md for the write-up.
param(
  [string]$ElectronExe = "$PSScriptRoot\..\..\app\dist\win-unpacked\Data Monitor.exe",
  [string]$RustExe = "$PSScriptRoot\..\target\release\data-monitor.exe",
  [int]$IdleSeconds = 20,
  [int]$PeakSeconds = 20
)

function Get-TreePids([int]$Root) {
  $all = Get-CimInstance Win32_Process | Select-Object ProcessId, ParentProcessId
  $q = [System.Collections.Generic.Queue[int]]::new()
  $q.Enqueue($Root)
  $tree = [System.Collections.Generic.List[int]]::new()
  while ($q.Count -gt 0) {
    $id = $q.Dequeue()
    $tree.Add($id)
    foreach ($c in ($all | Where-Object ParentProcessId -eq $id)) { $q.Enqueue([int]$c.ProcessId) }
  }
  return $tree
}

function Measure-Tree([int]$Root, [int]$Seconds, [string]$Label) {
  $pids = Get-TreePids $Root
  $procs = @($pids | ForEach-Object { Get-Process -Id $_ -ErrorAction SilentlyContinue })
  $cpu0 = ($procs | Measure-Object CPU -Sum).Sum
  $samples = @()
  $deadline = (Get-Date).AddSeconds($Seconds)
  while ((Get-Date) -lt $deadline) {
    $procs = @($pids | ForEach-Object { Get-Process -Id $_ -ErrorAction SilentlyContinue })
    if ($procs.Count) {
      $samples += [pscustomobject]@{
        WS = ($procs | Measure-Object WorkingSet64 -Sum).Sum
        Priv = ($procs | Measure-Object PrivateMemorySize64 -Sum).Sum
        N = $procs.Count
      }
    }
    Start-Sleep -Seconds 2
  }
  $procs = @($pids | ForEach-Object { Get-Process -Id $_ -ErrorAction SilentlyContinue })
  $cpu1 = ($procs | Measure-Object CPU -Sum).Sum
  $wsSorted = $samples.WS | Sort-Object
  $medianWs = if ($wsSorted.Count) { $wsSorted[[int]($wsSorted.Count / 2)] } else { 0 }
  $maxWs = if ($samples.Count) { ($samples | Measure-Object WS -Maximum).Maximum } else { 0 }
  [pscustomobject]@{
    label = $Label
    processes = $pids.Count
    ws_median_mb = [math]::Round($medianWs / 1MB, 1)
    ws_max_mb = [math]::Round($maxWs / 1MB, 1)
    private_mb = [math]::Round((($samples | Select-Object -Last 1).Priv) / 1MB, 1)
    cpu_pct_one_core = [math]::Round(($cpu1 - $cpu0) / $Seconds * 100, 2)
    cpu_seconds = [math]::Round($cpu1 - $cpu0, 2)
  }
}

function Measure-App($Name, $Exe, $ExtraArgs) {
  $sw = [System.Diagnostics.Stopwatch]::StartNew()
  if ($ExtraArgs) {
    $p = Start-Process $Exe -ArgumentList $ExtraArgs -PassThru -WindowStyle Hidden
  } else {
    $p = Start-Process $Exe -PassThru -WindowStyle Hidden
  }
  $startupMs = $null
  while ($sw.ElapsedMilliseconds -lt 30000) {
    $p.Refresh()
    if ($p.HasExited) { break }
    if ($p.MainWindowHandle -ne 0) { $startupMs = $sw.ElapsedMilliseconds; break }
    Start-Sleep -Milliseconds 100
  }
  if ($p.HasExited) {
    return [pscustomobject]@{ app = $Name; error = "exited early code=$($p.ExitCode)" }
  }
  Start-Sleep -Seconds 18  # settle (webviews, sampler baseline, caches)
  $idle = Measure-Tree $p.Id $IdleSeconds "$Name idle"

  # Peak: sustained downloads saturating the adapter.
  $curls = 1..3 | ForEach-Object {
    Start-Process curl.exe -ArgumentList '-s -o NUL https://proof.ovh.net/files/100Mb.dat' -PassThru -WindowStyle Hidden
  }
  Start-Sleep -Seconds 4
  $peak = Measure-Tree $p.Id $PeakSeconds "$Name peak"
  $curls | ForEach-Object { Stop-Process -Id $_.Id -Force -ErrorAction SilentlyContinue }

  [pscustomobject]@{
    app = $Name
    startup_ms_to_window = $startupMs
    idle = $idle
    peak = $peak
  }
  taskkill /PID $p.Id /T /F 2>$null | Out-Null
  Start-Sleep -Seconds 2
}

$electronArgs = @("--user-data-dir=$env:TEMP\dm-bench-electron")
$electron = Measure-App "electron-packaged" $ElectronExe $electronArgs
$electron | ConvertTo-Json -Depth 5 -Compress

$rust = Measure-App "rust-release" $RustExe @()
$rust | ConvertTo-Json -Depth 5 -Compress

# Usage-query cost (dashboard data load): Rust CLI vs usage.ps1 end to end.
$rustExe = $RustExe
$times = 1..3 | ForEach-Object {
  $sw = [System.Diagnostics.Stopwatch]::StartNew()
  & $rustExe usage *> $null
  $sw.Stop(); $sw.ElapsedMilliseconds
}
"usage rust ms: $($times -join ', ') median=$((($times | Sort-Object)[1]))"
$times = 1..3 | ForEach-Object {
  $sw = [System.Diagnostics.Stopwatch]::StartNew()
  & powershell.exe -NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$PSScriptRoot\..\..\app\usage.ps1" *> $null
  $sw.Stop(); $sw.ElapsedMilliseconds
}
"usage ps1 ms: $($times -join ', ') median=$((($times | Sort-Object)[1]))"
