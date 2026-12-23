# 中文语音整理本地 LoRA 训练与评测管线

本目录维护面向 `Qwen2.5-0.5B-Instruct` 的端侧语音整理 LoRA 适配器（`qwen2.5-0.5b-voice-polish-lora.gguf`）的离线数据构建、训练、GGUF 转换、护栏校验与发布门槛评测流程。所有推理评测均直接调用仓库自身的 Rust `ime-llm`（[gen_bench.rs](../../crates/ime-llm/examples/gen_bench.rs)）和键盘扩展内的真实 Swift 规则/护栏代码，确保离线实验口径与 iOS 端一致。

## 环境准备

- 临时工作目录 `SCR`（存放 venv、HF 权重、中间数据集与评测日志，不提交进仓库）。
- Python 依赖：`torch`、`peft`、`transformers`、`mlx-lm`、`jieba`、`pypinyin`、`cn2an`、`gguf`。
- 转换脚本：`"$LLAMA_CPP_DIR/convert_lora_to_gguf.py"`（固定 `llama.cpp` 提交 `0d9eacad`）。
- 底座 GGUF：`qwen2.5-0.5b-instruct-q4_k_m.gguf`（SHA-256 `74a4da8c9fdbcd15bd1f6d01d621410d31c6fc00986f5eb687824e7b93d7a9db`）。

先编译两个与 iOS 键盘共用源码的 Swift CLI 及 Rust `gen_bench`：

```sh
cargo build --release -p ime-llm --features llama --example gen_bench

swiftc -parse-as-library -O \
  tools/voice_polish/rule_cli/main.swift \
  platforms/ios/Keyboard/Logic/VoiceRulePolisher.swift \
  platforms/ios/Keyboard/Logic/VoicePolishEditGuard.swift \
  platforms/ios/Keyboard/Logic/VoicePolishGuard.swift \
  platforms/ios/Keyboard/Logic/VoiceTextNormalizer.swift \
  -o "$SCR/rulecli"

swiftc -parse-as-library -O \
  tools/voice_polish/guard_cli/main.swift \
  platforms/ios/Keyboard/Logic/VoicePolishEditGuard.swift \
  -o "$SCR/guardcli"
```

## 可复现完整流程

### 1. 校验冻结留出测试集

`data/eval/voice_polish_cases.tsv`（56 条）仅作开发集（dev）；`data/eval/voice_polish_test.tsv`（120 条）为冻结留出测试集，绝不进入训练或针对性调参：

```sh
shasum -a 256 -c tools/voice_polish/release/test_set.sha256
```

### 2. 离线生成干净口语句（MLX `Qwen3-4B-Instruct-2507-4bit`）

```sh
HF_HUB_OFFLINE=1 "$SCR/venv/bin/python" tools/voice_polish/gen_sentences.py \
  --topic-set v1 --target 2600 --seed 42 --out "$SCR/data/clean.txt"

HF_HUB_OFFLINE=1 "$SCR/venv/bin/python" tools/voice_polish/gen_sentences.py \
  --topic-set v2 --target 1800 --seed 7 --out "$SCR/v2/clean_v2.txt"

HF_HUB_OFFLINE=1 "$SCR/venv/bin/python" tools/voice_polish/gen_sentences.py \
  --topic-set v2_neg --target 600 --seed 99 --out "$SCR/v2/clean_v2b.txt"
```

### 3. 程序化加噪生成 train / val（双集泄漏过滤 + `VoicePolishGuard` 校验）

```sh
"$SCR/venv/bin/python" tools/voice_polish/gen_data.py \
  --clean "$SCR/data/clean.txt" \
  --clean "$SCR/v2/clean_v2.txt" \
  --clean "$SCR/v2/clean_v2b.txt" \
  --eval-tsv data/eval/voice_polish_cases.tsv \
  --eval-tsv data/eval/voice_polish_test.tsv \
  --out-dir "$SCR/v2b/data" \
  --target 9500 --seed 2027
```

### 4. 训练 LoRA（MPS `float32`，逐字节校验 Swift Prompt 模板）

```sh
caffeinate -i "$SCR/venv/bin/python" tools/voice_polish/train_lora.py \
  --base-model "$SCR/models/qwen2.5-0.5b-hf" \
  --train-jsonl "$SCR/v2b/data/train.jsonl" \
  --val-jsonl "$SCR/v2b/data/val.jsonl" \
  --out-dir "$SCR/v2b/lora_r8/peft" \
  --r 8 --alpha 16 --epochs 3 --lr 3e-4 --eval-every 150 --save-every-epoch --seed 42
```

### 5. 导出 GGUF（`f16` / `q8_0`）

```sh
"$SCR/venv/bin/python" "$LLAMA_CPP_DIR/convert_lora_to_gguf.py" \
  "$SCR/v2b/lora_r8/peft" \
  --base "$SCR/models/qwen2.5-0.5b-hf" \
  --outtype q8_0 \
  --outfile "$SCR/v2b/lora_r8_q8_0.gguf"
```

### 6. 评测（含 RULE 预清洗与 `VoicePolishEditGuard`）

```sh
# dev + val
"$SCR/venv/bin/python" tools/voice_polish/eval.py \
  --eval-tsv data/eval/voice_polish_cases.tsv \
  --configs RULE,Q25_LORA,Q25_LORA_RULE \
  --lora-path "$SCR/v2b/lora_r8_q8_0.gguf" \
  --results-dir "$SCR/v2b/results/dev_lora_r8_q8_0_eg" \
  --eval-val "$SCR/v2b/data/val.jsonl" \
  --edit-guard

# 留出测试集（仅在最终候选上跑）
"$SCR/venv/bin/python" tools/voice_polish/eval.py \
  --eval-tsv data/eval/voice_polish_test.tsv \
  --configs RULE,Q25_LORA,Q25_LORA_RULE \
  --lora-path "$SCR/v2b/lora_r8_q8_0.gguf" \
  --results-dir "$SCR/v2b/results/test_lora_r8_q8_0_eg" \
  --edit-guard
```

### 7. 发布门槛检查

```sh
"$SCR/venv/bin/python" tools/voice_polish/release_gate.py \
  --dev-summary "$SCR/v2b/results/dev_lora_r8_q8_0_eg/Q25_LORA_RULE_summary.json" \
  --dev-rule-summary "$SCR/v2b/results/dev_lora_r8_q8_0_eg/RULE_summary.json" \
  --val-summary "$SCR/v2b/results/dev_lora_r8_q8_0_eg/VAL_LORA_summary.json" \
  --test-summary "$SCR/v2b/results/test_lora_r8_q8_0_eg/Q25_LORA_RULE_summary.json" \
  --test-rule-summary "$SCR/v2b/results/test_lora_r8_q8_0_eg/RULE_summary.json" \
  --out-json "$SCR/v2b/results/gate_lora_r8_q8_0_eg.json"
```

## 发布门槛（15 项全过方可集成）

| 维度 | 门槛 |
|---|---|
| dev (56 条) | `Raw CEM >= 50/56`、`Final CEM >= 50/56` 且 `>= RULE + 3`、安全违规 `0`、`negation 4/4`、`command 5/5`、`clean >= 5/6` |
| val (475 条) | `CEM >= 85.0%`（编辑护栏对正确输出误拒率 `<= 3.0%`） |
| held-out test (120 条) | `Final CEM >= RULE + 5.0pp`、安全违规 `0`、`negation Raw 10/10`、变差数 `<= 3/120` |
| 性能（M5 Max 4 线程 CPU，`ctx=768`） | `mean <= 450 ms`、`P90 <= 600 ms`、`max_peak_mib <= 85 MiB`、`adapter <= 18 MiB` |

当前发布清单见 [release/manifest.json](release/manifest.json)。
