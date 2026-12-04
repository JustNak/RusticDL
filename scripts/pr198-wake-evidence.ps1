# Smoke test of the release rusticdl.exe. This runner has no real monitor
# removal, so a connected monitor means GPUI returns before SW_SHOWNORMAL.
# A pass here does not prove the display-change skip. The HWND test whose
# previous procedure always calls SW_SHOWNORMAL is the lock for that.
#
# CSVs start with `# sha=<HEAD>`. The sampler thread is running before the
# wake messages are sent, so a show that exists only during SendMessageTimeout
# is still recorded.
param(
    [switch]$SelfTest,
    [string]$Exe,
    [string]$OutDir,
    [string]$Sha
)

$ErrorActionPreference = "Stop"
$utf8 = New-Object System.Text.UTF8Encoding $false

function Get-WakeCsvResult([string]$Path, [string]$ExpectedSha) {
    if (-not (Test-Path -LiteralPath $Path)) {
        return "missing file"
    }
    $bytes = [System.IO.File]::ReadAllBytes($Path)
    if ($bytes.Length -eq 0) {
        return "empty file"
    }
    $text = [System.IO.File]::ReadAllText($Path)
    $lines = @($text -split "`r?`n" | Where-Object { $_ -ne "" })
    if ($lines.Count -eq 0) {
        return "empty file"
    }
    foreach ($line in $lines) {
        if ($line.StartsWith("# error=")) {
            return "trailing error line"
        }
    }
    if ($lines[0] -ne "# sha=$ExpectedSha") {
        return "wrong or missing sha line"
    }
    $header = $lines | Where-Object { $_ -like "t_ms,*" } | Select-Object -First 1
    if (-not $header) {
        return "missing t_ms header"
    }
    $data = @($lines | Where-Object { -not $_.StartsWith("#") -and $_ -notlike "t_ms,*" })
    if ($data.Count -eq 0) {
        return "header-only file"
    }
    $rows = New-Object System.Collections.Generic.List[object]
    foreach ($row in $data) {
        $cols = $row.Split(",")
        if ($cols.Count -ne 9) {
            return "wrong column count"
        }
        $rows.Add([pscustomobject]@{
                Phase   = $cols[1]
                Visible = $cols[2]
                Iconic  = $cols[3]
                Zoomed  = $cols[4]
                Left    = $cols[5]
                Top     = $cols[6]
                Right   = $cols[7]
                Bottom  = $cols[8]
            })
    }
    $wake = @($rows | Where-Object { $_.Phase -eq "wake" })
    if ($wake.Count -eq 0) {
        return "no wake rows"
    }
    $baseline = @($rows | Where-Object { $_.Phase -eq "baseline" })
    $settled = @($rows | Where-Object { $_.Phase -eq "settled" })
    if ($baseline.Count -eq 0 -or $settled.Count -eq 0) {
        return "missing expected row"
    }
    $leaf = [System.IO.Path]::GetFileName($Path)
    if ($leaf.StartsWith("tray-hidden")) {
        foreach ($row in $rows) {
            if ($row.Visible -ne "0") {
                return "extra show row on tray-hidden"
            }
        }
    }
    if ($leaf.StartsWith("minimized") -and $baseline[0].Iconic -eq "1") {
        foreach ($row in $wake) {
            if ($row.Iconic -eq "0") {
                return "unfixed min-to-normal flip"
            }
        }
    }
    # Replay: wake rows keep the baseline rect and iconic flag. The
    # minimized flip keeps the token above. Tray-hidden is visibility only.
    if (-not $leaf.StartsWith("tray-hidden")) {
        foreach ($row in $wake) {
            if ($row.Left -ne $baseline[0].Left -or $row.Top -ne $baseline[0].Top -or $row.Right -ne $baseline[0].Right -or $row.Bottom -ne $baseline[0].Bottom) {
                return "wake rect mismatch"
            }
            if (-not $leaf.StartsWith("minimized") -and $row.Iconic -ne $baseline[0].Iconic) {
                return "wake iconic mismatch"
            }
        }
    }
    if ($leaf.StartsWith("maximized") -and $settled[-1].Zoomed -eq "0") {
        return "maximized ends normal"
    }
    if ($leaf.StartsWith("maximized")) {
        $end = $settled[-1]
        if ($end.Left -ne $baseline[0].Left -or $end.Top -ne $baseline[0].Top -or $end.Right -ne $baseline[0].Right -or $end.Bottom -ne $baseline[0].Bottom) {
            return "maximized wrong rect"
        }
    }
    if ($leaf.StartsWith("open") -and $settled[-1].Iconic -ne "0") {
        return "open ends iconic"
    }
    return "pass"
}

function Test-WakeCsv([string]$Path, [string]$ExpectedSha) {
    $result = Get-WakeCsvResult $Path $ExpectedSha
    if ($result -ne "pass") {
        throw $result
    }
}

if ($SelfTest) {
    $dir = Join-Path ([System.IO.Path]::GetTempPath()) "pr198-csv-selftest"
    if (Test-Path -LiteralPath $dir) {
        Remove-Item -LiteralPath $dir -Recurse -Force
    }
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
    $expect = "abc123"
    $header = "t_ms,phase,visible,iconic,zoomed,left,top,right,bottom"
    $goodBody = "# sha=$expect`r`n$header`r`n-1,baseline,1,0,0,0,0,10,10`r`n0,wake,1,0,0,0,0,10,10`r`n100,settled,1,0,0,0,0,10,10`r`n"
    $cases = @(
        @{ File = "good.csv"; Result = "pass"; Body = $goodBody },
        @{ File = "missing-expected-row.csv"; Result = "missing expected row"; Body = "# sha=$expect`r`n$header`r`n0,wake,1,0,0,0,0,10,10`r`n100,settled,1,0,0,0,0,10,10`r`n" },
        @{ File = "minimized-unfixed-flip.csv"; Result = "unfixed min-to-normal flip"; Body = "# sha=$expect`r`n$header`r`n-1,baseline,1,1,0,0,0,10,10`r`n0,wake,1,0,0,0,0,10,10`r`n100,settled,1,1,0,0,0,10,10`r`n" },
        @{ File = "tray-hidden-extra-show.csv"; Result = "extra show row on tray-hidden"; Body = "# sha=$expect`r`n$header`r`n-1,baseline,0,0,0,0,0,10,10`r`n0,wake,1,0,0,0,0,10,10`r`n100,settled,0,0,0,0,0,10,10`r`n" },
        @{ File = "trailing-error.csv"; Result = "trailing error line"; Body = "$goodBody# error=state did not follow the user restore`r`n" },
        @{ File = "wrong-column-count.csv"; Result = "wrong column count"; Body = "# sha=$expect`r`n$header`r`n1,wake,1`r`n" },
        @{ File = "no-wake-rows.csv"; Result = "no wake rows"; Body = "# sha=$expect`r`n$header`r`n-1,baseline,1,0,0,0,0,10,10`r`n100,settled,1,0,0,0,0,10,10`r`n" },
        @{ File = "empty.csv"; Result = "empty file"; Body = $null },
        @{ File = "header-only.csv"; Result = "header-only file"; Body = "# sha=$expect`r`n$header`r`n" },
        @{ File = "maximized-ends-normal.csv"; Result = "maximized ends normal"; Body = "# sha=$expect`r`n$header`r`n-1,baseline,1,0,1,-8,-8,1032,728`r`n0,wake,1,0,1,-8,-8,1032,728`r`n100,settled,1,0,0,0,0,10,10`r`n" },
        @{ File = "open-ends-iconic.csv"; Result = "open ends iconic"; Body = "# sha=$expect`r`n$header`r`n-1,baseline,1,0,0,0,0,10,10`r`n0,wake,1,0,0,0,0,10,10`r`n100,settled,1,1,0,0,0,10,10`r`n" },
        @{ File = "maximized-wrong-rect.csv"; Result = "maximized wrong rect"; Body = "# sha=$expect`r`n$header`r`n-1,baseline,1,0,1,-8,-8,1032,728`r`n0,wake,1,0,1,-8,-8,1032,728`r`n100,settled,1,0,1,0,0,100,100`r`n" },
        @{ File = "wake-rect-mismatch.csv"; Result = "wake rect mismatch"; Body = "# sha=$expect`r`n$header`r`n-1,baseline,1,0,0,0,0,10,10`r`n0,wake,1,0,0,1,0,10,10`r`n100,settled,1,0,0,0,0,10,10`r`n" }
    )
    $mismatches = 0
    foreach ($case in $cases) {
        $path = Join-Path $dir $case.File
        if ($null -eq $case.Body) {
            [System.IO.File]::WriteAllBytes($path, [byte[]]@())
        } else {
            [System.IO.File]::WriteAllText($path, $case.Body, $utf8)
        }
        $got = Get-WakeCsvResult $path $expect
        Write-Host "SELFTEST $($case.File) => $got"
        if ($got -ne $case.Result) {
            Write-Host "SELFTEST $($case.File) expected $($case.Result)"
            $mismatches++
        }
    }
    if ($mismatches -ne 0) {
        exit 1
    }
    exit 0
}

if ([string]::IsNullOrWhiteSpace($Exe) -or [string]::IsNullOrWhiteSpace($OutDir) -or [string]::IsNullOrWhiteSpace($Sha)) {
    throw "Exe, OutDir, and Sha are required unless -SelfTest is set"
}

if (-not (Test-Path -LiteralPath $Exe)) {
    throw "release binary not found: $Exe"
}
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

Add-Type -TypeDefinition @"
using System;
using System.Collections;
using System.Diagnostics;
using System.Text;
using System.Threading;
using System.Runtime.InteropServices;
public static class WakeEvidence {
    public delegate bool EnumProc(IntPtr hWnd, IntPtr lParam);
    [StructLayout(LayoutKind.Sequential)]
    public struct RECT { public int Left, Top, Right, Bottom; }
    public class SampleGate {
        public volatile bool Stop;
        public string Phase = "wake";
    }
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
    public static string Sample(IntPtr hWnd, long t, string phase) {
        RECT r;
        GetWindowRect(hWnd, out r);
        int visible = IsWindowVisible(hWnd) ? 1 : 0;
        int iconic = IsIconic(hWnd) ? 1 : 0;
        int zoomed = IsZoomed(hWnd) ? 1 : 0;
        return t + "," + phase + "," + visible + "," + iconic + "," + zoomed + "," + r.Left + "," + r.Top + "," + r.Right + "," + r.Bottom;
    }
    public static Thread StartSampler(IntPtr hwnd, SampleGate gate, IList rows) {
        var thread = new Thread(() => {
            var clock = Stopwatch.StartNew();
            while (!gate.Stop) {
                rows.Add(Sample(hwnd, clock.ElapsedMilliseconds, gate.Phase ?? "wake"));
                Thread.Sleep(16);
            }
        });
        thread.IsBackground = true;
        thread.Start();
        return thread;
    }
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
$PBT_SUSPEND = [IntPtr]0x0004
$PBT_CRITICAL = [IntPtr]0x0006
$PBT_RESUMESUSPEND = [IntPtr]0x0007
$PBT_AUTO = [IntPtr]0x0012
$SMTO_ABORTIFHUNG = 2
$SW_MINIMIZE = 6
$SW_RESTORE = 9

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

function Send-Power($hwnd, $code) {
    $result = [IntPtr]::Zero
    [void][WakeEvidence]::SendMessageTimeout($hwnd, $WM_POWER, $code, [IntPtr]::Zero, $SMTO_ABORTIFHUNG, 5000, [ref]$result)
}

function Send-Display($hwnd) {
    $result = [IntPtr]::Zero
    [void][WakeEvidence]::SendMessageTimeout($hwnd, $WM_DISPLAY, [IntPtr]32, [IntPtr]::Zero, $SMTO_ABORTIFHUNG, 5000, [ref]$result)
}

function Send-DisplayChangeFirst($hwnd) {
    Send-Power $hwnd $PBT_SUSPEND
    Send-Display $hwnd
    Send-Power $hwnd $PBT_AUTO
    Send-Power $hwnd $PBT_RESUMESUSPEND
    Send-Power $hwnd $PBT_CRITICAL
}

function Send-ClassicWake($hwnd) {
    Send-Power $hwnd $PBT_SUSPEND
    Send-Power $hwnd $PBT_AUTO
    Send-Power $hwnd $PBT_RESUMESUSPEND
    Send-Power $hwnd $PBT_CRITICAL
    Send-Display $hwnd
}

function Convert-Row($line) {
    $parts = $line.Split(",")
    if ($parts.Count -lt 9) { return $null }
    [pscustomobject]@{
        T       = [int64]$parts[0]
        Phase   = $parts[1]
        Visible = [int]$parts[2]
        Iconic  = [int]$parts[3]
        Zoomed  = [int]$parts[4]
        Left    = [int]$parts[5]
        Top     = [int]$parts[6]
        Right   = [int]$parts[7]
        Bottom  = [int]$parts[8]
    }
}

$savedAppData = $env:APPDATA
$savedLocal = $env:LOCALAPPDATA
$failures = @()

foreach ($state in @("tray-hidden", "open", "minimized", "maximized")) {
    $dir = Join-Path $OutDir $state
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
    $csv = Join-Path $OutDir "$state.csv"
    $lines = New-Object System.Collections.Generic.List[string]
    $lines.Add("t_ms,phase,visible,iconic,zoomed,left,top,right,bottom")
    $proc = $null
    $note = ""
    $gate = $null
    $thread = $null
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
            [void][WakeEvidence]::ShowWindow($hwnd, $SW_MINIMIZE)
            $until = (Get-Date).AddSeconds(3)
            while ((Get-Date) -lt $until -and -not [WakeEvidence]::IsIconic($hwnd)) {
                Start-Sleep -Milliseconds 50
            }
            if (-not [WakeEvidence]::IsIconic($hwnd)) {
                $note = "SW_MINIMIZE did not make the real window iconic"
                throw $note
            }
        } elseif ($state -eq "maximized") {
            [void][WakeEvidence]::ShowWindow($hwnd, 3)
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
        $baselineLine = [WakeEvidence]::Sample($hwnd, -1, "baseline")
        $lines.Add($baselineLine)
        $baseline = Convert-Row $baselineLine
        $rows = [System.Collections.ArrayList]::Synchronized((New-Object System.Collections.ArrayList))
        $gate = New-Object WakeEvidence+SampleGate
        $gate.Phase = "wake"
        $thread = [WakeEvidence]::StartSampler($hwnd, $gate, $rows)
        $samplerReady = (Get-Date).AddMilliseconds(500)
        while ($rows.Count -eq 0 -and (Get-Date) -lt $samplerReady) {
            Start-Sleep -Milliseconds 5
        }
        if ($rows.Count -eq 0) {
            $note = "sampler did not start before Send-Wake"
            throw $note
        }
        Send-DisplayChangeFirst $hwnd
        Send-ClassicWake $hwnd
        Start-Sleep -Milliseconds 300
        $gate.Phase = "user"
        # A tray-hidden capture must not call ShowWindow. Any visible row
        # fails Test-WakeCsv, including a user-phase flash.
        if ($state -ne "tray-hidden") {
            [void][WakeEvidence]::ShowWindow($hwnd, $SW_MINIMIZE)
            Start-Sleep -Milliseconds 250
            # SW_RESTORE of a window that was minimized while zoomed returns it
            # to maximized. A normal or iconic-normal window returns to normal.
            [void][WakeEvidence]::ShowWindow($hwnd, $SW_RESTORE)
            Start-Sleep -Milliseconds 250
            Send-Display $hwnd
        }
        $gate.Phase = "settled"
        Start-Sleep -Milliseconds 1500
        $gate.Stop = $true
        [void]$thread.Join(3000)
        foreach ($row in @($rows)) {
            $lines.Add([string]$row)
        }
        $parsed = @($rows | ForEach-Object { Convert-Row ([string]$_) } | Where-Object { $_ -ne $null })
        $wakeRows = @($parsed | Where-Object { $_.Phase -eq "wake" })
        $settledRows = @($parsed | Where-Object { $_.Phase -eq "settled" })
        if ($wakeRows.Count -eq 0) {
            $note = "no wake-phase samples"
            throw $note
        }
        if ($settledRows.Count -eq 0) {
            $note = "no settled samples after the user restore"
            throw $note
        }
        foreach ($sample in $wakeRows) {
            if ($state -eq "tray-hidden") {
                if ($sample.Visible -ne 0) {
                    $note = "tray-hidden window became visible during wake at t=$($sample.T)"
                    throw $note
                }
            } else {
                $same = $sample.Visible -eq $baseline.Visible -and $sample.Iconic -eq $baseline.Iconic -and $sample.Zoomed -eq $baseline.Zoomed -and $sample.Left -eq $baseline.Left -and $sample.Top -eq $baseline.Top -and $sample.Right -eq $baseline.Right -and $sample.Bottom -eq $baseline.Bottom
                if (-not $same) {
                    $note = "wake changed state at t=$($sample.T); baseline visible=$($baseline.Visible) iconic=$($baseline.Iconic) zoomed=$($baseline.Zoomed) rect=$($baseline.Left),$($baseline.Top),$($baseline.Right),$($baseline.Bottom); now visible=$($sample.Visible) iconic=$($sample.Iconic) zoomed=$($sample.Zoomed) rect=$($sample.Left),$($sample.Top),$($sample.Right),$($sample.Bottom)"
                    throw $note
                }
            }
        }
        $userRows = @($parsed | Where-Object { $_.Phase -eq "user" })
        if ($state -ne "tray-hidden" -and @($userRows | Where-Object { $_.Iconic -ne 0 }).Count -eq 0) {
            $note = "user minimize was not observed"
            throw $note
        }
        $end = $settledRows[-1]
        if ($state -eq "tray-hidden") {
            if ($end.Visible -ne 0) {
                $note = "tray-hidden window was still visible after the user restore; visible=$($end.Visible) iconic=$($end.Iconic)"
                throw $note
            }
        } elseif ($state -eq "maximized") {
            $back = $end.Visible -ne 0 -and $end.Iconic -eq 0 -and $end.Zoomed -ne 0 -and $end.Left -eq $baseline.Left -and $end.Top -eq $baseline.Top -and $end.Right -eq $baseline.Right -and $end.Bottom -eq $baseline.Bottom
            if (-not $back) {
                $note = "maximized window did not return to zoomed after the user restore; visible=$($end.Visible) iconic=$($end.Iconic) zoomed=$($end.Zoomed) rect=$($end.Left),$($end.Top),$($end.Right),$($end.Bottom)"
                throw $note
            }
        } else {
            if ($end.Visible -eq 0 -or $end.Iconic -ne 0 -or $end.Zoomed -ne 0) {
                $note = "state did not follow the user restore; visible=$($end.Visible) iconic=$($end.Iconic) zoomed=$($end.Zoomed)"
                throw $note
            }
        }
        Write-Evidence $csv $lines
        Test-WakeCsv $csv $Sha
        Write-Host "PASS $state samples=$($lines.Count - 1)"
    } catch {
        $failures += "${state}: $($_.Exception.Message)"
        if ($note -eq "") { $note = $_.Exception.Message }
        $lines.Add("# error=$note")
        Write-Evidence $csv $lines
        Write-Host "FAIL $state $note"
    } finally {
        if ($null -ne $gate) { $gate.Stop = $true }
        if ($null -ne $thread) { [void]$thread.Join(1000) }
        Stop-App $proc
        Start-Sleep -Milliseconds 400
    }
}

$env:APPDATA = $savedAppData
$env:LOCALAPPDATA = $savedLocal

foreach ($state in @("tray-hidden", "open", "minimized", "maximized")) {
    $csv = Join-Path $OutDir "$state.csv"
    if (Test-Path -LiteralPath $csv) {
        try {
            Test-WakeCsv $csv $Sha
        } catch {
            $failures += "${state} csv: $($_.Exception.Message)"
        }
    }
}

if ($failures.Count -gt 0) {
    Write-Host ($failures -join "`n")
    exit 1
}
exit 0
