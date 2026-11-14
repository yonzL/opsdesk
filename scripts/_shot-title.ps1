# 按窗口标题截图（同进程多窗口时用）。
# 用法: powershell -File scripts\_shot-title.ps1 -TitleLike "分发文件" -Out docs\img\x.png
param(
    [string]$TitleLike = "分发",
    [string]$Out = "$env:TEMP\shot.png",
    # 指定进程名时，只抓该进程的窗口（自绘标题栏的程序靠标题抓不到）
    [string]$ProcessName = ""
)

Add-Type -AssemblyName System.Drawing
Add-Type @"
using System;
using System.Text;
using System.Runtime.InteropServices;
public class WinShot {
    public delegate bool EnumProc(IntPtr h, IntPtr p);
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc f, IntPtr p);
    [DllImport("user32.dll")] public static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint procId);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr hdc, uint f);
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
}
"@

$script:matchPid = 0
if ($ProcessName) {
    $proc = Get-Process -Name $ProcessName -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($proc) { $script:matchPid = $proc.Id }
}
$script:targets = @()
$cb = [WinShot+EnumProc] {
    param($h, $p)
    if ([WinShot]::IsWindowVisible($h)) {
        $sb = New-Object System.Text.StringBuilder 512
        [void][WinShot]::GetWindowText($h, $sb, 512)
        $title = $sb.ToString()
        $ownerId = 0
        [void][WinShot]::GetWindowThreadProcessId($h, [ref]$ownerId)
        $okByTitle = $title -and $title.Contains($TitleLike)
        $okByPid = $script:matchPid -ne 0 -and $ownerId -eq $script:matchPid
        if ($okByPid -or ($script:matchPid -eq 0 -and $okByTitle)) {
            $script:targets += , @($h, $title)
        }
    }
    return $true
}
[void][WinShot]::EnumWindows($cb, [IntPtr]::Zero)

if ($script:targets.Count -eq 0) {
    "no window matching '$TitleLike'"
    exit 1
}

$h = $script:targets[0][0]
$title = $script:targets[0][1]
$r = New-Object WinShot+RECT
[void][WinShot]::GetWindowRect($h, [ref]$r)
$w = $r.R - $r.L
$hh = $r.B - $r.T
if ($w -le 0 -or $hh -le 0) { "bad rect for '$title'"; exit 1 }

$bmp = New-Object System.Drawing.Bitmap $w, $hh
$g = [System.Drawing.Graphics]::FromImage($bmp)
$hdc = $g.GetHdc()
$ok = [WinShot]::PrintWindow($h, $hdc, 2)
$g.ReleaseHdc($hdc)
$bmp.Save($Out, [System.Drawing.Imaging.ImageFormat]::Png)
"title='$title' rect=$($r.L),$($r.T) size=${w}x${hh} printWindow=$ok out=$Out"
$g.Dispose()
$bmp.Dispose()
