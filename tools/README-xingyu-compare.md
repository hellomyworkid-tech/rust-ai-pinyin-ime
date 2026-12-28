# 星语同题对比工具

用星语输入法的官方评测集，对星语本体和本引擎做同题回放，用星语自己的打分器评分，
把「是否对齐星语」变成可量化的逐句 diff。

## 一键运行

```bash
# 首次：编译两个回放器
(cd tools/xingyu-replay && cargo build --release)
(cd tools/rust-replay && cargo build --release)

# 日常：前 20 句快速对比
python scripts/xingyu_compare.py 20

# 只比规则基线（最快）
python scripts/xingyu_compare.py 20 --no-nova

# 发版前：全量 5736 句
python scripts/xingyu_compare.py

# Nova 20 句体感测试：冷启动口径 vs 逐键体感口径（含末键延迟 p50/p95）
python scripts/nova_perf_20.py 80          # 80ms 击键间隔
# 星语侧同题同口径（便于直接对比）
python scripts/xingyu_perf_20.py 80
```

### 两种评测口径（`nova_perf_20.py` / `xingyu_perf_20.py`）

- **冷启动**：只在最后一键算一次、每句清树。测单帧最坏情况，全量评测用这个口径。
- **逐键体感**（本引擎 `NOVA_EVAL_PER_KEY=1`，星语 `--key-interval`）：每键都投递/处理，
  中间键按击键间隔等待但不采纳（generation 丢弃），只有末键采纳。本引擎 tree_lm 让在途 beam
  跑完写前缀缓存，末键命中缓存只算增量——这是用户真实打字的体感。核心指标是**末键延迟**
  （末键按下→候选就绪）。

**两侧口径差异**：星语 `process_key` 是同步的，返回时候选已就绪，末键延迟 = 末键
`process_key` 耗时；本引擎是异步调度，末键延迟 = 末键按下到候选就绪的墙钟时间。两者都对应
"打完末键到候选出来"的用户体感，但机制不同。星语逐键增量打分，击键间隔不影响结果，
只影响总耗时，所以两种口径准确率一致。

注意：逐键体感口径曾测出明显低于冷启动的准确率（55%/字91%），但那是**评测 harness 的竞态**，
不是产品问题：末键投递后，中间帧的 notify 会累积、pending 会在帧间隙短暂变 false，harness
误判"末键就绪"取到上一帧的过期缓存（如「其前五大」被写成「七千五大」）。修复后（末键前 drain
notify、用 `NovaScheduler::last_written_key()` 判定结果写入、等队列安静）逐键体感准确率回到
75%/96.17%，与冷启动一致。延迟用 notify 到达时间（产品真实体感），安静期只为保证结果完整。

**streaming 默认值（2026-12-21 优化）**：产品与回放器默认走逐键增量调度（`nova_streaming()`
默认 true，`NOVA_STREAMING=0` 可回退旧 debounce）。debounce 120ms 会折叠中间帧，快速打字时
前缀缓存建不起来、末键冷启动整句（长句 1.2-1.8s），是用户"打完要等 1-2 秒"的根源；逐键增量
让缓存逐帧建立，末键只算增量。冷启动基线不受影响（75%/96.17%）。诊断中发现降 `NOVA_BPE_BEAM_CAP`
或词库整句候选数都不能降延迟（耗时在逐音节 decode，不在候选宽度），已回退那些无效旋钮。

**句子结束清缓存（2026-12-21）**：`ime-session` 的 `reset_input_state()` 在上屏/取消/删空时
调 `nova.reset_for_new_sentence()` 清跨击键缓存——此前产品路径从未清过，缓存跨句残留。

**20 句实测（2026-12-21，tree_lm + beam20 + gpt2 + 上文，80ms 间隔）**：

| 口径 | 本引擎 整句/字 | 星语 整句/字 | 本引擎末键 p50 | 星语末键 p50 |
|---|---|---|---|---|
| 冷启动 | 75.0% / 96.17% | 65.0% / 92.77% | 450ms | 36ms |
| 逐键体感（harness 竞态修复后） | 75.0% / 96.17% | 65.0% / 92.77% | ~20-140ms | 38ms |

本引擎冷启动准确率高于星语，但逐键体感因缓存复用字形偏差降到 50%，低于星语的 65%；
末键延迟两侧都远低于冷启动单帧（本引擎靠 beam_reuse，星语靠同步逐键增量）。

## 真实打字时间线日志（PC 体感诊断）

给产品埋了按键→候选→Nova 修正→上屏的时间线日志，用于定位「打长句要等 1-2 秒才改对」这类体感问题（埋点在共享 `ime-session`，PC 全局服务/TSF 都生效）。

**开启**（任一方式，无需重启服务）：
- 创建文件 `%LOCALAPPDATA%\RustAiPinyinIME\enable_typing_log`（删掉即关闭）
- 或启动服务前设环境变量 `RUST_AI_IME_TYPING_LOG=1`

**查看**：日志写在 `%TEMP%\ime_typing_timeline.log`，每行格式：
- `KEY` 按键（key / gap 距上一键 / buf 当前编码）
- `CAND` 规则候选就绪（top 首选 / 末键→候选耗时）
- `NOVA` Nova 结果到达（top 首选 / 末键→修正耗时 / 首选是否改变）
- `COMMIT` 上屏（整句总时长 / 末键→上屏 / 末键→规则 / 末键→Nova 修正 / 编码）

**分析**：`python scripts/analyze_typing_log.py` 按句汇总，标出末键→Nova 修正超过 1 秒的句子。

实测示例（id7「其前五大股东全部为民营资本」冷启动）：`CAND` 阶段首选是「七千五大…」，`NOVA +1062ms 末键→修正=874ms [首选已改]` 才改成「其前五大…」——精确复现用户报告体感。

## 本机资源（路径可在脚本顶部环境变量覆盖）

| 资源 | 路径 |
|---|---|
| 星语评测集（5736 句） | `D:/WorkSpace/nova-eval/data/nova-eval.tsv` |
| 官方打分器 | `python -m nova_eval.score`（在 nova-eval 目录运行） |
| 星语本体 DLL | `C:/Program Files/Nova/nova-1.0.6.99/rime.dll` |
| 星语共享数据 | `C:/Program Files/Nova/nova-1.0.6.99/data`（含 lua、schema） |
| gpt2 模型 | `C:/Users/ABC/AppData/Local/RustAiPinyinIME/local_llm/models/nova-1-gpt2.gguf` |
| charmap | 同目录 `nova-gpt2-v1-charmap.tsv` |

若路径不同，设 `NOVA_EVAL_DIR` 指向 nova-eval 仓库，或给回放器传 `--dll/--shared/--user`。

## 两个回放器

- `tools/xingyu-replay`：动态加载 `rime.dll`，通过 librime C API 逐键送编码，取候选菜单首项。
  等价于星语官方 `replay/rime_replay.c`，但用 Rust FFI 实现，绕开本机没有 C 编译器/librime 开发包的限制。
- `tools/rust-replay`：本引擎逐键回放，走 `KeySession` 完整路径，最后一键挂 Nova scorer。

## 口径（两侧保持一致）

自然码双拼（`zrm`）、带上文（`context` → `nova_lm_history`）、Nova gpt2 模型、
beam 20（与星语公布口径一致）、不开 Qwen。本引擎回放器走产品实际后端 `tree_lm`
（`NovaTreeScorer`，与星语同源，不受 llama.cpp 的 `n_seq_max` 限制）。

**检查模型是否生效**：看 `data/eval/compare/rust.log`，应出现 `tree_lm scorer installed`，
且不应有 `NoKvSlot` / `前缀树 seq 耗尽` / `整句打分为空`。若出现这些报错，说明误用了
旧 llama.cpp 后端（需显式 `NOVA_EVAL_NOVA_BACKEND=llama` 才会启用），模型静默失效、
结果退化成规则基线，对比无效。

**为什么必须用 tree 后端**：产品 PC（`ime_global_service.rs`）与 iOS（`ime-ffi`）实际都用
`NovaTreeScorer`（tree_lm，cap 4096，与星语同源，commit aa44be6），不受 llama.cpp
`n_seq_max` 限制。回放器若用旧 `NovaLlmScorer`（llama.cpp），会因 32 槽不够出现
前缀树 seq 耗尽 / NoKvSlot / 词库整句候选恒空——那是评测口径错误，不是产品 bug，
拿到的准确率/速度数据都无效。2026-12-21 曾据此误判"产品系统性失败"，已纠正。

## 产物（已 gitignore）

`data/eval/compare/` 下：
- `xingyu_out.tsv` / `rust_out.tsv`：`id<TAB>上屏文字`
- `xingyu_score.json` / `rust_score.json`：整句全对率、字正确率、分领域
- `diff.tsv`：「仅星语对」的待改进清单（本引擎该补的用例）

## 回归沉淀

`diff.tsv` 里反复出现的用例，固化进 `data/eval/historical_regression_cases.tsv`，
并为典型问题写 Rust 单测（见 `AGENTS.md` 第 9 节）。
