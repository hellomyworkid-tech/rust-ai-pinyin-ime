#!/usr/bin/env python3
"""Rime-compatible auto-encoder and ARPA-calibrated weight assigner for rime-ice
supplementary dictionaries (ext, tencent, others).

Implements librime's ScriptEncoder algorithm (kMinimalWeightProportionForWordMaking = 0.05,
longest-first DFS up to 8 chars, capped at 32 encodings, scored by log-probability ratio,
emitting best + alternates within ln(0.2), at most 3 encodings per entry) using Python
stdlib only, deterministically preserving upstream line order.
"""

from __future__ import annotations

import argparse
import math
import statistics
import sys
from collections import defaultdict
from pathlib import Path
from typing import Dict, List, Optional, Tuple

DEFAULT_COMMIT = "d7f7ea50e0e8037a00924f482ae114534180583f"
MIN_PROPORTION = 0.05
MAX_SEG_LEN = 8
MAX_COMPLETE_ENCODINGS = 32
ALT_LOG_THRESHOLD = math.log(0.2)
MAX_EMITTED_ENCODINGS = 3


def normalize_code(raw_code: str) -> str:
    """Normalize a Rime pinyin code string to space-separated lowercase syllables."""
    out: List[str] = []
    for tok in raw_code.replace("'", " ").split():
        tok = tok.strip()
        if not tok:
            continue
        if len(tok) > 1 and tok[-1] in "12345":
            tok = tok[:-1]
        tok = tok.lower().replace("ü", "v").replace("u:", "v")
        if tok:
            out.append(tok)
    return " ".join(out)


def parse_weight(raw: str, default: float = 100.0) -> float:
    raw = raw.strip().rstrip("%")
    if not raw:
        return default
    try:
        return float(raw)
    except ValueError:
        return default


def iter_rime_rows(path: Path):
    """Yield raw tab-split fields for non-comment body lines of a Rime .dict.yaml."""
    in_header = False
    with path.open("r", encoding="utf-8") as fh:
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
            yield s.split("\t")


def filter_readings(
    raw_map: Dict[str, Dict[str, float]],
) -> Dict[str, Tuple[float, List[Tuple[str, float]]]]:
    """Keep readings >= 5% of total weight per key, sorted deterministically."""
    result: Dict[str, Tuple[float, List[Tuple[str, float]]]] = {}
    for key, readings in raw_map.items():
        total = sum(readings.values())
        if total <= 0.0:
            continue
        cutoff = total * MIN_PROPORTION
        kept = [(code, w) for code, w in readings.items() if w >= cutoff]
        if not kept:
            # Always keep at least the single strongest reading if total > 0
            best_item = max(readings.items(), key=lambda kv: (kv[1], kv[0]))
            kept = [best_item]
        # Deterministic: weight descending, then pinyin ascending
        kept.sort(key=lambda kv: (-kv[1], kv[0]))
        kept_total = sum(w for _, w in kept)
        result[key] = (kept_total, kept)
    return result


def load_char_table(path: Path) -> Dict[str, Tuple[float, List[Tuple[str, float]]]]:
    raw: Dict[str, Dict[str, float]] = defaultdict(lambda: defaultdict(float))
    for parts in iter_rime_rows(path):
        if len(parts) < 2:
            continue
        ch = parts[0].strip()
        if len(ch) != 1:
            continue
        code = normalize_code(parts[1])
        if not code:
            continue
        w = parse_weight(parts[2], 1.0) if len(parts) >= 3 else 1.0
        if w <= 0.0:
            w = 1.0
        raw[ch][code] += w
    return filter_readings(raw)


def load_phrase_table(
    paths: List[Path],
) -> Tuple[Dict[str, Tuple[float, List[Tuple[str, float]]]], Dict[str, float]]:
    """Load multi-char phrase readings and base word weights (from paths[0])."""
    raw: Dict[str, Dict[str, float]] = defaultdict(lambda: defaultdict(float))
    base_weights: Dict[str, float] = {}
    for idx, path in enumerate(paths):
        if not path.exists():
            continue
        for parts in iter_rime_rows(path):
            if len(parts) < 2:
                continue
            word = parts[0].strip()
            code = normalize_code(parts[1])
            if not word or not code:
                continue
            w = parse_weight(parts[2], 100.0) if len(parts) >= 3 else 100.0
            if w <= 0.0:
                w = 1.0
            if len(word) >= 2:
                raw[word][code] += w
            if idx == 0:
                # Track max/sum weight in base.dict.yaml per word
                base_weights[word] = base_weights.get(word, 0.0) + w
    return filter_readings(raw), base_weights


def load_arpa_unigrams(arpa_path: Path) -> Dict[str, float]:
    unigrams: Dict[str, float] = {}
    in_1grams = False
    with arpa_path.open("r", encoding="utf-8", errors="ignore") as fh:
        for line in fh:
            if not in_1grams:
                if line.startswith("\\1-grams:"):
                    in_1grams = True
                continue
            if line.startswith("\\2-grams:") or line.startswith("\\end\\"):
                break
            s = line.strip()
            if not s:
                continue
            parts = s.split("\t")
            if len(parts) < 2:
                continue
            try:
                logp = float(parts[0])
            except ValueError:
                continue
            word = parts[1].strip()
            if word and not word.startswith("<"):
                unigrams[word] = logp
    return unigrams


def fit_arpa_weights(
    base_weights: Dict[str, float],
    unigrams: Dict[str, float],
) -> Tuple[float, float, int, Dict[int, int]]:
    """Fit ln(w) = a * logp + b over 2..4 char base words with w > 1."""
    xs: List[float] = []
    ys: List[float] = []
    by_len: Dict[int, List[float]] = {2: [], 3: [], 4: []}

    for word, w in base_weights.items():
        clen = len(word)
        if clen >= 2:
            bucket = 4 if clen >= 4 else clen
            by_len[bucket].append(w)
        if 2 <= clen <= 4 and w > 1.0:
            logp = unigrams.get(word)
            if logp is not None and math.isfinite(logp):
                xs.append(logp)
                ys.append(math.log(w))

    n = len(xs)
    if n < 2:
        raise RuntimeError(f"Too few ARPA/base overlap samples for weight fit: {n}")
    mean_x = sum(xs) / n
    mean_y = sum(ys) / n
    sxx = sum((x - mean_x) ** 2 for x in xs)
    sxy = sum((x - mean_x) * (y - mean_y) for x, y in zip(xs, ys))
    a = sxy / sxx if sxx > 0.0 else 0.0
    b = mean_y - a * mean_x

    medians: Dict[int, int] = {}
    for k, vals in by_len.items():
        medians[k] = max(100, int(round(statistics.median(vals)))) if vals else 100
    return a, b, n, medians


def calibrated_weight(
    word: str,
    upstream_weight: float,
    unigrams: Dict[str, float],
    a: float,
    b: float,
    medians: Dict[int, int],
) -> int:
    logp = unigrams.get(word)
    if logp is not None and math.isfinite(logp):
        est = int(round(math.exp(a * logp + b)))
        cap = medians.get(min(max(len(word), 2), 4), 100)
        return max(100, min(est, cap))
    return max(1, int(round(upstream_weight)))


def encode_word(
    word: str,
    char_table: Dict[str, Tuple[float, List[Tuple[str, float]]]],
    phrase_table: Dict[str, Tuple[float, List[Tuple[str, float]]]],
) -> List[Tuple[str, float]]:
    """Return up to 3 (pinyin_code, relative_weight_factor) pairs via Rime ScriptEncoder DFS."""
    n = len(word)
    # Fast fail if any char is completely missing from char_table AND not in phrase_table
    # (actually per spec: skip words containing a char with no reading in char_table)
    for ch in word:
        if ch not in char_table:
            return []

    complete: List[Tuple[str, float, int, int]] = []  # (code, score, seg_count, dfs_idx)
    seg_codes: List[str] = []
    dead = set()

    def dfs(pos: int, score: float, segs: int) -> bool:
        if len(complete) >= MAX_COMPLETE_ENCODINGS:
            return True
        if pos == n:
            complete.append((" ".join(seg_codes), score, segs, len(complete)))
            return True
        if pos in dead:
            return False

        found_any = False
        max_k = min(MAX_SEG_LEN, n - pos)
        for k in range(max_k, 0, -1):
            sub = word[pos : pos + k]
            entry = phrase_table.get(sub) if k >= 2 else char_table.get(sub)
            if entry is None:
                continue
            seg_total, readings = entry
            log_total = math.log(seg_total)
            for code, rw in readings:
                seg_codes.append(code)
                if dfs(pos + k, score + math.log(rw) - log_total, segs + 1):
                    found_any = True
                seg_codes.pop()
                if len(complete) >= MAX_COMPLETE_ENCODINGS:
                    return True
        if not found_any:
            dead.add(pos)
        return found_any

    dfs(0, 0.0, 0)
    if not complete:
        return []

    # Deduplicate by pinyin string, keeping best (-score, seg_count, dfs_idx)
    best_by_code: Dict[str, Tuple[float, int, int]] = {}
    for code, sc, segs, idx in complete:
        prev = best_by_code.get(code)
        cand = (-sc, segs, idx)
        if prev is None or cand < (-prev[0], prev[1], prev[2]):
            best_by_code[code] = (sc, segs, idx)

    ranked = sorted(
        best_by_code.items(),
        key=lambda kv: (-kv[1][0], kv[1][1], kv[1][2]),
    )
    best_score = ranked[0][1][0]
    out: List[Tuple[str, float]] = []
    for code, (sc, _, _) in ranked:
        if len(out) >= MAX_EMITTED_ENCODINGS:
            break
        if len(out) == 0 or sc >= best_score + ALT_LOG_THRESHOLD:
            out.append((code, math.exp(sc - best_score)))
    return out


def make_header(
    name: str,
    source_file: str,
    commit: str,
    cmd_str: str,
    extra_note: str,
) -> str:
    return (
        f"# Rime supplementary dictionary (generated by tools/lexicon/rime_encode.py)\n"
        f"# Upstream: https://github.com/iDvel/rime-ice ({source_file} @ {commit})\n"
        f"# License: GPL-3.0-only (upstream rime-ice)\n"
        f"# Note: {extra_note}\n"
        f"# Command: {cmd_str}\n"
        f"---\n"
        f"name: {name}\n"
        f'version: "{commit[:12]}"\n'
        f"sort: original\n"
        f"columns:\n"
        f"  - text\n"
        f"  - code\n"
        f"  - weight\n"
        f"...\n"
    )


def main() -> int:
    parser = argparse.ArgumentParser(description="Encode rime-ice ext/tencent/others supplements.")
    parser.add_argument("--repo-root", type=Path, default=Path("."))
    parser.add_argument("--arpa", type=Path, required=True)
    parser.add_argument("--commit", default=DEFAULT_COMMIT)
    args = parser.parse_args()

    root = args.repo_root.resolve()
    raw_dir = root / "data/raw"
    seed_dir = root / "data/seed"
    up_dir = root / "data/upstream"

    char_path = raw_dir / "rime_ice_8105.dict.yaml"
    base_path = raw_dir / "rime_ice_base.dict.yaml"
    seed_base_path = seed_dir / "rime_ice.base.dict.yaml"
    ext_path = up_dir / "ext.dict.yaml"
    tencent_path = up_dir / "tencent.dict.yaml"
    others_path = up_dir / "others.dict.yaml"

    print(f"[rime_encode] loading char table: {char_path}")
    char_table = load_char_table(char_path)
    print(f"[rime_encode] char table: {len(char_table)} chars")

    print("[rime_encode] loading phrase table (base + seed + ext)...")
    phrase_table, base_weights = load_phrase_table([base_path, seed_base_path, ext_path])
    print(f"[rime_encode] phrase table: {len(phrase_table)} phrases, base words: {len(base_weights)}")

    print(f"[rime_encode] loading ARPA 1-grams: {args.arpa}")
    unigrams = load_arpa_unigrams(args.arpa)
    a, b, fit_n, medians = fit_arpa_weights(base_weights, unigrams)
    print(
        f"[rime_encode] ARPA weight fit: ln(w) = {a:.6f} * logp + {b:.6f} "
        f"(n={fit_n}, base medians: 2={medians[2]}, 3={medians[3]}, 4+={medians[4]})"
    )

    cmd_str = (
        f"python3 tools/lexicon/rime_encode.py --repo-root . "
        f"--arpa {args.arpa.name} --commit {args.commit}"
    )

    # 1. ext (keeps given pinyin, ARPA-calibrated weight)
    ext_out = raw_dir / "rime_ice_ext.supplement.dict.yaml"
    ext_count = 0
    ext_arpa_hits = 0
    with ext_out.open("w", encoding="utf-8", newline="\n") as out:
        out.write(
            make_header(
                "rime_ice_ext.supplement",
                "cn_dicts/ext.dict.yaml",
                args.commit,
                cmd_str,
                "Retains upstream pinyin; weights calibrated from Fcitx5 libime ARPA 1-grams clamped to [100, base length median].",
            )
        )
        for parts in iter_rime_rows(ext_path):
            if len(parts) < 2:
                continue
            word = parts[0].strip()
            code = normalize_code(parts[1])
            if not word or not code:
                continue
            up_w = parse_weight(parts[2], 100.0) if len(parts) >= 3 else 100.0
            if word in unigrams:
                ext_arpa_hits += 1
            w = calibrated_weight(word, up_w, unigrams, a, b, medians)
            out.write(f"{word}\t{code}\t{w}\n")
            ext_count += 1
    print(f"[rime_encode] wrote {ext_out}: {ext_count} entries ({ext_arpa_hits} ARPA-calibrated)")

    # 2. tencent (code-less, encoded via Rime ScriptEncoder DFS + ARPA-calibrated weight)
    ten_out = raw_dir / "rime_ice_tencent.supplement.dict.yaml"
    ten_words = 0
    ten_rows = 0
    ten_skipped = 0
    ten_arpa_hits = 0
    with ten_out.open("w", encoding="utf-8", newline="\n") as out:
        out.write(
            make_header(
                "rime_ice_tencent.supplement",
                "cn_dicts/tencent.dict.yaml",
                args.commit,
                cmd_str,
                "Auto-encoded with Rime ScriptEncoder rules (5% reading cutoff, max 3 encodings within ln(0.2)); weights calibrated from ARPA 1-grams.",
            )
        )
        for parts in iter_rime_rows(tencent_path):
            word = parts[0].strip()
            if not word:
                continue
            if len(parts) >= 3:
                code = normalize_code(parts[1])
                up_w = parse_weight(parts[2], 100.0)
                if not code:
                    ten_skipped += 1
                    continue
                if word in unigrams:
                    ten_arpa_hits += 1
                w = calibrated_weight(word, up_w, unigrams, a, b, medians)
                out.write(f"{word}\t{code}\t{w}\n")
                ten_words += 1
                ten_rows += 1
                continue

            up_w = parse_weight(parts[1], 100.0) if len(parts) >= 2 else 100.0
            encs = encode_word(word, char_table, phrase_table)
            if not encs:
                ten_skipped += 1
                continue
            if word in unigrams:
                ten_arpa_hits += 1
            base_w = calibrated_weight(word, up_w, unigrams, a, b, medians)
            ten_words += 1
            for code, factor in encs:
                ew = max(1, int(round(base_w * factor)))
                out.write(f"{word}\t{code}\t{ew}\n")
                ten_rows += 1
    print(
        f"[rime_encode] wrote {ten_out}: {ten_rows} rows from {ten_words} words "
        f"(skipped {ten_skipped} unencodable, {ten_arpa_hits} ARPA-calibrated)"
    )

    # 3. others (only lines with an explicit pinyin column, weight 100; drop code-less lines)
    if others_path.exists():
        oth_out = raw_dir / "rime_ice_others.supplement.dict.yaml"
        oth_rows = 0
        oth_skipped = 0
        with oth_out.open("w", encoding="utf-8", newline="\n") as out:
            out.write(
                make_header(
                    "rime_ice_others.supplement",
                    "cn_dicts/others.dict.yaml",
                    args.commit,
                    cmd_str,
                    "Explicitly coded entries only (weight 100); code-less radical-splitting entries omitted.",
                )
            )
            for parts in iter_rime_rows(others_path):
                if len(parts) < 2:
                    oth_skipped += 1
                    continue
                word = parts[0].strip()
                raw_col1 = parts[1].strip()
                # Ensure column 2 is actually pinyin, not a bare numeric weight
                if not word or not raw_col1 or raw_col1.replace(".", "", 1).isdigit():
                    oth_skipped += 1
                    continue
                code = normalize_code(raw_col1)
                if not code:
                    oth_skipped += 1
                    continue
                out.write(f"{word}\t{code}\t100\n")
                oth_rows += 1
        print(f"[rime_encode] wrote {oth_out}: {oth_rows} coded entries (dropped {oth_skipped} code-less)")

    return 0


if __name__ == "__main__":
    sys.exit(main())
