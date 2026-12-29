#!/usr/bin/env python3
"""给中英混输基准 data/eval/mixed_bench.tsv 的回放结果打分。

用法：
  python3 scripts/score_mixed_bench.py <输出1.tsv> [输出2.tsv ...]

打分口径（与项目现有评测一致，忽略空格与英文大小写，标点不计）：
  - 整句命中：归一化后首选文本 == gold
  - 字/词单位准确率：中文按字、英文/数字按词（与 nova-eval 口径接近）
每个输出文件打印：整句命中率、字/词准确率、与 gold 的差异条数。
再给多个输出时，额外打印逐句对比（全拼 vs 双拼一致率）。
"""
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BENCH = ROOT / "data" / "eval" / "mixed_bench.tsv"


def norm(s):
    return re.sub(r"\s+", "", s).lower()


def units(s):
    """中文逐字，连续 ASCII 字母/数字算一个词。"""
    return re.findall(r"[\u4e00-\u9fff]|[\w]+", s.lower())


def load_gold():
    d = {}
    for line in BENCH.open(encoding="utf-8"):
        c = line.rstrip("\n").split("\t")
        if len(c) >= 7 and c[0] != "id":
            d[c[0]] = c[3]
    return d


def load_out(path):
    d = {}
    for line in Path(path).open(encoding="utf-8"):
        c = line.rstrip("\n").split("\t")
        if len(c) >= 2:
            d[c[0]] = c[1]
    return d


def unit_acc(gold, pred):
    g, p = units(gold), units(pred)
    if not g:
        return 1.0
    # 按位置逐单位匹配的近似准确率（编辑距离更准，这里用 LCS）
    n, m = len(g), len(p)
    dp = [[0] * (m + 1) for _ in range(n + 1)]
    for i in range(1, n + 1):
        for j in range(1, m + 1):
            dp[i][j] = dp[i - 1][j - 1] + 1 if g[i - 1] == p[j - 1] else max(dp[i - 1][j], dp[i][j - 1])
    return dp[n][m] / n


def main():
    gold = load_gold()
    outs = [(p, load_out(p)) for p in sys.argv[1:]]
    if not outs:
        print("用法: score_mixed_bench.py <输出.tsv> [输出2.tsv ...]")
        return
    for path, d in outs:
        exact = sum(1 for k in gold if norm(d.get(k, "")) == norm(gold[k]))
        acc = sum(unit_acc(gold[k], d.get(k, "")) for k in gold) / len(gold)
        print(f"{Path(path).name}: 整句 {exact}/{len(gold)} = {exact/len(gold)*100:.1f}%  "
              f"字/词准确率 {acc*100:.2f}%")
    if len(outs) >= 2:
        for i in range(len(outs)):
            for j in range(i + 1, len(outs)):
                a, b = outs[i][1], outs[j][1]
                same = sum(1 for k in gold if norm(a.get(k, "")) == norm(b.get(k, "")))
                print(f"首选一致: {outs[i][0]} vs {outs[j][0]} = {same}/{len(gold)} = {same/len(gold)*100:.1f}%")


if __name__ == "__main__":
    main()
