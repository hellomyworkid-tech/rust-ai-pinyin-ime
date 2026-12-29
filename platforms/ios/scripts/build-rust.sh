#!/bin/zsh
# 构建 Rust 引擎并放到 Xcode 工程用得到的位置：
#   Frameworks/ImeFFI.xcframework   静态库（真机 + 模拟器，arm64）和 C 头文件，模块名 ImeFFI
#   Resources/merged_lexicon.bin    完整词库（AIMELX03，先校验再拷贝）。只打进调试构建；Release 由 App 下载
#   Resources/fallback_lexicon.bin  基础词库（AOSP 词库编译，见 scripts/build-fallback-lexicon.sh）
# 产物都不进版本库。改了 Rust 代码或词库之后重跑本脚本，再构建 Xcode 工程。
#
# 用法：scripts/build-rust.sh [--no-llama]
#   默认连同进程内 llama.cpp 打分器一起构建，需要先有 third_party/llama 下的静态库
#   （仓库根目录的 scripts/build_llama.sh ios ios-sim）；--no-llama 则只构建解码器与规则重排。
#
# 环境变量：
#   IPHONEOS_DEPLOYMENT_TARGET   默认 26.0，要与 project.yml 里的 deploymentTarget 一致
#   IME_LEXICON                  词库文件，默认 <仓库>/data/compiled/merged_lexicon.bin
set -euo pipefail

IOS_DIR="${0:A:h:h}"
ROOT="${IOS_DIR:h:h}"
export IPHONEOS_DEPLOYMENT_TARGET="${IPHONEOS_DEPLOYMENT_TARGET:-26.0}"
LEXICON="${IME_LEXICON:-$ROOT/data/compiled/merged_lexicon.bin}"
# 第 3 步从 $ROOT/target 取静态库。外面设了 CARGO_TARGET_DIR（或 cargo 配置里的 build.target-dir）时
# cargo 会把新库写到别处，打包的却是这里的旧库，所以固定下来
export CARGO_TARGET_DIR="$ROOT/target"

# llama-dlopen：上游候选打分的进程内 llama.cpp 后端（按需从 AIPinyinAux.framework 加载）
# nova-tree：星语 tree_lm 前缀树后端，完整 156 张量模型；默认优先它，失败回退 llama.cpp。
# 两者都编进 AIPinyinAux.framework（见 platforms/ios/project.yml），Rust 侧用 RTLD_DEFAULT 取符号。
FEATURES=(--features llama-dlopen,nova-tree)
for arg in "$@"; do
    case "$arg" in
        --no-llama) FEATURES=(--features nova-tree) ;;
        --no-tree) FEATURES=(--features llama-dlopen) ;;
        *) echo "未知参数: $arg" >&2; exit 2 ;;
    esac
done

if (( ${#FEATURES} )); then
    for slice in ios-arm64 ios-arm64-simulator; do
        if [[ ! -f "$ROOT/third_party/llama/$slice/lib/libime_llama.a" ]]; then
            echo "缺少 third_party/llama/$slice/lib/libime_llama.a。" >&2
            echo "先在仓库根目录运行 scripts/build_llama.sh ios ios-sim xcframework，或加 --no-llama。" >&2
            exit 1
        fi
    done
    if [[ ! -f "$ROOT/third_party/llama/ImeLlama.xcframework/Info.plist" ]]; then
        bash "$ROOT/scripts/build_llama.sh" xcframework
    fi
fi

echo "== 1/4 校验词库 $LEXICON"
if [[ ! -f "$LEXICON" ]]; then
    echo "找不到词库。先在仓库根目录运行 cargo run --release -p ime-lexicon --bin lexicon-builder" >&2
    exit 1
fi
cargo run --manifest-path "$ROOT/Cargo.toml" --release -q -p ime-lexicon --bin lexicon-builder -- --verify "$LEXICON"
mkdir -p "$IOS_DIR/Resources"
# 先拷成临时文件再改名：正在跑的模拟器键盘可能还映射着旧文件，不能原地改写
cp "$LEXICON" "$IOS_DIR/Resources/merged_lexicon.bin.tmp"
mv -f "$IOS_DIR/Resources/merged_lexicon.bin.tmp" "$IOS_DIR/Resources/merged_lexicon.bin"

echo "== 2/4 基础词库"
zsh "$IOS_DIR/scripts/build-fallback-lexicon.sh"

echo "== 2.5/4 星语 Nova 内置资源（charmap 必需；模型可选，自签无 App Group 时用）"
# charmap 是仓库自带的星语 v1 表（24KB），拷成 Rust NOVA_GPT2_CHARMAP_FILE 期望的名字。
cp "$ROOT/crates/ime-ai/assets/nova-gpt2-charmap.tsv" "$IOS_DIR/Resources/nova-gpt2-v1-charmap.tsv.tmp"
mv -f "$IOS_DIR/Resources/nova-gpt2-v1-charmap.tsv.tmp" "$IOS_DIR/Resources/nova-gpt2-v1-charmap.tsv"
# nova-1-lite.gguf 无法进版本库（约 66MB，只能从星语模型仓库取）。
# 设置 NOVA_LITE_MODEL=<路径> 后随键盘 bundle 内置；不设则跳过，键盘侧改走 App Group 下载目录。
NOVA_LITE_MODEL="${NOVA_LITE_MODEL:-}"
if [[ -n "$NOVA_LITE_MODEL" && -f "$NOVA_LITE_MODEL" ]]; then
    cp "$NOVA_LITE_MODEL" "$IOS_DIR/Resources/nova-1-lite.gguf.tmp"
    mv -f "$IOS_DIR/Resources/nova-1-lite.gguf.tmp" "$IOS_DIR/Resources/nova-1-lite.gguf"
    echo "  已内置 nova-1-lite.gguf ($(du -h "$IOS_DIR/Resources/nova-1-lite.gguf" | cut -f1))"
else
    echo "  跳过 nova-1-lite.gguf（设置 NOVA_LITE_MODEL=<gguf 路径> 可内置进 bundle）"
fi
# nova-1-gpt2.gguf 是星语 v1 原始 12 层 gpt2.gguf 的**完整 156 张量版**（111,465,824 字节，约 106MiB），
# 含 ent/seg 辅助头：默认 tree_lm 后端直读完整张量（与 PC 同款），因此内置原版不裁剪。
# 设置 NOVA_GPT2_MODEL=<完整 gguf 路径> 才随键盘内置（CI 见 .github/workflows/ios-ipa.yml）。
NOVA_GPT2_MODEL="${NOVA_GPT2_MODEL:-}"
if [[ -n "$NOVA_GPT2_MODEL" && -f "$NOVA_GPT2_MODEL" ]]; then
    cp "$NOVA_GPT2_MODEL" "$IOS_DIR/Resources/nova-1-gpt2.gguf.tmp"
    mv -f "$IOS_DIR/Resources/nova-1-gpt2.gguf.tmp" "$IOS_DIR/Resources/nova-1-gpt2.gguf"
    echo "  已内置 nova-1-gpt2.gguf 完整版 ($(du -h "$IOS_DIR/Resources/nova-1-gpt2.gguf" | cut -f1))"
else
    echo "  跳过 nova-1-gpt2.gguf（设置 NOVA_GPT2_MODEL=<完整 gguf 路径> 可内置测试）"
fi
# 裁剪版（148 张量）不再内置：iOS 默认 tree_lm 直读完整版，llama 回退属极端兜底，
# 为它多带一份约 105MB 不划算。清理本地可能残留的旧文件，避免被误打进 bundle。
rm -f "$IOS_DIR/Resources/nova-1-gpt2-stripped.gguf"

echo "== 3/4 构建静态库（iOS $IPHONEOS_DEPLOYMENT_TARGET，${FEATURES[*]:-不含 llama}）"
for target in aarch64-apple-ios aarch64-apple-ios-sim; do
    cargo build --manifest-path "$ROOT/Cargo.toml" --release -p ime-ffi --target "$target" "${FEATURES[@]}"
done

echo "== 4/4 打包 ImeFFI.xcframework"
rm -rf "$IOS_DIR/Frameworks/ImeFFI.xcframework"
mkdir -p "$IOS_DIR/Frameworks"
xcodebuild -create-xcframework \
    -library "$ROOT/target/aarch64-apple-ios/release/libime_ffi.a" -headers "$ROOT/crates/ime-ffi/include" \
    -library "$ROOT/target/aarch64-apple-ios-sim/release/libime_ffi.a" -headers "$ROOT/crates/ime-ffi/include" \
    -output "$IOS_DIR/Frameworks/ImeFFI.xcframework" >/dev/null

du -sh "$IOS_DIR/Frameworks/ImeFFI.xcframework" "$IOS_DIR/Resources/merged_lexicon.bin" "$IOS_DIR/Resources/fallback_lexicon.bin" "$IOS_DIR/Resources/nova-gpt2-v1-charmap.tsv"
echo "完成。接下来：cd platforms/ios && xcodegen generate，再构建 AIPinyin。"
