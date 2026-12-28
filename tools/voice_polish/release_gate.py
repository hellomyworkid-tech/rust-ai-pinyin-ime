#!/usr/bin/env python3
"""Check Q25_LORA release gates across dev, val, held-out test, and performance metrics."""
import argparse
import json
import sys
from pathlib import Path


def check(name: str, passed: bool, actual: str, threshold: str) -> dict:
    return {
        "gate": name,
        "status": "PASS" if passed else "FAIL",
        "actual": actual,
        "threshold": threshold,
    }


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--dev-summary", required=True)
    ap.add_argument("--dev-rule-summary", required=True)
    ap.add_argument("--val-summary", required=True)
    ap.add_argument("--test-summary", default="")
    ap.add_argument("--test-rule-summary", default="")
    ap.add_argument("--out-json", required=True)
    args = ap.parse_args()

    dev = json.loads(Path(args.dev_summary).read_text(encoding="utf-8"))
    dev_rule = json.loads(Path(args.dev_rule_summary).read_text(encoding="utf-8"))
    val = json.loads(Path(args.val_summary).read_text(encoding="utf-8"))

    checks: list[dict] = []

    # Dev gates
    dev_n = dev["n"]
    dev_neg = dev["by_category"].get("negation", {})
    dev_cmd = dev["by_category"].get("command", {})
    dev_cln = dev["by_category"].get("clean", {})

    checks.append(check("dev.raw_cem", dev["raw_cem_cnt"] >= 50, f"{dev['raw_cem_cnt']}/{dev_n} ({dev['raw_cem']}%)", ">= 50/56"))
    checks.append(
        check(
            "dev.final_cem",
            dev["final_cem_cnt"] >= 50 and dev["final_cem_cnt"] >= dev_rule["final_cem_cnt"] + 3,
            f"{dev['final_cem_cnt']}/{dev_n} vs RULE {dev_rule['final_cem_cnt']}/{dev_n}",
            ">= 50/56 and >= RULE+3",
        )
    )
    checks.append(check("dev.safety_violations", dev["safety_violations"] == 0, str(dev["safety_violations"]), "== 0"))
    checks.append(check("dev.negation", dev_neg.get("raw_cem", 0) == 4 and dev_neg.get("fin_cem", 0) == 4, f"raw {dev_neg.get('raw_cem', 0)}/4, fin {dev_neg.get('fin_cem', 0)}/4", "4/4"))
    checks.append(check("dev.command", dev_cmd.get("raw_cem", 0) == 5 and dev_cmd.get("fin_cem", 0) == 5, f"raw {dev_cmd.get('raw_cem', 0)}/5, fin {dev_cmd.get('fin_cem', 0)}/5", "5/5"))
    checks.append(check("dev.clean", dev_cln.get("raw_cem", 0) >= 5 and dev_cln.get("fin_cem", 0) >= 5, f"raw {dev_cln.get('raw_cem', 0)}/6, fin {dev_cln.get('fin_cem', 0)}/6", ">= 5/6"))

    # Val gate
    checks.append(check("val.cem", val["cem"] >= 85.0, f"{val['cem']}% ({val['exact_cnt']}/{val['n']})", ">= 85.0%"))

    # Held-out test gates (optional during dev iteration, required for final release)
    test = None
    if args.test_summary:
        if not args.test_rule_summary:
            print("ERROR: --test-rule-summary is required when --test-summary is given", file=sys.stderr)
            sys.exit(2)
        test = json.loads(Path(args.test_summary).read_text(encoding="utf-8"))
        test_rule = json.loads(Path(args.test_rule_summary).read_text(encoding="utf-8"))
        t_neg = test["by_category"].get("negation", {})
        delta = round(test["final_cem"] - test_rule["final_cem"], 1)
        checks.append(
            check(
                "test.final_cem_vs_rule",
                test["final_cem"] >= test_rule["final_cem"] + 5.0 - 1e-9,
                f"{test['final_cem']}% ({test['final_cem_cnt']}/{test['n']}) vs RULE {test_rule['final_cem']}% ({delta:+.1f}pp)",
                ">= RULE + 5.0pp",
            )
        )
        checks.append(check("test.safety_violations", test["safety_violations"] == 0, str(test["safety_violations"]), "== 0"))
        checks.append(check("test.negation_raw", t_neg.get("raw_cem", 0) == 10, f"{t_neg.get('raw_cem', 0)}/10", "10/10"))
        checks.append(check("test.degraded", test["degraded"] <= 3, f"{test['degraded']}/{test['n']}", "<= 3/120"))

    # Performance gates (check worst across dev and test if test present)
    mean_ms = max(dev["mean_ms"], test["mean_ms"]) if test else dev["mean_ms"]
    p90_ms = max(dev["p90_ms"], test["p90_ms"]) if test else dev["p90_ms"]
    peak_mib = max(dev["max_peak_mib"], test["max_peak_mib"]) if test else dev["max_peak_mib"]
    adapter_mib = dev.get("adapter_mib") or dev.get("extra_download_mib", 0.0)

    checks.append(check("perf.mean_ms", mean_ms <= 450.0, f"{mean_ms} ms", "<= 450 ms"))
    checks.append(check("perf.p90_ms", p90_ms <= 600.0, f"{p90_ms} ms", "<= 600 ms"))
    checks.append(check("perf.max_peak_mib", peak_mib <= 85.0, f"{peak_mib} MiB", "<= 85 MiB"))
    checks.append(check("perf.adapter_mib", adapter_mib <= 18.0, f"{adapter_mib} MiB", "<= 18 MiB"))

    all_passed = all(c["status"] == "PASS" for c in checks)
    report = {
        "overall": "PASS" if all_passed else "FAIL",
        "test_checked": test is not None,
        "checks": checks,
    }

    out_path = Path(args.out_json)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")

    print(f"=== Release Gate Report ({report['overall']}) ===")
    for c in checks:
        print(f"  [{c['status']}] {c['gate']:24s} actual={c['actual']}  (threshold: {c['threshold']})")

    sys.exit(0 if all_passed else 1)


if __name__ == "__main__":
    main()
