#!/usr/bin/env python3
"""生成中英混输准确度正式基准（全拼 + 自然码双拼两列，几百条）。

口径：
- gold（sentence 列）先定稿：人工设计的中文骨架 × 英文词/缩写/数字组合，
  覆盖纯英文词、单/多英文词混输、专有名词、版本数字、长句、带上下文等场景。
  不按引擎输出筛选或修改 gold。
- pinyin 列：中文段用 pypinyin 逐字转全拼，英文/数字段原样（按键为小写字母）；
  与 gold 一一对应。
- zrm 列：由 pinyin 列按 crates/ime-core/src/shuangpin.rs 的 ZIRANMA 表逐音节编码，
  英文/数字段原样；与 pinyin 列严格等价（同一串音节、同一段字面）。
- 双拼表与 ZIRANMA 保持一致，生成后由 gen_mixed_bench_zrm 引擎工具复核，
  确保 zrm 列与引擎 ZIRANMA.encode 逐字节一致。

TSV 列与 nova-eval.tsv / rust-replay 对齐：
  id  split  domain  sentence  zrm  pinyin  context
用法：
  python3 scripts/gen_mixed_bench.py
"""
from pypinyin import lazy_pinyin, Style
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "data" / "eval" / "mixed_bench.tsv"

# 自然码键位表（逐字抄自 crates/ime-core/src/shuangpin.rs ZIRANMA）
ZIRANMA = {
    'a':'a','o':'o','e':'e','i':'i','u':'u','v':'v',
    'ai':'l','ei':'z','ao':'k','ou':'b','er':'r',
    'an':'j','en':'f','ang':'h','eng':'g',
    'ia':'w','ie':'x','iao':'c','iu':'q','ian':'m',
    'in':'n','iang':'d','ing':'y','iong':'s','ong':'s',
    'ua':'w','uo':'o','uai':'y','ui':'v','uan':'r',
    'un':'p','uang':'d','ue':'t','ve':'t','van':'r','vn':'p',
}
ZH, CH, SH = 'v', 'i', 'u'
ZERO_FINALS = {'a','ai','an','ang','ao','e','ei','en','eng','er','o','ou'}
INITIALS = set('bpmfdtnlgkhjqxrzcsyw')


def canonical(s):
    return {'lue':'lve','nue':'nve'}.get(s, s)


def split_initial(s):
    for pre in ('zh','ch','sh'):
        if s.startswith(pre):
            return pre, s[len(pre):]
    if s and s[0] in INITIALS:
        return s[0], s[1:]
    return '', s


def encode_zrm(syl):
    syl = canonical(syl)
    ini, fin = split_initial(syl)
    if ini == '':
        if fin in ZERO_FINALS:
            if len(fin) == 2:
                return fin[0] + fin[1]
            return fin[0] + ZIRANMA.get(fin, '?')
        return ZIRANMA.get(fin, '?') * 2
    k1 = ZH if ini == 'zh' else CH if ini == 'ch' else SH if ini == 'sh' else ini
    if fin not in ZIRANMA:
        return '?' + k1
    return k1 + ZIRANMA[fin]


def key_of_ascii(seg):
    """英文/数字段的按键：去掉空格，字母转小写，数字保留。"""
    return ''.join(c.lower() for c in seg if not c.isspace())


def is_ascii_seg(s):
    return all(ord(c) < 128 for c in s)


def is_hanzi(c):
    return '\u4e00' <= c <= '\u9fff'


def build_codes(gold):
    """返回 (pinyin_keys, zrm_keys)。逐字符分组：连续汉字按音节转拼音/双拼，ASCII 段原样。"""
    py, zrm = [], []
    parts = []
    i = 0
    n = len(gold)
    while i < n:
        c = gold[i]
        if is_hanzi(c):
            j = i
            while j < n and is_hanzi(gold[j]):
                j += 1
            # 连续汉字块交给 pypinyin 按词组切分读音（多音字更准）
            for s in lazy_pinyin(gold[i:j], style=Style.NORMAL):
                s = s.replace('ü', 'v')
                py.append(s)
                zrm.append(encode_zrm(s))
                parts.append(s)
            i = j
        else:
            j = i
            while j < n and not is_hanzi(gold[j]):
                j += 1
            seg = gold[i:j]
            # 只保留字母/数字段（跳过空格与标点），编码为按键
            if all(ch.isascii() and ch.isalnum() for ch in seg):
                k = key_of_ascii(seg)
                py.append(k)
                zrm.append(k)
                parts.append(k)
            i = j
    return ''.join(py), ''.join(zrm), parts


# ---------------------------------------------------------------------------
# 语料：英文词表（含规范大小写、缩写、专有名词、带数字）
# ---------------------------------------------------------------------------
PLAIN_WORDS = [
    "CPU", "GPU", "API", "SQL", "CSS", "HTML", "PDF", "PPT", "CD", "DVD",
    "USB", "JSON", "XML", "HTTP", "HTTPS", "TCP", "IP", "DNS", "VPN", "AI",
    "OK", "App", "bug", "demo", "email", "WiFi", "VIP", "DNA", "CPU", "RAM",
    "SSD", "UI", "UX", "ID", "URL", "APK", "SDK", "CLI", "GUI", "OS",
    "Git", "Docker", "React", "Vue", "Rust", "Python", "Java", "Linux",
    "Redis", "MySQL", "Nginx", "Excel", "Word", "Office", "Zoom", "Mac",
    "iPhone", "iPad", "Android", "Windows", "Chrome", "Firefox", "Node",
    "TypeScript", "JavaScript", "GitHub", "GitLab", "OpenAI", "ChatGPT",
    "Copilot", "TensorFlow", "PyTorch", "CUDA", "OpenCV", "Figma", "Notion",
    "Slack", "Discord", "Telegram", "Spotify", "Netflix", "TikTok", "YouTube",
    "Google", "Amazon", "Apple", "Microsoft", "Meta", "Tesla", "NVIDIA", "AMD",
    "Intel", "Qualcomm", "BMW", "IKEA", "Starbucks", "Nike", "Adidas",
    "opensource", "backend", "frontend", "database", "server", "client",
    "kernel", "compiler", "runtime", "algorithm", "framework", "library",
    "package", "module", "interface", "function", "variable", "pointer",
    "thread", "process", "memory", "cache", "buffer", "socket", "token",
    "prompt", "model", "dataset", "benchmark", "pipeline", "deploy", "commit",
    "branch", "merge", "rebase", "pull", "push", "build", "release", "test",
    "debug", "refactor", "review", "issue", "ticket", "sprint", "standup",
    "hello", "world", "thanks", "sorry", "please", "yeah", "nice", "cool",
    "good", "bad", "top", "vip", "logo", "banner", "header", "footer",
    "menu", "button", "input", "output", "table", "chart", "report", "slide",
]

# 骨架：{E} 为英文词槽位，其余为中文（读音由 pypinyin 生成）
SINGLE_SLOT = [
    "这个{E}怎么用", "我在学{E}", "查一下{E}", "帮我看一下{E}",
    "这台电脑的{E}", "这块显卡的{E}", "这个{E}有点问题", "这个{E}很好用",
    "这个{E}需要更新", "这个{E}配置不对", "这个{E}下好了吗", "这个{E}打不开",
    "我用的是{E}", "他推荐用{E}", "我们公司用{E}", "项目里用了{E}",
    "请先安装{E}", "把{E}打开", "把{E}关掉", "重启一下{E}",
    "这个{E}太慢了", "这个{E}占内存", "检查一下{E}", "卸载掉{E}",
    "这个{E}是哪个版本", "新版{E}发布了", "{E}的文档在哪", "{E}支持中文吗",
    "用{E}写一个", "用{E}来实现", "换成{E}试试", "升级到{E}",
    "这个{E}报错了", "{E}跑不起来", "{E}需要联网吗", "{E}免费吗",
    "我买了{E}", "新买的{E}", "这个{E}多少钱", "{E}在哪里买",
    "今天学了{E}", "明天讲{E}", "先看看{E}", "再试试{E}",
    "这个{E}不错", "这个{E}真香", "这个{E}挺好", "这个{E}有点难",
    "你用过{E}吗", "你知道{E}吗", "推荐一个{E}", "找个{E}",
    "帮我装{E}", "帮我查{E}", "帮我改{E}", "帮我发{E}",
    "代码里有个{E}", "这里有个{E}", "加了{E}", "去掉{E}",
    "备份到{E}", "导出成{E}", "导入{E}", "同步到{E}",
    "连接{E}", "断开{E}", "登录{E}", "退出{E}",
    "这个{E}是什么", "那个{E}呢", "{E}和这个一样吗", "{E}区别在哪",
]

# 双槽位骨架（真·中英混输，两个英文词 + 中文）
TWO_SLOT = [
    "用{E1}写{E2}", "在{E1}上跑{E2}", "把{E1}导入{E2}", "从{E1}导出{E2}",
    "{E1}和{E2}哪个好用", "先装{E1}再装{E2}", "{E1}比{E2}快",
    "用{E1}替代{E2}", "{E1}连不上{E2}", "把{E1}发给{E2}",
    "这个{E1}支持{E2}吗", "{E1}里怎么调{E2}", "{E1}和{E2}都装了",
    "今天用{E1}做了个{E2}", "我拿{E1}打开{E2}", "{E1}需要{E2}吗",
    "从{E1}迁移到{E2}", "{E1}能读{E2}吗", "配置{E1}和{E2}",
    "{E1}的{E2}在哪", "用{E1}查{E2}", "在{E1}里搜{E2}",
    "把{E1}改成{E2}", "{E1}升级后{E2}没了", "一边{E1}一边{E2}",
    "不是{E1}就是{E2}", "除了{E1}还有{E2}", "{E1}配{E2}一起用",
]

# 手写长句（多段英文、数字版本、上下文、真实表达）
LONG_CASES = [
    ("", "我在用Rust写API", "mixed"),
    ("", "这个bug很难修复", "mixed"),
    ("", "去GitHub下载opensource项目", "mixed"),
    ("", "做一个PPT演示", "mixed"),
    ("", "打开Excel表格", "mixed"),
    ("", "我在学Python编程", "mixed"),
    ("", "先打开WiFi设置", "mixed"),
    ("", "读取JSON文件", "mixed"),
    ("", "调用API接口", "mixed"),
    ("", "给他发一个email", "mixed"),
    ("", "这段Python代码", "mixed"),
    ("", "这个bug很难修", "mixed"),
    ("", "用Docker部署一个Nginx服务", "mixed"),
    ("", "前端用React后端用Rust", "mixed"),
    ("", "把PDF转换成Word发给我", "mixed"),
    ("", "Python3.11装好了吗", "mixed"),
    ("", "显卡是NVIDIARTX4090", "mixed"),
    ("", "手机连的是WiFi6", "mixed"),
    ("", "这个需求要提个issue", "mixed"),
    ("", "先commit再push到GitHub", "mixed"),
    ("", "数据库用的是MySQL不是Redis", "mixed"),
    ("", "查一下CPU和GPU的温度", "mixed"),
    ("", "用ChatGPT帮我改这段prompt", "mixed"),
    ("", "把这段JavaScript改成TypeScript", "mixed"),
    ("", "新装的Ubuntu跑不起来CUDA", "mixed"),
    ("", "我在看OpenAI的API文档", "mixed"),
    ("", "这个App支持iOS和Android", "mixed"),
    ("", "用Figma画了个logo", "mixed"),
    ("", "会议在Zoom上开", "mixed"),
    ("", "把文件同步到GitHub和Notion", "mixed"),
    ("", "这个bug在Windows上复现不了", "mixed"),
    ("", "Chrome和Firefox都试过了", "mixed"),
    ("", "升级到Rust1.75后编译报错", "mixed"),
    ("", "这个Excel表格里有CPU的数据", "mixed"),
    ("", "帮我看下这段SQL有没有问题", "mixed"),
    ("", "用Python读JSON再写Excel", "mixed"),
    ("", "服务器IP是192.168.1.1", "mixed"),
    ("", "开通VIP才能用这个功能", "mixed"),
    ("", "这个PPT里要放几张chart", "mixed"),
    ("", "用Git管理代码用GitHub备份", "mixed"),
    ("", "查一下HTTP和HTTPS的区别", "mixed"),
    ("", "今天提了个PRreview了一下", "mixed"),
    ("", "把demo部署到服务器上", "mixed"),
    ("", "这个token过期了重新生成", "mixed"),
    ("", "用Docker起一个Redis容器", "mixed"),
    ("", "前端框架换成Vue试试", "mixed"),
    ("", "下了个PDF没打开", "mixed"),
    ("", "这个API返回的是JSON", "mixed"),
    ("", "Mac上装个Docker有点卡", "mixed"),
    ("", "用VSCode写Rust挺顺手", "mixed"),
    ("", "这段代码里有个nullptr", "mixed"),
    ("", "把log打到console里", "mixed"),
    ("", "这个feature下个版本上", "mixed"),
    ("", "配置一下DNS和VPN", "mixed"),
    ("", "用TensorFlow还是PyTorch", "mixed"),
    ("", "查一下这个commit改了什么", "mixed"),
    ("", "把branch合并到main", "mixed"),
    ("", "这个package太大了", "mixed"),
    ("", "安装Node和npm", "mixed"),
    ("", "用curl调一下这个API", "mixed"),
    ("", "这个error看不懂", "mixed"),
    ("", "帮我看一下这段HTML", "mixed"),
    ("", "把CSS调一下", "mixed"),
    ("", "用GitHubActions做CI", "mixed"),
    ("", "下载了个APK装到手机上", "mixed"),
    ("", "用ChatGPT写了个demo", "mixed"),
    ("", "这个model跑得有点慢", "mixed"),
    ("", "把dataset分成train和test", "mixed"),
    ("", "这个benchmark分数不错", "mixed"),
    ("", "用Python做数据分析", "mixed"),
    ("", "给我发个email确认一下", "mixed"),
    ("", "明天用Zoom开个会", "mixed"),
    ("", "这个slide帮我改改", "mixed"),
    ("", "把报告导出成PDF", "mixed"),
    ("", "查一下这个IP是谁的", "mixed"),
    ("", "用WiFi传文件太慢了", "mixed"),
    ("", "手机是iPhone15", "mixed"),
    ("", "买了台MacBookPro", "mixed"),
    ("", "这个bug我复现了", "mixed"),
    ("", "先把代码push上去", "mixed"),
    ("", "用Redis做缓存", "mixed"),
    ("", "这个接口走的是HTTPS", "mixed"),
    ("", "把配置写进JSON文件", "mixed"),
    ("", "这个版本支持Linux和Mac", "mixed"),
    ("", "前端用TypeScript重写了", "mixed"),
    ("", "用OpenCV处理图片", "mixed"),
    ("", "查一下这个SDK的用法", "mixed"),
    ("", "这个library文档不全", "mixed"),
    ("", "把UI改成深色模式", "mixed"),
    ("", "用Figma做了个原型", "mixed"),
    ("", "这个token不够用了", "mixed"),
    ("", "用Nginx做反向代理", "mixed"),
    ("", "今天学了个新algorithm", "mixed"),
    ("", "用Rust重写这个module", "mixed"),
    ("", "把log级别调成debug", "mixed"),
    ("", "这个feature开关在哪", "mixed"),
    ("", "用GitHub存代码", "mixed"),
    ("", "这个issue还没关", "mixed"),
    ("", "提了个PR等review", "mixed"),
    ("", "用dockercompose起服务", "mixed"),
    ("", "这个bug跟上次那个一样", "mixed"),
]

# 带上下文的用例：上下文能帮模型选对同音字/英文段
CONTEXT_CASES = [
    ("查一下", "CPU", "ctx"),
    ("我最近在学", "Python", "ctx"),
    ("这个项目是用", "Rust", "ctx"),
    ("我们公司用的是", "Docker", "ctx"),
    ("前端框架用的是", "React", "ctx"),
    ("手机上的", "App", "ctx"),
    ("代码里有一个", "bug", "ctx"),
    ("缓存用的是", "Redis", "ctx"),
    ("后端提供的", "API", "ctx"),
    ("这块显卡的", "GPU", "ctx"),
    ("数据库查询用的是", "SQL", "ctx"),
    ("网页的样式用", "CSS", "ctx"),
    ("请把文件导出成", "PDF", "ctx"),
    ("明天开会要用的", "PPT", "ctx"),
    ("他开的是", "BMW", "ctx"),
    ("处理器是", "Intel", "ctx"),
    ("人工智能的英文缩写是", "AI", "ctx"),
    ("我觉得", "ok", "ctx"),
    ("帮我看一下", "CPU", "ctx"),
    ("这台电脑的", "CPU", "ctx"),
    ("把数据导入", "Excel", "ctx"),
    ("插到", "USB接口", "ctx"),
    ("写一个", "HTML页面", "ctx"),
    ("这块显卡的", "GPU性能", "ctx"),
    ("开通", "VIP用户", "ctx"),
    ("去做", "DNA检测", "ctx"),
    ("我们", "用zoom开会", "ctx"),
    ("新买的", "Mac电脑", "ctx"),
    ("今天", "学了一下Python", "ctx"),
    ("先", "打开WiFi", "ctx"),
    ("请把", "PDF发给我", "ctx"),
    ("这个", "App很好用", "ctx"),
    ("读取", "JSON文件", "ctx"),
    ("调用", "API接口", "ctx"),
    ("给他", "发一个email", "ctx"),
    ("这段", "Python代码", "ctx"),
    ("做一个", "PPT演示", "ctx"),
    ("打开", "Excel表格", "ctx"),
    ("我在学", "Python编程", "ctx"),
    ("先", "打开WiFi设置", "ctx"),
]


def main():
    rows = []  # (domain, gold, context)
    seen = set()

    def add(domain, gold, context=""):
        gold = gold.strip()
        key = (context, gold)
        if key in seen:
            return
        seen.add(key)
        rows.append((domain, gold, context))

    # 1. 手写长句
    for ctx, gold, dom in LONG_CASES:
        add(dom, gold, ctx)

    # 2. 带上下文
    for ctx, gold, dom in CONTEXT_CASES:
        add(dom, gold, ctx)

    # 3. 单槽位骨架 × 英文词（均匀轮转，控制规模）
    n = 0
    for i, skel in enumerate(SINGLE_SLOT):
        for j in range(3):
            w = PLAIN_WORDS[(i * 3 + j) % len(PLAIN_WORDS)]
            add("single", skel.replace("{E}", w))
            n += 1

    # 4. 双槽位骨架 × 英文词对
    for i, skel in enumerate(TWO_SLOT):
        for j in range(3):
            w1 = PLAIN_WORDS[(i * 5 + j * 2) % len(PLAIN_WORDS)]
            w2 = PLAIN_WORDS[(i * 7 + j * 3 + 11) % len(PLAIN_WORDS)]
            if w1 == w2:
                continue
            add("two", skel.replace("{E1}", w1).replace("{E2}", w2))

    # 生成编码并校验
    bad = []
    out_lines = ["id\tsplit\tdomain\tsentence\tzrm\tpinyin\tcontext"]
    for idx, (domain, gold, context) in enumerate(rows, 1):
        py, zrm, parts = build_codes(gold)
        if '?' in zrm or any(not p for p in parts):
            bad.append((idx, gold, parts))
            continue
        out_lines.append(f"{idx}\tmixed_bench\t{domain}\t{gold}\t{zrm}\t{py}\t{context}")

    OUT.parent.mkdir(parents=True, exist_ok=True)
    with OUT.open("w", encoding="utf-8", newline="\n") as f:
        f.write("\n".join(out_lines) + "\n")
    print(f"写入 {OUT}: {len(out_lines)-1} 条（{len(rows)} 候选，{len(bad)} 条编码失败）")
    if bad:
        print("编码失败样例：")
        for idx, gold, parts in bad[:10]:
            print(f"  {idx} {gold} -> {parts}")


if __name__ == "__main__":
    main()
