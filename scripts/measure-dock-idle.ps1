<#
.SYNOPSIS
Measures an isolated, visible Glide-Dock process on Windows x64.
.DESCRIPTION
The requested mode is recorded separately from the backend in the Dock log.
For Liquid Glass choose soft, standard, or precise refraction.
Glass visibility and adjacency are blank when no backdrop window is present.
Use -KeepVisible to turn off smart hiding in the isolated test configuration.
.EXAMPLE
pwsh -File scripts/measure-dock-idle.ps1 -DurationSeconds 86400
.EXAMPLE
pwsh -File scripts/measure-dock-idle.ps1 -DurationSeconds 1800 -Cpu
.EXAMPLE
pwsh -File scripts/measure-dock-idle.ps1 -Mode auto -Material liquid_glass -Refraction precise -DurationSeconds 60 -SampleSeconds 5
#>
[CmdletBinding()]
param(
    [ValidateRange(5, 604800)][int]$DurationSeconds = 86400,
    [ValidateRange(1, 600)][int]$SampleSeconds = 60,
    [string]$Executable = (Join-Path $PSScriptRoot '..\target\release\glide-dock.exe'),
    [string]$OutputDirectory = (Join-Path $PSScriptRoot '..\target\idle-measurements'),
    [switch]$Cpu,
    [Alias('RenderMode')][ValidateSet('auto','cpu','gpu')][string]$Mode = 'gpu',
    [Alias('BackgroundStyle')][ValidateSet('frosted','liquid_glass','liquid_lite','modern_glass',
        'aurora','crystal','clear_glass','translucent','transparent')][string]$Material = 'crystal',
    [ValidateSet('desktop','dynamic','topmost')][string]$Layer = 'topmost',
    [switch]$KeepVisible,
    [ValidateSet('soft','standard','precise')][string]$Refraction = 'standard'
)
$ErrorActionPreference = 'Stop'
if ($Cpu -and $PSBoundParameters.ContainsKey('Mode') -and $Mode -ne 'cpu') {
    throw 'The -Cpu switch cannot be combined with a different -Mode.'
}
$Mode = if ($Cpu) { 'cpu' } else { $Mode.ToLowerInvariant() }
$Layer = $Layer.ToLowerInvariant()
$Material = $Material.ToLowerInvariant()
if ($PSBoundParameters.ContainsKey('Refraction') -and $Material -ne 'liquid_glass') {
    throw '-Refraction requires -Material liquid_glass.'
}
if (-not [Environment]::Is64BitProcess -or $env:OS -ne 'Windows_NT') {
    throw 'Use 64-bit PowerShell on Windows.'
}
$exe = (Resolve-Path -LiteralPath $Executable).Path
if (-not ('GlideIdleProbe' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Diagnostics;
using System.Runtime.InteropServices;

public static class GlideIdleProbe {
    [DllImport("user32.dll", CharSet=CharSet.Unicode)]
    static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string cls, string title);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr w, out uint id);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr w);
    [DllImport("user32.dll")] public static extern uint GetGuiResources(IntPtr p, uint kind);
    [DllImport("user32.dll")] static extern IntPtr GetWindow(IntPtr w, uint cmd);
    [DllImport("user32.dll")] static extern bool PostMessageW(IntPtr w, uint msg, IntPtr wp, IntPtr lp);
    [DllImport("psapi.dll")] static extern bool QueryWorkingSet(IntPtr p, IntPtr buf, int bytes);

    public static IntPtr Find(string cls, int pid) {
        IntPtr w = IntPtr.Zero;
        uint owner;
        while ((w = FindWindowEx(IntPtr.Zero, w, cls, null)) != IntPtr.Zero) {
            GetWindowThreadProcessId(w, out owner);
            if (pid == 0 || owner == pid) return w;
        }
        return IntPtr.Zero;
    }
    public static bool Adjacent(IntPtr dock, IntPtr glass) {
        return glass != IntPtr.Zero && GetWindow(dock, 2) == glass;
    }
    public static bool Close(int pid) {
        var w = Find("Glide-Dock.DockWindow", pid);
        return w != IntPtr.Zero && PostMessageW(w, 16, IntPtr.Zero, IntPtr.Zero);
    }
    public static long PrivateWorkingSet(Process process) {
        int pageSize = Environment.SystemPageSize;
        long pages = Math.Min(1000000L, process.WorkingSet64 / pageSize + 8192);
        int bytes = (int)(pages + 1) * IntPtr.Size;
        IntPtr buffer = Marshal.AllocHGlobal(bytes);
        try {
            if (!QueryWorkingSet(process.Handle, buffer, bytes)) return -1;
            long count = Marshal.ReadInt64(buffer);
            if (count < 0 || count > pages) return -1;
            long owned = 0;
            for (int i=1; i<=count; i++)
                if ((Marshal.ReadInt64(buffer, i*IntPtr.Size) & 256) == 0) owned++;
            return owned * pageSize;
        } finally {
            Marshal.FreeHGlobal(buffer);
        }
    }
}
'@
}

$dockClass = 'Glide-Dock.DockWindow'
if ([GlideIdleProbe]::Find($dockClass, 0) -ne [IntPtr]::Zero) {
    throw 'An existing Dock is running. It has been left untouched.'
}
$run = Join-Path $OutputDirectory ("{0:yyyyMMdd-HHmmss}-{1}" -f (Get-Date), [guid]::NewGuid().ToString('N').Substring(0,8))
$run = (New-Item -Path $run -ItemType Directory).FullName
$csv = Join-Path $run 'samples.csv'
$config = Join-Path $run 'config.json'
# Use harmless folder targets so an accidental click cannot run a program.
$items = foreach ($id in 1..20) {
    $folder = (New-Item -Path (Join-Path $run "item-$id") -ItemType Directory).FullName
    @{ id=$id; kind='folder'; target_path=$folder; display_name="Sample $id"
       icon_location="$env:SystemRoot\System32\shell32.dll,$id" }
}
$appearance = @{
    layer=$Layer
    background_style=$Material
    render_mode=$Mode
    liquid_window_refraction=($Refraction -ne 'soft')
    precise_liquid_refraction=($Refraction -eq 'precise')
}
$settings = @{
    version=7
    appearance=$appearance
    behavior=@{ auto_hide=(-not $KeepVisible); auto_hide_mode='smart'; toggle_hotkey=@{ enabled=$false } }
    items=@($items)
}
[IO.File]::WriteAllText($config, ($settings | ConvertTo-Json -Depth 6), [Text.UTF8Encoding]::new($false))
$start = [Diagnostics.ProcessStartInfo]::new()
$start.FileName = $exe
$start.WorkingDirectory = $run
$start.UseShellExecute = $false
$start.Arguments = '--config "' + $config + '"'
$start.EnvironmentVariables['APPDATA'] = $run
$start.EnvironmentVariables['LOCALAPPDATA'] = $run
$start.EnvironmentVariables['GLIDE_DOCK_GUARDED'] = '1'
$start.EnvironmentVariables['GLIDE_DOCK_FRAME_STATS'] = '1'
$start.EnvironmentVariables['RUST_LOG'] = 'info'
$start.EnvironmentVariables.Remove('GLIDE_DOCK_RENDERER')
$start.EnvironmentVariables.Remove('GLIDE_DOCK_GPU_TEST_FAULT')
$process = [Diagnostics.Process]::Start($start)
try {
    $timer = [Diagnostics.Stopwatch]::StartNew()
    do {
        if ($process.HasExited) { throw "Dock exited during startup. See $run" }
        $hwnd = [GlideIdleProbe]::Find($dockClass, $process.Id)
        if ($hwnd -ne [IntPtr]::Zero) { break }
        if ($timer.Elapsed.TotalSeconds -gt 15) { throw "No Dock window. See $run" }
        Start-Sleep -Milliseconds 100
    } while ($true)
    Write-Host "Sampling PID $($process.Id) into $csv"
    $marks = @(0,5,15,60,1800,7200,28800,86400,$DurationSeconds)
    $regular = for ($s=$SampleSeconds; $s -lt $DurationSeconds; $s+=$SampleSeconds) { $s }
    $times = ($marks + @($regular)) | Where-Object { $null -ne $_ -and $_ -le $DurationSeconds } | Sort-Object -Unique
    $lastTime = $null
    $lastCpu = 0
    foreach ($due in $times) {
        while (($remain = $due - $timer.Elapsed.TotalSeconds) -gt 0) {
            $ms = [Math]::Max(1, [int][Math]::Min(2000, [Math]::Ceiling($remain*1000)))
            if ($process.WaitForExit($ms)) { throw "Dock exited before $due seconds. See $run" }
        }
        $process.Refresh()
        if ($process.HasExited -or [GlideIdleProbe]::Find($dockClass, $process.Id) -ne $hwnd) {
            throw "Dock process or window disappeared. See $run"
        }
        $elapsed = $timer.Elapsed.TotalSeconds
        $totalCpu = $process.TotalProcessorTime.TotalSeconds
        $percent = if ($null -ne $lastTime -and $elapsed -gt $lastTime) {
            [Math]::Round(100 * ($totalCpu - $lastCpu) / ($elapsed - $lastTime) / [Environment]::ProcessorCount, 5)
        }
        $lastCpu = $totalCpu
        $lastTime = $elapsed
        $glass = [GlideIdleProbe]::Find('Glide-Dock.GlassBackdrop', $process.Id)
        $hasGlassWindow = $glass -ne [IntPtr]::Zero
        $private = [GlideIdleProbe]::PrivateWorkingSet($process)
        [pscustomobject]@{
            utc=[DateTime]::UtcNow.ToString('o')
            configVersion=$settings.version
            requestedMode=$Mode
            material=$Material
            requestedRefraction=$(if ($Material -eq 'liquid_glass') { $Refraction })
            layer=$Layer
            targetSeconds=$due
            elapsedSeconds=[Math]::Round($elapsed, 3)
            cpuPercent=$percent
            cpuSeconds=$totalCpu
            privateWorkingSetBytes=$(if ($private -ge 0) { $private })
            privateCommitBytes=$process.PrivateMemorySize64
            workingSetBytes=$process.WorkingSet64
            peakWorkingSetBytes=$process.PeakWorkingSet64
            gdi=[GlideIdleProbe]::GetGuiResources($process.Handle, 0)
            user=[GlideIdleProbe]::GetGuiResources($process.Handle, 1)
            handles=$process.HandleCount
            dockVisible=[GlideIdleProbe]::IsWindowVisible($hwnd)
            glassWindowPresent=$hasGlassWindow
            glassVisible=$(if ($hasGlassWindow) { [GlideIdleProbe]::IsWindowVisible($glass) })
            glassImmediatelyBelow=$(if ($hasGlassWindow) { [GlideIdleProbe]::Adjacent($hwnd, $glass) })
        } | Export-Csv -LiteralPath $csv -Append -Encoding UTF8
    }
} finally {
    if (-not $process.HasExited) {
        if (-not [GlideIdleProbe]::Close($process.Id) -or -not $process.WaitForExit(10000)) {
            Write-Warning "Test PID $($process.Id) did not close normally."
        }
    }
    $process.Dispose()
}
Write-Host "Sampling complete. Review $csv and the session logs in $run."
