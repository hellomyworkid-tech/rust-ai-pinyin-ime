#!/bin/zsh
# 把三元语言模型（AIMELM01）打成 iOS App 首次启动/更新时下载的发布包。
#
# 三元语言模型源自 Fcitx5 libime（LGPL-2.1-or-later）与雾凇词库多音读音权重（GPL-3.0），
# 不打进 App Store 安装包，由宿主 App 连上 Wi-Fi 后自动下载并解压到 AppGroup/Lexicon 目录
# （见 Shared/LexiconCatalog.swift）。本脚本：
# 1. 先校验镜像（trigram-builder --verify）；
# 2. 用系统自带 compression_tool 压成 xz（LZMA），保证 iOS Compression 框架与标准 xz 都能解；
# 3. 解压回来逐字节比对；
# 4. 写出 manifest.json，打印要抄进 Shared/LexiconCatalog.swift 的字段；
# 5. 打包自包含的编译器源码包（crates/ime-lexicon + 协议全文 + 上游精确来源与 SHA-256 说明）。
#
# 产物在 build/trigram-lm-release/<版本>/，不进版本库。上传到 GitHub Release（标签 trigram-lm-<版本>）后生效。
#
# 用法：scripts/package-trigram-lm.sh <版本，如 2026.12.22>
# 环境变量：IME_TRIGRAM_LM  三元模型镜像，默认 <仓库>/data/compiled/trigram_lm.bin
set -euo pipefail

IOS_DIR="${0:A:h:h}"
ROOT="${IOS_DIR:h:h}"
VERSION="${1:-}"
if [[ ! "$VERSION" =~ '^[0-9]{4}\.[0-9]{1,2}\.[0-9]{1,2}(\.[0-9]+)?$' ]]; then
    echo "用法：scripts/package-trigram-lm.sh <版本，形如 2026.12.22 或 2026.12.22.2>" >&2
    exit 2
fi
LM="${IME_TRIGRAM_LM:-$ROOT/data/compiled/trigram_lm.bin}"
OUT="$IOS_DIR/build/trigram-lm-release/$VERSION"
NAME="trigram_lm-$VERSION.bin"
ARCHIVE="$OUT/$NAME.xz"

echo "== 1/5 校验三元语言模型 $LM"
[[ -f "$LM" ]] || { echo "找不到三元语言模型。请先运行 trigram-builder 生成 data/compiled/trigram_lm.bin" >&2; exit 1; }
cargo run --manifest-path "$ROOT/Cargo.toml" --release -q -p ime-lexicon --bin trigram-builder -- --verify "$LM"

echo "== 2/5 压缩（macOS compression_tool LZMA/xz）"
rm -rf "$OUT"
mkdir -p "$OUT"
compression_tool -encode -a lzma -i "$LM" -o "$ARCHIVE"

echo "== 3/5 解压回环逐字节比对"
ROUNDTRIP="$OUT/.roundtrip.bin"
compression_tool -decode -a lzma -i "$ARCHIVE" -o "$ROUNDTRIP"
cmp "$ROUNDTRIP" "$LM"
rm -f "$ROUNDTRIP"

echo "== 4/5 写 manifest.json"
bytes=$(stat -f %z "$ARCHIVE")
sha=$(shasum -a 256 "$ARCHIVE" | cut -d' ' -f1)
installed_bytes=$(stat -f %z "$LM")
installed_sha=$(shasum -a 256 "$LM" | cut -d' ' -f1)
cat > "$OUT/manifest.json" <<EOF
{
  "version": "$VERSION",
  "file": "$NAME.xz",
  "bytes": $bytes,
  "sha256": "$sha",
  "installedFile": "$NAME",
  "installedBytes": $installed_bytes,
  "installedSHA256": "$installed_sha"
}
EOF
cat "$OUT/manifest.json"

echo "== 5/5 编译器源码与协议说明包"
SOURCES="$OUT/$NAME-sources"
mkdir -p "$SOURCES/crates/ime-lexicon" "$SOURCES/licenses"
cp "$ROOT/LICENSE" "$SOURCES/LICENSE"
if [[ -f "$ROOT/data/seed/LGPL-2.1-or-later.txt" ]]; then
    cp "$ROOT/data/seed/LGPL-2.1-or-later.txt" "$SOURCES/licenses/LGPL-2.1-or-later.txt"
fi
cp "$ROOT/Cargo.lock" "$SOURCES/Cargo.lock"
cp "$ROOT/crates/ime-lexicon/Cargo.toml" "$SOURCES/crates/ime-lexicon/"
cp -R "$ROOT/crates/ime-lexicon/src" "$SOURCES/crates/ime-lexicon/src"
cat > "$SOURCES/Cargo.toml" <<'EOF'
[workspace]
resolver = "2"
members = ["crates/ime-lexicon"]

[workspace.package]
version = "0.2.0"
edition = "2021"
license = "GPL-3.0-or-later"
repository = "https://github.com/hellomyworkid-tech/rust-ai-pinyin-ime"

[workspace.dependencies]
serde = { version = "1.0", features = ["derive"] }
serde_json = "1.0"
memmap2 = "0.9"
thiserror = "1.0"

[profile.release]
opt-level = 3
lto = "thin"
codegen-units = 1
EOF
cat > "$SOURCES/SOURCES.md" <<EOF
# $NAME 的来源与重编译说明

$NAME（AI 拼音零拷贝三元语言模型，AIMELM01 格式）由以下两份开源数据经本包内的 \`trigram-builder\` 编译而成：

1. **三元统计语言模型**：Fcitx5 libime 官方中文语言模型 \`lm_sc.arpa-20260629.tar.zst\`
   - 项目地址：https://github.com/fcitx/libime （Copyright (C) 2022-2026 CSSlayer）
   - 协议：LGPL-2.1-or-later（全文见 \`licenses/LGPL-2.1-or-later.txt\`）
   - 原始归档 SHA-256：\`06808333b9173e5374cf2cb5afc12d08f5625bf9abb536489cac376fc05f2e7f\`
2. **多音词读音先验权重**：提取自同期完整词库 \`merged_lexicon-2026.12.20.bin\`
   （源自雾凇拼音 rime-ice，GPL-3.0-only，发布于标签 \`lexicon-2026.12.20\`，SHA-256：\`874a142d8298e9e5f8188820ade4d26f9c348a53bc7bc6d91a9c2ebdae8b3f7a\`）

## 离线重编译步骤

准备好解压后的 \`lm_sc.arpa\` 与 \`merged_lexicon-2026.12.20.bin\`，在本目录运行（需要 Rust）：

    cargo run --release -p ime-lexicon --bin trigram-builder -- \\
      --arpa /path/to/lm_sc.arpa \\
      --lexicon /path/to/merged_lexicon-2026.12.20.bin \\
      --output $NAME

生成文件应与发布文件逐字节一致：$installed_bytes 字节，SHA-256 \`$installed_sha\`。

协议：组合产物依 LGPL-2.1 第 3 条以 GPL-3.0 兼容方式分发（见 \`LICENSE\` 与 \`licenses/LGPL-2.1-or-later.txt\`）。
EOF
COPYFILE_DISABLE=1 tar --no-mac-metadata --no-xattrs -C "$OUT" -cJf "$OUT/$NAME-sources.tar.xz" "$NAME-sources"
rm -rf "$SOURCES"

ls -lh "$OUT"
echo
echo "抄进 Shared/LexiconCatalog.swift："
echo "    version: \"$VERSION\","
echo "    bytes: $bytes,"
echo "    sha256: \"$sha\","
echo "    installedBytes: $installed_bytes,"
echo "    installedSHA256: \"$installed_sha\","
echo
echo "发布：gh release create trigram-lm-$VERSION \"$ARCHIVE\" \"$OUT/$NAME-sources.tar.xz\" --latest=false"
