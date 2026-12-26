#!/bin/zsh
# 构建 macOS 版 Rust 引擎（含进程内 llama.cpp 打分器）与基础兜底词库：
#   Frameworks/ImeFFI.xcframework    macOS arm64 静态库与 C 头文件，模块名 ImeFFI
#   Resources/fallback_lexicon.bin   基础词库（AOSP Apache-2.0，4.2 MB；完整词库首启自动下载）
#
# 用法：scripts/build-rust.sh [--no-llama]
set -euo pipefail

MAC_DIR="${0:A:h:h}"
ROOT="${MAC_DIR:h:h}"
export MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-14.0}"
export CARGO_TARGET_DIR="$ROOT/target"

FEATURES=(--features llama)
for arg in "$@"; do
    case "$arg" in
        --no-llama) FEATURES=() ;;
        *) echo "未知参数: $arg" >&2; exit 2 ;;
    esac
done

if (( ${#FEATURES} )); then
    if [[ ! "$ROOT/third_party/llama/macos-arm64/lib/libime_llama.a" -nt "$ROOT/scripts/llama-packed-vocab.patch" ]]; then
        echo "third_party/llama/macos-arm64/lib/libime_llama.a 没有，或者比 scripts/llama-packed-vocab.patch 旧，正在构建 macOS llama.cpp 静态库..."
        bash "$ROOT/scripts/build_llama.sh" macos
    fi
fi

echo "== 1/3 生成基础兜底词库 Resources/fallback_lexicon.bin"
DICT="$ROOT/data/fallback/aosp_pinyin.dict.yaml"
if [[ ! -f "$DICT" ]]; then
    echo "找不到基础词表 $DICT" >&2
    exit 1
fi
mkdir -p "$MAC_DIR/Resources"
OUT_FALLBACK="$MAC_DIR/Resources/fallback_lexicon.bin"
cargo run --manifest-path "$ROOT/Cargo.toml" --release -q -p ime-lexicon --bin lexicon-builder -- \
    --build "$OUT_FALLBACK.tmp" "$DICT"
mv -f "$OUT_FALLBACK.tmp" "$OUT_FALLBACK"

echo "== 2/3 构建 macOS arm64 静态库（macOS $MACOSX_DEPLOYMENT_TARGET，${FEATURES[*]:-不含 llama}）"
cargo build --manifest-path "$ROOT/Cargo.toml" --release -p ime-ffi \
    --target aarch64-apple-darwin "${FEATURES[@]}"

echo "== 3/3 打包 ImeFFI.xcframework"
rm -rf "$MAC_DIR/Frameworks/ImeFFI.xcframework"
mkdir -p "$MAC_DIR/Frameworks"
xcodebuild -create-xcframework \
    -library "$ROOT/target/aarch64-apple-darwin/release/libime_ffi.a" \
    -headers "$ROOT/crates/ime-ffi/include" \
    -output "$MAC_DIR/Frameworks/ImeFFI.xcframework" >/dev/null

du -sh "$MAC_DIR/Frameworks/ImeFFI.xcframework" "$OUT_FALLBACK"
echo "完成。接下来：cd platforms/macos && xcodegen generate，再构建或运行 scripts/install.sh。"
