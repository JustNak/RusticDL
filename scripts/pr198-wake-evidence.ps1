# Launch the release rusticdl.exe once per placement, broadcast a wake, and
# sample the real HWND for 2 seconds. CSVs start with `# sha=<HEAD>`.
param(
    [Parameter(Mandatory = $true)][string]$Exe,
    [Parameter(Mandatory = $true)][string]$OutDir,
    [Parameter(Mandatory = $true)][string]$Sha
)

$ErrorActionPreference = "Stop"
$utf8 = New-Object System.Text.UTF8Encoding $false

if (-not (Test-Path -LiteralPath $Exe)) {
    throw "release binary not found: $Exe"
}
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

Add-Type -TypeDefinition @"
using System;
using System.Text;
using System.Runtime.InteropServices;
public static class WakeEvidence {
    public delegate bool EnumProc(IntPtr hWnd, IntPtr lParam);
    [StructLayout(LayoutKind.Sequential)]
    public struct RECT { public int Left, Top, Right, Bottom; }
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc lpEnumFunc, IntPtr lParam);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint pid);
    [DllImport("user32.dll")] public static extern int GetWindowText(IntPtr hWnd, StringBuilder lpString, int nMaxCount);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hWnd);
    [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr hWnd);
    [DllImport("user32.dll")] public static extern bool IsZoomed(IntPtr hWnd);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hWnd, out RECT lpRect);
    [DllImport("user32.dll")] public static extern bool IsWindow(IntPtr hWnd);
    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr hWnd, int nCmdShow);
    [DllImport("user32.dll")] public static extern IntPtr SendMessageTimeout(IntPtr hWnd, uint Msg, IntPtr wParam, IntPtr lParam, uint fuFlags, uint uTimeout, out IntPtr lpdwResult);
    public static IntPtr FindMain(uint pid) {
        IntPtr best = IntPtr.Zero;
        int bestArea = -1;
        bool bestTitle = false;
        EnumWindows((h, l) => {
            uint owner = 0;
            GetWindowThreadProcessId(h, out owner);
            if (owner != pid) return true;
            var sb = new StringBuilder(512);
            GetWindowText(h, sb, sb.Capacity);
            string title = sb.ToString();
            bool titled = title.IndexOf("RusticDL", StringComparison.OrdinalIgnoreCase) >= 0;
            RECT r;
            if (!GetWindowRect(h, out r)) return true;
            int area = Math.Max(0, r.Right - r.Left) * Math.Max(0, r.Bottom - r.Top);
            if (titled && !bestTitle) { best = h; bestArea = area; bestTitle = true; }
            else if (titled == bestTitle && area > bestArea) { best = h; bestArea = area; }
            return true;
        }, IntPtr.Zero);
        return best;
    }
}
"@

$WM_CLOSE = 0x0010
$WM_POWER = 0x0218
$WM_DISPLAY = 0x007E
$PBT_AUTO = [IntPtr]0x0012
$PBT_SUSPEND = [IntPtr]0x0007
$SMTO_ABORTIFHUNG = 2

function Stop-App($proc) {
    if ($null -eq $proc) { return }
    try {
        if (-not $proc.HasExited) {
            Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue
            $proc.WaitForExit(5000) | Out-Null
        }
    } catch {}
}

function Write-Evidence($path, $lines) {
    $text = "# sha=$Sha`r`n" + ($lines -join "`r`n")
    if ($lines.Count -gt 0) { $text += "`r`n" }
    [System.IO.File]::WriteAllText($path, $text, $utf8)
}

function Get-Sample($hwnd) {
    $visible = [WakeEvidence]::IsWindowVisible($hwnd)
    $iconic = [WakeEvidence]::IsIconic($hwnd)
    $zoomed = [WakeEvidence]::IsZoomed($hwnd)
    $rect = New-Object WakeEvidence+RECT
    [void][WakeEvidence]::GetWindowRect($hwnd, [ref]$rect)
    return [pscustomobject]@{
        Visible = [int]$visible
        Iconic  = [int]$iconic
        Zoomed  = [int]$zoomed
        Left    = $rect.Left
        Top     = $rect.Top
        Right   = $rect.Right
        Bottom  = $rect.Bottom
    }
}

function Format-Sample($t, $s) {
    "{0},{1},{2},{3},{4},{5},{6},{7}" -f $t, $s.Visible, $s.Iconic, $s.Zoomed, $s.Left, $s.Top, $s.Right, $s.Bottom
}

function Send-Wake($hwnd) {
    $result = [IntPtr]::Zero
    [void][WakeEvidence]::SendMessageTimeout($hwnd, $WM_POWER, $PBT_AUTO, [IntPtr]::Zero, $SMTO_ABORTIFHUNG, 5000, [ref]$result)
    [void][WakeEvidence]::SendMessageTimeout($hwnd, $WM_POWER, $PBT_SUSPEND, [IntPtr]::Zero, $SMTO_ABORTIFHUNG, 5000, [ref]$result)
    [void][WakeEvidence]::SendMessageTimeout($hwnd, $WM_DISPLAY, [IntPtr]32, [IntPtr]::Zero, $SMTO_ABORTIFHUNG, 5000, [ref]$result)
}

$savedAppData = $env:APPDATA
$savedLocal = $env:LOCALAPPDATA
$failures = @()

foreach ($state in @("tray-hidden", "open", "minimized", "maximized")) {
    $dir = Join-Path $OutDir $state
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
    $csv = Join-Path $OutDir "$state.csv"
    $lines = New-Object System.Collections.Generic.List[string]
    $lines.Add("t_ms,visible,iconic,zoomed,left,top,right,bottom")
    $proc = $null
    $note = ""
    try {
        $env:APPDATA = Join-Path $dir "appdata"
        $env:LOCALAPPDATA = Join-Path $dir "localappdata"
        New-Item -ItemType Directory -Force -Path $env:APPDATA, $env:LOCALAPPDATA | Out-Null
        $proc = Start-Process -FilePath (Resolve-Path $Exe) -WorkingDirectory (Split-Path -Parent (Resolve-Path $Exe)) -PassThru -WindowStyle Normal `
            -RedirectStandardOutput (Join-Path $dir "stdout.txt") -RedirectStandardError (Join-Path $dir "stderr.txt")
        $hwnd = [IntPtr]::Zero
        $deadline = (Get-Date).AddSeconds(60)
        while ((Get-Date) -lt $deadline) {
            if ($proc.HasExited) { break }
            $hwnd = [WakeEvidence]::FindMain([uint32]$proc.Id)
            if ($hwnd -ne [IntPtr]::Zero -and [WakeEvidence]::IsWindowVisible($hwnd)) { break }
            Start-Sleep -Milliseconds 200
        }
        if ($proc.HasExited -or $hwnd -eq [IntPtr]::Zero) {
            $code = if ($proc.HasExited) { $proc.ExitCode } else { "still-running" }
            $note = "no RusticDL window after wait; exit=$code"
            throw $note
        }
        Start-Sleep -Milliseconds 500

        if ($state -eq "tray-hidden") {
            $result = [IntPtr]::Zero
            [void][WakeEvidence]::SendMessageTimeout($hwnd, $WM_CLOSE, [IntPtr]::Zero, [IntPtr]::Zero, $SMTO_ABORTIFHUNG, 8000, [ref]$result)
            $hideDeadline = (Get-Date).AddSeconds(8)
            while ((Get-Date) -lt $hideDeadline) {
                if ($proc.HasExited) { break }
                if (-not [WakeEvidence]::IsWindowVisible($hwnd)) { break }
                Start-Sleep -Milliseconds 50
            }
            if ($proc.HasExited) {
                $note = "WM_CLOSE quit the process (exit=$($proc.ExitCode)); tray hide requires a live notification icon, and decide_close_action quits on Windows when the tray is offline"
                throw $note
            }
            if ([WakeEvidence]::IsWindowVisible($hwnd)) {
                $note = "WM_CLOSE left the window visible"
                throw $note
            }
        } elseif ($state -eq "minimized") {
            [void][WakeEvidence]::ShowWindow($hwnd, 6) # SW_MINIMIZE from the open window
            $until = (Get-Date).AddSeconds(3)
            while ((Get-Date) -lt $until -and -not [WakeEvidence]::IsIconic($hwnd)) {
                Start-Sleep -Milliseconds 50
            }
            if (-not [WakeEvidence]::IsIconic($hwnd)) {
                $note = "SW_MINIMIZE did not make the real window iconic"
                throw $note
            }
        } elseif ($state -eq "maximized") {
            [void][WakeEvidence]::ShowWindow($hwnd, 3) # SW_MAXIMIZE
            $until = (Get-Date).AddSeconds(3)
            while ((Get-Date) -lt $until -and -not [WakeEvidence]::IsZoomed($hwnd)) {
                Start-Sleep -Milliseconds 50
            }
            if (-not [WakeEvidence]::IsZoomed($hwnd)) {
                $note = "SW_MAXIMIZE did not zoom the real window"
                throw $note
            }
        }

        Start-Sleep -Milliseconds 200
        $baseline = Get-Sample $hwnd
        $lines.Add((Format-Sample (-1) $baseline))
        Send-Wake $hwnd
        $clock = [Diagnostics.Stopwatch]::StartNew()
        while ($clock.ElapsedMilliseconds -lt 2000) {
            if ($proc.HasExited) {
                $note = "process exited during sampling; exit=$($proc.ExitCode)"
                throw $note
            }
            if (-not [WakeEvidence]::IsWindow($hwnd)) {
                $note = "main HWND was destroyed during sampling"
                throw $note
            }
            $sample = Get-Sample $hwnd
            $lines.Add((Format-Sample $clock.ElapsedMilliseconds $sample))
            if ($state -eq "tray-hidden") {
                if ($sample.Visible -ne 0) {
                    $note = "tray-hidden window became visible at t=$($clock.ElapsedMilliseconds)"
                    throw $note
                }
            } else {
                $same = $sample.Visible -eq $baseline.Visible -and $sample.Iconic -eq $baseline.Iconic -and $sample.Zoomed -eq $baseline.Zoomed -and $sample.Left -eq $baseline.Left -and $sample.Top -eq $baseline.Top -and $sample.Right -eq $baseline.Right -and $sample.Bottom -eq $baseline.Bottom
                if (-not $same) {
                    $note = "state changed at t=$($clock.ElapsedMilliseconds); baseline visible=$($baseline.Visible) iconic=$($baseline.Iconic) zoomed=$($baseline.Zoomed) rect=$($baseline.Left),$($baseline.Top),$($baseline.Right),$($baseline.Bottom); now visible=$($sample.Visible) iconic=$($sample.Iconic) zoomed=$($sample.Zoomed) rect=$($sample.Left),$($sample.Top),$($sample.Right),$($sample.Bottom)"
                    throw $note
                }
            }
            Start-Sleep -Milliseconds 16
        }
        Write-Evidence $csv $lines
        Write-Host "PASS $state samples=$($lines.Count - 1)"
    } catch {
        $failures += "${state}: $($_.Exception.Message)"
        if ($note -eq "") { $note = $_.Exception.Message }
        $lines.Add("# error=$note")
        Write-Evidence $csv $lines
        Write-Host "FAIL $state $note"
    } finally {
        Stop-App $proc
        Start-Sleep -Milliseconds 400
    }
}

$env:APPDATA = $savedAppData
$env:LOCALAPPDATA = $savedLocal

if ($failures.Count -gt 0) {
    Write-Host ($failures -join "`n")
    exit 1
}
exit 0
