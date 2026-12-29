#!/bin/zsh
# 将已构建的 Release 版 AIPinyin.app 打包成轻量 .dmg 安装镜像（输出到 build/AIPinyin-macOS-<version>.dmg）。
set -euo pipefail

MAC_DIR="${0:A:h:h}"
ROOT="${MAC_DIR:h:h}"
DERIVED="$MAC_DIR/build/DerivedData-release"
BUILT_APP="$DERIVED/Build/Products/Release/AIPinyin.app"

if [[ ! -d "$BUILT_APP" ]]; then
    echo "未找到 $BUILT_APP，先执行构建..."
    cd "$MAC_DIR"
    xcodegen generate
    xcodebuild build \
        -project AIPinyin.xcodeproj \
        -scheme AIPinyin \
        -configuration Release \
        -destination 'platform=macOS,arch=arm64' \
        -derivedDataPath "$DERIVED" >/dev/null
fi

VERSION=$(/usr/libexec/PlistBuddy -c "Print :CFBundleShortVersionString" "$BUILT_APP/Contents/Info.plist")
STAGE="$MAC_DIR/build/dmg-stage"
DMG_OUT="$MAC_DIR/build/AIPinyin-macOS-$VERSION-arm64.dmg"

rm -rf "$STAGE" "$DMG_OUT"
mkdir -p "$STAGE"
ditto "$BUILT_APP" "$STAGE/AIPinyin.app"
cp "$ROOT/LICENSE" "$STAGE/LICENSE.txt"

cat > "$STAGE/安装说明.txt" <<EOF
AI 拼音 macOS 版（v$VERSION，Apple Silicon）安装步骤：

1. 将 AIPinyin.app 拖入「~/Library/Input Methods/」（个人输入法目录）或「/Library/Input Methods/」（全局输入法目录）；
   快速打开个人输入法目录：在访达按 ⌘⇧G，输入 ~/Library/Input Methods 回车。
2. 注销重新登录，或在终端运行：
   ~/Library/Input\ Methods/AIPinyin.app/Contents/MacOS/AIPinyin --register
3. 打开「系统设置 → 键盘 → 文字输入 → 输入法 → 编辑 → + → 简体中文 → AI 拼音」启用。
4. 首次启用后将自动从 GitHub Release 下载完整词库（约 45 MB 压缩包），下载完成前内置基础词库可直接打字。
   点击顶部输入法菜单中的「偏好设置…」可配置横竖排、模糊音、本地 Qwen 模型、Apple 智能或云端/Ollama API。
EOF

# 添加一键双击安装脚本（带终端交互提示，方便非开发者安装）
cat > "$STAGE/一键安装到本机.command" <<'EOF'
#!/bin/zsh
set -euo pipefail
HERE="${0:A:h}"
DEST="$HOME/Library/Input Methods/AIPinyin.app"
mkdir -p "$HOME/Library/Input Methods"
pkill -x AIPinyin 2>/dev/null || true
sleep 0.3
rm -rf "$DEST"
ditto "$HERE/AIPinyin.app" "$DEST"
"$DEST/Contents/MacOS/AIPinyin" --register || true
echo
echo "✅ AI 拼音已安装到：$DEST"
echo "请前往「系统设置 → 键盘 → 文字输入 → 输入法 → 编辑 → + → 简体中文 → AI 拼音」启用。"
EOF
chmod +x "$STAGE/一键安装到本机.command"

hdiutil create \
    -volname "AI 拼音 $VERSION" \
    -srcfolder "$STAGE" \
    -ov \
    -format UDZO \
    "$DMG_OUT" >/dev/null

rm -rf "$STAGE"
ls -lh "$DMG_OUT"
shasum -a 256 "$DMG_OUT"
