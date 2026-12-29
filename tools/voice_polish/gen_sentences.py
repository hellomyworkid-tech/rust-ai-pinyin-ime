#!/usr/bin/env python3
"""Generate >=2500 diverse clean spoken-Chinese sentences using local MLX Qwen3-4B-Instruct."""
import argparse
import os
import random
import re
import sys
import time
from pathlib import Path

os.environ.setdefault("HF_HUB_OFFLINE", "1")

import mlx.core as mx
import mlx_lm
from mlx_lm.sample_utils import make_sampler

TOPICS_V1 = [
    ("工作沟通", "给同事发微信同步任务进度、催交付、对齐细节"),
    ("会议安排", "约会议时间、改会议室、通知参会人和议程"),
    ("项目排期", "讨论版本上线时间、测试回归、风险和延期"),
    ("外卖点餐", "跟朋友或同事商量吃什么、点外卖、备注口味"),
    ("网购快递", "查物流、催发货、退换货、签收快递"),
    ("家庭琐事", "和家人商量买菜、做饭、交水电费、修家电"),
    ("接送孩子", "学校通知、兴趣班时间、作业辅导、周末亲子活动"),
    ("交通出行", "打车、地铁换乘、高铁航班、堵车、约见面地点"),
    ("医疗健康", "挂号、看病复诊、买药、体检报告、提醒作息"),
    ("学习考试", "复习计划、背单词、论文修改、网课和考试安排"),
    ("编程开发", "讨论写代码、PR review、修 bug、merge 分支、deploy 上线、调 API"),
    ("运维测试", "服务器告警、看日志、压测、Docker 容器、发版回滚、CI 流水线"),
    ("移动端开发", "讨论 iOS/Android 适配、Xcode 编译、TestFlight 打包、内存优化、UI 布局"),
    ("财务报销", "开增值税发票、填报销单、走审批、核对合同金额和付款日期"),
    ("客服售后", "向客服反馈商品破损、保修、退款进度、预约师傅上门"),
    ("朋友闲聊", "约饭看电影、吐槽日常、推荐好物、聊近况"),
    ("日程提醒", "包含具体日期、星期、时刻、人数、楼层房间号或金额的口头备忘"),
    ("出差商旅", "订机票酒店、行程变更、机场接人、客户拜访安排"),
    ("租房买房", "看房时间、和中介房东沟通租金、水电网、物业维修"),
    ("运动健身", "约打羽毛球跑步、健身房私教课、控制饮食"),
    ("旅游攻略", "订景区门票、排几天行程、天气穿搭、酒店位置"),
    ("宠物日常", "带猫狗打疫苗、买猫粮狗粮、寄养、预约宠物医院"),
    ("汽车保养", "预约 4S 店保养、洗车换胎、续车险、违章缴费"),
    ("银行理财", "转账限额、信用卡还款日、定期存款、房贷利率"),
    ("行政人事", "请年假调休、领办公用品、新员工入职、团建报名"),
    ("商务谈判", "客户报价、折扣条件、合同条款修改、交付周期"),
    ("产品需求", "评审 PRD、画原型、埋点统计、AB 测试、用户反馈"),
    ("设计沟通", "改海报配色、字体大小、切图导出、Figma 标注"),
    ("电商运营", "大促活动排期、直播脚本、优惠券设置、库存补货"),
    ("餐饮聚会", "订餐厅包间、统计人数忌口、改时间、AA 结账"),
    ("数码产品", "买手机电脑配件、系统升级、续航发热、以旧换新"),
    ("房产装修", "瓷砖橱柜定制、水电改造验收、家具送货安装"),
    ("长句叙述", "用 35 到 65 字完整交代一件事的背景、时间安排和注意事项"),
    ("日常短句", "8 到 20 字简洁直接的口语消息，包含时间地点或人名"),
    ("否定与纠偏语句", "自然包含「不是……是……」「不对」「不要」「别」「没」的正常中文句子"),
    ("向助手提问", "日常询问天气、路线、时间、常识、建议、价格等问句，带问号"),
    ("向助手问技术问题", "询问编程、手机设置、Excel 公式、命令用法等问句，带问号"),
    ("向助手下写作指令", "让助手帮忙写邮件、起草通知、改简历、润色文案、总结要点的祈使句"),
    ("向助手下工具指令", "让助手翻译句子、算账、列清单、定闹钟、讲笑话、查信息的指令句"),
    ("口语叠词与指示词", "自然包含「那个」「这个」「看看」「试试」「研究研究」「谢谢」「刚刚」的正常句子"),
]

TOPICS_V2 = [
    ("指示词限定语", "自然使用「那个/这个+名词」作实义限定（如那个方案、那个合同、这个接口、那个快递、这个耳机、那个包、那家店），不要当作口头禅"),
    ("礼貌与合法叠词", "自然包含「谢谢谢谢」「好的好的」「对对对」「看看」「试试」「研究研究」「慢慢」「刚刚」「聊聊」「想想」「好好」等合法口语叠词"),
    ("发送放置约见", "自然使用「发到/发给/放在/约在/改到/订在/转给/存在」搭配具体地点、微信群、钉钉群、飞书群、邮箱、前台、共享盘、咖啡店或餐厅名"),
    ("多分句长叙述", "45 到 80 字、包含 3 到 4 个分句的完整日常或工作叙述，自然带有上午/下午/晚上、星期、具体时间、数字和人名"),
    ("带疑问词的问句", "自然包含「在哪」「多少钱」「怎么走」「几点」「哪一个」「多少」「几楼」等疑问词的日常或出行问句，句尾带问号"),
    ("连接词叙述", "自然使用「然后」「所以」「但是」「就是」「而且」连接前后两件事的流畅口语句，不要使用「然后呢」"),
    ("专有名词与生僻实词", "自然包含常见品牌、公司、医院、地名、产品型号或少见但常用的行业实词的日常口语句，表达准确自然"),
    ("中英混排技术口语", "研发、产品、测试、设计日常微信口语，自然夹杂英文术语（如 PR、API、bug、issue、Docker、Figma、merge、build、review、deploy、sprint、log 等）"),
]

TOPICS_V2_NEG = [
    ("真否定与判断句", "自然包含「不对」「不对，」「方向不对」「他说的不对」「方案不对」「统计口径不对」「错了，」「不是……是……」「不要」「别」「没有」的正常中文评价或否定句，绝对不是说话人中途改口"),
    ("礼貌叠词与口语保真", "自然包含「谢谢谢谢」「好的好的」「对对对」「没问题没问题」「研究研究」「看看」「试试」「慢慢」「刚刚」的日常客套或沟通句"),
    ("中英混排短句与常见词", "10 到 40 字的职场/日常短句，自然使用「开个 sync/review 会」「提个 PR」「改个 bug」「发个议程」「控脂」等准确表达，不要书面腔"),
]

TOPICS_BY_SET = {
    "v1": TOPICS_V1,
    "v2": TOPICS_V2,
    "v2_neg": TOPICS_V2_NEG,
}

CN_RE = re.compile(r"[\u4e00-\u9fff]")
NUM_PREFIX_RE = re.compile(r"^\s*(?:\d+[\.、\)）]\s*|[-*•·]\s*|第[一二三四五六七八九十\d]+条[:：]?\s*)")
QUOTE_WRAP_RE = re.compile(r"^[「“\"『](.+)[」”\"』]$")


def clean_line(raw: str, allow_negation_comma: bool = False) -> str:
    s = raw.strip()
    if not s:
        return ""
    s = NUM_PREFIX_RE.sub("", s).strip()
    m = QUOTE_WRAP_RE.match(s)
    if m:
        s = m.group(1).strip()
    # Skip meta lines or headings
    if any(k in s for k in ("以下是", "好的，", "当然可以", "```", "示例", "注：", "说明：")):
        return ""
    # Strip trailing notes in parentheses if suspicious
    s = re.sub(r"\s+", " ", s)
    if not CN_RE.search(s):
        return ""
    # Content length 6..110 (allow 45-80 char multi-clause sentences)
    if len(s) < 6 or len(s) > 110:
        return ""
    # Reject accidental filler / self-repair markers so clean base stays clean
    bad_markers = [
        "嗯那个", "呃那个", "啊那个", "嗯，", "呃，", "然后呢", "就是说",
        "不对不对", "哦不是", "啊不是", "哦不对", "不是不是", "说错了，", "讲错了",
        "我我", "你你", "这个这个",
    ]
    if not allow_negation_comma:
        bad_markers.append("不对，")
    if any(bad in s for bad in bad_markers):
        return ""
    # Drop unnatural 4x identical chars except 谢谢谢谢
    if re.search(r"([\u4e00-\u9fff])\1{3}", s) and "谢谢谢谢" not in s:
        return ""
    return s


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--model", default="mlx-community/Qwen3-4B-Instruct-2507-4bit")
    ap.add_argument("--topic-set", choices=["v1", "v2", "v2_neg"], default="v1")
    ap.add_argument("--target", type=int, default=2600)
    ap.add_argument("--out", required=True)
    ap.add_argument("--seed", type=int, default=42)
    ap.add_argument("--start-seed", type=int, default=None)
    args = ap.parse_args()

    effective_seed = args.start_seed if args.start_seed is not None else args.seed
    random.seed(effective_seed)
    mx.random.seed(effective_seed)
    topics = TOPICS_BY_SET[args.topic_set]
    t0 = time.time()
    print(
        f"[gen_sentences] loading {args.model} (topic_set={args.topic_set}, seed={effective_seed}, HF_HUB_OFFLINE={os.environ.get('HF_HUB_OFFLINE')})...",
        flush=True,
    )
    try:
        model, tokenizer = mlx_lm.load(args.model)
    except Exception as e:
        print(f"[gen_sentences] offline load failed ({e}), retrying online...", flush=True)
        os.environ["HF_HUB_OFFLINE"] = "0"
        model, tokenizer = mlx_lm.load(args.model)
    print(f"[gen_sentences] loaded in {time.time() - t0:.1f}s", flush=True)

    out_path = Path(args.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)

    seen: set[str] = set()
    rows: list[tuple[str, str]] = []  # (topic, sentence)
    sampler = make_sampler(temp=0.9, top_p=0.95)

    round_idx = 0
    max_rounds = max(240, args.target // 5)
    while len(rows) < args.target and round_idx < max_rounds:
        topic, desc = topics[round_idx % len(topics)]
        round_idx += 1
        if args.topic_set in ("v2", "v2_neg"):
            len_hint = "45 到 80 字" if topic == "多分句长叙述" else "10 到 60 字"
            user_msg = (
                f"请围绕「{topic}」（{desc}），生成 20 条像微信语音转文字后的自然中文口语句子。\n"
                f"要求：\n"
                f"1. 每条 {len_hint}，自然日常口语，不要书面官腔，标点正确；\n"
                f"2. 每行只写一条句子，不要编号、不要引号、不要分类标题、不要解释；\n"
                f"3. 句子必须干净流畅，绝对不要包含「嗯、呃、啊、额、就是说、然后呢、怎么说呢」等口头禅，也不要有结巴或中途改口；\n"
                f"4. 严格体现当前主题特征，20 条之间场景、主语和句式尽量多样不重复。"
            )
        else:
            user_msg = (
                f"请围绕「{topic}」（{desc}），生成 20 条像微信语音转文字后的自然中文口语句子。\n"
                f"要求：\n"
                f"1. 每条 8 到 60 字，自然日常口语，不要书面官腔，标点正确；\n"
                f"2. 每行只写一条句子，不要编号、不要引号、不要分类标题、不要解释；\n"
                f"3. 句子干净流畅，不要包含「嗯、呃、那个」等口头禅或改口；\n"
                f"4. 多用具体的时间、星期、数字、人名、地点或常见词，20 条之间尽量不要重复句式。"
            )
        messages = [
            {"role": "system", "content": "你是中文语音语料生成助手，只输出符合要求的句子列表，每行一条。"},
            {"role": "user", "content": user_msg},
        ]
        prompt = tokenizer.apply_chat_template(messages, tokenize=False, add_generation_prompt=True)
        resp = mlx_lm.generate(
            model,
            tokenizer,
            prompt=prompt,
            max_tokens=900,
            sampler=sampler,
            verbose=False,
        )
        # Strip any accidental think block
        resp = re.sub(r"<think>.*?</think>", "", resp, flags=re.S)
        allow_neg = topic in ("真否定与判断句", "否定与纠偏语句")
        added = 0
        for line in resp.splitlines():
            s = clean_line(line, allow_negation_comma=allow_neg)
            if s and s not in seen:
                seen.add(s)
                rows.append((topic, s))
                added += 1
        if round_idx % 10 == 0 or len(rows) >= args.target:
            elapsed = time.time() - t0
            print(
                f"[gen_sentences] round={round_idx} topic={topic} +{added} total={len(rows)}/{args.target} elapsed={elapsed:.1f}s",
                flush=True,
            )

    with out_path.open("w", encoding="utf-8") as f:
        for topic, s in rows:
            f.write(f"{topic}\t{s}\n")
    print(f"[gen_sentences] DONE: wrote {len(rows)} unique sentences to {out_path} in {time.time() - t0:.1f}s", flush=True)


if __name__ == "__main__":
    main()
