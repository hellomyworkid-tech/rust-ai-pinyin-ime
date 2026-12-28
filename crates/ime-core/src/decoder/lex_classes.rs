//! 汉语封闭类词性判定、量词/助词/动宾结构与离合词形态学辅助

use crate::lattice::{EdgeKind, LatticeEdge};
use ime_lexicon::CompiledLexicon;

#[inline]
pub(super) fn is_pivot_or_prep_char(c: char) -> bool {
    matches!(
        c,
        '让' | '把' | '被' | '给' | '叫' | '请' | '帮' | '带' | '送' | '陪' | '跟' | '和' | '对'
            | '向' | '为' | '替' | '使' | '令'
    )
}

/// 判断单字是否为现代汉语常见语法虚词/代词/介词/助词/方位词（在长句中合法独立成段，享有低步长 1.75 而非 3.25 孤立单字税）。
/// 注意：口语单字疑问词（如「咋/啥」）刻意不列入本表——它们在搭配支撑时通过 `paid_isolated_char_tax` 统一退税，
/// 防止无条件免税在长句中诱发误切或关闭双单字强搭配退税（例如 `他+咋+发火了` 保护）。
#[inline]
pub(super) fn is_common_sentence_particle(ch: &str) -> bool {
    matches!(
        ch,
        "的" | "了" | "在" | "是" | "有" | "和" | "与" | "或" | "但" | "而" | "并" | "把" | "被"
            | "给" | "让" | "向" | "从" | "到" | "对" | "于" | "上" | "下" | "中" | "里"
            | "内" | "外" | "前" | "后" | "不" | "没" | "很" | "更" | "最" | "也" | "都"
            | "就" | "才" | "又" | "再" | "还" | "吗" | "呢" | "吧" | "啊" | "呀" | "着"
            | "过" | "得" | "地" | "我" | "你" | "他" | "她" | "它" | "这" | "那" | "哪"
            | "谁" | "个" | "去" | "来" | "看" | "说" | "做" | "用" | "能" | "会" | "要"
            | "想" | "多" | "少" | "大" | "小" | "好" | "新" | "老" | "高" | "低"
    )
}

/// 单字边是否背负了孤立单字碎片税（3.25 而非虚词步长 1.75）。
/// 所有结构退税路径（双单字搭配退税、离合动宾退税、中心语素动宾退税）统一调用本函数，
/// 与 `step_transition_penalty` 保持单一真相源，杜绝规则漂移。
#[inline]
pub(super) fn paid_isolated_char_tax(edge: &LatticeEdge) -> bool {
    edge.kind == EdgeKind::ChineseChar && !is_common_sentence_particle(&edge.text)
}

/// 句末远距离 O…V 统计呼应（规则 `1c`）是否允许该单字作为实义动词参与统计核验（与步长税解耦）。
#[inline]
pub(super) fn is_ov_echo_content_verb(ch: &str) -> bool {
    !is_common_sentence_particle(ch)
}

/// 仅在句末或分句尾合法的语气助词，绝不作为独立单字领起多音节句子（如 `*吗+烦死了`、`*吧+...`、`*呢+...`）
#[inline]
pub(super) fn is_clause_final_modal_particle(ch: &str) -> bool {
    matches!(ch, "吗" | "呢" | "吧" | "啦" | "嘛" | "呗")
}

/// 需依附前词的结构/动态助词，在无上文句首时不作为独立单字享受虚词步长折扣（如 `*了+...`、`*的+...`）
#[inline]
pub(super) fn is_post_head_particle(ch: &str) -> bool {
    matches!(ch, "的" | "了" | "着" | "过" | "地" | "得")
}

/// 判断前词是否为现代汉语「指代/数词/动词 + 量词」短语（如「这个」「这只」「这把」「那头」「一根」「换个」「三斤」），
/// 以生成式封闭类规则替代枚举表，自动覆盖全部指示词/数词 × 封闭量词组合。
#[inline]
pub fn is_classifier_phrase(w: &str) -> bool {
    let mut chars = w.chars();
    let (Some(first), Some(last), None) = (chars.next(), chars.next(), chars.next()) else {
        return matches!(w, "另一个" | "多半个") || is_numeral_measure_phrase(w);
    };
    if last == '个' && !matches!(w, "各个" | "挨个" | "逐个" | "真个" | "高个" | "大个" | "小个" | "矮个") {
        return true;
    }
    let is_det_prefix = matches!(
        first,
        '这' | '那' | '哪' | '每' | '某' | '各' | '上' | '下' | '前' | '后' | '同' | '单' | '首' | '好' | '另'
    ) || crate::lattice::is_pure_numeral_char(first);
    if is_det_prefix
        && matches!(
            last,
            '个' | '些' | '种' | '类' | '件' | '条' | '段' | '句' | '篇' | '页' | '行' | '项'
                | '次' | '场' | '套' | '批' | '群' | '位' | '家' | '版' | '张' | '本' | '块'
                | '台' | '部' | '首' | '座' | '层' | '间' | '只' | '头' | '匹' | '把' | '根'
                | '棵' | '朵' | '颗' | '辆' | '栋' | '瓶' | '杯' | '碗' | '盒' | '箱' | '袋'
                | '包' | '双' | '对' | '份' | '扇' | '艘' | '架' | '粒' | '滴' | '趟' | '班'
        )
    {
        return true;
    }
    is_numeral_measure_phrase(w)
}

/// 判断是否为预组的「数词 + 实体度量/容器/个体量词」短语（如「三斤」「三亩」「四瓶」「两箱」「五盒」「两辆」「三张」）
#[inline]
pub(super) fn is_numeral_measure_phrase(w: &str) -> bool {
    let Some(last_c) = w.chars().next_back() else {
        return false;
    };
    let prefix = &w[..w.len() - last_c.len_utf8()];
    !prefix.is_empty()
        && is_chinese_numeral_word(prefix)
        && matches!(
            last_c,
            '斤' | '两' | '克' | '吨' | '亩' | '升' | '尺' | '寸' | '丈' | '瓶' | '杯' | '碗'
                | '盘' | '盒' | '箱' | '袋' | '包' | '桶' | '罐' | '双' | '套' | '台' | '辆'
                | '本' | '篇' | '张' | '条' | '件' | '栋' | '座' | '间' | '棵' | '朵' | '颗'
                | '粒' | '滴' | '只' | '匹' | '艘' | '架' | '扇'
        )
}

/// 判断单字是否为不能跟在「这个/一个/那个」等量词短语后面的文言代词、语气词、连词、介词、粘着语素或纯动量词/度量词（如 `*这个此`、`*这个次`、`*这个子`、`*一个之`、`*那个着`）
#[inline]
pub fn is_ungrammatical_after_classifier(ch: &str) -> bool {
    matches!(
        ch,
        "此" | "之" | "乎" | "者" | "也" | "矣" | "焉" | "哉" | "着" | "了" | "过" | "吗"
            | "呢" | "吧" | "啊" | "呀" | "和" | "与" | "或" | "及" | "而" | "且" | "但"
            | "却" | "虽" | "若" | "如" | "因" | "以" | "于" | "由" | "从" | "自" | "向"
            | "往" | "在" | "再" | "又" | "都" | "就" | "才" | "还" | "更" | "最" | "很"
            | "太" | "不" | "没" | "未" | "非" | "勿" | "莫" | "是" | "有" | "被" | "把"
            | "给" | "让" | "我" | "你" | "他" | "她" | "它" | "咱" | "谁" | "这" | "那"
            | "哪" | "次" | "回" | "趟" | "遍" | "番" | "顿" | "阵" | "元" | "斤" | "吨"
            | "米" | "尺" | "寸" | "亩" | "升" | "岁" | "倍" | "成" | "只" | "匹" | "辆"
            | "艘" | "栋" | "扇" | "双" | "子" | "办" | "半" | "越" | "约" | "动" | "懂"
            | "曾" | "据" | "断" | "接" | "提" | "体"
    )
}

/// 判断多字词是否为封闭类非名词性功能词（副词、助动词、否定/范围复合成分、人称/疑问代词、连词）：
/// 此类词绝不能充当「数词 + 量词 + 中心名词」构式中的被修饰名词中心语（如杜绝 `*四粒+好像`、`*四粒+都很`、`*四粒+好像要`、`*三个+已经`、`*两块+可以` 误拿量名加成）。
#[inline]
pub fn is_non_nominal_function_or_modal_word(w: &str) -> bool {
    if is_prepredicate_modifier_adverb(w) {
        return true;
    }
    if matches!(
        w,
        "好像" | "似乎" | "仿佛" | "大概" | "也许" | "恐怕" | "多半" | "难道" | "简直" | "几乎"
            | "差点" | "居然" | "竟然" | "果然" | "幸亏" | "偏偏" | "明明" | "到底" | "究竟"
            | "正在" | "将要" | "马上" | "立刻" | "赶紧" | "赶快" | "一定" | "肯定" | "必须"
            | "务必" | "尽量" | "千万" | "一起" | "一同" | "一共" | "总共" | "至少" | "至多"
            | "最多" | "最少" | "可以" | "能够" | "应该" | "应当" | "需要" | "愿意" | "打算"
            | "准备" | "可能" | "我们" | "你们" | "他们" | "她们" | "它们" | "咱们" | "自己"
            | "大家" | "怎么" | "怎样" | "如何" | "何必" | "为什么" | "如果" | "假如" | "要是"
            | "虽然" | "尽管" | "因为" | "所以" | "而且" | "并且" | "或者" | "不过" | "但是"
            | "可是" | "然而" | "否则" | "除非" | "只要" | "只有" | "无论" | "不管" | "不论"
            | "没有" | "没法" | "不是" | "不用" | "不必" | "一般" | "基本" | "通常" | "其实"
            | "本来" | "的确" | "确实" | "反正" | "最好" | "只好" | "只能" | "还是" | "就是"
            | "也是" | "都是" | "算是"
    ) {
        return true;
    }
    let is_adv_or_neg_prefix = |c: char| {
        matches!(
            c,
            '不' | '没' | '别' | '都' | '也' | '还' | '又' | '再' | '就' | '才' | '只' | '总'
                | '全' | '很' | '太' | '更' | '最' | '挺' | '蛮' | '真' | '超'
        )
    };
    let is_modal_or_deg_tail = |c: char| {
        matches!(
            c,
            '要' | '想' | '能' | '会' | '敢' | '肯' | '愿' | '该' | '得' | '去' | '来' | '到'
                | '在' | '是' | '有' | '让' | '把' | '被' | '给' | '很' | '太' | '更' | '最'
                | '挺' | '都' | '也' | '还' | '不' | '没'
        )
    };
    let mut it = w.chars();
    match (it.next(), it.next(), it.next(), it.next()) {
        // 组合式 2 字「副词/否定 + 助动词/程度/范围副词」（如 `都很`、`也很`、`都要`、`不想`、`不能`、`全都`、`太不`、`真会`）
        (Some(h), Some(t), None, None) => {
            is_adv_or_neg_prefix(h)
                && is_modal_or_deg_tail(t)
                && !matches!(
                    w,
                    "都市" | "都城" | "都会" | "都督" | "全能" | "全会" | "总会" | "真是"
                        | "真好" | "实在" | "存在" | "所在"
                )
        }
        // 组合式 3 字「副词1 + 非名词功能词2」（如 `都不想`、`都可以`、`都必须`、`也都要`）
        // 或「非名词功能词2 + 助动词/副词1」（如 `好像要`、`好像都`、`可能要`、`一定要`、`不想让`、`不要让`）
        (Some(c1), Some(c2), Some(c3), None) => {
            let tail2 = &w[c1.len_utf8()..];
            let head2 = &w[..c1.len_utf8() + c2.len_utf8()];
            (is_adv_or_neg_prefix(c1) && is_non_nominal_function_or_modal_word(tail2))
                || (is_modal_or_deg_tail(c3) && is_non_nominal_function_or_modal_word(head2))
        }
        // 组合式 4 字「非名词功能词2 + 非名词功能词2」（如 `好像可以`、`可能都要`、`好像需要`、`似乎可以`、`应该可以`）
        (Some(c1), Some(c2), Some(_), Some(_)) if it.next().is_none() => {
            let mid = c1.len_utf8() + c2.len_utf8();
            is_non_nominal_function_or_modal_word(&w[..mid])
                && is_non_nominal_function_or_modal_word(&w[mid..])
        }
        _ => false,
    }
}

/// 判断分词块是否可在主语/话题与谓词之间充当纯状语/情态/否定/范围桥接成分（支持 1~3 字，供话题-谓词相干性穿透）
#[inline]
pub(super) fn is_prepredicate_bridge_segment(w: &str) -> bool {
    matches!(
        w,
        "不" | "没" | "别" | "都" | "也" | "还" | "又" | "再" | "就" | "才" | "只" | "总" | "全"
            | "要" | "想" | "能" | "会" | "敢" | "肯" | "愿" | "该" | "得" | "很" | "太" | "更"
            | "最" | "挺" | "真" | "是"
    ) || is_non_nominal_function_or_modal_word(w)
}

/// 判断单字是否为现代汉语常见可受量词修饰的单音节可数名词（如「这个词」「这个人」「这件事」「加个群」「换个字」）
#[inline]
pub fn is_countable_single_noun(ch: &str) -> bool {
    matches!(
        ch,
        "词" | "字" | "人" | "事" | "点" | "月" | "年" | "周" | "天" | "夜" | "国" | "家"
            | "店" | "厂" | "校" | "院" | "馆" | "站" | "局" | "处" | "科" | "室" | "部"
            | "群" | "班" | "队" | "组" | "团" | "会" | "社" | "党" | "派" | "省" | "市"
            | "县" | "区" | "镇" | "乡" | "村" | "州" | "岛" | "山" | "河" | "湖" | "海"
            | "版" | "包" | "表" | "库" | "键" | "页" | "行" | "列" | "项" | "段" | "句"
            | "章" | "节" | "篇" | "册" | "卷" | "本" | "书" | "题" | "课" | "图" | "画"
            | "歌" | "曲" | "片" | "剧" | "戏" | "号" | "码" | "名" | "姓" | "数" | "值"
            | "率" | "度" | "量" | "步" | "招" | "法" | "方" | "式" | "面" | "边" | "角"
            | "端" | "侧" | "头" | "尾" | "底" | "顶" | "心" | "口" | "眼" | "手" | "脚"
            | "腿" | "脸" | "嘴" | "耳" | "鼻" | "位" | "座" | "间" | "层" | "楼" | "门"
            | "窗" | "墙" | "房" | "屋" | "洞" | "坑" | "沟" | "槽" | "孔" | "盒" | "箱"
            | "袋" | "瓶" | "杯" | "盘" | "碗" | "锅" | "盆" | "桶" | "罐" | "球" | "车"
            | "船" | "机" | "灯" | "钟" | "镜" | "床" | "桌" | "椅" | "柜" | "架" | "菜"
            | "饭" | "汤" | "果" | "瓜" | "蛋" | "肉" | "鱼" | "鸟" | "猫" | "狗" | "马"
            | "牛" | "羊" | "猪" | "鸡" | "虫" | "花" | "草" | "树" | "木" | "叶" | "根"
            | "星" | "云" | "风" | "雨" | "雷" | "电" | "火" | "水" | "土" | "石" | "金"
            | "银" | "铜" | "铁" | "钢" | "网" | "线" | "绳" | "带" | "链" | "环" | "圈"
            | "弯" | "折" | "扣" | "结" | "印" | "痕" | "疤" | "病" | "症" | "癌" | "瘤"
            | "药" | "针" | "刀" | "枪" | "剑" | "炮" | "弹" | "箭" | "盾" | "牌" | "旗"
            | "徽" | "票" | "券" | "卡" | "证" | "照" | "信" | "件" | "帖" | "榜" | "单"
            | "档" | "案" | "例" | "谜" | "梦" | "愿" | "福" | "祸" | "灾" | "难" | "劫"
            | "关" | "坎" | "鬼" | "神" | "仙" | "妖" | "魔" | "怪" | "佛" | "王" | "帝"
            | "皇" | "官" | "将" | "兵" | "贼" | "敌" | "友" | "客" | "主" | "徒" | "师"
            | "匠" | "医" | "生" | "员"
    )
}

#[inline]
pub(super) fn is_chinese_numeral_word(w: &str) -> bool {
    !w.is_empty() && w.chars().all(crate::lattice::is_pure_numeral_char)
}

#[inline]
pub(super) fn is_multi_char_unit_word(w: &str) -> bool {
    matches!(
        w,
        "平方" | "平方米" | "平米" | "平方公里" | "平方千米" | "平方厘米" | "平方毫米"
            | "平方分米" | "平方英尺" | "平方英寸" | "平方英里" | "平方公尺" | "平方公分"
            | "立方" | "立方米" | "立方厘米" | "立方毫米" | "公里" | "千米" | "厘米" | "毫米"
            | "分米" | "微米" | "纳米" | "海里" | "英里" | "英尺" | "英寸" | "公尺" | "公分"
            | "光年" | "公顷" | "公斤" | "千克" | "毫克" | "微克" | "克拉" | "毫升" | "千升"
            | "加仑" | "盎司" | "小时" | "钟头" | "分钟" | "毫秒" | "微秒" | "星期" | "礼拜"
            | "个月" | "周年" | "世纪" | "季度" | "辈子" | "昼夜" | "块钱" | "毛钱" | "分钱"
            | "万元" | "千元" | "百元" | "亿元" | "美元" | "欧元" | "日元" | "港币" | "英镑"
            | "韩元" | "千瓦" | "兆瓦" | "吉瓦" | "毫安" | "赫兹" | "分贝" | "摄氏度" | "华氏度"
            | "百分点" | "成新" | "个人"
    )
}

#[inline]
pub(super) fn is_strict_unit_word(w: &str) -> bool {
    matches!(
        w,
        "平方" | "平方米" | "平米" | "平方公里" | "平方千米" | "平方厘米" | "平方毫米"
            | "平方分米" | "立方" | "立方米" | "公里" | "千米" | "厘米" | "毫米" | "分米"
            | "公斤" | "千克" | "毫克" | "公顷" | "毫升" | "块钱" | "毛钱" | "分钱" | "千瓦"
            | "兆瓦" | "赫兹" | "摄氏度" | "百分点"
    )
}

#[inline]
pub(super) fn is_single_char_measure_word(w: &str) -> bool {
    matches!(
        w,
        "词" | "字" | "页" | "行" | "列" | "项" | "段" | "句" | "章" | "节" | "篇" | "条"
            | "件" | "次" | "回" | "场" | "遍" | "趟" | "步" | "招" | "层" | "楼" | "门"
            | "间" | "位" | "名" | "家" | "人" | "天" | "月" | "年" | "周" | "岁" | "代"
            | "点" | "分" | "秒" | "倍" | "元" | "块" | "斤" | "米" | "度" | "级" | "等"
            | "类" | "种" | "样" | "款" | "版" | "期" | "届" | "批" | "群" | "组" | "队"
            | "班" | "套" | "份" | "本" | "部" | "台" | "辆" | "座" | "张" | "颗" | "关"
            | "轮" | "波" | "站" | "课" | "题" | "幕" | "集" | "亩" | "克" | "吨" | "升"
            | "寸" | "尺" | "毛" | "角" | "成" | "折" | "平" | "坪" | "栋" | "号" | "室"
            | "厅" | "卫" | "只" | "双" | "对" | "包" | "盒" | "箱" | "瓶" | "杯" | "碗"
            | "盘"
    )
}

#[inline]
pub(super) fn is_aspectual_preverb_adverb(w: &str) -> bool {
    matches!(
        w,
        "刚" | "刚刚" | "先" | "快" | "已经" | "已" | "终于" | "总算" | "还没"
    )
}

#[inline]
pub(super) fn is_telic_action_verb(w: &str) -> bool {
    matches!(
        w,
        "收拾" | "整理" | "处理" | "讨论" | "编译" | "构建" | "部署" | "测试" | "调试"
            | "排查" | "修改" | "优化" | "重构" | "检查" | "核对" | "统计" | "汇报"
            | "沟通" | "准备" | "研究" | "复习" | "预习" | "洗漱" | "洗澡" | "洗碗"
            | "洗衣" | "做饭" | "打扫" | "清洁" | "消毒" | "装修" | "搬家" | "打包"
            | "发货" | "派送" | "审批" | "报销" | "结算" | "对账" | "盘点" | "清点"
            | "录入" | "备份" | "更新" | "升级" | "安装" | "下载" | "上传" | "导出"
            | "导入" | "打印" | "复印" | "扫描" | "录制" | "剪辑" | "渲染" | "修图"
            | "排版" | "校对" | "翻译" | "阅读" | "交代" | "安排" | "布置" | "分配"
            | "协调" | "解决" | "回复" | "填写" | "签署" | "办理"
    )
}

/// 数据驱动判定 2 字中文词是否为现代汉语动作/处置动词（零硬编码穷举）：
/// 直接在零拷贝百万级统计 Bigram 表中验证该词是否带动作体/连词或结果补语搭配
/// （前接 `并/已/已经/正在/重新/自动` 或后接 `完/成`，并保留既有核心动词兜底）。
pub(super) fn is_attested_action_verb(lexicon: &CompiledLexicon, w: &str) -> bool {
    if is_telic_action_verb(w) {
        return true;
    }
    if w.is_ascii() || w.chars().count() != 2 || lexicon.bigram_count() == 0 {
        return false;
    }
    if w.starts_with(['不', '没', '很', '太', '更', '最', '非', '无']) {
        return false;
    }
    const PRE_VERB_PROBES: [&str; 6] = ["并", "已", "已经", "正在", "重新", "自动"];
    PRE_VERB_PROBES
        .iter()
        .any(|p| lexicon.bigram_bonus(p, w) >= 0.85)
        || lexicon.bigram_bonus(w, "完") >= 0.90
}

/// 数据驱动判定 2 字词是否带显式动结完结搭配（可后接结果补语「完 / 完了」而不与时间副词「晚 / 晚了」冲突，
/// 如区分 `编译/安装/配置/处理/保存 + 完了` 与瞬时/时间动词 `起床/睡觉/出发/到达/发现 + 晚了`、状态变化动词 `变异成`、名词 `天气好/效果好`）。
pub(super) fn is_telic_resultative_verb(lexicon: &CompiledLexicon, w: &str) -> bool {
    if is_telic_action_verb(w) {
        return true;
    }
    if w.is_ascii() || w.chars().count() != 2 || lexicon.bigram_count() == 0 {
        return false;
    }
    if w.starts_with(['不', '没', '很', '太', '更', '最', '非', '无']) {
        return false;
    }
    if lexicon.bigram_bonus(w, "晚") >= 0.85 {
        return false;
    }
    if lexicon.bigram_bonus(w, "完") >= 0.90 {
        return true;
    }
    const PRE_VERB_PROBES: [&str; 6] = ["并", "已", "已经", "正在", "重新", "自动"];
    lexicon.bigram_bonus(w, "成") >= 0.90
        && PRE_VERB_PROBES
            .iter()
            .any(|p| lexicon.bigram_bonus(p, w) >= 0.85)
}

/// 离合动宾（吃饭/睡觉/开会/洗澡/看书）：词库 Bigram 里有「V完/V好/V了 + N」的拆开形式，结果补语应插在中间，不应后接
pub(super) fn is_separable_vo(lexicon: &CompiledLexicon, w: &str) -> bool {
    let cs: Vec<char> = w.chars().collect();
    if cs.len() != 2 {
        return false;
    }
    let (v, n) = (cs[0].to_string(), cs[1].to_string());
    ["完", "好", "了"]
        .iter()
        .any(|m| lexicon.bigram_bonus(&format!("{v}{m}"), &n) >= 1.0)
}

#[inline]
pub(super) fn is_preverb_conj_or_aspect_char(w: &str) -> bool {
    matches!(
        w,
        "并" | "刚" | "先" | "已" | "快" | "又" | "还" | "都" | "也" | "就" | "才"
    )
}

#[inline]
pub(super) fn is_place_or_play_prefix(w: &str) -> bool {
    matches!(
        w,
        "出去" | "出来" | "回来" | "过来" | "过去" | "下去" | "上去" | "进来" | "一起"
            | "一块" | "好好" | "陪你" | "带你" | "找你" | "到处" | "四处" | "怎么"
            | "这么" | "那么" | "很好" | "喜欢" | "开始" | "继续" | "公园" | "海边"
            | "家里" | "外面" | "游乐"
    ) || w.ends_with(['园', '院', '馆', '店', '场', '校', '家', '边', '外', '里'])
}


#[inline]
pub(super) fn is_vo_head_verb_char(c: char) -> bool {
    matches!(
        c,
        '付' | '交' | '缴' | '补' | '退' | '免' | '扣' | '欠' | '收' | '省' | '垫' | '还'
            | '借' | '结' | '续' | '花' | '报' | '逃' | '出' | '算' | '查' | '核' | '办'
            | '换' | '领' | '买' | '卖' | '订' | '取' | '刷' | '充' | '销' | '检' | '验'
    )
}

/// 判断 2~4 字中文词是否为现代汉语「右向中心语」纯名词性费用/票据/证件/卡税款复合词
/// （如 `快递费`/`手续费`/`运费`/`房租`/`车票`/`发票`/`身份证`/`银行卡`/`增值税`/`尾款`），
/// 严格排除同尾字的动词性动宾词（如 `免费`/`收费`/`退费`/`交费`/`保证`/`认证`/`出租`/`刷卡`/`付款`）
/// 与量词/指示词组合（如 `这款`/`一款`/`新款`/`第一款`），返回其右向中心语素字。
pub(super) fn pure_billing_or_doc_noun_head(w: &str) -> Option<char> {
    let chars: Vec<char> = w.chars().collect();
    let len = chars.len();
    if !(2..=4).contains(&len) || chars.iter().any(|c| c.is_ascii()) {
        return None;
    }
    let first = chars[0];
    if matches!(
        first,
        '不' | '没' | '无' | '非' | '很' | '更' | '最' | '太' | '也' | '都' | '已' | '正'
            | '在' | '再' | '又' | '还' | '就' | '才' | '为' | '以' | '与' | '和' | '及'
            | '并' | '乱' | '应' | '可' | '要' | '能' | '会' | '有' | '是' | '这' | '那'
            | '哪' | '每' | '各' | '某' | '此' | '该' | '一' | '两' | '二' | '三' | '四'
            | '五' | '六' | '七' | '八' | '九' | '十' | '几' | '多' | '少' | '全' | '半'
            | '零' | '第'
    ) {
        return None;
    }
    let head = chars[len - 1];
    let prev = chars[len - 2];
    let ok = match head {
        '费' => {
            if len == 2 {
                !matches!(
                    prev,
                    '免' | '消' | '收' | '浪' | '缴' | '花' | '付' | '计' | '交' | '耗' | '续'
                        | '退' | '扣' | '欠' | '白' | '枉' | '补' | '省' | '垫' | '报' | '逃'
                        | '取' | '汇' | '租' | '辞' | '破' | '徒' | '费' | '自'
                )
            } else {
                !matches!(
                    &w[w.len() - prev.len_utf8() - head.len_utf8()..],
                    "免费" | "收费" | "消费" | "浪费" | "耗费" | "白费" | "枉费"
                ) && !["完全", "提供", "铺张", "人均", "促进"]
                    .iter()
                    .any(|p| w.starts_with(p))
            }
        }
        '票' => {
            if len == 2 {
                !matches!(
                    prev,
                    '投' | '订' | '购' | '售' | '选' | '退' | '得' | '出' | '买' | '开' | '送'
                        | '补' | '检' | '免' | '逃' | '卖' | '查' | '验' | '换' | '领' | '取'
                        | '撕' | '抢' | '囤'
                )
            } else {
                !matches!(
                    &w[w.len() - prev.len_utf8() - head.len_utf8()..],
                    "投票" | "送票" | "抢票" | "检票" | "退票" | "买票" | "卖票" | "出票"
                        | "开票" | "订票" | "购票" | "售票" | "补票" | "选票" | "得票"
                ) && !matches!(first, '买' | '卖' | '退' | '订' | '补' | '开' | '发' | '代' | '免')
            }
        }
        '证' => {
            if len == 2 {
                matches!(prev, '签' | '凭' | '权' | '牌' | '票' | '单')
            } else {
                !matches!(
                    &w[w.len() - prev.len_utf8() - head.len_utf8()..],
                    "保证" | "认证" | "验证" | "论证" | "公证" | "见证" | "听证" | "考证"
                        | "辩证" | "印证" | "查证" | "举证" | "质证" | "实证" | "取证"
                        | "办证" | "领证" | "换证" | "发证"
                )
            }
        }
        '卡' => {
            if len == 2 {
                !matches!(
                    prev,
                    '刷' | '制' | '发' | '持' | '插' | '打' | '读' | '办' | '补' | '充' | '取'
                        | '开' | '挂' | '销' | '退' | '换' | '领' | '消' | '锁' | '剪' | '绑'
                        | '解' | '卡' | '千'
                )
            } else {
                !matches!(
                    &w[w.len() - prev.len_utf8() - head.len_utf8()..],
                    "刷卡" | "打卡" | "发卡" | "办卡" | "补卡" | "开卡" | "充卡" | "插卡"
                        | "读卡" | "持卡" | "制卡" | "斯卡" | "兰卡"
                )
            }
        }
        '税' => {
            if len == 2 {
                !matches!(
                    prev,
                    '纳' | '征' | '免' | '退' | '含' | '涉' | '办' | '避' | '缴' | '减' | '漏'
                        | '保' | '偷' | '报' | '欠' | '交' | '逃' | '扣' | '补' | '上' | '收'
                        | '抵' | '核' | '查' | '完' | '抗'
                )
            } else {
                !matches!(
                    &w[w.len() - prev.len_utf8() - head.len_utf8()..],
                    "纳税" | "退税" | "免税" | "含税" | "交税" | "缴税" | "报税" | "避税"
                        | "偷税" | "漏税" | "逃税" | "减税" | "征税" | "扣税" | "补税"
                        | "欠税" | "收税" | "办税"
                )
            }
        }
        '租' => {
            if len == 2 {
                matches!(prev, '房' | '月' | '地' | '日' | '年' | '车' | '店' | '场' | '摊' | '柜' | '仓' | '铺')
            } else {
                matches!(
                    &w[w.len() - prev.len_utf8() - head.len_utf8()..],
                    "房租" | "月租" | "地租" | "年租" | "车租" | "店租"
                )
            }
        }
        '款' => {
            if len == 2 {
                !matches!(
                    prev,
                    '新' | '老' | '旧' | '同' | '首' | '本' | '大' | '小' | '高' | '低' | '热'
                        | '爆' | '经' | '贷' | '存' | '罚' | '汇' | '付' | '捐' | '借' | '还'
                        | '收' | '拨' | '退' | '欠' | '取' | '交' | '缴' | '扣' | '打' | '放'
                        | '垫' | '赔' | '催' | '追' | '筹' | '募' | '提' | '结' | '划' | '补'
                        | '落' | '条' | '前' | '后' | '上' | '下'
                )
            } else {
                !matches!(
                    &w[w.len() - prev.len_utf8() - head.len_utf8()..],
                    "条款" | "贷款" | "存款" | "罚款" | "汇款" | "付款" | "捐款" | "借款"
                        | "还款" | "收款" | "退款" | "欠款" | "拨款" | "取款"
                )
            }
        }
        _ => false,
    };
    ok.then_some(head)
}

#[inline]
pub(super) fn lookup_two_char_word_cost(
    lexicon: &CompiledLexicon,
    c1: char,
    s1: &str,
    c2: char,
    s2: &str,
) -> Option<f32> {
    let syl_trie = lexicon.syllable_trie();
    let nd1 = syl_trie.advance_node(0, s1)?;
    let nd_sep = syl_trie.advance_node(nd1, "'")?;
    let nd2 = syl_trie.advance_node(nd_sep, s2)?;
    let target_len = c1.len_utf8() + c2.len_utf8();
    for id in syl_trie.exact_entries(nd2) {
        let entry = lexicon.entry(id);
        let et = entry.text();
        if et.len() == target_len && et.starts_with(c1) && et.ends_with(c2) {
            return Some(entry.cost());
        }
    }
    None
}

/// 词库驱动的汉语正序动宾中心语素泛化校验（`V + [X + H]`，如 `补+快递费`、`付+快递费`、`交/缴+快递费`、
/// `免+快递费`、`退+快递费`、`扣+快递费`、`欠+物业费`、`省+运费`、`垫+快递费`、`补+房租`、`补+身份证`、`补+银行卡`）：
///
/// 零硬编码短语表，直接在零拷贝词库 Trie 上做三层验证：
/// 1. 直接中心语素动宾词 `V + H`（如 `付费`/`交费`/`缴费`/`免费`/`退费`/`扣费`/`欠费`/`补票`/`补卡`/`补税`/`办证`）；
/// 2. 复合轻动词省并桥接 `V + LV` ∧ `LV + H`（如 `补交`∧`交费`/`交租`、`补办`∧`办证`/`办卡`、`垫付`∧`付费`/`付款`）；
/// 3. 金额类上位词桥接 `V + 钱`（如 `省钱` → `省+运费/快递费/手续费/房租`）。
///
/// 验证通过时返回该动词在宾语中心语素条件下的校准条件代价 `cond_v_cost`（用于贝叶斯 PMI 抵扣稀有动词的一元词频税）。
pub(crate) fn head_morpheme_vo_support(
    lexicon: &CompiledLexicon,
    v_char: char,
    v_syl: &str,
    obj_text: &str,
    obj_code_key: &str,
) -> Option<f32> {
    if v_syl.is_empty() || !is_vo_head_verb_char(v_char) {
        return None;
    }
    let head = pure_billing_or_doc_noun_head(obj_text)?;
    if head == v_char {
        return None;
    }
    let clean_code = obj_code_key.trim_matches('\'');
    let obj_char_cnt = obj_text.chars().count();
    let mut syl_cnt = 0usize;
    let mut head_syl = "";
    for s in clean_code.split('\'') {
        if !s.is_empty() {
            syl_cnt += 1;
            head_syl = s;
        }
    }
    if syl_cnt != obj_char_cnt || head_syl.is_empty() {
        return None;
    }

    // 1) 直接中心语素动宾词 `V + H`（如 付费/交费/缴费/免费/退费/扣费/欠费/补票/补卡/补税/办证/换证/刷卡）
    if let Some(c) = lookup_two_char_word_cost(lexicon, v_char, v_syl, head, head_syl) {
        if c < 14.2 {
            return Some(7.35);
        }
    }

    // 2) 复合轻动词省并桥接 `V + LV` ∧ `LV + H`（如 补交+交费→补快递费、补交+交租→补房租、补办+办证→补身份证、垫付+付费→垫快递费）
    if matches!(
        v_char,
        '补' | '垫' | '免' | '欠' | '扣' | '续' | '换' | '交' | '缴' | '收'
    ) {
        const LIGHT_VERBS: [(char, &str); 5] = [
            ('交', "jiao"),
            ('缴', "jiao"),
            ('付', "fu"),
            ('办', "ban"),
            ('领', "ling"),
        ];
        for (lv_char, lv_syl) in LIGHT_VERBS {
            if lv_char == v_char {
                continue;
            }
            if lookup_two_char_word_cost(lexicon, v_char, v_syl, lv_char, lv_syl)
                .is_some_and(|c| c < 13.6)
                && lookup_two_char_word_cost(lexicon, lv_char, lv_syl, head, head_syl)
                    .is_some_and(|c| c < 14.0)
            {
                return Some(7.75);
            }
        }
    }

    // 3) 金额上位词桥接 `V + 钱` → 费用/租/税/款（如 省钱 → 省运费/省快递费/省手续费，垫钱 → 垫房租）
    if matches!(head, '费' | '租' | '税' | '款')
        && lookup_two_char_word_cost(lexicon, v_char, v_syl, '钱', "qian")
            .is_some_and(|c| c < 12.6)
    {
        return Some(7.75);
    }

    None
}

#[inline]
pub(crate) fn is_separable_vo_verb_char(c: char) -> bool {
    matches!(
        c,
        '交' | '缴' | '报' | '退' | '免' | '逃' | '补' | '付' | '收' | '汇' | '贷' | '存'
            | '取' | '还' | '借' | '赚' | '挣' | '赔' | '亏' | '花' | '省' | '罚' | '捐'
            | '充' | '续' | '欠' | '请' | '休' | '放' | '开' | '散' | '聚' | '赴' | '上'
            | '下' | '加' | '值' | '排' | '插' | '签' | '写' | '填' | '辞' | '离' | '结'
            | '求' | '订' | '办' | '领' | '挂' | '销' | '买' | '卖' | '打' | '刷' | '发'
            | '验' | '洗' | '泡' | '冲' | '睡' | '理' | '烫' | '染' | '剪' | '跑' | '跳'
            | '唱' | '游' | '吵' | '帮' | '吃' | '受' | '生' | '出' | '回' | '入' | '毕'
            | '创' | '停' | '超' | '租' | '住' | '搬' | '投' | '检' | '记' | '算' | '对'
            | '转' | '坐' | '乘' | '骑' | '赶'
    )
}

#[inline]
pub(super) fn is_separable_vo_object_char(c: char) -> bool {
    matches!(
        c,
        '税' | '费' | '款' | '钱' | '账' | '单' | '票' | '价' | '货' | '假' | '班' | '会'
            | '课' | '学' | '业' | '职' | '差' | '婚' | '礼' | '澡' | '觉' | '脸' | '头'
            | '发' | '牙' | '步' | '舞' | '歌' | '泳' | '球' | '牌' | '架' | '警' | '名'
            | '号' | '队' | '卡' | '字' | '约' | '证' | '险' | '车' | '房' | '院' | '门'
            | '国' | '忙' | '亏' | '当' | '罪' | '气' | '火'
    )
}

#[inline]
pub(crate) fn is_vo_intervening_mod(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    matches!(
        s,
        "个" | "了个" | "过个" | "完个" | "一下" | "一会儿" | "半天" | "整天" | "很多"
            | "不少" | "几个" | "几天" | "好几" | "半小时" | "一小时" | "两小时"
    ) || crate::lattice::is_pure_numeral_char(first)
        || is_classifier_phrase(s)
}

/// 判断 `quant + unit` 是否构成语法合法的 2 段汉语时量补语
/// （如 `半+小时`、`两+小时`、`十+分钟`、`一+个月`、`一个+月`、`半个+小时`；排除 `*一个+个月`、`*半个+天`、`*一个+分钟`）。
pub(crate) fn is_vo_duration_unit_candidate(unit: &str) -> bool {
    matches!(
        unit,
        "小时" | "分钟" | "钟头" | "星期" | "礼拜" | "个月" | "月" | "天" | "年" | "周" | "秒"
            | "趟" | "班" | "辆" | "次" | "架" | "艘" | "列"
    )
}

pub(crate) fn is_vo_duration_pair(quant: &str, unit: &str) -> bool {
    let has_ge = matches!(quant, "半个" | "一个" | "两个" | "几个" | "好几个")
        || quant
            .strip_suffix('个')
            .is_some_and(|stem| !stem.is_empty() && is_chinese_numeral_word(stem));
    if has_ge {
        return matches!(unit, "小时" | "钟头" | "星期" | "礼拜" | "月");
    }
    if matches!(unit, "趟" | "班" | "辆" | "次" | "架" | "艘" | "列") {
        return matches!(quant, "这" | "那" | "哪" | "每" | "几" | "头" | "上" | "下")
            || is_chinese_numeral_word(quant);
    }
    let is_bare_quant = matches!(quant, "半" | "几" | "好几" | "整整" | "大半")
        || is_chinese_numeral_word(quant);
    is_bare_quant
        && matches!(
            unit,
            "小时" | "分钟" | "钟头" | "星期" | "礼拜" | "个月" | "天" | "年" | "周" | "秒"
        )
}

pub(crate) fn lookup_separable_vo_bonus(
    lexicon: &CompiledLexicon,
    v_char: char,
    v_syl: &str,
    edge: &LatticeEdge,
) -> f32 {
    if edge.is_fuzzy || edge.syllable_count != 1 || edge.kind != EdgeKind::ChineseChar {
        return 0.0;
    }
    if !is_separable_vo_verb_char(v_char) {
        return 0.0;
    }
    let mut o_chars = edge.text.chars();
    let (Some(o_char), None) = (o_chars.next(), o_chars.next()) else {
        return 0.0;
    };
    if !is_separable_vo_object_char(o_char) {
        return 0.0;
    }
    let o_syl = edge.code_key.trim_matches('\'');
    if v_syl.is_empty() || o_syl.is_empty() {
        return 0.0;
    }
    let vo_key = format!("{v_syl}'{o_syl}");
    let vo_text = format!("{v_char}{o_char}");
    for id in lexicon.syllable_trie().exact_lookup(&vo_key) {
        let entry = lexicon.entry(id);
        if entry.text() == vo_text {
            let vo_cost = entry.cost();
            if vo_cost < 12.6 {
                let cond_cost = (vo_cost - 8.80).max(1.80);
                return (edge.base_cost + 2.70 - cond_cost).clamp(3.20, 11.80);
            }
            break;
        }
    }
    0.0
}

/// 现代汉语动宾离合词拆插还原（如「交了+税」←「交税」、「请个+假」←「请假」、「休两天+假」←「休假」、「辞了+职」←「辞职」）：
/// 直接在零拷贝词库 `lexicon` 中验证还原后的双字词 `VO` 是否为真实高频词条（`cost < 12.6`），
/// 无需手工穷举离合词表，同时自动排除非离合假搭配（如 `*交睡`、`*请加`、`*开回`、`*辞值` 均不在词库中）。
pub(crate) fn separable_vo_bonus_from_code(
    lexicon: &CompiledLexicon,
    prev_word: &str,
    prev_code: &str,
    edge: &LatticeEdge,
) -> f32 {
    if edge.is_fuzzy || edge.syllable_count != 1 || edge.kind != EdgeKind::ChineseChar {
        return 0.0;
    }
    let mut pw_chars = prev_word.chars();
    let Some(v_char) = pw_chars.next() else {
        return 0.0;
    };
    if !is_separable_vo_verb_char(v_char) {
        return 0.0;
    }
    let rest = &prev_word[v_char.len_utf8()..];
    if rest.is_empty() {
        return 0.0;
    }

    let clean_prev = prev_code.trim_matches('\'');
    let v_syl = if let Some((first, _)) = clean_prev.split_once('\'') {
        if rest.chars().count() == 1 {
            let asp_char = rest.chars().next().unwrap();
            if !matches!(asp_char, '了' | '过' | '完' | '着' | '个') {
                return 0.0;
            }
        } else {
            // 支持融合词块 `V + 修饰语`（如「休两天」「请半天」）以及 `V + 了/过/完/着 + 修饰语`（如「排了半天」「请了三天」）
            let mod_rest = rest
                .strip_prefix(['了', '过', '完', '着'])
                .filter(|s| !s.is_empty())
                .unwrap_or(rest);
            if !is_vo_intervening_mod(mod_rest) {
                return 0.0;
            }
        }
        first
    } else {
        let asp_suf = match rest {
            "了" => "le",
            "过" => "guo",
            "完" => "wan",
            "着" => "zhe",
            "个" => "ge",
            _ => return 0.0,
        };
        match clean_prev.strip_suffix(asp_suf) {
            Some(s) if !s.is_empty() => s,
            _ => return 0.0,
        }
    };

    lookup_separable_vo_bonus(lexicon, v_char, v_syl, edge)
}

/// 计算相邻两词块（`prev_word` -> `next_word`）的统计二元语法加成，含四类纯结构化汉语词法/句法回退（不硬编码领域词表）：
/// 1. 精确命中词库 Bigram（`lexicon.bigram_bonus(prev, next)`）；
/// 2. 动体后缀剥离：`next` 为双字 `V+了/过/完/着` 时回退查 `(prev, V)`（对齐 ARPA 语料将「交了/订了/还了/洗了/死了」切为 `V + 了` 的分词粒度）；
/// 3. 指示/数词+量词尾字回退：`prev` 为「这/那/哪/一…+量词」双字词（如「这只」「这把」「那头」「一根」）时回退查 `(量词, next)`；
/// 4. 单字动词 + 3~4 字复合宾语头词回退：`prev` 为单字且 `next` 为 3~4 字词（如「戴 + 隐形眼镜」）时回退查 `(prev, next前2字)`；
/// 5. 汉语话题前置 O-V 逆序回退：`prev` 为多字话题名词且 `next` 为动词性 `V了/V过/V完/V着` 或非虚词单字动词时，
///    回退查询规范动宾语序 `(V, prev)`（如「尾款+付了」←「付+尾款」、「房贷+还了」←「还+房贷」、「作业+交了」←「交+作业」）。
#[inline]
pub(super) fn next_aspect_stem_of(next_word: &str, next_chars: usize) -> Option<&str> {
    if next_chars == 2 {
        let mut it = next_word.chars();
        match (it.next(), it.next()) {
            (Some(v), Some(suf)) if matches!(suf, '了' | '过' | '完' | '着') => {
                Some(&next_word[..v.len_utf8()])
            }
            _ => None,
        }
    } else if next_chars == 3 {
        let mut it = next_word.chars();
        match (it.next(), it.next(), it.next()) {
            (Some(c1), Some(c2), Some(suf))
                if matches!(suf, '了' | '过' | '完' | '着') && !matches!(c2, '不' | '得') =>
            {
                Some(&next_word[..c1.len_utf8() + c2.len_utf8()])
            }
            _ => None,
        }
    } else {
        None
    }
}

#[inline]
pub(super) fn is_ov_non_verb_function(s: &str) -> bool {
    matches!(
        s,
        "的" | "了" | "在" | "是" | "和" | "与" | "或" | "但" | "而" | "把" | "被"
            | "向" | "从" | "对" | "于" | "上" | "下" | "中" | "里" | "内" | "外"
            | "前" | "后" | "不" | "没" | "很" | "更" | "最" | "也" | "都" | "就"
            | "才" | "又" | "再" | "吗" | "呢" | "吧" | "啊" | "呀" | "着" | "过"
            | "得" | "地" | "我" | "你" | "他" | "她" | "它" | "这" | "那" | "哪"
            | "谁" | "个" | "一" | "二" | "两" | "三" | "四" | "五" | "六" | "七"
            | "八" | "九" | "十"
    )
}


/// 判断词块是否为「把」字处置介词或「主语/副词 + 把」融合前导块（如「把」「你把」「他把」「别把」「先把」），
/// 严格排除量词（「一把/这把/打一把/买把」）、局数时间词（「上把/下把/把把」）与器物/动词（「火把/扫把/严把」）。
#[inline]
pub(super) fn is_ba_preposition_chunk(s: &str) -> bool {
    if s == "把" {
        return true;
    }
    let mut chars = s.chars();
    let Some(c1) = chars.next() else {
        return false;
    };
    let Some(c2) = chars.next() else {
        return false;
    };
    match chars.next() {
        None => {
            c2 == '把'
                && matches!(
                    c1,
                    '我' | '你' | '他' | '她' | '它' | '咱' | '您' | '谁' | '别' | '不' | '没'
                        | '未' | '莫' | '勿' | '先' | '再' | '又' | '还' | '就' | '才' | '都'
                        | '也' | '只' | '仅' | '总' | '常' | '早' | '已' | '刚' | '快' | '真'
                        | '直' | '却' | '反' | '竟' | '便' | '即' | '则' | '而' | '并' | '或'
                        | '若' | '宁' | '非' | '误' | '错' | '该' | '应' | '必' | '可' | '能'
                        | '会' | '要' | '想' | '去' | '请' | '让' | '得' | '曾' | '更' | '为'
                        | '忙' | '将'
                )
        }
        Some(c3) => {
            chars.next().is_none()
                && c3 == '把'
                && !crate::lattice::is_pure_numeral_char(c1)
                && !crate::lattice::is_pure_numeral_char(c2)
                && !matches!(c1, '这' | '那' | '哪' | '每' | '第')
                && !matches!(
                    c2,
                    '几' | '多' | '半' | '大' | '小' | '数' | '撒' | '手' | '把' | '个'
                )
        }
    }
}

/// 判断光标前上文末尾是否为处置介词「把」（排除「打一把」「上把」「这把」「火把」「拖把」等量词/局数词/器物词尾）
#[inline]
pub(super) fn context_ends_with_ba_preposition(context_tail: &[String]) -> bool {
    if context_tail.last().map(String::as_str) != Some("把") {
        return false;
    }
    if context_tail.len() == 1 {
        return true;
    }
    let tail2 = &context_tail[context_tail.len() - 2];
    if is_ba_preposition_chunk(tail2) {
        return true;
    }
    let Some(c1) = tail2.chars().next() else {
        return false;
    };
    !crate::lattice::is_pure_numeral_char(c1)
        && !matches!(
            c1,
            '这' | '那' | '哪' | '每' | '各' | '某' | '另' | '上' | '下' | '前' | '后' | '头'
                | '同' | '单' | '首' | '个' | '把' | '几' | '多' | '大' | '小' | '整' | '满'
                | '火' | '扫' | '拖' | '车' | '门' | '刀' | '枪' | '挡' | '伞' | '壶' | '刹'
                | '手' | '握' | '扶' | '摇' | '严' | '倒' | '拜' | '撒' | '过' | '玩' | '来'
                | '买' | '拿' | '洗' | '打' | '带' | '抓' | '捏' | '攥' | '推' | '拉'
        )
}

/// 判断以「把」开头的 2~3 字词是否为已完结的「把 + 受事宾语 NP」（如「把我」「把他」「把门」「把事情」「把手机」），
/// 严格排除未完结的指示/数量/领属定语块（如「把这」「把这个」「把一个」「把所有」「把你的」）以及动词/名词性「把*」词条（如「把握」「把握好」「把手」「把关」）。
#[inline]
pub(super) fn is_fused_ba_object_np(s: &str) -> bool {
    if s.ends_with('的') {
        return false;
    }
    let mut chars = s.chars();
    if chars.next() != Some('把') {
        return false;
    }
    let Some(c2) = chars.next() else {
        return false;
    };
    match chars.next() {
        None => !matches!(
            c2,
            '这' | '那' | '哪' | '此' | '该' | '其' | '每' | '有' | '在' | '由' | '与' | '手'
                | '柄' | '握' | '戏' | '关' | '脉' | '持' | '守' | '控' | '玩' | '捉' | '女'
                | '头' | '式' | '子' | '儿' | '总' | '酒' | '盏' | '风' | '斋' | '妹' | '尿'
                | '稳' | '牢' | '住' | '好' | '着' | '弄' | '揽' | '舵' | '位' | '字' | '把'
                | '角' | '口'
        ),
        Some(_c3) => {
            chars.next().is_none()
                && (matches!(s, "把大家" | "把大伙")
                    || (!crate::lattice::is_pure_numeral_char(c2)
                        && !matches!(
                            c2,
                            '这' | '那' | '哪' | '此' | '该' | '其' | '每' | '各' | '某' | '几'
                                | '多' | '半' | '所' | '全' | '整' | '部' | '大' | '许' | '很'
                                | '更' | '不' | '相' | '原' | '已' | '应' | '只' | '好' | '握'
                                | '持' | '玩' | '弄' | '住' | '着' | '妹' | '角' | '口' | '门'
                                | '交' | '兄'
                        )))
        }
    }
}

/// 排除方位词、动态助词、语气助词、虚词、性质形容词及抽象派生词缀，仅允许实体中心语单字参与偏正复合词中心语投射
#[inline]
pub(super) fn is_non_head_nominal_tail_char(ch: char) -> bool {
    matches!(
        ch,
        '的' | '了' | '着' | '过' | '得' | '地' | '们' | '子' | '儿' | '头'
            | '吧' | '吗' | '呢' | '啊' | '呀' | '啦' | '嘛' | '哦' | '噢' | '呗' | '哈' | '呐'
            | '里' | '上' | '下' | '中' | '内' | '外' | '前' | '后' | '时'
            | '间' | '性' | '化' | '度' | '率' | '感' | '力' | '人' | '员'
            | '者' | '家' | '师' | '生' | '没' | '有' | '是' | '在' | '去'
            | '来' | '法' | '方' | '面' | '点' | '处' | '次' | '个' | '些'
            | '大' | '小' | '多' | '少' | '高' | '低' | '长' | '短' | '快'
            | '慢' | '好' | '坏' | '早' | '晚' | '新' | '旧' | '真' | '假'
            | '深' | '浅' | '美'
    )
}


/// 句内或当前分句是否包含方式疑问词（供进程内模型打分器按完句问号闭合评估完整度，零词表硬编码）
pub fn contains_manner_question(text: &str) -> bool {
    text.contains('咋')
        || text.contains("怎么")
        || text.contains("如何")
        || text.contains("怎样")
}

pub(super) fn is_parcel_question(prefix: &str, action: &str) -> bool {
    ends_with_how(prefix)
        && matches!(
            action,
            "取件" | "寄件" | "查件" | "退件" | "收件" | "派件" | "发件" | "送件"
        )
}

pub(super) fn ends_with_how(word: &str) -> bool {
    word.ends_with('咋') || word.ends_with("怎么") || word.ends_with("如何") || word.ends_with("怎样")
}

pub(super) fn is_non_serial_org_word(prev: &str) -> bool {
    matches!(
        prev,
        "全部" | "局部" | "内部" | "外部" | "上部" | "下部" | "顶部" | "底部" | "中部" | "大部"
            | "上班" | "下班" | "加班" | "值班" | "过期" | "失联" | "关联" | "互联"
    )
}

/// 纯情态/助动词前词（如 `需要/可以/必须/好像`）以及纯结构/动态助词（`的/地/得/了/着/过`），
/// 正常参与 L1 解码代价，但不作为「强语义领域搭配护盾」送入 L2 大模型重排（保留趋向/处所/兼语尾如 `想去/打算去/不想让`）。
#[inline]
pub(super) fn is_generic_modal_or_particle(w: &str) -> bool {
    !w.is_empty()
        && (is_post_head_particle(w)
            || (is_non_nominal_function_or_modal_word(w)
                && !w.chars().next_back().is_some_and(|c| {
                    matches!(c, '去' | '来' | '到' | '在' | '让' | '把' | '被' | '给')
                })))
}

/// 现代汉语「在」后接处所/方位宾语（如「家里/群里/手机上/公司/路上/哪里」），供 L1 与 `local_engine` 共享，
/// 避免把处所介词短语「在家里休息一下」「在群里问一下」误判为与「一下」互斥的进行体「在」。
#[inline]
pub fn is_zai_locative_target(w: &str) -> bool {
    let char_cnt = w.chars().count();
    matches!(
        w,
        "哪" | "哪里" | "哪儿" | "这" | "这里" | "这儿" | "那" | "那里" | "那儿" | "家"
            | "家里" | "公司" | "学校" | "医院" | "路上" | "车上" | "网上" | "线上"
            | "现场" | "外地" | "国外" | "国内" | "外面" | "里面" | "上面" | "下面"
            | "旁边" | "一起" | "一块" | "如图"
    ) || (char_cnt >= 2 && w.ends_with(['里', '上', '下', '内', '外', '中', '旁', '边', '处']))
        // 兼容词库融合的「处所 + 动词」块（如「手机上查」「电脑上看」「群里问」「网上查」）：
        // 方位词出现在非首非尾槽位（例如 2~3 字名词后接「上/里/中」再接动词）
        || (char_cnt >= 3
            && w.chars()
                .skip(1)
                .take(char_cnt - 2)
                .any(|c| matches!(c, '里' | '上' | '下' | '内' | '外' | '中')))
}

/// 现代汉语单字方位后置词（用于识别拆段处所短语「在 + 手机 + 上」「在 + 微信 + 里」「在 + 高速 + 上」）。
#[inline]
pub fn is_locative_postposition(w: &str) -> bool {
    matches!(w, "上" | "里" | "中" | "内" | "外" | "下" | "旁" | "边" | "前" | "后")
}

/// 现代汉语「在」后接高频进行体活动（如「开会/上班/上课/吃饭/睡觉/工作/学习/看书/休息/忙」）。
#[inline]
pub(super) fn is_zai_progressive_activity(w: &str) -> bool {
    matches!(
        w,
        "干嘛" | "干什么" | "做什么" | "忙什么" | "上班" | "上课" | "开会" | "吃饭" | "睡觉"
            | "休息" | "忙" | "看书" | "学习" | "工作"
    )
}

pub(super) fn is_reschedulable_subject(subject: &str) -> bool {
    let trimmed = subject.trim_end();
    // 排除跨边界构成「应该/不该/早该/快该/活该/本该/理该」的结尾单字（如「按规定这批货应｜该明天」）
    if trimmed.ends_with(['应', '不', '早', '快', '活', '本', '理']) {
        return false;
    }
    // 剥离末尾单字范围/时间副词（如「今天都/今天也/现在就/马上就」），防止绕过时间主语守卫
    let core = trimmed
        .strip_suffix(['都', '也', '就', '又', '还', '才', '却', '总', '只'])
        .filter(|s| s.chars().count() >= 2)
        .unwrap_or(trimmed);
    let Some((i, _)) = core.char_indices().rev().nth(1) else {
        return false;
    };
    let tail2 = &core[i..];
    // 排除「人称/指代 + 副词/情态」双字块（如「我也/他也/我都/你都/这就/那也」），其并非可改期事件主语
    let mut t2 = tail2.chars();
    if let (Some(c1), Some(c2), None) = (t2.next(), t2.next(), t2.next()) {
        if matches!(c1, '我' | '你' | '他' | '她' | '它' | '咱' | '这' | '那')
            && matches!(c2, '也' | '都' | '就' | '又' | '还' | '才' | '快' | '早' | '该' | '要' | '会')
        {
            return false;
        }
    }
    !is_schedule_time(core)
        && !is_schedule_time(tail2)
        && !is_non_nominal_function_or_modal_word(core)
        && !is_non_nominal_function_or_modal_word(tail2)
        && !is_change_adverb(core)
        && !is_change_adverb(tail2)
        && !matches!(
            tail2,
            "马上" | "立刻" | "快要" | "就要" | "早该" | "快该" | "应该" | "不该" | "现在" | "最近"
        )
}

pub(super) fn supports_interior(lexicon: &CompiledLexicon, noun: &str) -> bool {
    // 长名词取中心语，覆盖“我的文件、工作内容、快递柜、草稿箱”等合并词条以及尚未分词的上文。
    let Some((i, _)) = noun.char_indices().rev().nth(1) else {
        return false;
    };
    let head = &noun[i..];
    if lexicon.bigram_bonus(noun, "里") > 0.0
        || (head != noun && lexicon.bigram_bonus(head, "里") > 0.0)
        || lexicon.bigram_bonus(head, "里面") > 0.0
    {
        return true;
    }
    // 常见数字/信息载体词 + 现代汉语高产容器/空间尾语素泛化（如 快递柜/草稿箱/收件箱/塑料袋/文件夹/备注/备忘录/截图/附件/合同/表格/清单）
    if matches!(
        head,
        "内容" | "文章" | "资料" | "文件" | "文档" | "视频" | "邮件" | "邮箱" | "群聊" | "消息"
            | "相册" | "手机" | "电脑" | "书包" | "房间" | "备注" | "忘录" | "截图" | "附件"
            | "合同" | "表格" | "清单" | "包裹" | "行李" | "笔记" | "相机" | "草稿" | "书桌"
            | "抽屉" | "口袋"
    ) {
        return true;
    }
    !is_non_nominal_function_or_modal_word(head)
        && !head.ends_with(['的', '了', '着', '过', '吗', '呢', '吧', '啊', '呀'])
        && head.ends_with([
            '柜', '箱', '袋', '盒', '册', '夹', '框', '栏', '桶', '包', '车', '屋', '房', '群',
            '本', '单', '表', '图', '录', '库', '池', '仓', '馆', '室', '厅', '店', '院',
        ])
}

pub(super) fn is_change_adverb(word: &str) -> bool {
    matches!(word, "又" | "再" | "刚" | "已" | "都" | "还" | "也" | "会" | "要" | "已经" | "刚刚")
}

pub(super) fn is_weekday_word(word: &str) -> bool {
    let rest = word
        .strip_prefix("下")
        .or_else(|| word.strip_prefix("这"))
        .or_else(|| word.strip_prefix("本"))
        .or_else(|| word.strip_prefix("上"))
        .unwrap_or(word);
    rest.strip_prefix("星期")
        .or_else(|| rest.strip_prefix("礼拜"))
        .or_else(|| rest.strip_prefix('周'))
        .is_some_and(|day| matches!(day, "一" | "二" | "三" | "四" | "五" | "六" | "日" | "天"))
}

pub(super) fn is_reschedulable_pair(subject: &str, target_time: &str) -> bool {
    is_reschedulable_subject(subject)
        || (is_weekday_word(subject) && is_weekday_word(target_time) && subject != target_time)
}

pub(super) fn is_reschedule_target(word: &str) -> bool {
    is_schedule_time(word) || matches!(word, "时间" | "日期")
}

pub(super) fn is_future_schedule_time(word: &str) -> bool {
    if matches!(
        word,
        "明天" | "后天" | "大后天" | "明早" | "明晚" | "明年" | "下周" | "下星期" | "下月"
            | "下个月" | "下个星期" | "下个礼拜" | "月底" | "年底"
    ) {
        return true;
    }
    word.strip_prefix("下").is_some_and(|rest| {
        rest.strip_prefix("星期")
            .or_else(|| rest.strip_prefix("礼拜"))
            .or_else(|| rest.strip_prefix('周'))
            .is_some_and(|day| matches!(day, "一" | "二" | "三" | "四" | "五" | "六" | "日" | "天" | "末"))
    })
}

pub(super) fn is_schedule_time(word: &str) -> bool {
    if matches!(
        word,
        "今天" | "明天" | "后天" | "大后天" | "今晚" | "明早" | "明晚" | "上午" | "下午" | "中午"
            | "晚上" | "明年" | "下周" | "下星期" | "下月" | "下个月" | "下个星期" | "下个礼拜"
            | "周末" | "月底" | "年底"
    ) {
        return true;
    }
    let rest = word
        .strip_prefix("下")
        .or_else(|| word.strip_prefix("这"))
        .or_else(|| word.strip_prefix("本"))
        .or_else(|| word.strip_prefix("上"))
        .unwrap_or(word);
    rest.strip_prefix("星期")
        .or_else(|| rest.strip_prefix("礼拜"))
        .or_else(|| rest.strip_prefix('周'))
        .is_some_and(|day| matches!(day, "一" | "二" | "三" | "四" | "五" | "六" | "日" | "天" | "末"))
}

/// 兼容网格重括切分：「改下 + 周一/下个月」「改这 + 周五」「改本 + 周三」表面上与「改 + 下周一/这周五/本周三」完全等价
pub(super) fn is_split_schedule_time(carry: &str, rest: &str) -> bool {
    matches!(carry, "下" | "这" | "本")
        && (matches!(rest, "周" | "月" | "个月" | "星期" | "礼拜" | "个星期" | "个礼拜" | "周末")
            || rest
                .strip_prefix("星期")
                .or_else(|| rest.strip_prefix("礼拜"))
                .or_else(|| rest.strip_prefix('周'))
                .is_some_and(|day| matches!(day, "一" | "二" | "三" | "四" | "五" | "六" | "日" | "天" | "末")))
}


/// 封闭类谓词前状语副词（频率、程度、时间持续、情态方式）：
/// 用于恢复汉语 `S + Adv + P`（如「胃部 + 偶尔 + 不适」「身体 + 偶尔 + 不适」「睡眠 + 严重 + 不足」）
/// 被中间状语截断的一阶马尔可夫词库统计搭配 `bg(S, P)`。
pub fn is_prepredicate_modifier_adverb(word: &str) -> bool {
    matches!(
        word,
        "偶尔" | "经常" | "常常" | "往往" | "总是" | "老是" | "一向" | "一直"
            | "依然" | "仍然" | "依旧" | "暂时" | "反复" | "持续" | "不断" | "渐渐" | "逐渐"
            | "稍微" | "稍许" | "略微" | "有点" | "有些" | "略有" | "稍有" | "偶有" | "常有"
            | "十分" | "非常" | "特别" | "格外" | "极其" | "极度" | "相当"
            | "明显" | "严重" | "轻微" | "突然" | "忽然" | "已经" | "曾经" | "刚刚"
    )
}

/// 句末孤立无宾语时不能直接接系动词「不是」的程度/频率/存现修饰词
pub(crate) fn is_non_copula_clause_final_modifier(prev_word: &str) -> bool {
    matches!(
        prev_word,
        "非常" | "十分" | "极度" | "极其" | "格外" | "稍微" | "略微" | "轻微" | "严重"
            | "偶尔" | "经常" | "常常" | "反复" | "持续" | "不断"
            | "略有" | "稍有" | "偶有" | "常有" | "如有" | "若有" | "伴有" | "伴随" | "毫无" | "并无"
    )
}

/// 是否为「异音异义」型极端不对称多音词的次要生僻读音：
/// 主读音占现代汉语语料 95%~99.9% 且与次要读音词义完全不同（如「便宜」`pian'yi` 廉价 vs `bian'yi` 古义方便、
/// 「打着」`da'zhe` 动词进行体 vs `da'zhao` 打中/点着、「大夫」`dai'fu` 医生 vs `da'fu` 古代官职）。
/// 此类次要读音不可继承仅按汉字索引的词库二元搭配分（如 `bg("团战", "打着")`、`bg("非常", "便宜")` 均来自主读音），
/// 并在 L2 端侧模型重排时施加更强的贝叶斯发射先验罚分。
#[inline]
pub(crate) fn is_semantic_split_secondary_reading(text: &str, code_key: &str) -> bool {
    matches!(
        (text, code_key),
        ("便宜", "bian'yi")
            | ("打着", "da'zhao")
            | ("大夫", "da'fu")
            | ("衣裳", "yi'chang")
            | ("浅浅", "jian'jian")
            | ("了了", "liao'liao")
            | ("没过", "mo'guo")
    )
}

/// 多音词次要生僻读音的贝叶斯发射先验罚分 $-\ln P(\text{pinyin} \mid \text{word})$（供 L2 端侧大模型重排使用）：
///
/// 端侧语言模型仅根据汉字序列计算条件似然 $\log P(W \mid C)$，无法区分同一汉字词的常用读音与极罕见多音异读
/// （例如「便宜」`pian'yi` 占 98.4%、「大夫」`dai'fu` 占 99.0%、「打着」`da'zhe` 占 99.0%、「血管」`xue'guan` 占 99.0%）。
/// 当用户输入次要读音（如 `ranhouyegeiwobianyi`、`tuanzhan|dazhaohaole`、`de|shuidou`、`bangwo|xieguan`）时，
/// 模型会把主读音的超高先验误算到次要读音上，导致「便宜」劫持「编译」、「打着」劫持「大招」、「谁都」劫持「水痘」。
///
/// 本函数对全词库实测主次读音频次比 $\ge 8\times$ 且存在高冲突同音竞争词的 2 字多音词，实时查询词库中
/// 主读音与当前读音的真实对数代价差 $(\text{sec\_cost} - \text{pri\_cost})$：
/// - 异音异义型次要读音（`便宜/bian'yi`、`打着/da'zhao`、`大夫/da'fu` 等）：系数 `2.2`、上限 `9.5 nat`；
/// - 同义口语异读型次要读音（`成熟/cheng'shou`、`熟练/shou'lian`、`止血/zhi'xie`、`所长/suo'chang` 等）：系数 `1.4`、上限 `7.5 nat`（保留强语境可覆盖）；
/// - 正常主读音（`pian'yi`、`dai'fu`、`da'zhe`、`xue'guan`）与 4 字成语整词（`bian'yi'xing'shi` → 「便宜行事」）均返回 `0.0`；
/// - `多重 (duo'zhong)` 因现代口语「多重（多少斤）」为常用标准读音而刻意豁免。
pub(crate) fn reading_emission_penalty(
    lexicon: &CompiledLexicon,
    text: &str,
    code_key: &str,
) -> f32 {
    let (primary_key, scale, cap) = match (text, code_key) {
        // 异音异义型（主次读音词义分裂，Rime 次要读音频次多为人工兜底值）
        ("便宜", "bian'yi") => ("pian'yi", 2.2f32, 9.5f32),
        ("打着", "da'zhao") => ("da'zhe", 2.2, 9.5),
        ("大夫", "da'fu") => ("dai'fu", 2.2, 9.5),
        ("衣裳", "yi'chang") => ("yi'shang", 2.2, 9.5),
        ("浅浅", "jian'jian") => ("qian'qian", 2.2, 9.5),
        ("了了", "liao'liao") => ("liao'le", 2.2, 9.5),
        ("没过", "mo'guo") => ("mei'guo", 2.2, 9.5),
        // 同义异读/口语异读型（保留强上下文纠回能力）
        ("成熟", "cheng'shou") => ("cheng'shu", 1.4, 7.5),
        ("血管", "xie'guan") => ("xue'guan", 1.4, 7.5),
        ("熟练", "shou'lian") => ("shu'lian", 1.4, 7.5),
        ("所长", "suo'chang") => ("suo'zhang", 1.4, 7.5),
        ("谁都", "shui'dou") => ("shei'dou", 1.4, 7.5),
        ("谁知", "shui'zhi") => ("shei'zhi", 1.4, 7.5),
        ("血清", "xie'qing") => ("xue'qing", 1.4, 7.5),
        ("贫血", "pin'xie") => ("pin'xue", 1.4, 7.5),
        ("止血", "zhi'xie") => ("zhi'xue", 1.4, 7.5),
        ("熟的", "shou'de") => ("shu'de", 1.4, 7.5),
        ("娴熟", "xian'shou") => ("xian'shu", 1.4, 7.5),
        ("早熟", "zao'shou") => ("zao'shu", 1.4, 7.5),
        _ => return 0.0,
    };
    let trie = lexicon.syllable_trie();
    let pri_cost = trie.exact_lookup(primary_key).iter().find_map(|id| {
        let e = lexicon.entry(id);
        (e.text() == text).then(|| e.cost())
    });
    let sec_cost = trie.exact_lookup(code_key).iter().find_map(|id| {
        let e = lexicon.entry(id);
        (e.text() == text).then(|| e.cost())
    });
    match (pri_cost, sec_cost) {
        (Some(pri), Some(sec)) if sec > pri => ((sec - pri) * scale).min(cap),
        _ => 0.0,
    }
}

