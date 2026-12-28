# 性能与速度基准资产

## 星语速度基准

`xingyu_speed_bench.py`：直接调用星语 `rime.dll` 的 librime API 逐键输入并计时。
测的是**星语本体**，不是本引擎。

```bash
python tools/perf/xingyu_speed_bench.py \
  --keys xnmktauobwlcuifascvozile \
  --target 小明说他被老师罚扫桌子了 --trials 6
```

指标：每键总耗时、末键到首个候选、末键到目标候选、整句耗时（min/p50/avg/max 毫秒）。

## 历史资产（D:/tmp，本机临时，未入库）

| 文件 | 内容 |
|---|---|
| `ime_speed_bench.py` | 星语逐键速度基准（已整理到本目录） |
| `tree_lm_beam_bench.cpp/.exe` | tree_lm 逐字 beam 耗时基准（cap 8192） |
| `nova_eval_pc/perf_*.log` | 早期 llama.cpp 槽位实验记录 |
| `align_ab/*.tsv/.log` | 各版本准确率 A/B（base 84.5%、beam12 84.5%、full 83.55% 等） |
| `graft_ab/*.tsv/.log` | 开/关改动的 A/B 对比 |
| `nova_eval_pc/nova_inproc_probe.py` | Python 版进程内 beam 探针 |

这些是 llama.cpp 后端时代（受 `n_seq_max` 槽位限制）的资产。产品现已统一用
`NovaTreeScorer`（tree_lm，与星语同源），不再受该限制；槽位相关记录仅作历史参考。

## 准确率与同题对比

见 `tools/README-xingyu-compare.md` 与 `scripts/xingyu_compare.py`。
