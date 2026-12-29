# build_installer.ps1
# 一键编译 Windows 安装包：准备词库 -> Release 编译 -> 组装目录 -> 生成 zip。
#
# 用法（任意目录）：
#   powershell -ExecutionPolicy Bypass -File scripts\build_installer.ps1
#   powershell -ExecutionPolicy Bypass -File scripts\build_installer.ps1 -Version 0.2.52 -SkipLexiconDownload
#
# 参数：
#   -Version              安装包版本号（默认，发版时改这里并同步 installer.iss 的 MyAppVersion）
#   -TargetDir            cargo 构建目录（默认 C:\rust-build\rust-ai-pinyin-ime-dist，纯英文路径避免 MinGW 编码问题）
#   -SkipLexiconDownload  跳过联网下载，仅用 data/seed 内置种子词库（离线可用）
#   -RebuildLexicon       强制重新编译二进制词库
#   -InstallX86Toolchain  缺失时自动添加 32 位 target（i686-pc-windows-msvc，生成 32 位 TSF DLL）
#   -NoZip                只组装目录，不打 zip
#   -NoSetup              不打 setup.exe（默认检测到 Inno Setup 就打）
#
# setup.exe 需要 Inno Setup 6：winget install JRSoftware.InnoSetup
# 没有装时会跳过并提示，zip 照常生成。

param(
    [string]$Version = "0.2.52",
    [string]$TargetDir = "C:\rust-build\rust-ai-pinyin-ime-dist",
    [switch]$SkipLexiconDownload,
    [switch]$RebuildLexicon,
    [switch]$InstallX86Toolchain,
    [switch]$NoZip,
    [switch]$NoSetup
)

$ErrorActionPreference = "Stop"
# 让 native 命令（cargo / lexicon-builder）的中文输出正确显示
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$OutputEncoding = [System.Text.Encoding]::UTF8
$RootDir = Split-Path -Parent $PSScriptRoot
$Lexicon = Join-Path $RootDir "data\compiled\merged_lexicon.bin"
$Bin = Join-Path $TargetDir "release"
$Stage = Join-Path $RootDir "release\RustAI-Pinyin-IME-v$Version-windows-x64"
$Zip = "$Stage.zip"

function Write-Step([string]$msg) {
    Write-Host "`n===== $msg =====" -ForegroundColor Cyan
}

function Invoke-Cargo([string[]]$cargoArguments) {
    # cargo 会把 warning 写到 stderr，PowerShell 在 Stop 模式下会误判为终止错误；
    # 这里临时放行，最终成败只以退出码为准。
    $previous = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    try {
        & cargo @cargoArguments
    } finally {
        $ErrorActionPreference = $previous
    }
    if ($LASTEXITCODE -ne 0) { throw "cargo 失败（退出码 $LASTEXITCODE）：cargo $($cargoArguments -join ' ')" }
}

Write-Step "环境检查"
if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) { throw "未找到 cargo，请先安装 Rust stable。" }
rustc --version
Push-Location $RootDir
try {
    # ---------- 1. 词库 ----------
    Write-Step "准备词库"
    if (-not (Test-Path $Lexicon) -or $RebuildLexicon) {
        if (-not $SkipLexiconDownload) {
            try {
                & (Join-Path $PSScriptRoot "sync_open_lexicons.ps1")
            } catch {
                Write-Warning "联网同步词库失败，改用内置种子词库：$_"
            }
        }
        if (-not (Test-Path $Lexicon)) {
            Write-Host "使用 data/seed 内置种子词库编译 ..." -ForegroundColor Yellow
            Invoke-Cargo @("run", "--release", "-p", "ime-lexicon", "--bin", "lexicon-builder")
        }
    } else {
        Write-Host "已存在编译词库：$Lexicon（加 -RebuildLexicon 可强制重建）"
    }
    if (-not (Test-Path $Lexicon)) { throw "词库不可用：$Lexicon" }
    Invoke-Cargo @("run", "--release", "-p", "ime-lexicon", "--bin", "lexicon-builder", "--", "--verify", $Lexicon)

    # ---------- 2. 编译 ----------
    Write-Step "编译 Release 版（x64）"
    # 去除二进制中嵌入的本机绝对路径，避免泄露个人信息
    $env:RUSTFLAGS = "--remap-path-prefix=$env:USERPROFILE=C:\build --remap-path-prefix=$RootDir=C:\src"
    Invoke-Cargo @("build", "--release", "-p", "ime-tsf-win", "--target-dir", $TargetDir)

    # 32 位 TSF 组件。优先 i686-pc-windows-msvc：它只是给现有 x86_64-msvc 工具链加一个交叉
    # target，链接器直接用本机 Visual Studio 的 x86 库，不需要另装 MinGW。
    # 回退 i686-pc-windows-gnu（老路径，要求本机有 i686 MinGW 的 gcc/ld）。
    #
    # 注意：这里每次都走一遍 cargo，不复用上次的产物 —— 增量编译在没有改动时几乎不花时间，
    # 而「文件存在就跳过」会让改了代码却打进旧的 32 位 DLL。
    $x86Targets = @("i686-pc-windows-msvc", "i686-pc-windows-gnu")
    $x86Target = $null
    $x86Dll = $null
    $x86Ok = $false
    $installed = (& rustup target list --installed 2>$null) -join "`n"
    foreach ($t in $x86Targets) {
        if ($installed -notmatch [regex]::Escape($t) -and $InstallX86Toolchain) {
            Write-Host "添加 32 位 target $t ..." -ForegroundColor Yellow
            & rustup target add $t
            if ($LASTEXITCODE -eq 0) { $installed = (& rustup target list --installed 2>$null) -join "`n" }
            else { Write-Warning "target $t 安装失败。" }
        }
        if ($installed -match [regex]::Escape($t)) { $x86Target = $t; break }
    }
    if (-not $x86Target) {
        Write-Warning "未安装 32 位 target，跳过 32 位 DLL（x64 本地测试不受影响）。"
        Write-Host "如需支持 WPS 等 32 位程序，安装后重跑并加 -InstallX86Toolchain，或手动执行："
        Write-Host "  rustup target add i686-pc-windows-msvc"
    } else {
        Write-Step "编译 Release 版（x86 TSF 组件）"
        try {
            Invoke-Cargo @("build", "--release", "-p", "ime-tsf-win", "--lib", "--target", $x86Target, "--target-dir", $TargetDir)
            $x86Dll = Join-Path $TargetDir "$x86Target\release\ime_tsf_win.dll"
            $x86Ok = Test-Path $x86Dll
            if (-not $x86Ok) { Write-Warning "编译完成但没找到 $x86Dll。" }
        } catch {
            Write-Warning "32 位 DLL 编译失败，安装包将不含 x86 组件：$_"
            $x86Ok = $false
        }
    }

    # ---------- 2.5 进程内 Nova 垫片 ----------
    Write-Step "编译进程内 Nova Windows 垫片"
    & (Join-Path $PSScriptRoot "build_windows_nova_shim.ps1") -OutDir @($Bin)
    if (-not (Test-Path (Join-Path $Bin "ime_llm_shim.dll"))) { throw "Nova 垫片 DLL 未生成" }
    # tree_lm 垫片为可选项：缺失时不阻断 llama.cpp 安装包，但要明确告诉用户是否复用了旧产物。
    $treeShim = Join-Path $Bin "nova_tree_shim.dll"
    try {
        & (Join-Path $PSScriptRoot "build_nova_tree_shim.ps1") -OutDir @($Bin)
    } catch {
        $reason = "$_"
        Write-Warning "跳过 tree_lm 垫片：$reason"
        if (-not (Test-Path $treeShim)) {
            Write-Warning "构建目录没有 nova_tree_shim.dll，本次安装包将缺少完整 GPT 支持（只有 llama/HTTP 回退）。请按 deps\README.md 准备依赖后重跑。"
        } else {
            $dllTime = (Get-Item $treeShim).LastWriteTime
            $newestSrc = @(
                (Join-Path $RootDir "crates\ime-llm\shim\nova_tree_shim.cpp"),
                (Join-Path $RootDir "crates\ime-llm\shim\nova_tree_shim.def")
            ) | Where-Object { Test-Path $_ } | ForEach-Object { (Get-Item $_).LastWriteTime } |
                Sort-Object -Descending | Select-Object -First 1
            if ($dllTime -lt $newestSrc) {
                Write-Warning "现有 nova_tree_shim.dll（$dllTime）早于垫片源码（$newestSrc），复用会带上过期垫片。"
                throw "tree_lm 垫片无法重新编译且已有产物过期，已中止打包。"
            }
            Write-Warning "复用已有 nova_tree_shim.dll（$dllTime）；垫片源码未变，本次可接受。"
        }
    }

    # ---------- 3. 组装 ----------
    Write-Step "组装安装包目录"
    Remove-Item $Stage -Recurse -Force -ErrorAction SilentlyContinue
    New-Item -ItemType Directory -Force -Path (Join-Path $Stage "data\compiled") | Out-Null
    New-Item -ItemType Directory -Force -Path (Join-Path $Stage "local_llm") | Out-Null

    $required = @(
        @{ Src = "ime-global-service.exe"; Dst = "RustAI拼音输入法.exe" },
        @{ Src = "ime-installer.exe";      Dst = "RustAI拼音输入法_安装程序.exe" },
        @{ Src = "ime-desktop-ui.exe";     Dst = "AI拼音输入法桌面体验台.exe" },
        @{ Src = "ime_tsf_win.dll";        Dst = "ime_tsf_win.dll" }
    )
    foreach ($item in $required) {
        $src = Join-Path $Bin $item.Src
        if (-not (Test-Path $src)) { throw "缺少编译产物：$src" }
        Copy-Item $src (Join-Path $Stage $item.Dst)
    }
    if ($x86Ok) {
        Copy-Item $x86Dll (Join-Path $Stage "ime_tsf_win_x86.dll")
    }
    # 进程内 Nova 垫片：主程序同目录一份（默认加载路径），local_llm 再放一份兜底
    Copy-Item (Join-Path $Bin "ime_llm_shim.dll") (Join-Path $Stage "ime_llm_shim.dll") -ErrorAction Stop
    Copy-Item (Join-Path $Bin "ime_llm_shim.dll") (Join-Path $Stage "local_llm\ime_llm_shim.dll") -ErrorAction Stop
    $treeShim = Join-Path $Bin "nova_tree_shim.dll"
    if (Test-Path $treeShim) {
        Copy-Item $treeShim (Join-Path $Stage "nova_tree_shim.dll") -ErrorAction Stop
        Copy-Item $treeShim (Join-Path $Stage "local_llm\nova_tree_shim.dll") -ErrorAction Stop
    }
    Copy-Item $Lexicon (Join-Path $Stage "data\compiled\merged_lexicon.bin")
    Copy-Item (Join-Path $RootDir "LICENSE") $Stage
    Copy-Item (Join-Path $RootDir "README.md") $Stage

    # 本机路径残留检查（只查完整路径，避免短用户名 "ABC" 在二进制里偶然命中造成误报）
    $markers = @($env:USERPROFILE, $RootDir) | Where-Object { $_ } | Select-Object -Unique
    foreach ($f in Get-ChildItem $Stage -File -Include *.exe, *.dll -Recurse) {
        $text = [System.Text.Encoding]::ASCII.GetString([System.IO.File]::ReadAllBytes($f.FullName))
        foreach ($marker in $markers) {
            if ($text.IndexOf($marker, [StringComparison]::OrdinalIgnoreCase) -ge 0) {
                throw "产物 $($f.Name) 中仍包含本机路径 $marker，已中止打包。"
            }
        }
    }

    # ---------- 4. 压缩 ----------
    if (-not $NoZip) {
        Write-Step "生成 zip 安装包"
        Remove-Item $Zip -Force -ErrorAction SilentlyContinue
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        [System.IO.Compression.ZipFile]::CreateFromDirectory(
            $Stage, $Zip, [System.IO.Compression.CompressionLevel]::Optimal, $true, [System.Text.Encoding]::UTF8)
        Write-Host "`nzip 已生成：$Zip" -ForegroundColor Green
    }

    # ---------- 5. 打 setup.exe（Inno Setup） ----------
    # zip 是便携包：解压即用，但「设置 → 应用」里看不到、也没有卸载程序。
    # setup.exe 才是正常输入法的安装方式：装到 Program Files、TSF 组件进 System32\IME、
    # 由 Inno 写 Uninstall 键，于是能出现在程序和功能里、能正常卸载。
    if (-not $NoSetup) {
        Write-Step "生成 setup.exe 安装包（Inno Setup）"
        $iscc = $null
        foreach ($candidate in @(
            (Join-Path $env:ProgramFiles "Inno Setup 6\ISCC.exe"),
            (Join-Path ${env:ProgramFiles(x86)} "Inno Setup 6\ISCC.exe"),
            (Join-Path $env:LOCALAPPDATA "Programs\Inno Setup 6\ISCC.exe")
        )) {
            if ($candidate -and (Test-Path $candidate)) { $iscc = $candidate; break }
        }
        if (-not $iscc) {
            $cmd = Get-Command ISCC.exe -ErrorAction SilentlyContinue
            if ($cmd) { $iscc = $cmd.Source }
        }
        if (-not $iscc) {
            Write-Warning "未找到 Inno Setup 6 的 ISCC.exe，跳过 setup.exe。"
            Write-Host "  安装后重跑即可：winget install JRSoftware.InnoSetup" -ForegroundColor Yellow
        } else {
            $iss = Join-Path $PSScriptRoot "installer.iss"
            $setup = Join-Path $RootDir "release\RustAI-Pinyin-IME-v$Version-setup.exe"
            Remove-Item $setup -Force -ErrorAction SilentlyContinue
            & $iscc "/Qp" "/DMyAppVersion=$Version" "/DMySourceDir=$Stage" $iss
            if ($LASTEXITCODE -ne 0) {
                throw "Inno Setup 编译失败（ISCC 退出码 $LASTEXITCODE），见上方输出。"
            }
            if (Test-Path $setup) {
                $mb = [math]::Round((Get-Item $setup).Length / 1MB, 1)
                Write-Host "`nsetup.exe 已生成：$setup（$mb MB）" -ForegroundColor Green
            } else {
                Write-Warning "ISCC 报告成功但没找到 $setup，请检查 installer.iss 的 OutputDir。"
            }
        }
    }

    Write-Host "`n目录内容：" -ForegroundColor Green
    Get-ChildItem $Stage | Select-Object Name, Length | Format-Table -AutoSize | Out-Host
    Write-Host "双拼使用：状态栏 设置 -> 输入与纠错 -> 输入方案 -> 双拼 -> 小鹤双拼，保存后生效。"
    if (-not $x86Ok) { Write-Warning "本次未包含 32 位 TSF DLL；如需 WPS 等 32 位程序支持，先 rustup target add i686-pc-windows-msvc 再重跑。" }
} finally {
    Pop-Location
    if ([System.Environment]::GetEnvironmentVariable("RUSTFLAGS", "Process")) {
        $env:RUSTFLAGS = $null
    }
}
