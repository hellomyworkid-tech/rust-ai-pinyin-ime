import XCTest

final class VoicePolishEditGuardTests: XCTestCase {
    // MARK: - 合法编辑（应放行）

    func testAcceptsStutterRemoval() {
        XCTAssertTrue(
            VoicePolishEditGuard.accept(
                source: "我我我觉得这个方案可以",
                polished: "我觉得这个方案可以"
            )
        )
        XCTAssertTrue(
            VoicePolishEditGuard.accept(
                source: "我们我们下周一起去",
                polished: "我们下周一起去"
            )
        )
    }

    func testAcceptsRepairRemoval() {
        XCTAssertTrue(
            VoicePolishEditGuard.accept(
                source: "周二，不对，周三上午开会",
                polished: "周三上午开会"
            )
        )
        XCTAssertTrue(
            VoicePolishEditGuard.accept(
                source: "把文件发到我的邮箱，哦不对，发到群里吧",
                polished: "把文件发到群里吧"
            )
        )
    }

    func testAcceptsFillerRemoval() {
        XCTAssertTrue(
            VoicePolishEditGuard.accept(
                source: "呃那个明天下午三点到",
                polished: "明天下午三点到"
            )
        )
        XCTAssertTrue(
            VoicePolishEditGuard.accept(
                source: "怎么说呢，这个版本然后呢整体还行",
                polished: "这个版本整体还行"
            )
        )
    }

    func testAcceptsExactAndFuzzyHomophoneReplace() {
        XCTAssertTrue(
            VoicePolishEditGuard.accept(
                source: "进度有点之后了",
                polished: "进度有点滞后了"
            )
        )
        XCTAssertTrue(
            VoicePolishEditGuard.accept(
                source: "生产层本又涨了",
                polished: "生产成本又涨了"
            )
        )
    }

    func testAcceptsPunctuationOnlyChange() {
        XCTAssertTrue(
            VoicePolishEditGuard.accept(
                source: "明天下午三点在三楼开会别忘了",
                polished: "明天下午三点在三楼开会，别忘了。"
            )
        )
        XCTAssertTrue(
            VoicePolishEditGuard.accept(
                source: "把这个 PR merge 一下",
                polished: "把这个 pr merge 一下。"
            )
        )
    }

    // MARK: - 非法编辑（应拒收）

    func testRejectsCrossSoundProperNounSwap() {
        XCTAssertFalse(
            VoicePolishEditGuard.accept(
                source: "我下周去杭州出差",
                polished: "我下周去成都出差"
            )
        )
    }

    func testRejectsRepeatedDigitDeduplication() {
        XCTAssertFalse(
            VoicePolishEditGuard.accept(
                source: "号码是一一零",
                polished: "号码是一零"
            )
        )
        XCTAssertFalse(
            VoicePolishEditGuard.accept(
                source: "验证码是八八六",
                polished: "验证码是八六"
            )
        )
    }

    func testRejectsPoliteReduplicationDeletion() {
        XCTAssertFalse(
            VoicePolishEditGuard.accept(
                source: "好的好的，马上就来",
                polished: "好的，马上就来"
            )
        )
        XCTAssertFalse(
            VoicePolishEditGuard.accept(
                source: "谢谢谢谢，帮大忙了",
                polished: "谢谢，帮大忙了"
            )
        )
    }

    /// 本地模型会把「在十二楼，不对，十二楼在装修」整理成「在十二楼，装修」，意思正好相反：删掉的一段里有「不对」不等于在改口
    func testRepairMarkerAloneDoesNotJustifyDeletion() {
        let rejected = [
            // 同一个数值又说了一遍，是补充说明
            ("会议室在十二楼，不对，十二楼在装修", "会议室在十二楼，装修"),
            ("他买了两本书，不对，两本是我买的", "他买了两本，是我买的。"),
            ("飞机六点落地，不对，六点是起飞时间", "飞机六点是起飞时间"),
            ("她今天生日，不对，今天是她妹妹生日", "她今天是她妹妹生日"),
            ("我做了五次，错了，三次是手滑", "我做了三次是手滑"),
            // 「不对」「不是」「错了」是这句话的谓语，或者在转述
            ("妈妈说不是，爸爸说是", "爸爸说是"),
            ("我刚发的那条说错了，你别看", "我刚发的那条，你别看。"),
            ("这个价格不对，你再跟供应商确认一下", "你再跟供应商确认一下"),
            ("不对，他上周就已经离职了", "他上周就已经离职了"),
            // 旧说法没换干净，或者多删了一句
            ("今天下午三点，不对不对，明天下午三点", "今天下午三点，明天下午三点"),
            ("我明天上午，不对，后天上午去保养", "我明天后天上午去保养"),
            ("我去过他家，他家在二楼，不对，在三楼", "在三楼"),
        ]
        for (source, polished) in rejected {
            XCTAssertFalse(VoicePolishEditGuard.accept(source: source, polished: polished), source)
        }
        let accepted = [
            ("我们周三开会，不对，周四开会", "我们周四开会"),
            ("会议室在十二楼，不对，在十三楼", "会议室在十三楼"),
            ("三号楼没电，不对，三号楼有电", "三号楼有电"),
            ("我们三点，不对，三点半开会", "我们三点半开会"),
            ("我们三点，不对，下午三点开会", "我们下午三点开会"),
            ("押金是三千，不对，三千五", "押金是三千五"),
            ("电话是138，不对，是139开头", "电话是139开头"),
            ("预算大概五万，不对，应该是八万左右", "预算大概八万左右"),
            ("这个 bug，不对，这个 issue 已经关掉了", "这个 issue 已经关掉了"),
            ("会议改到周二不对周三上午", "会议改到周三上午"),
            ("不是不是我干的", "不是我干的。"),
        ]
        for (source, polished) in accepted {
            XCTAssertTrue(VoicePolishEditGuard.accept(source: source, polished: polished), source)
        }
    }

    /// 改动有好几种对齐法时，有一种能解释成允许的修改就放行；改口标记要删就删完整
    func testFindsTheAlignmentThatExplainsACorrection() {
        let accepted = [
            ("我今年三十二，不对，三十三岁", "我今年三十三岁"),
            ("尾号是1234，不对，是1243", "尾号是1243"),
            ("一共来了57，不对，75个人", "一共来了75个人"),
            ("这周投诉45个，说错了是54个", "这周投诉54个"),
            ("就是那个人，那个人", "那个人"),
            ("然后后天上午去", "后天上午去"),
        ]
        for (source, polished) in accepted {
            XCTAssertTrue(VoicePolishEditGuard.accept(source: source, polished: polished), source)
        }
        let rejected = [
            ("我们周三开会，讲错了，周四开会", "我们了周四开会"),
            ("我们周三开会，不对不对，周四开会", "我们不对，周四开会"),
        ]
        for (source, polished) in rejected {
            XCTAssertFalse(VoicePolishEditGuard.accept(source: source, polished: polished), source)
        }
    }

    /// 改口时从哪里重说，就只能从哪里开始删；再往前删，丢的是没有被改掉的内容
    func testCorrectionDeletesOnlyFromWhereTheSpeakerRestarted() {
        let accepted = [
            ("地址是幸福路二十六号三单元。错了，是二单元，五零一室。", "地址是幸福路二十六号二单元，五零一室。"),
            ("回来的时间大概是下午四点。不对，是下午五点，路上可能会堵车。", "回来的时间大概是下午五点，路上可能会堵车。"),
            ("活动从12月10号开始，不对，12月12号开始", "活动从12月12号开始"),
            ("那个周三开会，不对，周四开会", "周四开会"),
            ("你把文件发给小王，不对，发给小李", "你把文件发给小李"),
        ]
        for (source, polished) in accepted {
            XCTAssertTrue(VoicePolishEditGuard.accept(source: source, polished: polished), source)
        }
        let rejected = [
            ("地址是幸福路二十六号三单元。错了，是二单元，五零一室。", "地址是幸福路二单元，五零一室。"),
            ("活动从12月10号开始，不对，12号开始", "活动从12号开始"),
            ("我们周三开会，不对，周四开会", "周四开会"),
            ("你把文件发给小王，不对，发给小李", "你发给小李"),
            // 「我是说错了」里的「说」是「说错了」的一部分，不能先当成「我是说」跳过去
            ("那天是周二，我是说错了，是周三", "那天是周二，是周三"),
            ("我是说错了，是周三", "是周三"),
        ]
        for (source, polished) in rejected {
            XCTAssertFalse(VoicePolishEditGuard.accept(source: source, polished: polished), source)
        }
    }

    /// 本地模型真的会这样改：「X 不是 Y」是对比，当成改口只留下 Y，人名、金额、楼层就反了
    func testContrastIsNotACorrection() {
        let rejected = [
            ("发给小王不是小李", "发给小李。"),
            ("在三号楼不是四号楼", "在四号楼"),
            ("一共十二个人不是二十个人", "一共二十个人。"),
            ("我明天去不是今天去", "我今天去。"),
            ("转账五万，不是五千，你看清楚", "转账五千，你看清楚"),
            ("他今年四十岁，不是十四岁", "他今年十四岁"),
            ("一共三百二，不是三百五", "一共三百五"),
            ("发两百不是两千", "发两千"),
            ("在五楼不是六楼", "在六楼"),
            ("一共12个人不是20个人", "一共20个人"),
            ("转账50000，不是5000，你看清楚", "转账5000，你看清楚"),
            ("车停在B2不是B3", "车停在B3"),
            ("我要退货而不是要换货", "我要换货"),
            ("我同意不是我不同意", "我不同意"),
            // 「啊」「哦」挂在前一句的句尾
            ("今天轮到你洗碗啊不是我洗碗", "今天轮到我洗碗"),
            ("定的是三点哦不是四点", "定的是四点"),
            // 问句、转述、回答，和自己带「是」的后半句
            ("这是不是这家店的招牌菜", "这家店的招牌菜"),
            ("妈妈说，不是，妈妈没去过那家店", "妈妈没去过那家店"),
            ("是三号楼吗，不是，是四号楼", "是四号楼"),
            ("他不是，他弟弟是", "他弟弟是"),
            ("三号不是，四号才是交房的日子", "四号才是交房的日子"),
            ("他不是，他弟弟去", "他弟弟去"),
            // 同一类：标记词其实是谓语
            ("这样也不对，那样也不对", "那样也不对"),
            ("我做了八道题，错了三道", "我做了三道"),
            ("我背了五句，讲错了一句", "我背了一句"),
        ]
        for (source, polished) in rejected {
            XCTAssertFalse(VoicePolishEditGuard.accept(source: source, polished: polished), source)
        }
    }

    /// 单独成一顿的「不是」、带语气词的、说了两遍的、后面又起一个「是」的，还是改口
    func testBuShiStillCorrectsWhenItStandsAlone() {
        let accepted = [
            ("三点，不是，四点出发", "四点出发"),
            ("我们三点不是，四点出发", "我们四点出发"),
            ("星期四不是，星期五交材料", "星期五交材料"),
            ("明天，哦不是，后天去医院", "后天去医院"),
            ("三点不是是四点", "是四点"),
            ("把合同寄给陈总呃不是寄给程总", "把合同寄给程总"),
            ("把合同寄给陈总不是不是寄给程总", "把合同寄给程总"),
            ("把合同寄给陈总，不是，是程总", "把合同寄给程总"),
            ("晚上六点半集合。不是，七点半集合。", "晚上七点半集合。"),
            ("预算是五万啊不是，八万", "预算是八万"),
            ("一共320，不是，350", "一共350"),
            ("他是我表哥，不是，是我堂哥", "他是我堂哥"),
            // 旧说法前面的字正好和标记最后一个字一样
            ("尾号是5678，不是，5687", "尾号是5687"),
            ("我买了三箱，错了，五箱", "我买了五箱"),
            ("三点，说错了四点", "四点"),
        ]
        for (source, polished) in accepted {
            XCTAssertTrue(VoicePolishEditGuard.accept(source: source, polished: polished), source)
        }
    }

    /// 同音纠错不能换掉数量，也不能换成意思相反的字
    func testHomophoneRepairKeepsQuantitiesAndOpposites() {
        let rejected = [
            ("一共十个人", "一共四个人"),
            ("十点开会", "四点开会"),
            ("他今年四十岁", "他今年十十岁"),
            ("一共四十四块", "一共是十四块"),
            ("他就十个苹果", "他九十个苹果"),
            ("我要买房子", "我要卖房子"),
            ("把那本书给我", "把哪本书给我"),
            ("这家店收票", "这家店售票"),
            ("每人都有", "没人都有"),
        ]
        for (source, polished) in rejected {
            XCTAssertFalse(VoicePolishEditGuard.accept(source: source, polished: polished), source)
        }
        let accepted = [
            ("这个界面的不局有问题", "这个界面的布局有问题"),
            ("一半来说没问题", "一般来说没问题"),
            ("明天的会议记得带充电起", "明天的会议记得带充电器"),
            ("生产层本涨了三成", "生产成本涨了三成"),
            ("这不是我们的配制文件", "这不是我们的配置文件"),
        ]
        for (source, polished) in accepted {
            XCTAssertTrue(VoicePolishEditGuard.accept(source: source, polished: polished), source)
        }
    }

    /// 「不是」两边靠一个同音字区分：换过去或对调，说的就是另一个人了
    func testHomophonesBeingContrastedAreNotMixedUp() {
        for polished in ["我找的是程老师，不是陈老师。", "我找的是程老师，不是程老师。", "我找的是陈老师，不是陈老师。"] {
            XCTAssertFalse(VoicePolishEditGuard.accept(source: "我找的是陈老师不是程老师", polished: polished), polished)
        }
        XCTAssertTrue(VoicePolishEditGuard.accept(source: "我找的是陈老师不是程老师", polished: "我找的是陈老师，不是程老师。"))
    }

    /// 模型自己也可能把「不加班了，不对，还是加班」缩成「不加班」：留下否定、换掉后面的，一律不收
    func testRepairMayNotKeepTheNegation() {
        for (source, polished) in [
            ("今天不加班了，不对，还是加班吧", "今天不加班吧。"),
            ("你不用来接我了，不对，还是来接我吧", "你不用来接我吧。"),
            ("你别告诉他这件事，不对，还是告诉他吧", "你别告诉他吧。"),
            ("今天不是周三，不对，是周四", "今天不是周四。"),
            ("价格不是三百，不对，是五百", "价格不是五百。"),
            ("今天取消开会了，不对，还是开会吧", "今天取消开会吧。"),
            ("我懒得去健身房了，不对，还是去健身房吧", "我懒得去健身房吧。"),
            ("小王送小李回家，不对，小李送小王回家", "小王送小李送小王回家。"),
        ] {
            XCTAssertFalse(VoicePolishEditGuard.accept(source: source, polished: polished), source)
        }
        // 连否定一起换掉，说的就是最后的意思
        XCTAssertTrue(VoicePolishEditGuard.accept(source: "今天不加班，不对，今天要加班", polished: "今天要加班。"))
        XCTAssertTrue(VoicePolishEditGuard.accept(source: "你能不能发给张三，不对，发给李四", polished: "你能不能发给李四？"))
    }

    func testHaiShiReplacesTheClauseOnlyWhenItRestates() {
        let rejected = [
            ("我觉得他是对的，不对，还是错的", "还是错的"),
            ("今天是周五，不对，还是周四", "还是周四"),
        ]
        for (source, polished) in rejected {
            XCTAssertFalse(VoicePolishEditGuard.accept(source: source, polished: polished), source)
        }
        let accepted = [
            ("我觉得他是对的，不对，还是错的", "我觉得他是错的"),
            ("今天是周五，不对，还是周四", "今天是周四"),
            ("先去北京，不对不对，还是先去上海吧", "还是先去上海吧"),
            ("还是周五去，不对，还是周四去", "还是周四去"),
            ("你先联系小赵，不对，还是联系小周吧", "你先联系小周吧"),
        ]
        for (source, polished) in accepted {
            XCTAssertTrue(VoicePolishEditGuard.accept(source: source, polished: polished), source)
        }
    }

    /// 「这个月」「那个时候」里的「这个／那个」不是口头禅；「那个，」加上完整的时间词才是
    func testKeepsDemonstrativesThatTimeNounsNeed() {
        XCTAssertFalse(VoicePolishEditGuard.accept(source: "把这个月的账单发我", polished: "把月的账单发我"))
        XCTAssertFalse(VoicePolishEditGuard.accept(source: "那个时候，他还小", polished: "时候，他还小"))
        XCTAssertTrue(VoicePolishEditGuard.accept(source: "那个月底前给我", polished: "月底前给我"))
        XCTAssertTrue(VoicePolishEditGuard.accept(source: "呃那个星期三开会", polished: "星期三开会"))
    }

    func testRejectsDeletingPronounSubjectAndWordParts() {
        for (source, polished) in [
            ("那个就是我说的店", "我说的店"),
            ("这个是给你的", "是给你的"),
            ("其实呢子大衣也挺贵", "其实，子大衣也挺贵。"),
            ("嗯哼，我就知道", "哼，我就知道"),
        ] {
            XCTAssertFalse(VoicePolishEditGuard.accept(source: source, polished: polished), source)
        }
        XCTAssertTrue(VoicePolishEditGuard.accept(source: "那个，是这样的，我明天请假", polished: "是这样的，我明天请假"))
        XCTAssertTrue(VoicePolishEditGuard.accept(source: "那个就是说我们明天再定", polished: "我们明天再定"))
    }

    /// 真机上本地模型把「就是说不清楚的事情」整理成了「不清楚的事情」：「说」是动词时不能放行。
    /// 后面有停顿，或接着的是一句完整的话，才是口头禅
    func testJiuShiShuoDeletionDependsOnWhatFollows() {
        let rejected = [
            ("就是说不清楚的事情，你别着急下结论。", "不清楚的事情，你别着急下结论。"),
            ("呃就是说到做到", "到做到"),
            ("他这个人就是说得好听", "他这个人得好听"),
        ]
        for (source, polished) in rejected {
            XCTAssertFalse(VoicePolishEditGuard.accept(source: source, polished: polished), source)
        }
        let accepted = [
            ("就是说，不清楚的地方先空着", "不清楚的地方先空着"),
            ("呃就是说这个需求我们下周再排期", "这个需求我们下周再排期。"),
            ("这个耳机降噪还可以，就是说戴久了有点夹耳朵", "这个耳机降噪还可以，戴久了有点夹耳朵"),
        ]
        for (source, polished) in accepted {
            XCTAssertTrue(VoicePolishEditGuard.accept(source: source, polished: polished), source)
        }
    }

    func testRejectsPureInsertion() {
        XCTAssertFalse(
            VoicePolishEditGuard.accept(
                source: "我到了",
                polished: "我已经到了"
            )
        )
    }

    func testRejectsUnjustifiedContentDeletion() {
        XCTAssertFalse(
            VoicePolishEditGuard.accept(
                source: "顺路买点水果回来",
                polished: "买点水果回来"
            )
        )
    }

    func testRejectsLengthChangingSynonymRewrite() {
        XCTAssertFalse(
            VoicePolishEditGuard.accept(
                source: "两粒消炎交囊",
                polished: "两粒消炎药"
            )
        )
    }

    func testRejectsEmptyNormalizedText() {
        XCTAssertFalse(VoicePolishEditGuard.accept(source: "你好", polished: "。。。"))
        XCTAssertFalse(VoicePolishEditGuard.accept(source: "   ", polished: "你好"))
    }

    func testRejectsNumericDecimalSignPercentMergeAndUnitCorruptions() {
        XCTAssertFalse(
            VoicePolishEditGuard.accept(
                source: "这里的距离是9.5公分。",
                polished: "这里的距离是95公分。"
            )
        )
        XCTAssertFalse(
            VoicePolishEditGuard.accept(
                source: "实际误差为-3.20%。",
                polished: "实际误差为320。"
            )
        )
        XCTAssertFalse(
            VoicePolishEditGuard.accept(
                source: "距离大概是3。20公分。",
                polished: "距离大概是320公分。"
            )
        )
        XCTAssertFalse(
            VoicePolishEditGuard.accept(
                source: "这里的距离是9公分。",
                polished: "这里的距离是9厘米。"
            )
        )
        XCTAssertFalse(
            VoicePolishEditGuard.accept(
                source: "预计需要3-5天完成。",
                polished: "预计需要35天完成。"
            )
        )
    }

    func testAcceptsNumericPreservationAndExplicitNumericSelfRepair() {
        XCTAssertTrue(
            VoicePolishEditGuard.accept(
                source: "那就是中心点离墙，大概是，320。",
                polished: "那就是中心点离墙，大概是320。"
            )
        )
        XCTAssertTrue(
            VoicePolishEditGuard.accept(
                source: "一共买了3箱，错了，是5箱矿泉水",
                polished: "一共买了5箱矿泉水"
            )
        )
        XCTAssertTrue(
            VoicePolishEditGuard.accept(
                source: "距离是3.5米，不对，是4.5米",
                polished: "距离是4.5米"
            )
        )
        XCTAssertFalse(
            VoicePolishEditGuard.accept(
                source: "距离是3.5米，不对，是4.5米",
                polished: "距离是45米"
            )
        )
    }

    func testRejectsDeletingProtectedMorphemesAndQuotedFillers() {
        XCTAssertFalse(
            VoicePolishEditGuard.accept(
                source: "呃逆持续了多久",
                polished: "逆持续了多久？"
            )
        )
        XCTAssertFalse(
            VoicePolishEditGuard.accept(
                source: "额度不足请充值",
                polished: "度不足请充值"
            )
        )
        XCTAssertFalse(
            VoicePolishEditGuard.accept(
                source: "金额一共是320元",
                polished: "金一共是320元"
            )
        )
        XCTAssertFalse(
            VoicePolishEditGuard.accept(
                source: "他说“呃，我再想想”。",
                polished: "他说“我再想想”。"
            )
        )
    }
}
