#!/usr/bin/env python3
"""从现有雾凇扩展词表（ext / tencent / others 的 4 字词）与百万级 Fcitx5 libime 二元语法表中，
确定性地挖掘缺失的现代高频双字实词（解决上游扩展词表仅收录 3+ 字词导致的 2 字词断层，如 `在售 / 场均 / 战疫 / 首店 / 快消 / 切碎 / 连帽 / 清远 / 本溪`）。

产出文件：data/raw/compound_subwords.supplement.dict.yaml
  - 按 `.supplement.dict.yaml` 规则在 `freeze_normalization()` 之后加载，不漂移任何既有词条 1 bit 代价；
  - 严格四重过滤：
    1) 不在既有 2 字基线词表中，排除数词、虚词/助词及文言黏着碎片字；
    2) `[2+2]` 成分结构校验：在 >= 5 个不同 4 字词中作为干净 2 字半边出现（另一半为高频 2 字基线词 `wt >= 500`），
       且整体不构成 `[3+1]` / `[1+3]` 跨界切片（如自动排除 `流动性|强`、`安定路|站`、`一致性|差`）；
    3) 百万级二元表 `libime_sc.bigram.tsv` 存在双字统计实证（`bg(c1, c2) >= 1.1`）；
    4) 同音保守定权：若同拼音已存在基线 2 字词，有效权重严格封顶在最高同音词的 25%（落后 >= 1.39 分），
       绝不在无上文时盲目抢占固有高频词（如保住 `在手`、`战役`），同时稳进前排供上下文与大模型优选。
"""

from __future__ import annotations

import argparse
import collections
import os
from typing import Dict, List, Set, Tuple

SUPPLEMENT_SOURCE_SCALE = 0.5
OWN_DICT_NAME = "compound_subwords.supplement.dict.yaml"

# 排除数词、虚词、助词及常见文言/成语黏着碎片字
BAN_CHARS: Set[str] = set(
    "一二两三四五六七八九十百千万亿零〇"
    "的了着过得地们之不没很太更最也早就才又还吗呢吧啊呀"
    "而于与及或但并如若甚越别视匹名面"
)


def parse_dict_file(path: str):
    if not os.path.exists(path):
        return
    with open(path, "r", encoding="utf-8") as f:
        for line in f:
            if not line or line[0] in "#.- \t\r\n":
                continue
            parts = line.rstrip("\r\n").split("\t")
            w = parts[0].strip()
            if not w or w.isascii():
                continue
            py = parts[1].strip() if len(parts) >= 2 else ""
            wt = int(parts[2]) if len(parts) >= 3 and parts[2].strip().isdigit() else 100
            yield w, py, wt


def mine(repo_root: str, min_partners: int = 5, min_bg: float = 1.1) -> List[Tuple[str, str, int, int, float]]:
    raw_dir = os.path.join(repo_root, "data", "raw")
    base2: Dict[str, int] = {}
    base3: Set[str] = set()
    py_best_wt: Dict[str, int] = collections.defaultdict(int)

    for name in ("rime_ice_base.dict.yaml", "libime_sc.paradigm.supplement.dict.yaml"):
        for w, py, wt in parse_dict_file(os.path.join(raw_dir, name)):
            if len(w) == 2:
                if wt > base2.get(w, 0):
                    base2[w] = wt
                if name == "rime_ice_base.dict.yaml" and py:
                    if wt > py_best_wt[py]:
                        py_best_wt[py] = wt
            elif len(w) == 3:
                base3.add(w)

    four_entries: List[Tuple[str, List[str]]] = []
    for name in (
        "rime_ice_ext.supplement.dict.yaml",
        "rime_ice_tencent.supplement.dict.yaml",
        "rime_ice_others.supplement.dict.yaml",
    ):
        for w, py, _ in parse_dict_file(os.path.join(raw_dir, name)):
            if len(w) == 3:
                base3.add(w)
            elif len(w) == 4 and py:
                syls = py.split()
                if len(syls) == 4:
                    four_entries.append((w, syls))

    bg11: Dict[str, float] = {}
    bg_path = os.path.join(raw_dir, "libime_sc.bigram.tsv")
    with open(bg_path, "r", encoding="utf-8") as f:
        for line in f:
            parts = line.rstrip("\r\n").split("\t")
            if len(parts) >= 3 and len(parts[0]) == 1 and len(parts[1]) == 1:
                bg11[parts[0] + parts[1]] = float(parts[2])

    partners: Dict[str, Set[Tuple[str, str]]] = collections.defaultdict(set)
    pinyins: Dict[str, collections.Counter] = collections.defaultdict(collections.Counter)
    for w, syls in four_entries:
        a, b = w[:2], w[2:]
        if base2.get(a, 0) >= 500 and b not in base2 and w[:3] not in base3 and not (set(b) & BAN_CHARS):
            partners[b].add(("L", a))
            pinyins[b][f"{syls[2]} {syls[3]}"] += 1
        if base2.get(b, 0) >= 500 and a not in base2 and w[1:] not in base3 and not (set(a) & BAN_CHARS):
            partners[a].add(("R", b))
            pinyins[a][f"{syls[0]} {syls[1]}"] += 1

    results: List[Tuple[str, str, int, int, float]] = []
    for w, ps in partners.items():
        bg = bg11.get(w, 0.0)
        cnt = len(ps)
        if cnt < min_partners or bg < min_bg:
            continue
        # 多数票确定读音，同票按字典序保证完全确定性
        py = sorted(pinyins[w].items(), key=lambda kv: (-kv[1], kv[0]))[0][0]
        raw_eff = min(22000, max(3500, int(1200 * cnt * (0.7 + 0.3 * bg))))
        best_homo = py_best_wt.get(py, 0)
        if best_homo > 0:
            # 严格封顶在最高同音基线词有效权重的 25%（不设高于 25% 的绝对下限，避免越过低频同音原词如 `乘幂`）
            eff_w = min(raw_eff, max(1, int(best_homo * 0.25)))
        else:
            eff_w = raw_eff
        yaml_weight = max(1, int(round(eff_w / SUPPLEMENT_SOURCE_SCALE)))
        results.append((w, py, yaml_weight, cnt, bg))

    results.sort(key=lambda r: (-r[2], r[0], r[1]))
    return results


def main() -> None:
    parser = argparse.ArgumentParser(description="Mine missing [2+2] 2-char subwords from supplement 4-char dicts.")
    parser.add_argument("--repo-root", default=".", help="Repository root directory")
    parser.add_argument("--min-partners", type=int, default=5)
    parser.add_argument("--min-bg", type=float, default=1.1)
    args = parser.parse_args()

    results = mine(args.repo_root, args.min_partners, args.min_bg)
    out_path = os.path.join(args.repo_root, "data", "raw", OWN_DICT_NAME)
    with open(out_path, "w", encoding="utf-8", newline="\n") as f:
        f.write("# [2+2] 复合词边界缺失双字词补充词表（由 tools/lexicon/mine_compound_subwords.py 确定性生成，勿手改）\n")
        f.write(f"# 参数：min_partners={args.min_partners} min_bg={args.min_bg} scale={SUPPLEMENT_SOURCE_SCALE} homophone_cap=0.25\n")
        f.write("---\n")
        f.write("name: compound_subwords\n")
        f.write('version: "2026.12.20"\n')
        f.write("sort: by_weight\n")
        f.write("...\n")
        for w, py, wt, _cnt, _bg in results:
            f.write(f"{w}\t{py}\t{wt}\n")
    print(f"Wrote {len(results)} mined 2-char subwords to {out_path}")


if __name__ == "__main__":
    main()
