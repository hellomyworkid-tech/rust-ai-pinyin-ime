#!/bin/zsh
# 把官方的 Qwen2.5-0.5B-Instruct 量化成 iOS App 下载的本地模型文件。
#
# 官方 GGUF 的 q4_k_m 在手机上慢：这个模型的层宽是 896，不是 256 的倍数，一半以上的权重退成了 Q5_0，
# 而 ggml 在 ARM 上没有给它成批计算的写法。这里改成词表和注意力 Q8_0、ffn_gate/ffn_up Q4_0、ffn_down Q4_K，
# 用中文口语句子的重要性矩阵校准；权重没有再训练。本脚本：
# 1. 核对官方权重的 SHA-256，用 llama.cpp 转成 f16 的 GGUF；
# 2. 量化；
# 3. 重写文件头里的说明：来源、协议、改了什么（Apache-2.0 第 4 条要求改过的文件带说明）；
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

echo "== 3/4 重写文件头"
"$PYTHON" -I - "$OUT/quantized.gguf" "$OUT/$NAME" "$VERSION" <<'PY'
import hashlib, struct, sys
source, target, version = sys.argv[1:]
SCALARS = {0: '<B', 1: '<b', 2: '<H', 3: '<h', 4: '<I', 5: '<i', 6: '<f', 7: '<?', 10: '<Q', 11: '<q', 12: '<d'}
TEXT, ARRAY = 8, 9

def number(f, fmt): return struct.unpack(fmt, f.read(struct.calcsize(fmt)))[0]
def text(f): return f.read(number(f, '<Q'))
def value(f, kind):
    if kind == TEXT: return text(f)
    if kind == ARRAY:
        item, count = number(f, '<I'), number(f, '<Q')
        return item, [value(f, item) for _ in range(count)]
    return number(f, SCALARS[kind])
def encoded(kind, v):
    if kind == TEXT: return struct.pack('<Q', len(v)) + v
    if kind == ARRAY: return struct.pack('<IQ', v[0], len(v[1])) + b''.join(encoded(v[0], x) for x in v[1])
    return struct.pack(SCALARS[kind], v)
def string(s): return TEXT, s.encode()

f = open(source, 'rb')
assert f.read(4) == b'GGUF' and number(f, '<I') == 3
tensor_count, field_count = number(f, '<Q'), number(f, '<Q')
fields = {}
for _ in range(field_count):
    key = text(f).decode(); kind = number(f, '<I'); fields[key] = (kind, value(f, kind))
# 张量的名字、形状、类型和位置（位置从数据区开头算，文件头变长不影响），连同后面的权重原样照抄
start = f.tell()
for _ in range(tensor_count):
    text(f); f.read(8 * number(f, '<I')); f.read(12)
end = f.tell()
f.seek(start); infos = f.read(end - start)
f.seek(-(-end // 32) * 32)

upstream = 'https://huggingface.co/Qwen/Qwen2.5-0.5B-Instruct'
notice = {
    'general.name': string('Qwen2.5 0.5B Instruct'),
    'general.version': string(version),
    'general.description': string(
        'Modified file, not an official Qwen release. Qwen2.5-0.5B-Instruct by the Qwen team (Alibaba Cloud), '
        'Apache License 2.0, converted to GGUF and re-quantized for the AI Pinyin keyboard: token embedding and '
        'attention Q8_0, ffn_gate/ffn_up Q4_0, ffn_down Q4_K, calibrated with an importance matrix from Chinese '
        'sentences. The weights were not trained further.'),
    'general.basename': string('Qwen2.5'),
    'general.finetune': string('Instruct'),
    'general.license': string('apache-2.0'),
    'general.license.name': string('Apache License 2.0'),
    'general.license.link': string(upstream + '/blob/main/LICENSE'),
    'general.repo_url': string('https://github.com/hellomyworkid-tech/rust-ai-pinyin-ime'),
    'general.source.repo_url': string(upstream),
    'general.base_model.count': (4, 1),
    'general.base_model.0.name': string('Qwen2.5 0.5B Instruct'),
    'general.base_model.0.organization': string('Qwen'),
    'general.base_model.0.repo_url': string(upstream),
    'general.languages': (ARRAY, (TEXT, [b'zh', b'en'])),
    'quantize.imatrix.dataset': string('machine-generated colloquial Chinese sentences, 120 chunks of 512 tokens'),
}
fields.pop('quantize.imatrix.file', None)
# 架构、类型放最前，说明随后，其余（模型参数、分词表）照抄
ordered = {k: fields.pop(k) for k in ('general.architecture', 'general.type')}
ordered.update(notice)
ordered.update({k: v for k, v in fields.items() if k not in notice})
head = b'GGUF' + struct.pack('<IQQ', 3, tensor_count, len(ordered))
for key, (kind, v) in ordered.items():
    head += struct.pack('<Q', len(key)) + key.encode() + struct.pack('<I', kind) + encoded(kind, v)
head += infos
head += b'\0' * (-len(head) % 32)
weights = hashlib.sha256()
with open(target, 'wb') as out:
    out.write(head)
    while chunk := f.read(8 << 20):
        out.write(chunk); weights.update(chunk)
print('权重数据 SHA-256', weights.hexdigest())
PY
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
