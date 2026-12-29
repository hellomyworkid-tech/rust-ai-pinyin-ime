#!/bin/zsh
# 构建 Release 版 AIPinyin.app，安装到 ~/Library/Input Methods/AIPinyin.app，
# 注册输入法源并重启旧进程（系统将在下次切换时自动拉起新版）。
#
# 用法：
#   scripts/install.sh               # 自动检查 Rust 产物并构建安装
#   scripts/install.sh --skip-rust   # 跳过 Rust 重编
#   scripts/install.sh --seed-lexicon # 若本机仓库已有完整词库，顺便复制到应用数据目录免首启下载
set -euo pipefail

MAC_DIR="${0:A:h:h}"
ROOT="${MAC_DIR:h:h}"
SKIP_RUST=0
SEED_LEXICON=0

for arg in "$@"; do
    case "$arg" in
        --skip-rust) SKIP_RUST=1 ;;
        --seed-lexicon) SEED_LEXICON=1 ;;
        *) echo "未知参数: $arg" >&2; exit 2 ;;
    esac
done

if (( SKIP_RUST == 0 )); then
    if [[ ! -f "$MAC_DIR/Frameworks/ImeFFI.xcframework/Info.plist" ]] || \
       [[ ! -f "$MAC_DIR/Resources/fallback_lexicon.bin" ]] || \
       [[ -n "$(find "$ROOT/crates" -name '*.rs' -newer "$MAC_DIR/Frameworks/ImeFFI.xcframework/Info.plist" 2>/dev/null)" ]]; then
        zsh "$MAC_DIR/scripts/build-rust.sh"
    fi
fi

echo "== 1/4 生成 Xcode 工程"
cd "$MAC_DIR"
xcodegen generate

echo "== 2/4 编译 Release 版 AIPinyin.app"
DERIVED="$MAC_DIR/build/DerivedData-release"
xcodebuild build \
    -project AIPinyin.xcodeproj \
    -scheme AIPinyin \
    -configuration Release \
    -destination 'platform=macOS,arch=arm64' \
    -derivedDataPath "$DERIVED" \
    | tail -n 20

BUILT_APP="$DERIVED/Build/Products/Release/AIPinyin.app"
if [[ ! -d "$BUILT_APP" ]]; then
    echo "构建失败：找不到 $BUILT_APP" >&2
    exit 1
fi

echo "== 3/4 安装到 ~/Library/Input Methods/AIPinyin.app"
DEST_DIR="$HOME/Library/Input Methods"
DEST_APP="$DEST_DIR/AIPinyin.app"
mkdir -p "$DEST_DIR"

# 先终止旧输入法进程（若正在运行），避免替换 bundle 期间映射冲突
pkill -x AIPinyin 2>/dev/null || true
sleep 0.3

rm -rf "$DEST_APP"
ditto "$BUILT_APP" "$DEST_APP"

if (( SEED_LEXICON == 1 )); then
    LOCAL_LEX="$ROOT/data/compiled/merged_lexicon.bin"
    LEX_VER=$(sed -n 's/.*version: "\([^"]*\)".*/\1/p' "$MAC_DIR/Sources/Core/MacLexiconCatalog.swift" | head -n 1)
    if [[ -f "$LOCAL_LEX" && -n "$LEX_VER" ]]; then
        APP_LEX_DIR="$HOME/Library/Application Support/AIPinyin/Lexicon"
        mkdir -p "$APP_LEX_DIR"
        TARGET_LEX="$APP_LEX_DIR/merged_lexicon-$LEX_VER.bin"
        cp "$LOCAL_LEX" "$TARGET_LEX.tmp"
        mv -f "$TARGET_LEX.tmp" "$TARGET_LEX"
        echo "已预置完整词库：$TARGET_LEX"
    fi
fi

echo "== 4/4 注册并启用输入法源"
"$DEST_APP/Contents/MacOS/AIPinyin" --register || true
"$DEST_APP/Contents/MacOS/AIPinyin" --select || true

du -sh "$DEST_APP"
echo
echo "安装完成：$DEST_APP"
echo "首次启用步骤：打开「系统设置 → 键盘 → 文字输入 → 输入法 → 编辑 → + → 简体中文 → AI 拼音」。"
echo "若此前已启用过，切一下输入法即可自动拉起最新版本。"
