# Windows Sandbox guest only. scripts/test-windows-installer.ps1 maps input and results.
$ErrorActionPreference = 'Stop'
if ($env:USERNAME -ne 'WDAGUtilityAccount' -or
    -not (Test-Path 'C:\ScreenCraftInput\setup.exe') -or
    -not (Test-Path 'C:\ScreenCraftResults')) { throw 'Windows Sandbox guest required' }
function Record-Check([string]$message) {
    Add-Content -LiteralPath 'C:\ScreenCraftResults\checks.txt' -Value $message -Encoding UTF8
}
function Invoke-Setup([string]$path) {
    $job = Start-Process -FilePath $path -ArgumentList '/S' -WindowStyle Hidden -PassThru
    if (-not $job.WaitForExit(60000) -or $job.ExitCode -ne 0) { throw "Setup failed $path" }
}
try {
    Record-Check "Windows $([Environment]::OSVersion.Version)"
    if (Get-Command python,python3,py -ErrorAction SilentlyContinue) { throw 'Python on PATH' }
    Record-Check 'No Python launcher or interpreter on PATH'
    $root = Join-Path $env:LOCALAPPDATA 'Programs\ScreenCraft'
    if (Test-Path $root) { throw 'Existing installation' }
    Invoke-Setup 'C:\ScreenCraftInput\setup.exe'
    $hashes = Get-Content C:\ScreenCraftInput\hashes.json -Raw | ConvertFrom-Json
    foreach ($item in $hashes) {
        $path = Join-Path $root $item.Name
        if ((Get-FileHash $path).Hash -ne $item.Hash) { throw "Installer payload mismatch $path" }
    }
    $link = Join-Path ([Environment]::GetFolderPath('Desktop')) 'ScreenCraft.lnk'
    if (-not (Test-Path $link)) { throw 'Missing shortcut' }
    Record-Check 'Installed per user, verified payload and shortcut'
    foreach ($dll in @('msvcp140.dll','vcruntime140.dll')) {
        Record-Check "$dll system=$(Test-Path "$env:SystemRoot\System32\$dll") local=$(Test-Path "$root\$dll")"
        if (-not (Test-Path "$root\$dll")) { throw 'Missing runtime' }
    }
    $version = & "$root\screencraft-cli.exe" --version
    Record-Check "CLI exit $LASTEXITCODE"
    $expected = (Get-Item 'C:\ScreenCraftInput\setup.exe').VersionInfo.ProductVersion
    if ($LASTEXITCODE -ne 0 -or !$expected -or $version -ne "screencraft-cli $expected") { throw 'CLI version mismatch' }
    Record-Check $version
    $bench = & "$root\screencraft-bench.exe" --seconds 2 --stream | Out-String | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0 -or $bench.status -ne 'passed' -or $bench.version -ne $expected -or
        $bench.mjpeg.verified_frames -ne 4) { throw 'Packaged bench failed' }
    Record-Check "Bench $expected passed with four MJPEG frames"
    $report = & "$root\screencraft-desktop.exe" --seconds 3 --fps 15 | Select-Object -Last 1 | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0 -or -not $report.desktop_handle_closed -or -not $report.pixel_checks_passed -or -not $report.input_desktop_unchanged) { throw 'Desktop failed' }
    Record-Check "Private desktop passed with $($report.frames) frames"
    foreach ($dll in @('mfplat.dll','mf.dll','mfreadwrite.dll','d3d12.dll','dxgi.dll')) {
        Record-Check "$dll system=$(Test-Path "$env:SystemRoot\System32\$dll")"
    }
    $help = & "$root\screencraft-stream.exe" --help
    Record-Check "Publisher startup exit $LASTEXITCODE"
    $publisherOk = $false
    if ($LASTEXITCODE -eq 0) {
        # .NET Framework flushes the console encoding preamble into a redirected
        # stdin pipe even when BinaryWriter writes to BaseStream. Match Rust's UTF-8.
        Record-Check "Original stdin preamble length $([Console]::InputEncoding.GetPreamble().Length)"
        [Console]::InputEncoding = [Text.UTF8Encoding]::new($false)
        $info = New-Object System.Diagnostics.ProcessStartInfo
        $info.FileName = "$root\screencraft-stream.exe"
        $info.Arguments = '--publish'
        $info.UseShellExecute = $false
        $info.CreateNoWindow = $true
        $info.RedirectStandardInput = $true
        $info.RedirectStandardOutput = $true
        $worker = [Diagnostics.Process]::Start($info)
        try {
            $pipe = New-Object IO.BinaryWriter($worker.StandardInput.BaseStream)
            $pipe.Write([Text.Encoding]::ASCII.GetBytes('{"mode":"mjpeg"}' + [Environment]::NewLine))
            $pipe.Write([byte]86)
            $pipe.Write([uint32]16384)
            $pipe.Write([uint64]0)
            $pipe.Write([uint32]64)
            $pipe.Write([uint32]64)
            $pipe.Write([byte[]]::new(16384))
            $pipe.Flush()
            $line = $worker.StandardOutput.ReadLineAsync()
            if (-not $line.Wait(15000)) { throw 'No publisher event' }
            $status = $line.Result | ConvertFrom-Json
            if ($status.state -ne 'live' -or $status.viewer -notlike 'http://127.0.0.1:*') { throw 'No local viewer' }
            $response = Invoke-WebRequest -UseBasicParsing -Uri $status.viewer -TimeoutSec 5
            if ($response.Content -notmatch 'ScreenCraft live') { throw 'Unexpected viewer page' }
            $pipe.Close()
            if (-not $worker.WaitForExit(5000) -or $worker.ExitCode -ne 0) { throw 'Publisher shutdown failed' }
            Record-Check 'Native MJPEG viewer opened and stopped'
            $publisherOk = $true
        } catch {
            Record-Check "Publisher failed at line $($_.InvocationInfo.ScriptLineNumber), exit $($worker.ExitCode)"
        } finally { if (-not $worker.HasExited) { $worker.Kill() } }
    }
    $env:SCREENCRAFT_NO_LIVE = '1'
    $app = Start-Process -FilePath "$root\ScreenCraft.exe" -WindowStyle Hidden -PassThru
    try {
        Start-Sleep -Seconds 7
        $app.Refresh()
        Record-Check "Recorder exited=$($app.HasExited) code=$($app.ExitCode) responding=$($app.Responding)"
        if ($app.HasExited -or -not $app.Responding) { throw 'Recorder startup failed' }
        Record-Check 'Recorder running and responsive'
    } finally {
        if (-not $app.HasExited) {
            $null = $app.CloseMainWindow()
            if (-not $app.WaitForExit(3000)) { $app.Kill(); $app.WaitForExit() }
        }
    }
    Invoke-Setup "$root\Uninstall.exe"
    for ($i=0; $i -lt 60 -and (Test-Path "$root\ScreenCraft.exe"); $i++) { Start-Sleep -Milliseconds 250 }
    foreach ($item in $hashes) {
        if (Test-Path (Join-Path $root $item.Name)) { throw 'Uninstall left a binary behind' }
    }
    if (Test-Path "$root\*.dll") { throw "Uninstall left runtime files" }
    if (Test-Path $link) { throw 'Uninstall left a shortcut' }
    Record-Check 'Uninstalled'
    if (-not $publisherOk) { throw 'Publisher failed' }
    Record-Check 'PASS'
} catch {
    Record-Check "FAIL at line $($_.InvocationInfo.ScriptLineNumber) $($_.Exception.GetType().Name)"
} finally {
    # Only this disposable guest, never run on the build host.
    if ($env:USERNAME -eq 'WDAGUtilityAccount' -and (Test-Path C:\ScreenCraftInput\setup.exe)) {
        & "$env:SystemRoot\System32\shutdown.exe" /s /t 0
    }
}
