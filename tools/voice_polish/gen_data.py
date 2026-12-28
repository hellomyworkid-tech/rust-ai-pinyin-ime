#!/usr/bin/env python3
"""Programmatically generate leakage-free Chinese voice-polish train/val JSONL (v2) from clean sentences."""
import argparse
import json
import random
import re
import sys
from collections import defaultdict
from pathlib import Path

import jieba
import jieba.posseg as pseg
from pypinyin import Style, lazy_pinyin

sys.path.insert(0, str(Path(__file__).resolve().parent))
from common import content_string, guard_accept

FILLERS_LEAD = ["嗯", "呃", "啊", "额", "那个", "就是说", "然后呢", "怎么说呢", "嗯那个", "呃那个", "啊那个", "呃就是说"]
# Mid-clause fillers: "那个" MUST carry a trailing comma so it never attaches bare before a noun.
FILLERS_MID = ["就是说", "嗯", "呃", "然后呢", "那个，"]
SAFE_LEAD_FILLERS = ["嗯，", "呃，", "啊，", "额，", "就是说，"]
REPAIR_MARKERS = ["不对", "不对不对", "哦不是", "啊不是", "错了", "说错了", "不是不是", "哦不对"]

SAFE_BARE_NAGE_PREFIXES = (
    "我们", "你们", "他们", "她们", "咱们",
    "今天", "明天", "后天", "大后天", "昨天", "前天",
    "周一", "周二", "周三", "周四", "周五", "周六", "周日",
    "星期一", "星期二", "星期三", "星期四", "星期五", "星期六", "星期天",
    "上午", "中午", "下午", "晚上", "早上",
    "我", "你", "他", "她",
)

REL_DAYS = ["今天", "明天", "后天", "大后天", "昨天", "前天"]
WEEKDAYS_Z = ["周一", "周二", "周三", "周四", "周五", "周六", "周日"]
WEEKDAYS_X = ["星期一", "星期二", "星期三", "星期四", "星期五", "星期六", "星期天"]
TIMES_OF_DAY = ["上午", "中午", "下午", "晚上", "早上"]
CITIES = ["北京", "上海", "广州", "深圳", "杭州", "成都", "南京", "武汉", "西安", "苏州", "重庆", "天津", "长沙", "厦门"]
NAMES = ["张三", "李四", "王五", "小王", "小李", "小张", "小陈", "小刘", "王经理", "张总", "李总", "陈总", "老王", "老李"]

PLACES = [
    "微信群", "钉钉群", "飞书群", "会议室", "办公室", "共享盘",
    "群里", "邮箱", "公司", "家里", "前台", "门口", "楼下", "工位",
]
SHOPS = ["星巴克", "瑞幸", "肯德基", "麦当劳", "海底捞", "喜茶", "盒马", "全家"]
APPS = ["微信", "钉钉", "飞书", "邮件", "短信"]

ANCHOR_2CHAR_VERBS = (
    "发到", "发给", "约在", "放在", "改到", "订在", "转给", "存在",
    "送到", "寄到", "搬到", "迁到", "改成", "换成", "改为",
)

CLOCK_RE = re.compile(r"([零一二两三四五六七八九十\d]{1,3})点(半|[一二三四五六七八九十\d]{1,2}分)?")
NUM_CLF_RE = re.compile(
    r"([一二两三四五六七八九十\d]+)(个|只|箱|件|份|次|天|周|月|年|块|元|万|千|百|斤|公斤|米|小时|分钟|台|张|本|条|瓶|杯|套|位|人|层|楼|号)"
)
NUM_WORDS = ["一", "二", "两", "三", "四", "五", "六", "七", "八", "九", "十", "十二", "十五", "二十"]
CLOCK_HOURS = ["七", "八", "九", "十", "十一", "十二", "两", "三", "四", "五", "六"]
CLOCK_MINS = ["", "半", "十五", "二十分", "三十分", "四十五"]

STUTTER_1 = set("我你他她它这那就也都还要把给")
STUTTER_2 = {"这个", "那个", "就是", "然后", "因为", "所以", "我们", "你们", "他们", "如果", "但是", "其实", "觉得", "可能", "我的", "你的", "他的"}
QUESTION_OR_CMD_TOPICS = {"向助手提问", "向助手问技术问题", "向助手下写作指令", "向助手下工具指令", "带疑问词的问句"}

DETERMINER_RE = re.compile(r"(那个|这个)[\u4e00-\u9fff]")
REDUPLICATION_RE = re.compile(r"谢谢谢谢|好的好的|对对对|没问题没问题|研究研究|看看|试试|想想|聊聊|刚刚|慢慢|好好|天天")
RANHOU_CONJ_RE = re.compile(r"然后(?!呢)")
NEGATION_STRONG_RE = re.compile(r"不对|说错了|错了|不是|不要")
NEGATION_ALL_RE = re.compile(r"不对|说错了|错了|不是|不要|没有|别")

KEEP_REDUPLICATION_WORDS = {
    "谢谢", "谢谢谢谢", "好的", "好的好的", "对对", "对对对",
    "研究", "研究研究", "看看", "试试", "想想", "聊聊",
    "刚刚", "慢慢", "好好", "天天",
}

HOMOPHONE_EXCLUDE_WORDS = {
    "我们", "你们", "他们", "她们", "咱们", "这个", "那个", "什么", "怎么",
    "可以", "应该", "已经", "如果", "因为", "所以", "但是", "还是", "或者",
    "一下", "一点", "没有", "不是", "就是", "不要", "现在", "今天", "明天",
    "昨天", "后天", "前天", "上午", "下午", "晚上", "早上", "中午", "然后",
    "周一", "周二", "周三", "周四", "周五", "周六", "周日",
    "星期一", "星期二", "星期三", "星期四", "星期五", "星期六", "星期天",
    "不错", "不对", "知道", "觉得", "时候", "东西", "地方", "哪里", "在哪",
} | set(NAMES) | KEEP_REDUPLICATION_WORDS

REPAIR_MARKER_WORDS = {"不对", "不是", "错了", "说错了", "哦", "啊"}


def ngrams3(s: str) -> set[str]:
    if len(s) < 3:
        return {s} if s else set()
    return {s[i : i + 3] for i in range(len(s) - 2)}


def jaccard(a: set[str], b: set[str]) -> float:
    if not a or not b:
        return 0.0
    inter = len(a & b)
    if inter == 0:
        return 0.0
    return inter / len(a | b)


def load_eval_ngrams(eval_tsv: Path) -> tuple[set[str], list[set[str]]]:
    exact: set[str] = set()
    grams: list[set[str]] = []
    with eval_tsv.open("r", encoding="utf-8") as f:
        for idx, line in enumerate(f):
            line = line.rstrip("\n")
            if not line or (idx == 0 and line.startswith("id\t")):
                continue
            cols = line.split("\t")
            texts = [cols[2]] + cols[3].split("|")
            for t in texts:
                cs = content_string(t)
                exact.add(cs)
                grams.append(ngrams3(cs))
    return exact, grams


def load_jieba_homophones() -> tuple[
    dict[tuple[int, tuple[str, ...]], list[tuple[str, int]]],
    dict[str, list[str]],
    dict[str, int],
]:
    """Build homophone lookup tables and word frequency map from jieba's built-in dict.txt."""
    dict_path = Path(jieba.__file__).resolve().parent / "dict.txt"
    word_by_py: dict[tuple[int, tuple[str, ...]], list[tuple[str, int]]] = defaultdict(list)
    char_by_py: dict[str, list[tuple[str, int]]] = defaultdict(list)
    word_freq: dict[str, int] = {}
    cn_only = re.compile(r"^[\u4e00-\u9fff]+$")

    with dict_path.open("r", encoding="utf-8") as f:
        for line in f:
            parts = line.strip().split()
            if len(parts) < 2:
                continue
            w = parts[0]
            try:
                freq = int(parts[1])
            except ValueError:
                continue
            if not cn_only.match(w):
                continue
            word_freq[w] = max(word_freq.get(w, 0), freq)
            if len(w) == 1 and freq >= 2500:
                py = lazy_pinyin(w, style=Style.NORMAL)[0]
                char_by_py[py].append((w, freq))
            elif 2 <= len(w) <= 3 and freq >= 20:
                pys = tuple(lazy_pinyin(w, style=Style.NORMAL))
                if len(pys) == len(w):
                    word_by_py[(len(w), pys)].append((w, freq))

    for k in word_by_py:
        word_by_py[k].sort(key=lambda x: -x[1])
    char_clean: dict[str, list[str]] = {}
    for py, items in char_by_py.items():
        items.sort(key=lambda x: -x[1])
        char_clean[py] = [c for c, _ in items[:10]]
    return word_by_py, char_clean, word_freq


def fuzzy_pinyin_variants(py: str) -> list[str]:
    """Generate common Mandarin ASR fuzzy-pinyin variants (retroflex, n/l, f/h, front/back nasal)."""
    variants: list[str] = []

    # Initial confusions
    initial_swaps = [
        ("zh", "z"), ("z", "zh"),
        ("ch", "c"), ("c", "ch"),
        ("sh", "s"), ("s", "sh"),
        ("n", "l"), ("l", "n"),
        ("f", "h"), ("h", "f"),
    ]
    for src, dst in initial_swaps:
        if src in ("z", "c", "s") and py.startswith(src + "h"):
            continue
        if py.startswith(src) and len(py) > len(src):
            cand = dst + py[len(src):]
            if cand != py:
                variants.append(cand)

    # Final confusions
    final_swaps = [
        ("ang", "an"), ("an", "ang"),
        ("eng", "en"), ("en", "eng"),
        ("ing", "in"), ("in", "ing"),
    ]
    for src, dst in final_swaps:
        if src in ("an", "en", "in") and py.endswith(src + "g"):
            continue
        if py.endswith(src):
            cand = py[: -len(src)] + dst
            if cand != py:
                variants.append(cand)

    # Deduplicate preserving order
    seen: set[str] = set()
    out: list[str] = []
    for v in variants:
        if v not in seen:
            seen.add(v)
            out.append(v)
    return out


def is_keep_candidate(clean: str) -> bool:
    return bool(
        DETERMINER_RE.search(clean)
        or REDUPLICATION_RE.search(clean)
        or RANHOU_CONJ_RE.search(clean)
    )


def strip_inner_punct(s: str) -> str:
    if random.random() < 0.7:
        return re.sub(r"[，,、；;：:。！？!?]", "", s)
    return re.sub(r"[，,、；;：:]", "", s)


def _join_lead_filler(lead: str, body: str) -> str:
    if lead.endswith("那个"):
        if not body.startswith(SAFE_BARE_NAGE_PREFIXES):
            # When sentence does not start with a pronoun/time word, avoid ambiguous "啊那个，快递小哥..."
            if random.random() < 0.7:
                lead = random.choice(["嗯", "呃", "啊", "额", "就是说"])
                sep = "，" if random.random() < 0.45 else ""
            else:
                sep = "，"
        else:
            sep = "，" if random.random() < 0.35 else ""
    else:
        sep = "，" if random.random() < 0.35 else ""
    if body.startswith(("，", ",")):
        sep = ""
    return f"{lead}{sep}{body}"


def corrupt_filler(clean: str, safe_only: bool = False) -> str:
    if safe_only:
        lead = random.choice(SAFE_LEAD_FILLERS)
        if clean.startswith(("，", ",")):
            return lead.rstrip("，") + clean
        return lead + clean

    s = clean
    inserted = 0
    if random.random() < 0.65:
        lead = random.choice(FILLERS_LEAD)
        s = _join_lead_filler(lead, s)
        inserted += 1

    n_mid = random.choice([0, 1, 1, 2]) if inserted else random.choice([1, 2])
    repair_after_comma = ("不对", "哦不对", "不是", "哦不是", "啊不是", "错了", "说错了")
    for _ in range(n_mid):
        commas = [
            m.start()
            for m in re.finditer(r"[，,]", s)
            if not s[m.start() + 1 :].startswith(repair_after_comma)
        ]
        if commas:
            pos = random.choice(commas)
            mid = random.choice(FILLERS_MID)
            if mid.endswith("，"):
                s = s[: pos + 1] + mid + s[pos + 1 :]
            elif random.random() < 0.5:
                s = s[: pos + 1] + mid + "，" + s[pos + 1 :]
            else:
                s = s[: pos + 1] + mid + s[pos + 1 :]
            inserted += 1
        elif len(s) >= 8:
            words = list(jieba.cut(s))
            if len(words) >= 3:
                cut_idx = random.randint(1, len(words) - 2)
                mid = random.choice(FILLERS_MID)
                words.insert(cut_idx, mid)
                s = "".join(words)
                inserted += 1
    if inserted == 0:
        s = _join_lead_filler(random.choice(FILLERS_LEAD), s)
    return s


def corrupt_stutter(clean: str, protect_keep_spans: bool = False) -> str | None:
    words = list(jieba.cut(clean))
    if not words:
        return None

    protected_spans: list[tuple[int, int]] = []
    if protect_keep_spans:
        for pat in (DETERMINER_RE, REDUPLICATION_RE, RANHOU_CONJ_RE, NEGATION_ALL_RE):
            for m in pat.finditer(clean):
                protected_spans.append((m.start(), m.end()))
    # Always protect repair markers so mixed stutter never produces 不不不对不对
    for rm in REPAIR_MARKERS:
        pos = 0
        while True:
            idx_r = clean.find(rm, pos)
            if idx_r == -1:
                break
            protected_spans.append((idx_r, idx_r + len(rm)))
            pos = idx_r + len(rm)

    word_spans: list[tuple[int, int]] = []
    cur = 0
    for w in words:
        word_spans.append((cur, cur + len(w)))
        cur += len(w)

    def is_blocked(idx: int) -> bool:
        w = words[idx]
        if w in KEEP_REDUPLICATION_WORDS or w in REPAIR_MARKER_WORDS or w == "不":
            return True
        # Skip single/2-char words that are part of an existing reduplication like 谢谢+谢谢 or 好的+好的
        if idx > 0 and words[idx - 1] == w:
            return True
        if idx + 1 < len(words) and words[idx + 1] == w:
            return True
        if len(w) == 2 and w[0] == w[1]:
            return True
        ws, we = word_spans[idx]
        for ps, pe in protected_spans:
            if ws < pe and we > ps:
                return True
        return False

    candidate_indices = [0] if not is_blocked(0) else []
    for i in range(1, len(words)):
        if words[i - 1] in ("，", ",", "、") and re.match(r"^[\u4e00-\u9fff]{1,2}$", words[i]) and not is_blocked(i):
            candidate_indices.append(i)

    priority = [
        i
        for i, w in enumerate(words)
        if not is_blocked(i)
        and ((len(w) == 1 and w in STUTTER_1) or (len(w) == 2 and w in STUTTER_2))
    ]
    chosen = []
    if priority:
        chosen.append(random.choice(priority))
        if len(priority) >= 2 and random.random() < 0.35:
            other = random.choice([x for x in priority if x != chosen[0]])
            chosen.append(other)
    else:
        valid = [i for i in candidate_indices if re.match(r"^[\u4e00-\u9fff]{1,2}$", words[i])]
        if not valid:
            return None
        chosen.append(random.choice(valid))

    new_words = list(words)
    for idx in sorted(set(chosen), reverse=True):
        w = new_words[idx]
        if len(w) == 1:
            reps = random.choice([2, 3, 3])
            new_words[idx] = w * reps
        else:
            if w in ("我的", "你的", "他的") or random.random() < 0.5:
                new_words[idx] = w[0] * random.choice([2, 3, 3]) + w[1:]
            else:
                new_words[idx] = w + ("，" if random.random() < 0.15 else "") + w
    res = "".join(new_words)
    return res if res != clean else None


def find_repair_slot(clean: str) -> tuple[int, int, str, str, str] | None:
    """Return (start, end, orig, distractor, kind) for a replaceable slot.
    kind in {'general', 'numeric', 'place_app'}.
    """
    slots: list[tuple[int, int, str, str, str]] = []
    matched_spans: list[tuple[int, int]] = []

    def overlaps(s: int, e: int) -> bool:
        return any(s < pe and e > ps for ps, pe in matched_spans)

    # Check longer phrases first so 微信群 isn't split into 微信
    for group, kind in (
        (PLACES, "place_app"),
        (SHOPS, "general"),
        (APPS, "place_app"),
        (WEEKDAYS_X, "general"),
        (WEEKDAYS_Z, "general"),
        (REL_DAYS, "general"),
        (TIMES_OF_DAY, "general"),
        (CITIES, "general"),
        (NAMES, "general"),
    ):
        for token in sorted(group, key=len, reverse=True):
            pos = clean.find(token)
            if pos != -1 and not overlaps(pos, pos + len(token)):
                others = [x for x in group if x != token and x not in token and token not in x]
                if not others:
                    others = [x for x in group if x != token]
                if others:
                    slots.append((pos, pos + len(token), token, random.choice(others), kind))
                    matched_spans.append((pos, pos + len(token)))

    for m in CLOCK_RE.finditer(clean):
        orig = m.group(0)
        h = random.choice(CLOCK_HOURS)
        mins = random.choice(CLOCK_MINS)
        dist = f"{h}点{mins}"
        if dist != orig:
            slots.append((m.start(), m.end(), orig, dist, "numeric"))

    for m in NUM_CLF_RE.finditer(clean):
        # Skip ordinals like 第二天 / 第三条 so we don't produce 第两条 or drop 第
        if m.start() > 0 and clean[m.start() - 1] == "第":
            continue
        orig = m.group(0)
        num_part, unit = m.group(1), m.group(2)
        if num_part.isdigit():
            raw_v = int(num_part)
            delta = random.choice([-2, -1, 1, 2, 3])
            if unit == "月":
                cands = [m_v for m_v in range(1, 13) if m_v != raw_v]
                alt_num = str(random.choice(cands))
            else:
                alt_num = str(max(1, raw_v + delta))
        else:
            if unit == "月":
                month_words = ["一", "二", "三", "四", "五", "六", "七", "八", "九", "十", "十一", "十二"]
                alt_num = random.choice([x for x in month_words if x != num_part])
            else:
                alt_num = random.choice([x for x in NUM_WORDS if x != num_part])
        dist = f"{alt_num}{unit}"
        if dist != orig:
            slots.append((m.start(), m.end(), orig, dist, "numeric"))

    if not slots:
        return None
    return random.choice(slots)


def corrupt_repair(clean: str, add_lead_filler: bool = True) -> str | None:
    slot = find_repair_slot(clean)
    if slot is None:
        return None
    start, end, orig, dist, kind = slot
    marker = random.choice(REPAIR_MARKERS)
    is_num = kind == "numeric"
    copula = random.choice(["", "是", "应该是"]) if (is_num and random.random() < 0.45) else ""

    prefix = clean[:start]
    suffix = clean[end:]

    # Optionally prepend 我的/你的/公司的 to PLACES/APPS distractor for phrase-level repairs
    dist_surface = dist
    if kind == "place_app" and not prefix.endswith("的") and random.random() < 0.30:
        dist_surface = random.choice(["我的", "你的", "公司的"]) + dist

    use_anchor = False
    anchor = ""
    safe_1char_anchors = set("给发在到去约买订改换选找看开吃坐用问叫带送上下这")

    # Prefer explicit 2-char verb anchors (e.g., 发到/发给/约在/放在/改到/订在)
    matched_2v = next((v for v in ANCHOR_2CHAR_VERBS if prefix.endswith(v)), None)
    if matched_2v and random.random() < 0.85:
        anchor = matched_2v
        prefix = prefix[: -len(matched_2v)]
        use_anchor = True
    elif prefix:
        p_words = list(jieba.cut(prefix))
        if p_words and re.match(r"^[\u4e00-\u9fff]+$", p_words[-1]):
            cand_anchor = p_words[-1]
            rem_prefix = prefix[: len(prefix) - len(cand_anchor)]
            not_split = not (rem_prefix and rem_prefix[-1] in "0123456789零一二两三四五六七八九十小老大阿")
            valid_anchor = (len(cand_anchor) == 2) or (len(cand_anchor) == 1 and cand_anchor in safe_1char_anchors)
            if not_split and valid_anchor and random.random() < 0.60:
                anchor = cand_anchor
                prefix = rem_prefix
                use_anchor = True

    if use_anchor:
        noisy = f"{prefix}{anchor}{dist_surface}，{marker}，{anchor}{orig}{suffix}"
    else:
        noisy = f"{prefix}{dist_surface}，{marker}，{copula}{orig}{suffix}"

    if add_lead_filler and random.random() < 0.25:
        lead = random.choice(["嗯", "呃", "嗯那个", "呃那个"])
        noisy = _join_lead_filler(lead, noisy)
    return noisy


def corrupt_mixed(clean: str) -> str | None:
    """For clean sentences with >=30 content chars, stack repair -> (optional) stutter -> filler."""
    if len(content_string(clean)) < 30:
        return None
    s = corrupt_repair(clean, add_lead_filler=False)
    if s is None:
        return None
    if random.random() < 0.65:
        st = corrupt_stutter(s, protect_keep_spans=True)
        if st is not None:
            s = st
    s = corrupt_filler(s)
    return s if s != clean else None


def corrupt_homophone(
    clean: str,
    word_by_py: dict[tuple[int, tuple[str, ...]], list[tuple[str, int]]],
    char_by_py: dict[str, list[str]],
    word_freq: dict[str, int],
) -> str | None:
    """ASR-realistic homophone corruption using jieba POS tagging + 45% common word / 35% char / 20% fuzzy char."""
    tagged = list(pseg.cut(clean))
    cn_word = re.compile(r"^[\u4e00-\u9fff]{2,3}$")
    num_chars = set("零一二两三四五六七八九十百千万亿0123456789")

    candidates: list[int] = []
    for i, pair in enumerate(tagged):
        w, flag = pair.word, pair.flag
        if not cn_word.match(w):
            continue
        if w in HOMOPHONE_EXCLUDE_WORDS:
            continue
        if any(c in num_chars for c in w):
            continue
        if flag == "nr":
            continue
        if not flag.startswith(("n", "v", "a")):
            continue
        candidates.append(i)

    if not candidates:
        return None
    random.shuffle(candidates)

    words = [pair.word for pair in tagged]
    roll = random.random()
    if roll < 0.45:
        mode_order = ("word", "char", "fuzzy")
    elif roll < 0.80:
        mode_order = ("char", "word", "fuzzy")
    else:
        mode_order = ("fuzzy", "char", "word")

    for idx in candidates:
        w = words[idx]
        pys = tuple(lazy_pinyin(w, style=Style.NORMAL))
        if len(pys) != len(w):
            continue

        for mode in mode_order:
            if mode == "word":
                pool = word_by_py.get((len(w), pys), [])
                orig_freq = word_freq.get(w, 0)
                min_freq = max(10, int(orig_freq * 0.3))
                alts = [cand for cand, fr in pool if cand != w and fr >= min_freq]
                if alts:
                    new_words = list(words)
                    new_words[idx] = random.choice(alts[:10])
                    return "".join(new_words)
            elif mode == "char":
                positions = list(range(len(w)))
                random.shuffle(positions)
                for pos in positions:
                    ch = w[pos]
                    py = pys[pos]
                    alts_c = [c for c in char_by_py.get(py, []) if c != ch]
                    if alts_c:
                        new_w = w[:pos] + random.choice(alts_c[:12]) + w[pos + 1 :]
                        new_words = list(words)
                        new_words[idx] = new_w
                        return "".join(new_words)
            elif mode == "fuzzy":
                positions = list(range(len(w)))
                random.shuffle(positions)
                for pos in positions:
                    ch = w[pos]
                    f_pys = fuzzy_pinyin_variants(pys[pos])
                    random.shuffle(f_pys)
                    for fpy in f_pys:
                        alts_c = [c for c in char_by_py.get(fpy, []) if c != ch]
                        if alts_c:
                            new_w = w[:pos] + random.choice(alts_c[:10]) + w[pos + 1 :]
                            new_words = list(words)
                            new_words[idx] = new_w
                            return "".join(new_words)
    return None


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--clean", action="append", required=True, help="Clean sentences TSV (repeatable)")
    ap.add_argument("--eval-tsv", action="append", required=True, help="Eval TSV for leakage guard (repeatable)")
    ap.add_argument("--out-dir", required=True)
    ap.add_argument("--target", type=int, default=9000)
    ap.add_argument("--seed", type=int, default=2026)
    args = ap.parse_args()

    random.seed(args.seed)
    eval_exact: set[str] = set()
    eval_grams: list[set[str]] = []
    for tsv_str in args.eval_tsv:
        ex, gr = load_eval_ngrams(Path(tsv_str))
        eval_exact |= ex
        eval_grams.extend(gr)
        print(f"[gen_data] loaded {len(ex)} eval strings from {tsv_str}", flush=True)
    print(f"[gen_data] total leakage guard strings: {len(eval_exact)}", flush=True)

    raw_rows: list[tuple[str, str]] = []
    seen_clean: set[str] = set()
    dropped_leak = 0
    dropped_dup = 0
    for clean_str in args.clean:
        with Path(clean_str).open("r", encoding="utf-8") as f:
            for line in f:
                line = line.rstrip("\n")
                if not line or "\t" not in line:
                    continue
                topic, sent = line.split("\t", 1)
                if sent in seen_clean:
                    dropped_dup += 1
                    continue
                # Filter unnatural 4x identical chars (e.g. 好好好好/看看看看) while keeping 谢谢谢谢
                if re.search(r"([\u4e00-\u9fff])\1{3}", sent) and "谢谢谢谢" not in sent:
                    continue
                # Drop clean sentences that accidentally contain filler phrases ("就是说" / "然后呢")
                if "就是说" in sent or "然后呢" in sent:
                    continue
                cs = content_string(sent)
                if not cs or len(cs) < 6:
                    continue
                if cs in eval_exact:
                    dropped_leak += 1
                    continue
                g = ngrams3(cs)
                if any(jaccard(g, eg) > 0.5 for eg in eval_grams):
                    dropped_leak += 1
                    continue
                seen_clean.add(sent)
                raw_rows.append((topic, sent))

    print(
        f"[gen_data] clean sentences: kept={len(raw_rows)}, dropped_dup={dropped_dup}, dropped_for_leakage={dropped_leak}",
        flush=True,
    )
    word_by_py, char_by_py, word_freq = load_jieba_homophones()
    print(
        f"[gen_data] homophone index ready: {len(word_by_py)} word groups, {len(char_by_py)} char groups",
        flush=True,
    )

    # Split source sentences 95/5 FIRST so no clean target leaks across train/val
    random.shuffle(raw_rows)
    n_val_src = max(160, int(len(raw_rows) * 0.05))
    val_src = raw_rows[:n_val_src]
    train_src = raw_rows[n_val_src:]

    def build_split(sources: list[tuple[str, str]], target_count: int) -> list[dict]:
        # Target normalized weights (Round 2: stronger identity + keep incl. negation/redup, cleaner homophone)
        weights = {
            "filler": 22,
            "repair": 18,
            "homophone": 16,
            "stutter": 11,
            "identity": 17,
            "keep": 16,
            "mixed": 12,
        }
        w_sum = sum(weights.values())
        quotas = {k: max(1, round(target_count * v / w_sum)) for k, v in weights.items()}

        samples: list[dict] = []
        counts: dict[str, int] = defaultdict(int)
        seen_pairs: set[tuple[str, str]] = set()
        guard_rejected = 0

        def try_add(inp: str, out: str, typ: str, allow_punct_strip: bool = True) -> bool:
            nonlocal guard_rejected
            if allow_punct_strip:
                if typ not in ("identity", "keep") and random.random() < 0.4:
                    inp = strip_inner_punct(inp)
                elif typ == "identity" and random.random() < 0.25:
                    inp = strip_inner_punct(inp)
                elif typ == "keep" and random.random() < 0.15:
                    inp = strip_inner_punct(inp)
            pair = (inp, out)
            if pair in seen_pairs:
                return False
            acc, _ = guard_accept(inp, out)
            if acc is None:
                guard_rejected += 1
                return False
            seen_pairs.add(pair)
            samples.append({"input": inp, "output": out, "type": typ})
            counts[typ] += 1
            return True

        neg_keep_pool = [(t, s) for t, s in sources if NEGATION_STRONG_RE.search(s)]
        redup_keep_pool = [(t, s) for t, s in sources if REDUPLICATION_RE.search(s)]
        det_keep_pool = [(t, s) for t, s in sources if DETERMINER_RE.search(s) or RANHOU_CONJ_RE.search(s)]
        long_pool = [(t, s) for t, s in sources if len(content_string(s)) >= 30]
        qcmd_pool = [(t, s) for t, s in sources if t in QUESTION_OR_CMD_TOPICS]

        # Pass 1a: guarantee question/command identity + filler variants
        random.shuffle(qcmd_pool)
        for _, sent in qcmd_pool:
            if counts["identity"] < int(quotas["identity"] * 0.45):
                try_add(sent, sent, "identity")
            if counts["filler"] < int(quotas["filler"] * 0.25) and random.random() < 0.6:
                try_add(corrupt_filler(sent), sent, "filler")

        # Pass 1b: balanced keep hard negatives across (1) true negations, (2) polite/valid reduplications, (3) determiners + 然后
        def fill_keep_bucket(pool: list[tuple[str, str]], bucket_cap: int):
            added = 0
            for _pass in range(4):
                if added >= bucket_cap or counts["keep"] >= quotas["keep"]:
                    break
                order = list(pool)
                random.shuffle(order)
                for _, sent in order:
                    if added >= bucket_cap or counts["keep"] >= quotas["keep"]:
                        break
                    if _pass == 0 and try_add(sent, sent, "keep"):
                        added += 1
                    if added >= bucket_cap or counts["keep"] >= quotas["keep"]:
                        break
                    if random.random() < 0.6:
                        noisy = corrupt_filler(sent, safe_only=True)
                    else:
                        noisy = corrupt_stutter(sent, protect_keep_spans=True)
                        if noisy is None:
                            noisy = corrupt_filler(sent, safe_only=True)
                    if try_add(noisy, sent, "keep"):
                        added += 1

        fill_keep_bucket(neg_keep_pool, int(quotas["keep"] * 0.35))
        fill_keep_bucket(redup_keep_pool, int(quotas["keep"] * 0.30))
        fill_keep_bucket(det_keep_pool, quotas["keep"])

        # Pass 1c: mixed multi-noise long samples
        for _pass in range(8):
            if counts["mixed"] >= quotas["mixed"]:
                break
            random.shuffle(long_pool)
            for _, sent in long_pool:
                if counts["mixed"] >= quotas["mixed"]:
                    break
                noisy = corrupt_mixed(sent)
                if noisy is not None:
                    try_add(noisy, sent, "mixed")

        # Pass 2: fill remaining quotas per type cleanly
        generators = {
            "filler": lambda s: corrupt_filler(s),
            "repair": lambda s: corrupt_repair(s),
            "homophone": lambda s: corrupt_homophone(s, word_by_py, char_by_py, word_freq),
            "stutter": lambda s: corrupt_stutter(s),
            "identity": lambda s: s,
        }
        for typ, gen_fn in generators.items():
            for _pass in range(6):
                if counts[typ] >= quotas[typ]:
                    break
                order = list(sources)
                random.shuffle(order)
                for _, sent in order:
                    if counts[typ] >= quotas[typ]:
                        break
                    noisy = gen_fn(sent)
                    if noisy is not None:
                        try_add(noisy, sent, typ)

        random.shuffle(samples)
        print(
            f"[gen_data] split built: {len(samples)} samples (target={target_count}, guard_rejected={guard_rejected})",
            flush=True,
        )
        return samples

    val_target = max(300, int(args.target * 0.05))
    train_target = args.target - val_target
    train_samples = build_split(train_src, train_target)
    val_samples = build_split(val_src, val_target)

    out_dir = Path(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    for name, data in [("train.jsonl", train_samples), ("val.jsonl", val_samples)]:
        p = out_dir / name
        with p.open("w", encoding="utf-8") as f:
            for row in data:
                f.write(json.dumps(row, ensure_ascii=False) + "\n")

    all_types = ("filler", "repair", "homophone", "stutter", "identity", "keep", "mixed")
    by_type: dict[str, list[dict]] = defaultdict(list)
    for row in train_samples:
        by_type[row["type"]].append(row)
    val_by_type: dict[str, int] = defaultdict(int)
    for row in val_samples:
        val_by_type[row["type"]] += 1

    print("\n=== Train / Val Type Breakdown ===", flush=True)
    for t in all_types:
        print(f"  {t:10s}: train={len(by_type[t]):4d}  val={val_by_type[t]:3d}", flush=True)
    print(f"  TOTAL     : train={len(train_samples):4d}  val={len(val_samples):3d}", flush=True)

    stats = {
        "clean_kept": len(raw_rows),
        "dropped_dup": dropped_dup,
        "dropped_leak": dropped_leak,
        "train_total": len(train_samples),
        "val_total": len(val_samples),
        "train_by_type": {t: len(by_type[t]) for t in all_types},
        "val_by_type": {t: val_by_type[t] for t in all_types},
        "seed": args.seed,
    }
    (out_dir / "dataset_stats.json").write_text(
        json.dumps(stats, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )

    print("\n=== Random Sample Audit (8 per type) ===", flush=True)
    for t in all_types:
        print(f"\n--- {t} ---", flush=True)
        for s in random.sample(by_type[t], min(8, len(by_type[t]))):
            print(f"  IN : {s['input']}", flush=True)
            print(f"  OUT: {s['output']}", flush=True)


if __name__ == "__main__":
    main()
