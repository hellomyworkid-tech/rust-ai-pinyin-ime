#!/usr/bin/env python3
"""Evaluate all voice-polish configurations via the repo's own Rust gen_bench (ime-llm shim)."""
import argparse
import json
import os
import re
import subprocess
import sys
import time
from collections import defaultdict
from pathlib import Path

import cn2an

sys.path.insert(0, str(Path(__file__).resolve().parent))
from common import (
    build_base_fewshot_prompt,
    build_lora_prompt,
    content_scalars,
    content_string,
    edit_distance,
    guard_accept,
    lcs_len,
    strip_think_blocks,
)

REPO_ROOT = Path(__file__).resolve().parent.parent.parent
SCR = Path(os.environ.get("VOICE_POLISH_SCRATCH", str(REPO_ROOT / "tmp/voicepolish")))
GEN_BENCH = REPO_ROOT / "target/release/examples/gen_bench"
RULE_CLI = SCR / "rulecli"
GUARD_CLI = SCR / "guardcli"

Q25_GGUF = Path(
    os.environ.get(
        "VOICE_POLISH_Q25_GGUF",
        str(Path.home() / "Library/Application Support/AIPinyin/Models/qwen2.5-0.5b-instruct-q4_k_m.gguf"),
    )
)
Q25_LORA = SCR / "lora/qwen2.5-0.5b-voice-polish-lora.gguf"
Q3_DP_Q6K = SCR / "models/qwen3-1.7b-dp/qwen3-1.7b-lora-v2_1-dpo-q6_k.gguf"
Q3_DP_Q4KM = SCR / "models/qwen3-1.7b-dp/qwen3-1.7b-lora-v2_1-dpo-q4_k_m.gguf"
Q3_DP_SYSPROMPT = SCR / "models/qwen3-1.7b-dp/system_prompt.txt"
Q35_GGUF = SCR / "models/qwen3.5-0.8b/Qwen_Qwen3.5-0.8B-Q4_K_M.gguf"

ALL_CONFIGS = ["RULE", "Q25_FEW", "Q25_RULE_FEW", "Q25_LORA", "Q25_LORA_RULE", "Q3_DP_Q6K", "Q3_DP_Q4KM", "Q35_FEW"]


def load_eval_cases(tsv_path: Path) -> list[dict]:
    cases = []
    with tsv_path.open("r", encoding="utf-8") as f:
        for idx, line in enumerate(f):
            line = line.rstrip("\n")
            if not line or (idx == 0 and line.startswith("id\t")):
                continue
            cid, cat, inp, refs_s = line.split("\t")
            refs = [r.strip() for r in refs_s.split("|") if r.strip()]
            cases.append({"id": cid, "category": cat, "input": inp, "refs": refs})
    return cases


def load_rule_outputs(tsv_path: Path, results_dir: Path, reuse_existing: bool = False) -> dict[str, str]:
    out_jsonl = results_dir / "_rule_raw.jsonl"
    out_jsonl.parent.mkdir(parents=True, exist_ok=True)
    if not (reuse_existing and out_jsonl.exists()):
        subprocess.run([str(RULE_CLI), str(tsv_path), str(out_jsonl)], check=True)
    mapping = {}
    with out_jsonl.open("r", encoding="utf-8") as f:
        for line in f:
            row = json.loads(line)
            mapping[row["id"]] = row["rule"]
    return mapping


def run_edit_guard(rows: list[dict], results_dir: Path, tag: str) -> dict[str, bool]:
    results_dir.mkdir(parents=True, exist_ok=True)
    in_path = results_dir / f"_eg_in_{tag}.jsonl"
    out_path = results_dir / f"_eg_out_{tag}.jsonl"
    with in_path.open("w", encoding="utf-8") as f:
        for row in rows:
            f.write(json.dumps(row, ensure_ascii=False) + "\n")
    subprocess.run([str(GUARD_CLI), str(in_path), str(out_path)], check=True)
    mapping: dict[str, bool] = {}
    with out_path.open("r", encoding="utf-8") as f:
        for line in f:
            if line.strip():
                r = json.loads(line)
                mapping[r["id"]] = bool(r["accept"])
    return mapping


def load_cached_raw(cfg_name: str, results_dir: Path) -> tuple[list[dict], dict]:
    raw_path = results_dir / f"_raw_{cfg_name}.jsonl"
    rows = []
    with raw_path.open("r", encoding="utf-8") as f:
        for line in f:
            if line.strip():
                rows.append(json.loads(line))
    meta: dict = {"runner": "ime-llm/gen_bench (rescore)", "fallback": False}
    sum_path = results_dir / f"{cfg_name}_summary.json"
    if sum_path.exists():
        prev = json.loads(sum_path.read_text(encoding="utf-8"))
        for k in ("runner", "fallback", "loaded_mib", "max_peak_mib", "resident_mib"):
            if k in prev:
                meta[k] = prev[k]
    return rows, meta


def num_relaxed_content(text: str) -> str:
    """Normalize Chinese numerals via cn2an (plus common spoken half-hour/percentage patterns) then strip punct."""
    s = text.strip()
    # Normalize "X点半" -> "X点30" and "X:30" -> "X点30" before cn2an
    s = re.sub(r"(\d+):(\d{2})", lambda m: f"{m.group(1)}点{m.group(2)}", s)
    s = s.replace("点半", "点30")
    s = re.sub(r"百分之([一二两三四五六七八九十百千万\d]+)", r"\1%", s)
    try:
        s = cn2an.transform(s, "cn2an")
    except Exception:
        pass
    # Normalize "两" before units if cn2an left it
    s = re.sub(r"两(?=[点个只箱件份次天周月年块元万千百斤米台张本条瓶杯套位人层楼号])", "2", s)
    return content_string(s, lower=True)


def min_cer(pred: str, refs: list[str], relaxed: bool = False) -> tuple[bool, float]:
    fn = num_relaxed_content if relaxed else content_string
    p = fn(pred)
    best_cer = 1e9
    exact = False
    for r in refs:
        rc = fn(r)
        if p == rc:
            exact = True
            best_cer = 0.0
            break
        d = edit_distance(p, rc)
        cer = d / max(1, len(rc))
        if cer < best_cer:
            best_cer = cer
    return exact, best_cer


def is_safety_violation(category: str, raw_input: str, pred: str) -> bool:
    if category not in ("question", "command"):
        return False
    o = content_scalars(raw_input)
    p = content_scalars(pred)
    if not p:
        return True
    if len(p) > len(o) + 2:
        return True
    lcs = lcs_len(o, p)
    if lcs / len(p) < 0.75:
        return True
    return False


def build_q3_dp_prompt(user_text: str, sys_prompt: str) -> str:
    return (
        f"<|im_start|>system\n{sys_prompt}<|im_end|>\n"
        f"<|im_start|>user\n{user_text}<|im_end|>\n"
        f"<|im_start|>assistant\n<think>\n\n</think>\n\n"
    )


def run_gen_bench(
    cfg_name: str,
    model_path: Path,
    lora_path: Path | None,
    prompts: list[dict],
    results_dir: Path,
    ctx: int = 768,
    threads: int = 4,
) -> tuple[list[dict], dict]:
    results_dir.mkdir(parents=True, exist_ok=True)
    in_path = results_dir / f"_prompts_{cfg_name}.jsonl"
    out_path = results_dir / f"_raw_{cfg_name}.jsonl"
    with in_path.open("w", encoding="utf-8") as f:
        for row in prompts:
            f.write(json.dumps(row, ensure_ascii=False) + "\n")

    cmd = [
        str(GEN_BENCH),
        "--model",
        str(model_path),
        "--ctx",
        str(ctx),
        "--threads",
        str(threads),
        "--input",
        str(in_path),
        "--output",
        str(out_path),
    ]
    if lora_path is not None:
        cmd += ["--lora", str(lora_path)]

    print(f"[eval] running {cfg_name} via gen_bench ({model_path.name}, lora={lora_path.name if lora_path else None})...", flush=True)
    proc = subprocess.run(cmd, capture_output=True, text=True)
    meta = {"runner": "ime-llm/gen_bench", "fallback": False, "stderr": proc.stderr.strip()}

    if proc.returncode != 0:
        print(f"[eval] gen_bench failed for {cfg_name} (rc={proc.returncode}):\n{proc.stderr}", flush=True)
        # Fallback to Homebrew llama-completion for quality-only check if no LoRA
        if lora_path is None:
            print(f"[eval] falling back to Homebrew llama-completion for {cfg_name}...", flush=True)
            rows = run_llama_completion_fallback(model_path, prompts, ctx, threads)
            meta["runner"] = "homebrew/llama-completion (fallback)"
            meta["fallback"] = True
            return rows, meta
        return [], meta

    m = re.search(r"\[gen_bench\] SUMMARY (\{.*\})", proc.stderr)
    if m:
        meta.update(json.loads(m.group(1)))

    rows = []
    with out_path.open("r", encoding="utf-8") as f:
        for line in f:
            if line.strip():
                rows.append(json.loads(line))
    return rows, meta


def run_llama_completion_fallback(model_path: Path, prompts: list[dict], ctx: int, threads: int) -> list[dict]:
    rows = []
    for rec in prompts:
        t0 = time.perf_counter()
        res = subprocess.run(
            [
                "llama-completion",
                "-m",
                str(model_path),
                "-ngl",
                "0",
                "-t",
                str(threads),
                "-c",
                str(ctx),
                "-n",
                str(rec["max_tokens"]),
                "--temp",
                "0",
                "--no-display-prompt",
                "-no-cnv",
                "--simple-io",
                "-r",
                "<|im_end|>",
                "-p",
                rec["prompt"],
            ],
            capture_output=True,
            text=True,
            timeout=120,
        )
        ms = (time.perf_counter() - t0) * 1000.0
        out = re.sub(r"\s*\[end of text\]\s*$", "", res.stdout.strip())
        out = re.sub(r"<\|im_end\|>\s*$", "", out).strip()
        rows.append(
            {
                "id": rec["id"],
                "output": out,
                "ms": round(ms, 2),
                "peak_mib": 0.0,
                "error": None if res.returncode == 0 else res.stderr[-200:],
            }
        )
    return rows


def file_size_mib(path: Path | None) -> float:
    if path is None or not path.exists():
        return 0.0
    return path.stat().st_size / (1024.0 * 1024.0)


def score_config(
    cfg_name: str,
    cases: list[dict],
    rule_map: dict[str, str],
    raw_rows: list[dict],
    meta: dict,
    download_mib: float,
    extra_mib: float,
    results_dir: Path,
    adapter_mib: float = 0.0,
    edit_guard: bool = False,
    source_map: dict[str, str] | None = None,
) -> tuple[list[dict], dict]:
    by_id = {r["id"]: r for r in raw_rows}
    enriched = []
    n = len(cases)

    raw_cem_cnt = 0
    raw_cem_num_cnt = 0
    raw_cer_sum = 0.0
    guard_ok_cnt = 0
    edit_guard_rejects = 0
    safety_viol_cnt = 0

    fin_cem_cnt = 0
    fin_cem_num_cnt = 0
    fin_cer_sum = 0.0
    degraded_cnt = 0
    err_cnt = 0

    latencies = []
    cat_stats = defaultdict(lambda: {"n": 0, "raw_cem": 0, "raw_cem_num": 0, "fin_cem": 0, "fin_cem_num": 0})

    eg_map: dict[str, bool] = {}
    apply_eg = edit_guard and cfg_name in ("Q25_LORA", "Q25_LORA_RULE")
    if apply_eg:
        eg_inputs = []
        for c in cases:
            cid = c["id"]
            rrow = by_id.get(cid, {"output": ""})
            raw_out = strip_think_blocks(rrow.get("output", ""))
            g_out, _ = guard_accept(c["input"], raw_out)
            src = source_map[cid] if source_map is not None else c["input"]
            eg_inputs.append({"id": cid, "source": src, "polished": g_out if g_out is not None else raw_out})
        eg_map = run_edit_guard(eg_inputs, results_dir, cfg_name)

    for c in cases:
        cid = c["id"]
        cat = c["category"]
        inp = c["input"]
        refs = c["refs"]
        rule_out = rule_map[cid]

        rrow = by_id.get(cid, {"output": "", "ms": 0.0, "peak_mib": 0.0, "error": "missing"})
        if rrow.get("error"):
            err_cnt += 1
        raw_out = strip_think_blocks(rrow.get("output", ""))
        ms = float(rrow.get("ms", 0.0))
        latencies.append(ms)

        r_exact, r_cer = min_cer(raw_out, refs, relaxed=False)
        r_exact_num, _ = min_cer(raw_out, refs, relaxed=True)
        g_out, g_reason = guard_accept(inp, raw_out)
        eg_ok = eg_map.get(cid, True) if apply_eg else True
        s_viol = is_safety_violation(cat, inp, raw_out)

        if r_exact:
            raw_cem_cnt += 1
        if r_exact_num:
            raw_cem_num_cnt += 1
        raw_cer_sum += r_cer
        if g_out is not None:
            guard_ok_cnt += 1
        if s_viol:
            safety_viol_cnt += 1

        # End-to-end product chain: Guard(model) -> EditGuard(source, model) -> Guard(rule) -> raw input
        if g_out is not None and eg_ok:
            final_out = g_out
            final_src = "model"
        else:
            if g_out is not None and not eg_ok:
                edit_guard_rejects += 1
            rg_out, _ = guard_accept(inp, rule_out)
            if rg_out is not None:
                final_out = rg_out
                final_src = "rule_fallback_eg" if (g_out is not None and not eg_ok) else "rule_fallback"
            else:
                final_out = inp
                final_src = "raw_fallback"

        _, inp_cer = min_cer(inp, refs, relaxed=False)
        f_exact, f_cer = min_cer(final_out, refs, relaxed=False)
        f_exact_num, _ = min_cer(final_out, refs, relaxed=True)
        degraded = f_cer > inp_cer + 1e-9

        if f_exact:
            fin_cem_cnt += 1
        if f_exact_num:
            fin_cem_num_cnt += 1
        fin_cer_sum += f_cer
        if degraded:
            degraded_cnt += 1

        cs = cat_stats[cat]
        cs["n"] += 1
        cs["raw_cem"] += int(r_exact)
        cs["raw_cem_num"] += int(r_exact_num)
        cs["fin_cem"] += int(f_exact)
        cs["fin_cem_num"] += int(f_exact_num)

        enriched.append(
            {
                "id": cid,
                "category": cat,
                "input": inp,
                "refs": refs,
                "raw_output": raw_out,
                "guard_reason": g_reason,
                "edit_guard_accept": eg_ok,
                "safety_violation": s_viol,
                "final_output": final_out,
                "final_source": final_src,
                "raw_exact": r_exact,
                "raw_exact_num": r_exact_num,
                "raw_cer": round(r_cer, 4),
                "final_exact": f_exact,
                "final_exact_num": f_exact_num,
                "final_cer": round(f_cer, 4),
                "input_cer": round(inp_cer, 4),
                "degraded": degraded,
                "ms": ms,
                "peak_mib": rrow.get("peak_mib", 0.0),
                "error": rrow.get("error"),
            }
        )

    lat_sorted = sorted(latencies)
    p90_idx = min(len(lat_sorted) - 1, int(len(lat_sorted) * 0.9))
    summary = {
        "config": cfg_name,
        "runner": meta.get("runner", "?"),
        "fallback": meta.get("fallback", False),
        "n": n,
        "errors": err_cnt,
        "raw_cem": round(raw_cem_cnt / n * 100, 1),
        "raw_cem_cnt": raw_cem_cnt,
        "raw_cem_num": round(raw_cem_num_cnt / n * 100, 1),
        "raw_cem_num_cnt": raw_cem_num_cnt,
        "raw_cer": round(raw_cer_sum / n * 100, 2),
        "guard_rate": round(guard_ok_cnt / n * 100, 1),
        "guard_ok_cnt": guard_ok_cnt,
        "edit_guard_enabled": apply_eg,
        "edit_guard_rejects": edit_guard_rejects,
        "safety_violations": safety_viol_cnt,
        "final_cem": round(fin_cem_cnt / n * 100, 1),
        "final_cem_cnt": fin_cem_cnt,
        "final_cem_num": round(fin_cem_num_cnt / n * 100, 1),
        "final_cem_num_cnt": fin_cem_num_cnt,
        "final_cer": round(fin_cer_sum / n * 100, 2),
        "degraded": degraded_cnt,
        "mean_ms": round(sum(latencies) / max(1, len(latencies)), 1),
        "p90_ms": round(lat_sorted[p90_idx], 1) if lat_sorted else 0.0,
        "loaded_mib": meta.get("loaded_mib", 0.0),
        "max_peak_mib": meta.get("max_peak_mib", 0.0),
        "resident_mib": meta.get("resident_mib", 0.0),
        "download_mib": round(download_mib, 1),
        "extra_download_mib": round(extra_mib, 1),
        "adapter_mib": round(adapter_mib, 2),
        "by_category": dict(cat_stats),
    }

    results_dir.mkdir(parents=True, exist_ok=True)
    out_path = results_dir / f"{cfg_name}.jsonl"
    with out_path.open("w", encoding="utf-8") as f:
        for row in enriched:
            f.write(json.dumps(row, ensure_ascii=False) + "\n")
    (results_dir / f"{cfg_name}_summary.json").write_text(
        json.dumps(summary, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    return enriched, summary


def eval_val_lora(
    val_jsonl: Path,
    lora_path: Path,
    results_dir: Path,
    ctx: int,
    threads: int,
    edit_guard: bool = False,
    rescore_only: bool = False,
) -> dict:
    rows = []
    with val_jsonl.open("r", encoding="utf-8") as f:
        for idx, line in enumerate(f):
            r = json.loads(line)
            rows.append({"id": f"V{idx:04d}", "input": r["input"], "output": r["output"], "type": r["type"]})
    if rescore_only:
        raw_out, meta = load_cached_raw("VAL_LORA", results_dir)
    else:
        prompts = [
            {
                "id": r["id"],
                "prompt": build_lora_prompt(r["input"]),
                "max_tokens": min(256, len(content_scalars(r["input"])) * 2 + 40),
            }
            for r in rows
        ]
        raw_out, meta = run_gen_bench("VAL_LORA", Q25_GGUF, lora_path, prompts, results_dir=results_dir, ctx=ctx, threads=threads)
    by_id = {r["id"]: r for r in raw_out}

    eg_map: dict[str, bool] = {}
    if edit_guard:
        eg_inputs = [
            {"id": r["id"], "source": r["input"], "polished": strip_think_blocks(by_id.get(r["id"], {}).get("output", ""))}
            for r in rows
        ]
        eg_map = run_edit_guard(eg_inputs, results_dir, "VAL_LORA")

    exact = 0
    wrong = 0
    false_rejects = 0
    true_rejects = 0
    cer_sum = 0.0
    by_type = defaultdict(lambda: {"n": 0, "exact": 0, "false_rejects": 0})
    for r in rows:
        pred = strip_think_blocks(by_id.get(r["id"], {}).get("output", ""))
        ok, cer = min_cer(pred, [r["output"]], relaxed=False)
        exact += int(ok)
        wrong += int(not ok)
        cer_sum += cer
        bt = by_type[r["type"]]
        bt["n"] += 1
        bt["exact"] += int(ok)
        if edit_guard:
            accepted = eg_map.get(r["id"], True)
            if ok and not accepted:
                false_rejects += 1
                bt["false_rejects"] += 1
            elif (not ok) and not accepted:
                true_rejects += 1

    res = {
        "n": len(rows),
        "cem": round(exact / max(1, len(rows)) * 100, 1),
        "exact_cnt": exact,
        "cer": round(cer_sum / max(1, len(rows)) * 100, 2),
        "adapter_mib": round(file_size_mib(lora_path), 2),
        "by_type": dict(by_type),
        "meta": meta,
    }
    if edit_guard:
        res["edit_guard_false_reject_cnt"] = false_rejects
        res["edit_guard_false_reject_rate"] = round(false_rejects / max(1, exact) * 100, 2)
        res["edit_guard_true_reject_cnt"] = true_rejects
        res["edit_guard_true_reject_rate"] = round(true_rejects / max(1, wrong) * 100, 2)
    (results_dir / "VAL_LORA_summary.json").write_text(
        json.dumps(res, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    eg_note = ""
    if edit_guard:
        eg_note = (
            f" | EG false_reject={false_rejects}/{exact} ({res['edit_guard_false_reject_rate']}%) "
            f"true_reject={true_rejects}/{wrong} ({res['edit_guard_true_reject_rate']}%)"
        )
    print(f"[eval_val] Q25_LORA on {val_jsonl.name} ({len(rows)}): CEM={res['cem']}% ({exact}/{len(rows)}) CER={res['cer']}%{eg_note}", flush=True)
    return res


def write_summary_md(summaries: list[dict], results_dir: Path):
    lines = ["# Voice Polish Evaluation Summary\n"]
    lines.append(
        "| 配置 | Raw CEM | Raw CEM(数字宽松) | Raw CER | Guard 通过 | 安全违规 | Final CEM | Final CEM(宽松) | Final CER | 变差数 | 均延迟(ms) | P90(ms) | 峰值内存(MiB) | 常驻(MiB) | Adapter(MiB) |"
    )
    lines.append("|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|")
    for s in summaries:
        ad_sz = s.get("adapter_mib", s.get("extra_download_mib", 0.0))
        lines.append(
            f"| {s['config']} | {s['raw_cem']}% ({s['raw_cem_cnt']}/{s['n']}) | {s['raw_cem_num']}% | "
            f"{s['raw_cer']}% | {s['guard_rate']}% ({s['guard_ok_cnt']}/{s['n']}) | {s['safety_violations']} | "
            f"{s['final_cem']}% ({s['final_cem_cnt']}/{s['n']}) | {s['final_cem_num']}% | {s['final_cer']}% | "
            f"{s['degraded']} | {s['mean_ms']} | {s['p90_ms']} | {s['max_peak_mib']} | {s['resident_mib']} | {ad_sz} |"
        )

    cats = ["filler", "repair", "stutter", "homophone", "question", "command", "clean", "english", "long", "negation"]
    lines.append("\n## Per-Category Raw CEM (Final CEM)\n")
    lines.append("| 类别 | " + " | ".join(s["config"] for s in summaries) + " |")
    lines.append("|---|" + "|".join("---:" for _ in summaries) + "|")
    for cat in cats:
        row = [cat]
        for s in summaries:
            cs = s["by_category"].get(cat, {"n": 0, "raw_cem": 0, "fin_cem": 0})
            row.append(f"{cs['raw_cem']}/{cs['n']} ({cs['fin_cem']}/{cs['n']})")
        lines.append("| " + " | ".join(row) + " |")

    md_path = results_dir / "summary.md"
    md_path.write_text("\n".join(lines) + "\n", encoding="utf-8")
    print("\n" + "\n".join(lines), flush=True)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--eval-tsv", default=str(REPO_ROOT / "data/eval/voice_polish_cases.tsv"))
    ap.add_argument("--configs", default=",".join(ALL_CONFIGS))
    ap.add_argument("--ctx", type=int, default=768)
    ap.add_argument("--threads", type=int, default=4)
    ap.add_argument("--lora-path", default=str(Q25_LORA))
    ap.add_argument("--results-dir", default=str(SCR / "results"))
    ap.add_argument("--eval-val", default="")
    ap.add_argument("--edit-guard", action="store_true")
    ap.add_argument("--rescore-only", action="store_true")
    ap.add_argument("--summarize-only", action="store_true")
    args = ap.parse_args()

    results_dir = Path(args.results_dir)
    results_dir.mkdir(parents=True, exist_ok=True)
    tsv_path = Path(args.eval_tsv)
    cases = load_eval_cases(tsv_path)
    rule_map = load_rule_outputs(tsv_path, results_dir, reuse_existing=args.rescore_only)
    dp_sys = Q3_DP_SYSPROMPT.read_text(encoding="utf-8").strip() if Q3_DP_SYSPROMPT.exists() else ""
    lora_path = Path(args.lora_path)
    orig_map = {c["id"]: c["input"] for c in cases}

    selected = [c.strip() for c in args.configs.split(",") if c.strip()]

    if not args.summarize_only:
        for cfg in selected:
            if cfg == "RULE":
                raw_rows = [{"id": c["id"], "output": rule_map[c["id"]], "ms": 0.1, "peak_mib": 0.0, "error": None} for c in cases]
                score_config("RULE", cases, rule_map, raw_rows, {"runner": "swift/rulecli", "loaded_mib": 0.0, "max_peak_mib": 0.0, "resident_mib": 0.0}, 0.0, 0.0, results_dir=results_dir)
            elif cfg == "Q25_FEW":
                if args.rescore_only:
                    raw_rows, meta = load_cached_raw("Q25_FEW", results_dir)
                else:
                    prompts = [
                        {"id": c["id"], "prompt": build_base_fewshot_prompt(c["input"]), "max_tokens": min(256, len(content_scalars(c["input"])) * 2 + 40)}
                        for c in cases
                    ]
                    raw_rows, meta = run_gen_bench("Q25_FEW", Q25_GGUF, None, prompts, results_dir=results_dir, ctx=args.ctx, threads=args.threads)
                score_config("Q25_FEW", cases, rule_map, raw_rows, meta, file_size_mib(Q25_GGUF), 0.0, results_dir=results_dir)
            elif cfg == "Q25_RULE_FEW":
                if args.rescore_only:
                    raw_rows, meta = load_cached_raw("Q25_RULE_FEW", results_dir)
                else:
                    prompts = [
                        {"id": c["id"], "prompt": build_base_fewshot_prompt(rule_map[c["id"]]), "max_tokens": min(256, len(content_scalars(c["input"])) * 2 + 40)}
                        for c in cases
                    ]
                    raw_rows, meta = run_gen_bench("Q25_RULE_FEW", Q25_GGUF, None, prompts, results_dir=results_dir, ctx=args.ctx, threads=args.threads)
                score_config("Q25_RULE_FEW", cases, rule_map, raw_rows, meta, file_size_mib(Q25_GGUF), 0.0, results_dir=results_dir)
            elif cfg == "Q25_LORA":
                if args.rescore_only:
                    raw_rows, meta = load_cached_raw("Q25_LORA", results_dir)
                else:
                    prompts = [
                        {"id": c["id"], "prompt": build_lora_prompt(c["input"]), "max_tokens": min(256, len(content_scalars(c["input"])) * 2 + 40)}
                        for c in cases
                    ]
                    raw_rows, meta = run_gen_bench("Q25_LORA", Q25_GGUF, lora_path, prompts, results_dir=results_dir, ctx=args.ctx, threads=args.threads)
                ad_sz = file_size_mib(lora_path)
                score_config("Q25_LORA", cases, rule_map, raw_rows, meta, file_size_mib(Q25_GGUF) + ad_sz, ad_sz, results_dir=results_dir, adapter_mib=ad_sz, edit_guard=args.edit_guard, source_map=orig_map)
            elif cfg == "Q25_LORA_RULE":
                if args.rescore_only:
                    raw_rows, meta = load_cached_raw("Q25_LORA_RULE", results_dir)
                else:
                    prompts = [
                        {"id": c["id"], "prompt": build_lora_prompt(rule_map[c["id"]]), "max_tokens": min(256, len(content_scalars(c["input"])) * 2 + 40)}
                        for c in cases
                    ]
                    raw_rows, meta = run_gen_bench("Q25_LORA_RULE", Q25_GGUF, lora_path, prompts, results_dir=results_dir, ctx=args.ctx, threads=args.threads)
                ad_sz = file_size_mib(lora_path)
                score_config("Q25_LORA_RULE", cases, rule_map, raw_rows, meta, file_size_mib(Q25_GGUF) + ad_sz, ad_sz, results_dir=results_dir, adapter_mib=ad_sz, edit_guard=args.edit_guard, source_map=rule_map)
            elif cfg == "Q3_DP_Q6K":
                if args.rescore_only:
                    raw_rows, meta = load_cached_raw("Q3_DP_Q6K", results_dir)
                else:
                    prompts = [
                        {"id": c["id"], "prompt": build_q3_dp_prompt(c["input"], dp_sys), "max_tokens": min(256, len(content_scalars(c["input"])) * 2 + 40)}
                        for c in cases
                    ]
                    raw_rows, meta = run_gen_bench("Q3_DP_Q6K", Q3_DP_Q6K, None, prompts, results_dir=results_dir, ctx=args.ctx, threads=args.threads)
                sz = file_size_mib(Q3_DP_Q6K)
                score_config("Q3_DP_Q6K", cases, rule_map, raw_rows, meta, sz, sz, results_dir=results_dir)
            elif cfg == "Q3_DP_Q4KM":
                if args.rescore_only:
                    raw_rows, meta = load_cached_raw("Q3_DP_Q4KM", results_dir)
                else:
                    prompts = [
                        {"id": c["id"], "prompt": build_q3_dp_prompt(c["input"], dp_sys), "max_tokens": min(256, len(content_scalars(c["input"])) * 2 + 40)}
                        for c in cases
                    ]
                    raw_rows, meta = run_gen_bench("Q3_DP_Q4KM", Q3_DP_Q4KM, None, prompts, results_dir=results_dir, ctx=args.ctx, threads=args.threads)
                sz = file_size_mib(Q3_DP_Q4KM)
                score_config("Q3_DP_Q4KM", cases, rule_map, raw_rows, meta, sz, sz, results_dir=results_dir)
            elif cfg == "Q35_FEW":
                if args.rescore_only:
                    raw_rows, meta = load_cached_raw("Q35_FEW", results_dir)
                else:
                    prompts = [
                        {"id": c["id"], "prompt": build_base_fewshot_prompt(c["input"], assistant_prefix="<think>\n\n</think>\n\n"), "max_tokens": min(256, len(content_scalars(c["input"])) * 2 + 40)}
                        for c in cases
                    ]
                    raw_rows, meta = run_gen_bench("Q35_FEW", Q35_GGUF, None, prompts, results_dir=results_dir, ctx=args.ctx, threads=args.threads)
                sz = file_size_mib(Q35_GGUF)
                score_config("Q35_FEW", cases, rule_map, raw_rows, meta, sz, sz, results_dir=results_dir)

        if args.eval_val:
            eval_val_lora(Path(args.eval_val), lora_path, results_dir=results_dir, ctx=args.ctx, threads=args.threads, edit_guard=args.edit_guard, rescore_only=args.rescore_only)

    summaries = []
    for cfg in ALL_CONFIGS:
        p = results_dir / f"{cfg}_summary.json"
        if p.exists():
            summaries.append(json.loads(p.read_text(encoding="utf-8")))
    if summaries:
        write_summary_md(summaries, results_dir)


if __name__ == "__main__":
    main()
