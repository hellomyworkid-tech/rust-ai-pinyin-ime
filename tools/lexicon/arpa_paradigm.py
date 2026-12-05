#!/usr/bin/env python3
"""从 Fcitx5 libime 的标准 ARPA 语言模型（lm_sc.arpa，LGPL-2.1-or-later）离线补齐
「指示词/统括限定词（这/那/哪/每）+ 量词」范式空缺与高置信量名搭配。

产出两个确定性文件（位于 data/raw/，由 lexicon-builder 自动加载）：
  1. data/raw/libime_sc.paradigm.supplement.dict.yaml
     按补充词表规则加载（冻结归一化，不漂移既有词条 cost，不覆盖已有文本）；
  2. data/raw/libime_sc.paradigm.bigram.tsv
     高置信「限定词量词 -> 中心名词」二元语法转移对，供整句解码与运行时联想补全共同使用。

用法：
    python3 -I tools/lexicon/arpa_paradigm.py <lm_sc.arpa> \
        [--repo-root .] [--source-note lm_sc.arpa-20260629.tar.zst]
"""

from __future__ import annotations

import argparse
import collections
import math
import os
import sys
from typing import Dict, List, Optional, Set, Tuple

LN10 = math.log(10.0)
SUPPLEMENT_SOURCE_SCALE = 0.5
OWN_DICT_NAME = "libime_sc.paradigm.supplement.dict.yaml"
OWN_BIGRAM_NAME = "libime_sc.paradigm.bigram.tsv"

NUMERALS: Set[str] = set("一二两三四五六七八九十百千万亿零半几")
DETS: Tuple[str, ...] = ("这", "那", "哪", "每")
NUMQ: Tuple[str, ...] = ("一", "两", "几", "每", "这", "那", "哪")
NUMQ_SET: Set[str] = set(NUMQ)
TRI_HEADS: Set[str] = set(DETS) | {"一"}


def normalize_pinyin_code(raw_code: str) -> str:
    """复刻 MultiSourceBuilder::normalize_pinyin_code，产出空格分隔的无调小写音节串。"""
    syllables: List[str] = []
    for tok in raw_code.replace("'", " ").split():
        tok = tok.strip()
        if not tok:
            continue
        if len(tok) > 1 and tok[-1] in "12345":
            tok = tok[:-1]
        clean = tok.lower().replace("ü", "v").replace("u:", "v")
        if clean:
            syllables.append(clean)
    return " ".join(syllables)


def iter_rime_entries(path: str):
    in_header = False
    with open(path, encoding="utf-8") as fh:
        for line in fh:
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
            code = normalize_pinyin_code(raw_code)
            if not code:
                continue
            syl_cnt = code.count(" ") + 1
            if syl_cnt > 12:
                continue
            w = 100.0
            if len(parts) >= 3 and parts[2].strip():
                try:
                    w = float(parts[2].strip().rstrip("%"))
                except ValueError:
                    w = 100.0
            yield text, code, w


def load_effective_lexicon(
    repo_root: str,
) -> Tuple[
    Dict[str, float],
    Dict[str, str],
    Dict[str, Dict[str, float]],
    Set[Tuple[str, str]],
    Dict[str, float],
]:
    """复刻 lexicon-builder 的基线×10/×1 冻结与补充词表×0.5 加载规则，计算各词有效权重。"""
    merged: Dict[Tuple[str, str], float] = {}
    char_py: Dict[str, Dict[str, float]] = collections.defaultdict(dict)

    seed_base = os.path.join(repo_root, "data", "seed", "rime_ice.base.dict.yaml")
    raw_dir = os.path.join(repo_root, "data", "raw")

    def record_char_py(text: str, code: str, eff_w: float) -> None:
        if len(text) == 1 and " " not in code:
            prev = char_py[text].get(code, 0.0)
            if eff_w > prev:
                char_py[text][code] = eff_w

    def load_base(path: str, scale: float) -> None:
        if not os.path.exists(path):
            return
        for text, code, w in iter_rime_entries(path):
            scaled = w * scale
            key = (text, code)
            if key in merged:
                merged[key] += scaled
            else:
                merged[key] = max(scaled, 1.0)
            record_char_py(text, code, merged[key])

    load_base(seed_base, 10.0)

    raw_base_files: List[str] = []
    raw_supp_files: List[str] = []
    raw_bigram_files: List[str] = []
    if os.path.isdir(raw_dir):
        for name in sorted(os.listdir(raw_dir)):
            if name.startswith("."):
                continue
            if name in (OWN_DICT_NAME, OWN_BIGRAM_NAME):
                continue
            full = os.path.join(raw_dir, name)
            if not os.path.isfile(full):
                continue
            if name.endswith(".supplement.dict.yaml"):
                if "eng" not in name:
                    raw_supp_files.append(full)
            elif name.endswith(".dict.yaml"):
                if "eng" not in name:
                    raw_base_files.append(full)
            elif name.endswith(".bigram.tsv"):
                raw_bigram_files.append(full)

    for path in raw_base_files:
        load_base(path, 1.0)

    frozen_texts: Set[str] = {text for text, _ in merged.keys()}

    for path in raw_supp_files:
        for text, code, w in iter_rime_entries(path):
            scaled = max(w * SUPPLEMENT_SOURCE_SCALE, 1.0)
            record_char_py(text, code, scaled)
            if text in frozen_texts:
                continue
            key = (text, code)
            if key not in merged:
                merged[key] = scaled

    w_eff: Dict[str, float] = {}
    best_code: Dict[str, str] = {}
    same_py_max: Dict[str, float] = {}
    for (text, code), weight in sorted(merged.items()):
        prev_w = w_eff.get(text)
        if prev_w is None or weight > prev_w:
            w_eff[text] = weight
            best_code[text] = code
        if len(text) == 2 and weight > 100.0:
            prev_py_w = same_py_max.get(code)
            if prev_py_w is None or weight > prev_py_w:
                same_py_max[code] = weight

    existing_bigrams: Set[Tuple[str, str]] = set()
    seed_bigram = os.path.join(repo_root, "data", "seed", "wanxiang.bigram.tsv")
    for bp in raw_bigram_files + ([seed_bigram] if os.path.isfile(seed_bigram) else []):
        with open(bp, encoding="utf-8") as fh:
            for line in fh:
                s = line.strip()
                if not s or s.startswith("#"):
                    continue
                parts = s.split("\t")
                if len(parts) >= 3:
                    existing_bigrams.add((parts[0].strip(), parts[1].strip()))

    return w_eff, best_code, char_py, existing_bigrams, same_py_max


def load_arpa(
    arpa_path: str,
) -> Tuple[Dict[str, float], Dict[Tuple[str, str], float], Dict[Tuple[str, str, str], float]]:
    uni: Dict[str, float] = {}
    big: Dict[Tuple[str, str], float] = {}
    tri: Dict[Tuple[str, str, str], float] = {}
    section = 0
    with open(arpa_path, encoding="utf-8", errors="replace") as fh:
        for line in fh:
            s = line.rstrip("\n")
            if not s:
                continue
            if s == "\\1-grams:":
                section = 1
                continue
            if s == "\\2-grams:":
                section = 2
                continue
            if s == "\\3-grams:":
                section = 3
                continue
            if s == "\\end\\":
                break
            parts = s.split("\t")
            if len(parts) < 2:
                continue
            if section == 1:
                try:
                    uni[parts[1]] = float(parts[0])
                except ValueError:
                    pass
            elif section == 2:
                toks = parts[1].split(" ")
                if len(toks) == 2:
                    try:
                        big[(toks[0], toks[1])] = float(parts[0])
                    except ValueError:
                        pass
            elif section == 3:
                toks = parts[1].split(" ")
                if len(toks) == 3 and toks[0] in TRI_HEADS and len(toks[1]) == 1:
                    try:
                        tri[(toks[0], toks[1], toks[2])] = float(parts[0])
                    except ValueError:
                        pass
    return uni, big, tri


def main() -> None:
    parser = argparse.ArgumentParser(
        description="从 Fcitx5 libime lm_sc.arpa 提取限定词量词范式空缺与量名搭配"
    )
    parser.add_argument("arpa", help="lm_sc.arpa 路径")
    parser.add_argument("--repo-root", default=".", help="仓库根目录")
    parser.add_argument(
        "--source-note",
        default="lm_sc.arpa-20260629.tar.zst",
        help="写入文件头的上游来源标识",
    )
    parser.add_argument("--min-clf-pmi", type=float, default=1.5)
    parser.add_argument("--min-clf-share", type=float, default=0.08)
    parser.add_argument("--min-gap-joint", type=float, default=-7.0)
    parser.add_argument("--comp-pmi", type=float, default=1.5)
    parser.add_argument("--comp-margin", type=float, default=0.5)
    parser.add_argument("--min-tri-prob", type=float, default=0.10)
    parser.add_argument("--min-cn-pmi", type=float, default=1.0)
    parser.add_argument("--min-yi-tri-prob", type=float, default=0.03)
    parser.add_argument("--min-bigram-bonus", type=float, default=2.0)
    parser.add_argument("--max-phrases-per-w", type=int, default=3)
    args = parser.parse_args()

    w_eff, best_code, char_py, existing_bigrams, same_py_max = load_effective_lexicon(
        args.repo_root
    )
    uni, big, tri = load_arpa(args.arpa)

    def joint(x: str, y: str) -> Optional[float]:
        u = uni.get(x)
        b = big.get((x, y))
        if u is None or b is None:
            return None
        return u + b

    def pmi(x: str, y: str) -> Optional[float]:
        b = big.get((x, y))
        u = uni.get(y)
        if b is None or u is None:
            return None
        return (b - u) * LN10

    def char_share(ch: str, py: str) -> float:
        d = char_py.get(ch)
        if not d:
            return 0.0
        tot = sum(d.values())
        return d.get(py, 0.0) / tot if tot > 0.0 else 0.0

    # 按尾字归集全部 2 字词与 3 字词索引
    heads: Dict[str, Dict[str, float]] = collections.defaultdict(dict)
    has_3char_cn: Set[Tuple[str, str]] = set()
    for text, weight in w_eff.items():
        if len(text) == 2:
            heads[text[1]][text[0]] = weight
        elif len(text) == 3 and text[0] in NUMQ_SET:
            has_3char_cn.add((text[1], text[2]))

    # 2.2 纯数据量词判定
    classifiers: List[str] = []
    for c, hmap in sorted(heads.items()):
        if len(c) != 1 or c in NUMERALS or "一" not in hmap:
            continue
        p_liang = pmi("两", c)
        p_ji = pmi("几", c)
        if p_liang is None or p_ji is None:
            continue
        if p_liang < args.min_clf_pmi or p_ji < args.min_clf_pmi:
            continue
        uc = uni.get(c)
        if uc is None:
            continue
        mass = sum(10.0 ** j for n in NUMQ if (j := joint(n, c)) is not None)
        r_c = mass / (10.0 ** uc)
        if r_c < args.min_clf_share:
            continue
        classifiers.append(c)
    clf_set: Set[str] = set(classifiers)

    # 2.3 A 段：读音投票
    det_py: Dict[str, Optional[str]] = {}
    for d in DETS:
        votes: Dict[str, float] = collections.defaultdict(float)
        for text, weight in w_eff.items():
            if len(text) == 2 and text[0] == d and text[1] in clf_set:
                code = best_code.get(text, "")
                syls = code.split(" ")
                if len(syls) == 2:
                    votes[syls[0]] += weight
        det_py[d] = (
            min(votes.items(), key=lambda kv: (-kv[1], kv[0]))[0] if votes else None
        )

    clf_py: Dict[str, Optional[str]] = {}
    for c in classifiers:
        votes = collections.defaultdict(float)
        for x, weight in heads[c].items():
            if x not in NUMQ_SET:
                continue
            code = best_code.get(x + c, "")
            syls = code.split(" ")
            if len(syls) == 2:
                votes[syls[1]] += weight
        clf_py[c] = (
            min(votes.items(), key=lambda kv: (-kv[1], kv[0]))[0] if votes else None
        )

    by_reading: Dict[str, List[str]] = collections.defaultdict(list)
    for ch, pmap in sorted(char_py.items()):
        for py in pmap:
            by_reading[py].append(ch)

    # 收集候选范式空缺
    gaps: Dict[str, Tuple[str, str, float]] = {}
    for c in classifiers:
        for d in DETS:
            t = d + c
            if t in w_eff:
                continue
            j = joint(d, c)
            if j is None or j < args.min_gap_joint:
                continue
            gaps[t] = (d, c, j)

    added_a: Dict[str, Tuple[str, float, float, int]] = {}  # text -> (code, j, eff_w, file_w)
    blocked_a: Dict[str, Tuple[float, str, float]] = {}

    for t, (d, c, j) in sorted(gaps.items()):
        pd = det_py.get(d)
        pc = clf_py.get(c)
        if not pd or not pc:
            continue
        # 同音竞争保护
        comp: Optional[Tuple[float, str]] = None
        for x in by_reading.get(pd, ()):
            sx = math.log10(max(char_share(x, pd), 1e-6))
            for y in by_reading.get(pc, ()):
                s = x + y
                if s == t or s in w_eff or s in gaps:
                    continue
                jj = joint(x, y)
                if jj is None:
                    continue
                pm = pmi(x, y)
                if pm is None or pm < args.comp_pmi:
                    continue
                adj = jj + sx + math.log10(max(char_share(y, pc), 1e-6))
                if adj >= j - args.comp_margin:
                    if comp is None or adj > comp[0]:
                        comp = (adj, s)
        if comp is not None:
            blocked_a[t] = (j, comp[1], comp[0])
            continue

        # 兄弟锚定权重（中位数 + 同读音兄弟上界）
        ests: List[float] = []
        same_py_cap: Optional[float] = None
        for s in NUMQ:
            ws = heads[c].get(s)
            if ws is None or ws <= 100.0:
                continue
            js = joint(s, c)
            if js is None:
                continue
            est = ws * (10.0 ** (j - js))
            ests.append(est)
            if s != d and det_py.get(s) == pd:
                same_py_cap = est if same_py_cap is None else min(same_py_cap, est)
        if not ests:
            continue
        ests.sort()
        w_est = ests[len(ests) // 2]
        if same_py_cap is not None:
            w_est = min(w_est, same_py_cap)
        existing_py_w = same_py_max.get(f"{pd} {pc}")
        if existing_py_w is not None:
            w_est = min(w_est, existing_py_w * 0.75)
        file_w = max(1, int(round(w_est / SUPPLEMENT_SOURCE_SCALE)))
        added_a[t] = (f"{pd} {pc}", j, w_est, file_w)

    # 2.4 B 段：限定词量词 + 中心名词搭配
    min_tri_lp = math.log10(args.min_tri_prob)
    min_yi_lp = math.log10(args.min_yi_tri_prob)
    by_w: Dict[str, List[Tuple[float, float, str]]] = collections.defaultdict(list)
    for (d, c, noun), lp in tri.items():
        if d not in DETS or c not in clf_set:
            continue
        w_text = d + c
        if w_text not in w_eff and w_text not in added_a:
            continue
        if not (1 <= len(noun) <= 2) or noun not in w_eff:
            continue
        if lp < min_tri_lp:
            continue
        pm_cn = pmi(c, noun)
        if pm_cn is None or pm_cn < args.min_cn_pmi:
            continue
        yi_lp = tri.get(("一", c, noun))
        if yi_lp is None or yi_lp < min_yi_lp:
            continue
        if len(noun) == 1 and (c, noun) not in has_3char_cn:
            continue
        noun_code = best_code.get(noun, "")
        if not noun_code or len(noun_code.split(" ")) != len(noun):
            continue
        by_w[w_text].append((10.0 ** lp, lp, noun))

    added_b_dict: Dict[str, Tuple[str, int]] = {}
    added_b_bigrams: Dict[Tuple[str, str], float] = {}
    for w_text, items in sorted(by_w.items()):
        items.sort(key=lambda x: (-x[0], x[2]))
        if w_text in w_eff:
            w_weight = w_eff[w_text]
            w_code = best_code[w_text]
        else:
            w_code, _, w_weight, _ = added_a[w_text]
        for prob, lp, noun in items[: args.max_phrases_per_w]:
            phrase = w_text + noun
            if phrase not in w_eff and phrase not in added_b_dict:
                noun_code = best_code[noun]
                file_w = max(1, int(round(w_weight * prob / SUPPLEMENT_SOURCE_SCALE)))
                added_b_dict[phrase] = (f"{w_code} {noun_code}", file_w)
            if (w_text, noun) not in existing_bigrams and noun in uni:
                bonus = min(5.0, 0.7 * (lp - uni[noun]) * LN10)
                if bonus >= args.min_bigram_bonus:
                    added_b_bigrams[(w_text, noun)] = round(bonus, 3)

    # 写出两个确定性文件
    dict_rows: List[Tuple[str, str, int]] = []
    for text, (code, _, _, file_w) in added_a.items():
        dict_rows.append((text, code, file_w))
    for text, (code, file_w) in added_b_dict.items():
        dict_rows.append((text, code, file_w))
    dict_rows.sort(key=lambda r: (r[0], r[1]))

    bigram_rows: List[Tuple[str, str, float]] = [
        (w, n, b) for (w, n), b in sorted(added_b_bigrams.items())
    ]

    raw_dir = os.path.join(args.repo_root, "data", "raw")
    os.makedirs(raw_dir, exist_ok=True)
    dict_out = os.path.join(raw_dir, OWN_DICT_NAME)
    bigram_out = os.path.join(raw_dir, OWN_BIGRAM_NAME)

    param_line = (
        f"# 参数：min_clf_pmi={args.min_clf_pmi} min_clf_share={args.min_clf_share} "
        f"min_gap_joint={args.min_gap_joint} comp_pmi={args.comp_pmi} "
        f"comp_margin={args.comp_margin} min_tri_prob={args.min_tri_prob} "
        f"min_cn_pmi={args.min_cn_pmi} min_yi_tri_prob={args.min_yi_tri_prob} "
        f"min_bigram_bonus={args.min_bigram_bonus} max_phrases_per_w={args.max_phrases_per_w} "
        f"scale={SUPPLEMENT_SOURCE_SCALE}\n"
    )
    common_header = (
        f"# 上游来源：Fcitx5 libime ({args.source_note}) https://github.com/fcitx/libime\n"
        "# Copyright (C) 2022-2026 CSSlayer <wengxt@gmail.com>, LGPL-2.1-or-later\n"
        + param_line
    )

    with open(dict_out, "w", encoding="utf-8", newline="\n") as fh:
        fh.write("# 限定词量词范式空缺与高置信量名搭配补充词表（由 tools/lexicon/arpa_paradigm.py 生成，勿手改）\n")
        fh.write(common_header)
        fh.write("---\n")
        fh.write("name: libime_sc.paradigm\n")
        fh.write(f'version: "{args.source_note}"\n')
        fh.write("sort: by_weight\n")
        fh.write("...\n")
        for text, code, file_w in dict_rows:
            fh.write(f"{text}\t{code}\t{file_w}\n")

    with open(bigram_out, "w", encoding="utf-8", newline="\n") as fh:
        fh.write("# 限定词量词-中心名词统计二元语法表（由 tools/lexicon/arpa_paradigm.py 生成，勿手改）\n")
        fh.write(common_header)
        for w, n, b in bigram_rows:
            fh.write(f"{w}\t{n}\t{b:.3f}\n")

    # 2.5 摘要与自检输出到 stderr
    print(
        f"[arpa_paradigm] classifiers={len(classifiers)}, det_py={det_py}",
        file=sys.stderr,
    )
    print(
        f"[arpa_paradigm] Stage A: added={len(added_a)}, blocked={len(blocked_a)}; "
        f"Stage B: phrases={len(added_b_dict)}, bigrams={len(bigram_rows)}",
        file=sys.stderr,
    )
    probe_words = [
        "这单",
        "那单",
        "这桌",
        "这册",
        "这卷",
        "这餐",
        "这袋",
        "这单生意",
        "每票",
        "那包",
        "哪杯",
        "那票",
        "那大",
        "那单生意",
        "这桌菜",
        "这笔钱",
        "这顿饭",
        "这本书",
        "这辆车",
    ]
    for pw in probe_words:
        if pw in w_eff:
            status = "DICT"
        elif pw in added_a:
            status = f"ADDED ({added_a[pw][0]}, file_w={added_a[pw][3]})"
        elif pw in added_b_dict:
            status = f"PHRASE ({added_b_dict[pw][0]}, file_w={added_b_dict[pw][1]})"
        elif pw in blocked_a:
            status = f"BLOCKED (vs {blocked_a[pw][1]})"
        else:
            status = "-"
        print(f"  {pw}: {status}", file=sys.stderr)
    has_zhedan_bg = ("这单", "生意") in added_b_bigrams
    print(
        f"  bigram(这单, 生意): {added_b_bigrams.get(('这单', '生意')) if has_zhedan_bg else 'MISSING'}",
        file=sys.stderr,
    )
    print(f"写出 {len(dict_rows)} 条词条 -> {dict_out}")
    print(f"写出 {len(bigram_rows)} 条 Bigram -> {bigram_out}")


if __name__ == "__main__":
    main()
