#!/usr/bin/env python3
"""分析打字时间线日志（%TEMP%\\ime_typing_timeline.log）。

按句子分组，输出每句的：
  - 按键数、整句时长
  - 末键→规则候选耗时
  - 末键→Nova 修正耗时（用户真正等待「候选改对」的时间）
  - 上屏文本

用法：
  python scripts/analyze_typing_log.py [日志文件]
"""
import os
import re
import sys
from pathlib import Path

DEFAULT = Path(os.environ.get("TEMP", ".")) / "ime_typing_timeline.log"


def main():
    path = Path(sys.argv[1]) if len(sys.argv) > 1 else DEFAULT
    if not path.exists():
        print(f"日志文件不存在: {path}")
        print("开启方法: 创建文件 %LOCALAPPDATA%\\RustAiPinyinIME\\enable_typing_log，或设 RUST_AI_IME_TYPING_LOG=1")
        sys.exit(1)

    sentences = []
    cur = []
    for line in path.read_text(encoding="utf-8", errors="replace").splitlines():
        if line.startswith("----") or line.startswith("CANCEL"):
            if cur:
                sentences.append(cur)
                cur = []
        else:
            cur.append(line)
    if cur:
        sentences.append(cur)

    rows = []
    for s in sentences:
        keys = [l for l in s if l.startswith("KEY")]
        commit = next((l for l in s if l.startswith("COMMIT")), None)
        novas = [l for l in s if l.startswith("NOVA") and "[首选已改]" in l]
        if not commit:
            continue  # 没上屏的句子不算完整打字
        m_text = re.search(r"text=(\S+)", commit)
        m_total = re.search(r"整句=(\d+)ms", commit)
        m_rule = re.search(r"末键→规则候选=(\d+)ms", commit)
        m_nova = re.search(r"末键→Nova修正=(\d+)ms", commit)
        m_keys = re.search(r"keys=(\S+)", commit)
        rows.append({
            "text": m_text.group(1) if m_text else "?",
            "nkeys": len(keys),
            "total": int(m_total.group(1)) if m_total else 0,
            "rule": int(m_rule.group(1)) if m_rule else -1,
            "nova": int(m_nova.group(1)) if m_nova else -1,
            "keys": m_keys.group(1) if m_keys else "",
            "n_nova_fix": len(novas),
        })

    print(f"日志文件: {path}")
    print(f"完整上屏句子: {len(rows)}\n")
    print(f"{'#':>3} {'编码':<28} {'上屏文字':<16} {'键':>3} {'整句ms':>8} {'末键→规则':>10} {'末键→Nova修正':>14}")
    print("-" * 90)
    for i, r in enumerate(rows, 1):
        keys = r["keys"] if len(r["keys"]) <= 27 else r["keys"][:24] + "..."
        nova = f"{r['nova']}ms" if r["nova"] >= 0 else "未修正"
        rule = f"{r['rule']}ms" if r["rule"] >= 0 else "-"
        text = r["text"] if len(r["text"]) <= 15 else r["text"][:13] + ".."
        print(f"{i:>3} {keys:<28} {text:<16} {r['nkeys']:>3} {r['total']:>8} {rule:>10} {nova:>14}")

    fixed = [r for r in rows if r["nova"] >= 0]
    if fixed:
        vals = sorted(r["nova"] for r in fixed)
        p50 = vals[len(vals) // 2]
        p95 = vals[min(len(vals) - 1, int(len(vals) * 0.95))]
        print(f"\nNova 修正的 {len(fixed)} 句：末键→修正 p50={p50}ms  p95={p95}ms  max={vals[-1]}ms")
        slow = [r for r in fixed if r["nova"] >= 1000]
        if slow:
            print(f"其中 {len(slow)} 句超过 1 秒（体感明显卡顿）:")
            for r in slow:
                print(f"  {r['text']}: {r['nova']}ms  编码={r['keys']}")


if __name__ == "__main__":
    main()
