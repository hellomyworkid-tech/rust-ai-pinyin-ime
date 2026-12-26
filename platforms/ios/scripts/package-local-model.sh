#!/bin/zsh
# 把官方的 Qwen2.5-0.5B-Instruct 量化成 iOS App 下载的本地模型文件。
#
# 官方 GGUF 的 q4_k_m 在手机上慢：这个模型的层宽是 896，不是 256 的倍数，一半以上的权重退成了 Q5_0，
# 而 ggml 在 ARM 上没有给它成批计算的写法。这里改成词表和注意力 Q8_0、ffn_gate/ffn_up Q4_0、ffn_down Q4_K，
# 用中文口语句子的重要性矩阵校准；权重没有再训练。本脚本：
# 1. 核对官方权重的 SHA-256，用 llama.cpp 转成 f16 的 GGUF；
# 2. 量化；
# 3. 裁小词表（留哪些见 finish-local-model.py），在文件头写上来源、协议、改了什么（Apache-2.0 第 4 条要求改过的文件带说明）；
# 4. 写出 manifest.json，打印要抄进 Shared/ModelCatalog.swift 的字段。
#
# 产物在 build/local-model-release/<版本>/，不进版本库。上传到 GitHub Release（标签 model-qwen2.5-0.5b-<版本>）后生效。
#
# 用法：scripts/package-local-model.sh <版本，如 2026.12.23>
# 环境变量：
#   QWEN_DIR       从 Hugging Face 下载的 Qwen/Qwen2.5-0.5B-Instruct（safetensors）目录
#   LLAMA_CPP_DIR  llama.cpp 源码，提交 0d9eacad（和 third_party/llama 同一版）
#   LLAMA_BIN      编译好的 llama-quantize 所在目录，默认 $LLAMA_CPP_DIR/build/bin
#   IMATRIX        重要性矩阵，用 llama-imatrix 从中文口语文本算出（--parse-special -c 512 --chunks 120）。
#                  同一份矩阵每次做出逐字节相同的文件，换一份会有细小差别，要重新测准确率
#   PYTHON         装有 torch、transformers、gguf 的 Python，默认 python3
set -euo pipefail

IOS_DIR="${0:A:h:h}"
VERSION="${1:-}"
if [[ ! "$VERSION" =~ '^[0-9]{4}\.[0-9]{1,2}\.[0-9]{1,2}(\.[0-9]+)?$' ]]; then
    echo "用法：scripts/package-local-model.sh <版本，形如 2026.12.23 或 2026.12.23.2>" >&2
    exit 2
fi
: "${QWEN_DIR:?要设 QWEN_DIR}" "${LLAMA_CPP_DIR:?要设 LLAMA_CPP_DIR}" "${IMATRIX:?要设 IMATRIX}"
LLAMA_BIN="${LLAMA_BIN:-$LLAMA_CPP_DIR/build/bin}"
PYTHON="${PYTHON:-python3}"
OUT="$IOS_DIR/build/local-model-release/$VERSION"
NAME="qwen2.5-0.5b-instruct-ime-$VERSION.gguf"
TAG="model-qwen2.5-0.5b-$VERSION"
export PYTHONDONTWRITEBYTECODE=1 HF_HUB_OFFLINE=1

rm -rf "$OUT"
mkdir -p "$OUT"

echo "== 1/4 核对官方权重，转成 f16"
# Hugging Face 公布的哈希
echo "fdf756fa7fcbe7404d5c60e26bff1a0c8b8aa1f72ced49e7dd0210fe288fb7fe  $QWEN_DIR/model.safetensors" | shasum -a 256 -c -
"$PYTHON" "$LLAMA_CPP_DIR/convert_hf_to_gguf.py" "$QWEN_DIR" --outtype f16 --outfile "$OUT/f16.gguf" > "$OUT/convert.log" 2>&1 \
    || { tail -20 "$OUT/convert.log" >&2; exit 1; }

echo "== 2/4 量化"
"$LLAMA_BIN/llama-quantize" --imatrix "$IMATRIX" --token-embedding-type q8_0 \
    --tensor-type "attn_.*=q8_0" --tensor-type "ffn_(gate|up)=q4_0" --tensor-type "ffn_down=q4_k" \
    "$OUT/f16.gguf" "$OUT/quantized.gguf" Q4_0 > "$OUT/quantize.log" 2>&1 \
    || { tail -20 "$OUT/quantize.log" >&2; exit 1; }

echo "== 3/4 裁词表，重写文件头"
"$PYTHON" -I "$IOS_DIR/scripts/finish-local-model.py" "$OUT/quantized.gguf" "$OUT/$NAME" "$VERSION"
rm -f "$OUT/f16.gguf" "$OUT/quantized.gguf"
cp "$QWEN_DIR/LICENSE" "$OUT/LICENSE.txt"

echo "== 4/4 写 manifest.json"
bytes=$(stat -f %z "$OUT/$NAME")
sha=$(shasum -a 256 "$OUT/$NAME" | cut -d' ' -f1)
cat > "$OUT/manifest.json" <<EOF
{
  "version": "$VERSION",
  "file": "$NAME",
  "bytes": $bytes,
  "sha256": "$sha"
}
EOF
ls -lh "$OUT"
echo
echo "抄进 Shared/ModelCatalog.swift："
echo "    id: \"qwen2.5-0.5b-$VERSION\","
echo "    fileName: \"$NAME\","
echo "    bytes: $bytes,"
echo "    sha256: \"$sha\","
echo
echo "发布：gh release create $TAG \"$OUT/$NAME\" \"$OUT/LICENSE.txt\" --latest=false"
