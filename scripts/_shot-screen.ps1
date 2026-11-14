# Screen-region capture (BitBlt), not PrintWindow.
# PrintWindow returns a partial/stale surface for Direct3D-composited (gpui) windows.
# Usage: powershell -File scripts\_shot-screen.ps1 -Out x.png [-Index 0]
param(
    [string]$ProcessName = "opsdesk-client",
    [string]$Out = "$env:TEMP\shot.png",
    [int]$Index = 0
)

Add-Type -AssemblyName System.Drawing
Add-Type @"
using System;
using System.Text;
using System.Runtime.InteropServices;
public class WScr {
    public delegate bool EnumProc(IntPtr h, IntPtr p);
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc f, IntPtr p);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint procId);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int n);
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
}
"@

$proc = Get-Process -Name $ProcessName -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $proc) { "process $ProcessName not running"; exit 1 }
$wantPid = $proc.Id

$script:found = New-Object System.Collections.ArrayList
$cb = [WScr+EnumProc] {
    param($h, $p)
    $owner = 0
    [void][WScr]::GetWindowThreadProcessId($h, [ref]$owner)
    if ($owner -ne $wantPid) { return $true }
    if (-not [WScr]::IsWindowVisible($h)) { return $true }
    $r = New-Object WScr+RECT
    [void][WScr]::GetWindowRect($h, [ref]$r)
    $area = ($r.R - $r.L) * ($r.B - $r.T)
    if ($area -gt 0) { [void]$script:found.Add([pscustomobject]@{ H = $h; R = $r; Area = $area }) }
    return $true
}
[void][WScr]::EnumWindows($cb, [IntPtr]::Zero)

if ($script:found.Count -eq 0) { "no visible window"; exit 1 }
$sorted = $script:found | Sort-Object -Property Area -Descending
if ($Index -ge $sorted.Count) { $Index = $sorted.Count - 1 }
$win = $sorted[$Index]

[void][WScr]::ShowWindow($win.H, 5)
[void][WScr]::SetForegroundWindow($win.H)
Start-Sleep -Milliseconds 800

$r = $win.R
$x = $r.L; $y = $r.T
$w = $r.R - $r.L
$hh = $r.B - $r.T
$bmp = New-Object System.Drawing.Bitmap $w, $hh
$g = [System.Drawing.Graphics]::FromImage($bmp)
$g.CopyFromScreen($x, $y, 0, 0, (New-Object System.Drawing.Size $w, $hh))
$bmp.Save($Out, [System.Drawing.Imaging.ImageFormat]::Png)
$g.Dispose(); $bmp.Dispose()
"screen-copy rect=$x,$y size=${w}x${hh} -> $Out"