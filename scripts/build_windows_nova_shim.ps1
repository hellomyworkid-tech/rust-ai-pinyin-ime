# Build ime_llm_shim.dll for Windows in-process Nova.
#
# This shim does not need llama.h or a static lib: at runtime it LoadLibraryA's
# llama.dll / ggml.dll from the Qwen engine directory. Nova GPT/Lite models use
# nova_tree_shim.dll (NovaTreeScorer) first; this shim is the llama.cpp fallback.
# Needs MSVC (cl.exe) + Windows SDK, found through vswhere.exe.
param(
    [string[]]$OutDir = @()
)

$ErrorActionPreference = "Stop"

$RootDir = Split-Path -Parent $PSScriptRoot
$ShimDir = Join-Path $RootDir "crates\ime-llm\shim"
$Source = Join-Path $ShimDir "ime_llm_shim_win.cpp"
$Def = Join-Path $ShimDir "ime_llm_shim.def"
if (-not (Test-Path $Source)) { throw "Missing shim source: $Source" }
if (-not (Test-Path $Def)) { throw "Missing exports file: $Def" }

$vswhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio\Installer\vswhere.exe"
if (-not (Test-Path $vswhere)) { throw "vswhere.exe not found. Install Visual Studio with the C++ desktop workload." }
$vsInstall = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
if (-not $vsInstall -or $LASTEXITCODE -ne 0) { throw "No Visual Studio installation with MSVC tools found." }

$msvcRoot = Join-Path $vsInstall "VC\Tools\MSVC"
$msvc = Get-ChildItem -Directory $msvcRoot | Sort-Object { [version]($_.Name -replace '^v','') } -Descending | Select-Object -First 1
if (-not $msvc) { throw "No MSVC toolchain found in $msvcRoot" }
$cl = Join-Path $msvc.FullName "bin\Hostx64\x64\cl.exe"
if (-not (Test-Path $cl)) { throw "64-bit MSVC compiler not found: $cl" }

$sdkRoot = Join-Path ${env:ProgramFiles(x86)} "Windows Kits\10"
$includeRoot = Join-Path $sdkRoot "Include"
$libRoot = Join-Path $sdkRoot "Lib"
$includeVer = Get-ChildItem -Directory $includeRoot | Where-Object { $_.Name -match '^10\.' } | Sort-Object Name -Descending | Select-Object -First 1
$libVer = Get-ChildItem -Directory $libRoot | Where-Object { $_.Name -match '^10\.' } | Sort-Object Name -Descending | Select-Object -First 1
if (-not $includeVer -or -not $libVer) { throw "Windows 10/11 SDK not found." }

$env:INCLUDE = @(
    (Join-Path $msvc.FullName "include"),
    (Join-Path $includeVer.FullName "ucrt"),
    (Join-Path $includeVer.FullName "shared"),
    (Join-Path $includeVer.FullName "um")
) -join ';'
$env:LIB = @(
    (Join-Path $msvc.FullName "lib\x64"),
    (Join-Path $libVer.FullName "ucrt\x64"),
    (Join-Path $libVer.FullName "um\x64")
) -join ';'

$tmp = Join-Path $env:TEMP ("ime-llm-shim-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $tmp | Out-Null
try {
    $dll = Join-Path $tmp "ime_llm_shim.dll"
    $obj = Join-Path $tmp "ime_llm_shim_win.obj"
    $previous = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    try {
        & $cl "/nologo" "/utf-8" "/std:c++17" "/O2" "/EHsc" "/LD" "/I$ShimDir" $Source "/Fo:$obj" "/Fe:$dll" "/link" "/DLL" "/SUBSYSTEM:WINDOWS" "/DEF:$Def"
    } finally {
        $ErrorActionPreference = $previous
    }
    if ($LASTEXITCODE -ne 0 -or -not (Test-Path $dll)) { throw "ime_llm_shim.dll build failed (cl exit code $LASTEXITCODE)." }

    $targets = @()
    foreach ($dir in $OutDir) {
        if (-not [string]::IsNullOrWhiteSpace($dir)) { $targets += $dir }
    }
    if ($targets.Count -eq 0) {
        $targets += (Join-Path $RootDir "release\nova-shim")
    }
    foreach ($dir in $targets) {
        New-Item -ItemType Directory -Force -Path $dir | Out-Null
        Copy-Item $dll (Join-Path $dir "ime_llm_shim.dll") -Force
        Write-Host "ime_llm_shim.dll -> $(Join-Path $dir 'ime_llm_shim.dll')"
    }
} finally {
    Remove-Item $tmp -Recurse -Force -ErrorAction SilentlyContinue
}
