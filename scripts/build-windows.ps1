# Builds ScreenCraft for Windows and packs the installer.
#
# Needs, on a Windows 10/11 PC:
#   - Rust with the MSVC toolchain  (https://rustup.rs, and the "Desktop development
#     with C++" workload from the Visual Studio Build Tools)
#   - NSIS                          (winget install NSIS.NSIS)
#   - CMake                         (winget install Kitware.CMake) - builds libopus and whisper.cpp
#   - LLVM (libclang)               (winget install LLVM.LLVM) - lets the whisper.cpp bindings generate
#
# Usage (from the repository root, in PowerShell):
#   powershell -ExecutionPolicy Bypass -File scripts\build-windows.ps1
#   powershell -ExecutionPolicy Bypass -File scripts\build-windows.ps1 -AppOnly
#   powershell -ExecutionPolicy Bypass -File scripts\build-windows.ps1 -Out custom-name.exe
#   powershell -ExecutionPolicy Bypass -File scripts\build-windows.ps1 -ReleaseDir dist
# -ReleaseDir creates a new versioned directory with an installer, portable ZIP and checksums.
param([string]$Out = "", [switch]$AppOnly, [string]$ReleaseDir = "")

$ErrorActionPreference = "Stop"
Set-Location (Join-Path $PSScriptRoot "..")
if ($ReleaseDir -and ($Out -or $AppOnly)) { throw "Use -ReleaseDir by itself" }
$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.+)"' | Select-Object -First 1).Matches.Groups[1].Value
if ($version -notmatch '^(\d+\.\d+\.\d+)(?:-rc\.\d+)?$') { throw "Unsupported Windows package version $version" }
# Windows VERSIONINFO has four numeric fields. Keep the full SemVer in the text fields.
$numericVersion = "$($Matches[1]).0"
if ($ReleaseDir) {
    $folder = Join-Path $ReleaseDir $version
    if (Test-Path -LiteralPath $folder) { throw "Release directory already exists: $folder" }
    if ($env:CARGO_BUILD_TARGET -or $env:CARGO_TARGET_DIR -or (& rustc -vV) -notcontains 'host: x86_64-pc-windows-msvc') {
        throw "Release packaging requires native Windows x64 MSVC and the default target directory"
    }
}

# Load the Visual Studio C++ environment (INCLUDE/LIB/PATH) even when this isn't a
# "Developer PowerShell".
if (-not $env:INCLUDE) {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio\Installer\vswhere.exe"
    if (Test-Path $vswhere) {
        $vs = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
        $vcvars = if ($vs) { Join-Path $vs "VC\Auxiliary\Build\vcvars64.bat" } else { $null }
        if ($vcvars -and (Test-Path $vcvars)) {
            cmd /c "`"$vcvars`" >nul && set" | ForEach-Object {
                if ($_ -match '^([^=]+)=(.*)$') { Set-Item -Path "env:$($Matches[1])" -Value $Matches[2] }
            }
        }
    }
}
if (-not $env:INCLUDE) { throw "Visual C++ environment not found - install the 'Desktop development with C++' workload" }

if (-not $env:LIBCLANG_PATH -and (Test-Path "$env:ProgramFiles\LLVM\bin\libclang.dll")) {
    $env:LIBCLANG_PATH = "$env:ProgramFiles\LLVM\bin"
}
if ($env:VisualStudioVersion -eq '15.0') {
    # whisper.cpp uses M_PI, which the VS 2017 headers expose on opt-in.
    $env:CXXFLAGS = "$env:CXXFLAGS /D_USE_MATH_DEFINES".Trim()
}

# CMake may be installed but not on this session's PATH yet.
if (-not (Get-Command cmake -ErrorAction SilentlyContinue)) {
    $cm = Join-Path $env:ProgramFiles "CMake\bin"
    if (Test-Path (Join-Path $cm "cmake.exe")) { $env:PATH = "$cm;$env:PATH" }
    else { throw "cmake not found - install it first (winget install Kitware.CMake), then open a new PowerShell" }
}

# CMake 4 dropped support for projects that declare an old minimum version (libopus does).
$env:CMAKE_POLICY_VERSION_MINIMUM = "3.5"

$packages = @('screencraft', 'screencraft-cli', 'screencraft-desktop', 'screencraft-stream', 'screencraft-bench')
$buildArgs = @('build', '--locked', '--release', '--jobs', '1')
if ($ReleaseDir) { $buildArgs += @('--target-dir', 'target') }
foreach ($package in $packages) {
    $buildArgs += @('-p', $package, '--bin', $package)
}
& cargo @buildArgs
if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }
if ($AppOnly) { return }

$makensis = (Get-Command makensis -ErrorAction SilentlyContinue).Source
if (-not $makensis) {
    foreach ($dir in @($env:ProgramFiles, ${env:ProgramFiles(x86)})) {
        $candidate = Join-Path $dir "NSIS\makensis.exe"
        if (Test-Path $candidate) { $makensis = $candidate; break }
    }
}
if (-not $makensis) { throw "makensis not found - install NSIS first (winget install NSIS.NSIS)" }

if (-not $Out) { $Out = "screencraft_$($version -replace '\.', '_').exe" }
$exe = (Resolve-Path "target\release\screencraft.exe").Path
$cli = (Resolve-Path "target\release\screencraft-cli.exe").Path
$desktop = (Resolve-Path "target\release\screencraft-desktop.exe").Path
$stream = (Resolve-Path "target\release\screencraft-stream.exe").Path
$bench = (Resolve-Path "target\release\screencraft-bench.exe").Path
# App-local MSVC runtime for a clean Windows installation. Only use the
# redistributable directory of the active compiler, never a DLL from PATH.
if (-not $env:VCToolsRedistDir) { throw "Visual C++ redistributable directory not found" }
$crt = (Get-ChildItem "$env:VCToolsRedistDir\x64\Microsoft.VC*.CRT" -Directory |
    Sort-Object Name -Descending | Select-Object -First 1).FullName
if (-not $crt) { throw "Install the x64 MSVC redistributable files from Visual Studio Build Tools" }
$runtime = @((Resolve-Path "$crt\vcruntime140.dll").Path, (Resolve-Path "$crt\msvcp140.dll").Path)
if (Test-Path "$crt\vcruntime140_1.dll") { $runtime += "$crt\vcruntime140_1.dll" }
$ico = (Resolve-Path "assets\icons\icon.ico").Path
if ($ReleaseDir) {
    $reported = & $cli --version
    if ($LASTEXITCODE -ne 0 -or $reported -ne "screencraft-cli $version") { throw "Unexpected CLI version: $reported" }
    $folder = (New-Item -ItemType Directory -Path $folder).FullName
    $outPath = Join-Path $folder "ScreenCraft-$version-Windows-x64.exe"
} else {
    $outPath = Join-Path (Get-Location) $Out
}

& $makensis "/DVERSION=$version" "/DNUMERIC_VERSION=$numericVersion" "/DEXE_PATH=$exe" "/DCLI_PATH=$cli" "/DDESKTOP_PATH=$desktop" "/DSTREAM_PATH=$stream" "/DBENCH_PATH=$bench" "/DCRT_PATH=$crt" "/DICON_PATH=$ico" "/DOUT_FILE=$outPath" "scripts\installer.nsi"
if ($LASTEXITCODE -ne 0) { throw "makensis failed" }
if ((Get-Item -LiteralPath $outPath).VersionInfo.ProductVersion -ne $version) { throw "Incorrect installer version" }

Write-Host ""
$portable = [IO.Path]::ChangeExtension($outPath, 'zip')
if ($ReleaseDir) { $portable = Join-Path $folder "ScreenCraft-$version-Windows-x64-Portable.zip" }
$files = @($exe, $cli, $desktop, $stream, $bench, "LICENSE", "THIRD-PARTY-NOTICES.md") + $runtime
Compress-Archive -LiteralPath $files -DestinationPath $portable -Force
if ($ReleaseDir) {
    Get-FileHash -LiteralPath @($outPath, $portable) -Algorithm SHA256 |
        ForEach-Object { "$($_.Hash.ToLowerInvariant())  $([IO.Path]::GetFileName($_.Path))" } |
        Set-Content -LiteralPath (Join-Path $folder 'SHA256SUMS.txt') -Encoding Ascii
}
Write-Host "Portable bundle $portable"
Write-Host "Built $outPath"
Write-Host "SHA-256: $((Get-FileHash $outPath -Algorithm SHA256).Hash)"
