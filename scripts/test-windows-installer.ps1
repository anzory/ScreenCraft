# Run in a disposable Windows Sandbox with no network or access to the checkout.
param([Parameter(Mandatory)][string]$Installer)
$ErrorActionPreference = 'Stop'
$root = Join-Path (Split-Path $PSScriptRoot) 'target'
$folder = Join-Path $root "sandbox-$([guid]::NewGuid())"
$source = New-Item -ItemType Directory -Path "$folder\input"
$results = New-Item -ItemType Directory -Path "$folder\results"
Copy-Item -LiteralPath $Installer -Destination "$source\setup.exe"
Copy-Item -LiteralPath "$PSScriptRoot\test-sandbox.ps1" -Destination $source.FullName
@('ScreenCraft.exe', 'screencraft-cli.exe', 'screencraft-desktop.exe', 'screencraft-stream.exe', 'screencraft-bench.exe') |
    ForEach-Object { [pscustomobject]@{Name=$_; Hash=(Get-FileHash "$root\release\$_").Hash} } |
    ConvertTo-Json | Set-Content "$source\hashes.json" -Encoding UTF8
$wsb = Join-Path $folder 'test.wsb'
@"
<Configuration>
  <Networking>Disable</Networking>
  <ClipboardRedirection>Disable</ClipboardRedirection>
  <AudioInput>Disable</AudioInput>
  <VideoInput>Disable</VideoInput>
  <MappedFolders>
    <MappedFolder><HostFolder>$([Security.SecurityElement]::Escape($source.FullName))</HostFolder><SandboxFolder>C:\ScreenCraftInput</SandboxFolder><ReadOnly>true</ReadOnly></MappedFolder>
    <MappedFolder><HostFolder>$([Security.SecurityElement]::Escape($results.FullName))</HostFolder><SandboxFolder>C:\ScreenCraftResults</SandboxFolder><ReadOnly>false</ReadOnly></MappedFolder>
  </MappedFolders>
  <LogonCommand><Command>powershell.exe -NoProfile -ExecutionPolicy Bypass -File C:\ScreenCraftInput\test-sandbox.ps1</Command></LogonCommand>
</Configuration>
"@ | Set-Content $wsb -Encoding UTF8
Write-Host "Results in $results"
$guest = Start-Process -FilePath "$env:SystemRoot\System32\WindowsSandbox.exe" -ArgumentList ('"' + $wsb + '"') -WindowStyle Hidden -PassThru
$checks = "$results\checks.txt"
for ($i=0; $i -lt 180; $i++) {
    Start-Sleep -Seconds 1
    if (Test-Path $checks) {
        $lines = Get-Content $checks
        if ($lines -match '^(PASS|FAIL)') {
            $lines
            if ($lines -notcontains 'PASS') { throw 'Guest verification failed' }
            return
        }
    }
    if ($guest.HasExited -and $guest.ExitCode -ne 0) { throw "Windows Sandbox exited with $($guest.ExitCode)" }
}
throw "No final result in $checks"
