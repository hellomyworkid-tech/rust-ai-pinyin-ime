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

    func testProtectsRealWordPrefixesQuotesAndStandaloneReplies() {
        let protected = [
            "额度不足请充值",
            "额外费用另算请知悉",
            "额头有点烫去量一下体温",
            "额定功率是五百瓦",
            "金额一共是320元",
            "呃逆持续了多久",
            "嗯？",
            "嗯嗯",
            "嗯嗯。",
            "嗯嗯！",
            "他说“呃，我再想想”。",
            "别老说「呃，那个」了。",
            "不要在文案里写\"明天，不对，后天\"。",
        ]
        for sentence in protected {
            XCTAssertEqual(VoiceRulePolisher.polish(sentence), sentence, "不得误删保护词/引述/应答：\(sentence)")
        }

        // 「额」后跟明确停顿标点或口头禅时仍正常清理
        XCTAssertEqual(VoiceRulePolisher.polish("额，我明天去公司"), "我明天去公司")
        XCTAssertEqual(VoiceRulePolisher.polish("额那个我明天去公司"), "我明天去公司")
    }

    func testRemovesIsolatedErAfterSentenceAndClausePunctuation() {
        XCTAssertEqual(
            VoiceRulePolisher.polish("我上网查了一下这个东西他是能。问一个。呃，9公分。"),
            "我上网查了一下这个东西他是能。问一个。9公分。"
        )
        XCTAssertEqual(
            VoiceRulePolisher.polish("我上网查了一下这个东西他是能，问一个，呃，9公分。"),
            "我上网查了一下这个东西他是能，问一个，9公分。"
        )
        XCTAssertEqual(
            VoiceRulePolisher.polish("明天开会。呃，下午三点。"),
            "明天开会。下午三点。"
        )
        XCTAssertEqual(
            VoiceRulePolisher.polish("这个方案行吗？呃，应该可以。"),
            "这个方案行吗？应该可以。"
        )
        XCTAssertEqual(
            VoiceRulePolisher.polish("太好了！呃，我们出发吧。"),
            "太好了！我们出发吧。"
        )
        XCTAssertEqual(
            VoiceRulePolisher.polish("OK. 呃, let's go."),
            "OK. let's go."
        )
        // 「。呃逆」不得误删
        XCTAssertEqual(
            VoiceRulePolisher.polish("吃太快了。呃逆持续了十分钟。"),
            "吃太快了。呃逆持续了十分钟。"
        )
    }

    func testNarrowStripIsolatedErForShortUtterancesAndIdempotency() {
        XCTAssertEqual(VoiceRulePolisher.stripIsolatedEr("呃，320"), "320")
        XCTAssertEqual(VoiceRulePolisher.stripIsolatedEr("呃，9公分。"), "9公分。")
        XCTAssertEqual(VoiceRulePolisher.stripIsolatedEr("呃，呃，320"), "320")
        XCTAssertEqual(VoiceRulePolisher.stripIsolatedEr("问一个。呃，9公分。"), "问一个。9公分。")

        // 剩余不足 2 个内容字符或非「呃」短句必须保守保留
        let untouched = [
            "呃，9",
            "呃逆",
            "额度不足",
            "额外费用",
            "嗯嗯",
            "嗯？",
            "那个，放这里",
            "他说“呃，320”。",
        ]
        for s in untouched {
            XCTAssertEqual(VoiceRulePolisher.stripIsolatedEr(s), s, "窄范围清理不应误改：\(s)")
        }

        // 幂等性校验
        let once = VoiceRulePolisher.stripIsolatedEr("问一个。呃，9公分。")
        XCTAssertEqual(VoiceRulePolisher.stripIsolatedEr(once), once)
    }
}
