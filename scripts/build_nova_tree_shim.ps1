# Build nova_tree_shim.dll: a narrow C ABI over Nova's tree_lm GGUF reader.
#
# Required inputs (auto-detected when installed side by side with this repo):
#   - NovaLmDir: directory containing tree_lm.h (nova-macos/nova-lm)
#   - GgmlIncludeDir / GgmlLibDir: ggml headers and static libs
#
# Environment shortcuts:
#   NOVA_LM_DIR, NOVA_GGML_DIR (= <prefix> with include/ and lib/)
#   GGML_INCLUDE_DIR, GGML_LIB_DIR
param(
    [string]$NovaLmDir = "",
    [string]$GgmlIncludeDir = "",
    [string]$GgmlLibDir = "",
    [string[]]$OutDir = @()
)

$ErrorActionPreference = "Stop"

$RootDir = Split-Path -Parent $PSScriptRoot
$ShimDir = Join-Path $RootDir "crates\ime-llm\shim"
$Source = Join-Path $ShimDir "nova_tree_shim.cpp"
$Def = Join-Path $ShimDir "nova_tree_shim.def"
if (-not (Test-Path $Source)) { throw "Missing shim source: $Source" }
if (-not (Test-Path $Def)) { throw "Missing exports file: $Def" }

# tree_lm.h 以仓库内 `shim/vendor/tree_lm.h` 为准（与 iOS 的 HEADER_SEARCH_PATHS 同一份）：
# 它自包含、只依赖 ggml 头，这样 PC 打包不再依赖仓库外的 nova-macos/nova-lm 检出，
# 也不会出现「iOS 编 A 版本、PC 编 B 版本」的垫片行为不一致。
$VendorDir = Join-Path $ShimDir "vendor"
$useVendoredHeader = Test-Path (Join-Path $VendorDir "tree_lm.h")

if (-not $useVendoredHeader) {
    if ([string]::IsNullOrWhiteSpace($NovaLmDir)) {
        $NovaLmDir = $env:NOVA_LM_DIR
    }
    if ([string]::IsNullOrWhiteSpace($NovaLmDir)) {
        $depsNovaLm = Join-Path $RootDir "deps\nova-lm"
        if (Test-Path (Join-Path $depsNovaLm "tree_lm.h")) {
            $NovaLmDir = $depsNovaLm
        } else {
            $NovaLmDir = Join-Path (Split-Path -Parent $RootDir) "nova-macos\nova-lm"
        }
    }
    if (-not (Test-Path (Join-Path $NovaLmDir "tree_lm.h"))) {
        throw "tree_lm.h not found in $NovaLmDir. Set -NovaLmDir or NOVA_LM_DIR."
    }
}

if ([string]::IsNullOrWhiteSpace($GgmlIncludeDir) -and -not [string]::IsNullOrWhiteSpace($env:GGML_INCLUDE_DIR)) {
    $GgmlIncludeDir = $env:GGML_INCLUDE_DIR
}
if ([string]::IsNullOrWhiteSpace($GgmlLibDir) -and -not [string]::IsNullOrWhiteSpace($env:GGML_LIB_DIR)) {
    $GgmlLibDir = $env:GGML_LIB_DIR
}
$ggmlPrefix = $env:NOVA_GGML_DIR
if ([string]::IsNullOrWhiteSpace($GgmlIncludeDir) -and -not [string]::IsNullOrWhiteSpace($ggmlPrefix)) {
    $GgmlIncludeDir = Join-Path $ggmlPrefix "include"
}
if ([string]::IsNullOrWhiteSpace($GgmlLibDir) -and -not [string]::IsNullOrWhiteSpace($ggmlPrefix)) {
    $GgmlLibDir = Join-Path $ggmlPrefix "lib"
}
if ([string]::IsNullOrWhiteSpace($GgmlIncludeDir)) {
    $depsInclude = Join-Path $RootDir "deps\ggml\include"
    if (Test-Path (Join-Path $depsInclude "gguf.h")) {
        $GgmlIncludeDir = $depsInclude
    } else {
        $GgmlIncludeDir = Join-Path (Split-Path -Parent $RootDir) "ggml\include"
    }
}
if ([string]::IsNullOrWhiteSpace($GgmlLibDir)) {
    $depsLib = Join-Path $RootDir "deps\ggml\lib"
    if (Test-Path (Join-Path $depsLib "ggml.lib")) {
        $GgmlLibDir = $depsLib
    } else {
        $GgmlLibDir = Join-Path (Split-Path -Parent $RootDir) "ggml\build\src"
    }
}
Write-Host "tree_lm deps: header=$(if ($useVendoredHeader) { $VendorDir } else { $NovaLmDir }) | ggml.include=$GgmlIncludeDir | ggml.lib=$GgmlLibDir"
if (-not (Test-Path (Join-Path $GgmlIncludeDir "gguf.h"))) {
    throw "gguf.h not found in $GgmlIncludeDir. Set -GgmlIncludeDir / GGML_INCLUDE_DIR."
}
if (-not (Test-Path (Join-Path $GgmlLibDir "ggml.lib"))) {
    throw "ggml.lib not found in $GgmlLibDir. Set -GgmlLibDir / GGML_LIB_DIR."
}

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
$includeVer = Get-ChildItem -Directory $includeRoot | Sort-Object Name -Descending | Select-Object -First 1
$libVer = Get-ChildItem -Directory $libRoot | Sort-Object Name -Descending | Select-Object -First 1
if (-not $includeVer -or -not $libVer) { throw "Windows 10/11 SDK not found." }

$env:INCLUDE = @(
    (Join-Path $msvc.FullName "include"),
    (Join-Path $includeVer.FullName "ucrt"),
    (Join-Path $includeVer.FullName "um"),
    (Join-Path $includeVer.FullName "shared")
) -join ';'
$env:LIB = @(
    (Join-Path $msvc.FullName "lib\x64"),
    (Join-Path $libVer.FullName "ucrt\x64"),
    (Join-Path $libVer.FullName "um\x64")
) -join ';'

$tmp = Join-Path $env:TEMP ("nova-tree-shim-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $tmp | Out-Null
try {
    $dll = Join-Path $tmp "nova_tree_shim.dll"
    $obj = Join-Path $tmp "nova_tree_shim.obj"
    $previous = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    try {
        & $cl "/nologo" "/utf-8" "/std:c++17" "/O2" "/EHsc" "/MD" "/DNOEMINMAX" "/DNOMINMAX" "/D_USE_MATH_DEFINES" `
            "/I$ShimDir" $(if ($useVendoredHeader) { "/I$VendorDir" } else { "/I$NovaLmDir" }) "/I$GgmlIncludeDir" $Source `
            "/Fo:$obj" "/LD" "/Fe:$dll" `
            (Join-Path $GgmlLibDir "ggml.lib") `
            (Join-Path $GgmlLibDir "ggml-base.lib") `
            (Join-Path $GgmlLibDir "ggml-cpu.lib") `
            "/link" "/DLL" "/DEF:$Def" "advapi32.lib"
    } finally {
        $ErrorActionPreference = $previous
    }
    if ($LASTEXITCODE -ne 0 -or -not (Test-Path $dll)) {
        throw "nova_tree_shim.dll build failed (cl exit code $LASTEXITCODE)."
    }

    $targets = @()
    foreach ($dir in $OutDir) {
        if (-not [string]::IsNullOrWhiteSpace($dir)) { $targets += $dir }
    }
    if ($targets.Count -eq 0) { $targets = @((Join-Path $RootDir "release\nova-shim")) }
    foreach ($dir in $targets) {
        New-Item -ItemType Directory -Force -Path $dir | Out-Null
        $dest = Join-Path $dir "nova_tree_shim.dll"
        Copy-Item $dll $dest -Force
        Write-Host "nova_tree_shim.dll -> $dest"
    }
} finally {
    Remove-Item $tmp -Recurse -Force -ErrorAction SilentlyContinue
}
