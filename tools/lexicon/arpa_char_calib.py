#!/usr/bin/env python3
"""从 Fcitx5 libime 的标准 ARPA 语言模型（lm_sc.arpa，LGPL-2.1-or-later）校准单字词频极端异常值。

背景：
  rime_ice_8105.dict.yaml 的单字权重来自切词后的独立单字统计，导致极少成词的感叹/噪声字（如「嗯」185×、
  「突」30×、「哇」18×）被系统性高估，而高频成词的常用独立单字（如「你」7×、「都」14×、「呢」19×）
  被系统性低估；与来自同一 lm_sc.arpa 的统计 Bigram（PMI）相加时，未抵消的边际分布差会扭曲短语解码。

算法（零自由斜率/截距参数，非对称极端异常值阻尼，保留 98%+ 常规单字原貌）：
  1. 按 lexicon-builder 相同规则汇总基线词表总权重 Z 与每个汉字的最大单读音权重 w_base(c)
     （使用 max 而非 sum，避免多音字在 8105 中按各读音重复记权导致重复累计）；
  2. 以严格概率尺度 w_arpa(c) = Z * P_arpa(c)（即 ln(w_arpa) = ln(10) * log10 P_arpa + ln(Z)）为参照；
  3. 仅对常用单字（w_base >= min_weight）中出现极端偏差的异常字校准：
       - 显著低估（diff < -tau_up，默认 -1.85，约 >6.4×）：在同样经过切词的 ARPA 中仍极高频，
         说明该字确实是高频独立单字，向上拉回；
       - 极度高估（diff > +tau_down，默认 +2.90，约 >18×）：仅阻尼极端感叹/噪声尖峰（嗯/突/哇），
         不误伤「觉/思/司/理/公/关/洗/发/队」等因 ARPA 切词而独立频次偏低的常规语素；
     缩放量 `adj = clamp(-alpha * diff, -max_down, max_up)`，`factor = exp(adj)`；
  4. 输出按汉字 Unicode 码位确定性排序的 `char\\tfactor` 表，保证源码包离线重编逐字节一致。

用法：
    python3 -I tools/lexicon/arpa_char_calib.py <lm_sc.arpa> <输出.char_calib.tsv> \\
        [--repo-root .] [--tau-up 1.85] [--tau-down 2.90] [--alpha 0.70] [--min-weight 5000]
"""

from __future__ import annotations

import argparse
import collections
import math
import os
import sys

LN10 = math.log(10.0)


def iter_rime_entries(path: str):
    in_header = False
    with open(path, encoding="utf-8") as f:
        for line in f:
            s = line.strip()
            if not s or s.startswith("#"):
                continue
            if s == "---":
                in_header = True
                continue
            if s == "...":
                in_header = False
                continue
            if in_header:
                continue
            parts = s.split("\t")
            if len(parts) < 2:
                continue
            text = parts[0].strip()
            raw_code = parts[1].strip()
            if not text or not raw_code:
                continue
            w = 100.0
            if len(parts) >= 3 and parts[2].strip():
                try:
                    w = float(parts[2].strip().rstrip("%"))
                except ValueError:
                    w = 100.0
            syls = []
            for tok in raw_code.replace("'", " ").split():
                tok = tok.strip()
                if not tok:
                    continue
                if len(tok) > 1 and tok[-1] in "12345":
                    tok = tok[:-1]
                tok = tok.lower().replace("ü", "v").replace("u:", "v")
                if tok:
                    syls.append(tok)
            if not syls or len(syls) > 12:
                continue
            yield text, "'".join(syls), w


def load_baseline_stats(repo_root: str) -> tuple[float, dict[str, float]]:
    merged: dict[tuple[str, str], float] = {}
    sources: list[tuple[str, float]] = [
        (os.path.join(repo_root, "data", "seed", "rime_ice.base.dict.yaml"), 10.0),
    ]
    raw_dir = os.path.join(repo_root, "data", "raw")
    for name in sorted(os.listdir(raw_dir)):
        if name.startswith(".") or not name.endswith(".dict.yaml"):
            continue
        if name.endswith(".supplement.dict.yaml") or "eng" in name:
            continue
        sources.append((os.path.join(raw_dir, name), 1.0))

    for path, scale in sources:
        if not os.path.exists(path):
            continue
        for text, syl_key, w in iter_rime_entries(path):
            sw = w * scale
            key = (text, syl_key)
            if key in merged:
                merged[key] += sw
            else:
                merged[key] = max(1.0, sw)

    total_weight = sum(merged.values())
    # 多音字在 8105 中各读音可能共享同一原频（如「长 chang/zhang 3.1M」），取 max 避免虚高
    char_weights: dict[str, float] = collections.defaultdict(float)
    for (text, syl_key), w in merged.items():
        if len(text) == 1 and "'" not in syl_key:
            if w > char_weights[text]:
                char_weights[text] = w
    return total_weight, char_weights


def load_arpa_char_unigrams(arpa_path: str) -> dict[str, float]:
    out: dict[str, float] = {}
    sec = 0
    with open(arpa_path, encoding="utf-8", errors="replace") as f:
        for line in f:
            s = line.strip()
            if not s:
                continue
            if s == "\\1-grams:":
                sec = 1
                continue
            if s == "\\2-grams:" or s == "\\end\\":
                break
            if sec == 1:
                parts = s.split("\t")
                if len(parts) >= 2 and len(parts[1]) == 1:
                    try:
                        out[parts[1]] = float(parts[0])
                    except ValueError:
                        pass
    return out


def main() -> None:
    parser = argparse.ArgumentParser(description="从 lm_sc.arpa 生成单字词频极端异常值校准表")
    parser.add_argument("arpa", help="lm_sc.arpa 路径")
    parser.add_argument("output", help="输出 .char_calib.tsv 路径")
    parser.add_argument("--repo-root", default=".", help="仓库根目录")
    parser.add_argument("--tau-up", type=float, default=1.85, help="低估异常触发阈值（nat）")
    parser.add_argument("--tau-down", type=float, default=2.90, help="高估异常触发阈值（nat）")
    parser.add_argument("--alpha", type=float, default=0.80, help="极端异常阻尼系数")
    parser.add_argument("--max-up", type=float, default=1.80, help="单字最大上调对数幅度（nat）")
    parser.add_argument("--max-down", type=float, default=1.60, help="单字最大下调对数幅度（nat）")
    parser.add_argument("--max-up-base", type=float, default=5_000_000.0, help="上调保护上限（避免重复抬高「了」等超高频虚字）")
    parser.add_argument("--min-weight", type=float, default=5000.0, help="参与校准的最低基线单字权重")
    parser.add_argument("--source-note", default="lm_sc.arpa-20260629.tar.zst", help="上游来源标识")
    args = parser.parse_args()

    total_weight, char_weights = load_baseline_stats(args.repo_root)
    arpa1 = load_arpa_char_unigrams(args.arpa)
    ln_z = math.log(total_weight)

    rows: list[tuple[str, float]] = []
    for ch in sorted(char_weights.keys()):
        wbase = char_weights[ch]
        if wbase < args.min_weight:
            continue
        lp = arpa1.get(ch)
        if lp is None or not math.isfinite(lp):
            continue
        pred = LN10 * lp + ln_z
        diff = math.log(wbase) - pred
        if (diff < -args.tau_up and wbase < args.max_up_base) or diff > args.tau_down:
            adj = max(-args.max_down, min(args.max_up, -args.alpha * diff))
            factor = math.exp(adj)
            if abs(factor - 1.0) >= 0.005:
                rows.append((ch, round(factor, 4)))

    os.makedirs(os.path.dirname(os.path.abspath(args.output)), exist_ok=True)
    with open(args.output, "w", encoding="utf-8", newline="\n") as out:
        out.write("# 单字词频极端异常值 ARPA 校准表（由 tools/lexicon/arpa_char_calib.py 自动生成）\n")
        out.write(
            f"# 上游来源: Fcitx5 libime ({args.source_note}, LGPL-2.1-or-later, https://github.com/fcitx/libime)\n"
        )
        out.write(
            f"# 参数: Z={total_weight:.0f}, tau_up={args.tau_up}, tau_down={args.tau_down}, "
            f"alpha={args.alpha}, min_weight={args.min_weight:.0f}, count={len(rows)}\n"
        )
        out.write("# 格式: 汉字\\t权重缩放系数\n")
        for ch, factor in rows:
            out.write(f"{ch}\t{factor:.4f}\n")

    print(
        f"[arpa_char_calib] Z={total_weight:,.0f}, arpa_chars={len(arpa1):,}, calibrated={len(rows):,} -> {args.output}",
        file=sys.stderr,
    )


if __name__ == "__main__":
    main()
