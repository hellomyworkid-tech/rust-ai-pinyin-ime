import XCTest

final class VoiceRulePolisherTests: XCTestCase {
    func testRemovesLeadingFillersWhilePreservingDemonstrativesAndShortWords() {
        XCTAssertEqual(
            VoiceRulePolisher.polish("嗯那个我明天下午三点到公司"),
            "我明天下午三点到公司"
        )
        XCTAssertEqual(
            VoiceRulePolisher.polish("呃，那个，把这个 PR merge 一下"),
            "把这个 PR merge 一下"
        )
        XCTAssertEqual(
            VoiceRulePolisher.polish("嗯那个把这个 PR merge 一下然后重新 build 一下吧"),
            "把这个 PR merge 一下然后重新 build 一下吧"
        )

        // 保护实词「那个」和单独短语
        XCTAssertEqual(VoiceRulePolisher.polish("那个方案不错"), "那个方案不错")
        XCTAssertEqual(VoiceRulePolisher.polish("那个苹果给我"), "那个苹果给我")
        XCTAssertEqual(VoiceRulePolisher.polish("嗯"), "嗯")
        XCTAssertEqual(VoiceRulePolisher.polish("好的"), "好的")
        XCTAssertEqual(VoiceRulePolisher.polish("哎呀忘了带钥匙"), "哎呀忘了带钥匙")
    }

    func testCollapsesStuttersWithoutDamagingChineseReduplication() {
        XCTAssertEqual(
            VoiceRulePolisher.polish("我我我觉得这个这个方案可以再讨论一下"),
            "我觉得这个方案可以再讨论一下"
        )
        XCTAssertEqual(
            VoiceRulePolisher.polish("你你你把那个报表发给我"),
            "你把那个报表发给我"
        )
        XCTAssertEqual(
            VoiceRulePolisher.polish("我们我们今天先研究研究再讨论讨论"),
            "我们今天先研究研究再讨论讨论"
        )

        // 正常叠词不得被误删
        XCTAssertEqual(VoiceRulePolisher.polish("谢谢谢谢大家"), "谢谢谢谢大家")
        XCTAssertEqual(VoiceRulePolisher.polish("可以可以，你先看看试试"), "可以可以，你先看看试试")
        XCTAssertEqual(VoiceRulePolisher.polish("我刚刚才到，天天都很忙"), "我刚刚才到，天天都很忙")
    }

    func testRemovesUnambiguousMidSentenceFillers() {
        XCTAssertEqual(
            VoiceRulePolisher.polish("我们这次版本呢就是说主要修一下语音的问题然后呢下周再看"),
            "我们这次版本主要修一下语音的问题，下周再看"
        )
        XCTAssertEqual(
            VoiceRulePolisher.polish("明天下午，嗯，那个，三点开会"),
            "明天下午，三点开会"
        )

        // 保护「也就是说」「这就是说」和句末问句「然后呢？」
        XCTAssertEqual(VoiceRulePolisher.polish("也就是说今天不用去了"), "也就是说今天不用去了")
        XCTAssertEqual(VoiceRulePolisher.polish("然后呢？"), "然后呢？")
    }

    func testAppliesExplicitSelfRepairsAcrossSlotsAnchorsAndClauses() {
        // 相对日期槽位
        XCTAssertEqual(
            VoiceRulePolisher.polish("嗯那个我明天，不对，后天下午三点到"),
            "我后天下午三点到"
        )
        // 共享锚点（发给）
        XCTAssertEqual(
            VoiceRulePolisher.polish("把这个文件发给张三，哦不是，发给李四"),
            "把这个文件发给李四"
        )
        // 同量词数词槽位（箱）
        XCTAssertEqual(
            VoiceRulePolisher.polish("一共买了三箱，错了，是五箱矿泉水"),
            "一共买了五箱矿泉水"
        )
        // 时刻槽位保留时段前缀
        XCTAssertEqual(
            VoiceRulePolisher.polish("下午三点，不对，四点半出发"),
            "下午四点半出发"
        )
        // 整段推翻改口
        XCTAssertEqual(
            VoiceRulePolisher.polish("嗯那个明天下午，不对不对，改成周五开会"),
            "改成周五开会"
        )
        // 长段落多处清洗（口头禅 + 共享锚点改口 + 然后呢）
        XCTAssertEqual(
            VoiceRulePolisher.polish("呃大家好就是说我们今天主要是过一下这个季度的发布计划，原本是定在下周二，不对，定在下周四上线，所以测试同学最好在周三中午前把回归跑完然后呢有问题随时在群里说一声"),
            "大家好，我们今天主要是过一下这个季度的发布计划，原本是定在下周四上线，所以测试同学最好在周三中午前把回归跑完，有问题随时在群里说一声"
        )
    }

    func testNeverDamagesNegationQuestionsCommandsOrCleanSentences() {
        let unchanged = [
            "不是明天去，是后天再去",
            "我觉得这个方案不对，需要再改一下",
            "明天北京天气怎么样啊",
            "请问这个快递大概几天能到",
            "帮我写一封请假邮件给王经理",
            "翻译一下这句话到英文",
            "下午两点半在三号会议室评审需求",
            "请不要删除这个目录里的配置文件",
        ]
        for sentence in unchanged {
            XCTAssertEqual(VoiceRulePolisher.polish(sentence), sentence, "不应误改：\(sentence)")
        }
    }

    func testAllRuleCleanedOutputsPassVoicePolishGuard() {
        let samples = [
            "嗯那个我明天下午三点到公司",
            "我们这次版本呢就是说主要修一下语音的问题然后呢下周再看",
            "嗯那个我明天，不对，后天下午三点到",
            "把这个文件发给张三，哦不是，发给李四",
            "嗯那个明天下午，不对不对，改成周五开会",
            "一共买了三箱，错了，是五箱矿泉水",
            "我我我觉得这个这个方案可以再讨论一下",
        ]
        for sample in samples {
            let cleaned = VoiceRulePolisher.polish(sample)
            XCTAssertNotNil(
                VoicePolishGuard.accept(original: sample, polished: cleaned),
                "规则整理结果应通过 VoicePolishGuard：\(sample) -> \(cleaned)"
            )
        }
    }
}
