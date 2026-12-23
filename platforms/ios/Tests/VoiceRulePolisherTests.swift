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

    func testNeverAltersMeaningOnAuditProbeCases() {
        // 来自 2026-12-22 审计报告 4.1 节的真实误改案例，必须全部原样保留
        let mustPreserve = [
            "我做了五次，错了三次",
            "一共二十个，错了两个",
            "我做了20次，错了3次",
            "今天考了十页，错了三页",
            "买了三箱，错了一箱",
            "问题就是说明书写得不清楚",
            "重点就是说服他签字",
            "他不就是说说而已吗",
            "老师讲的就是说话要算数",
            "他的意思就是说不能去",
            "那个就行",
            "那个让人很头疼",
            "那个给你留着",
            "那个就是我要的",
            "那个他已经付过钱了",
            "那个先放着别动",
            "就是就是，你说得对",
            "今天，错了明天还能补",
            "周二，不对外开放",
            "下周一，不对外营业",
            "那个，放这里",
            "这个，那个，都要",
            "这个，那个，还有那个，都帮我拿过来",
            "我要的是红色，那个，不是蓝色",
            "他问我然后呢我说没了",
            "啊里那边怎么说",
            "额头上有个包",
            "诶你到哪了",
            "嗯嗯好的",
            "我觉得不对，我觉得应该再等等",
            "他说不是，他说是别人干的",
        ]
        for s in mustPreserve {
            XCTAssertEqual(VoiceRulePolisher.polish(s), s, "绝不可改变原意：\(s)")
        }

        // 同时保持真正改口的正常处理
        XCTAssertEqual(VoiceRulePolisher.polish("价格是三百，不对，是五百"), "价格是五百")
        XCTAssertEqual(VoiceRulePolisher.polish("我在一号楼，不对，二号楼等你"), "我在二号楼等你")
        XCTAssertEqual(VoiceRulePolisher.polish("你说的是三楼，不对，是四楼吗"), "你说的是四楼吗")
    }

    func testFreshAuditSentencesPreserveMeaningAndCleanSafeFillers() {
        // 来自 2026-12-22 第二轮独立复审（3.4）的新增不该改样本：原意必须完全保留
        let mustPreserve = [
            "他说周五交，不对，周五我不在",
            "你的意思是周三去，不对，周三我有课",
            "我以为是三点，不对，三点他还没下班",
            "我记得是二十块，不对，二十块是运费",
            "他今天来，不对，今天是周日",
            "我把钥匙给你了，不对，给你的是门卡",
            "他考了八十分，错了，八十分是他弟弟",
            "我做了五次，错了，三次是手滑",
            "答案选二，错了，扣两分",
            "如果答错了，不对，如果没答，就给零分",
            "你告诉我我就去",
            "他骂我我也不生气",
            "你给他他会要吗",
            "我把书给你你看完还我",
            "谁惹你你找谁去",
            "这个价格给他他肯定不同意",
            "这件事告诉她她会难过的",
            "那那个怎么办",
            "这个这个都给我来一份",
            "我说的是然后然后",
            "他没来，就是说他生病了",
            "你说你不去，就是说我们也不用去了",
            "这个意思，就是说谁先到谁先得",
            "老师说，然后呢要写一篇作文",
            "你先说然后呢我再说",
            "我想问一下然后呢怎么办",
            "不是不是我干的",
            "他说，不是不是，你误会了",
            "我说错了，你别介意",
        ]
        for s in mustPreserve {
            XCTAssertEqual(VoiceRulePolisher.polish(s), s, "第二轮复审新例句不得误改：\(s)")
        }

        // 「嗯/呃/啊/哎」后跟指示代词「那个+名词」时只删语气词、绝不删「那个」
        XCTAssertEqual(VoiceRulePolisher.polish("嗯那个人是谁啊"), "那个人是谁啊")
        XCTAssertEqual(VoiceRulePolisher.polish("嗯，那个方案我看过了"), "那个方案我看过了")
        XCTAssertEqual(VoiceRulePolisher.polish("呃，那个男的是谁"), "那个男的是谁")
        XCTAssertEqual(VoiceRulePolisher.polish("嗯那个苹果是我的"), "那个苹果是我的")
        XCTAssertEqual(VoiceRulePolisher.polish("啊，那个包给我拿一下"), "那个包给我拿一下")
        XCTAssertEqual(VoiceRulePolisher.polish("嗯，那个地方我去过"), "那个地方我去过")
        XCTAssertEqual(VoiceRulePolisher.polish("哎那个快递到了吗"), "那个快递到了吗")
        XCTAssertEqual(VoiceRulePolisher.polish("嗯，那个多少钱"), "那个多少钱")
        XCTAssertEqual(VoiceRulePolisher.polish("嗯，那个颜色不好看"), "那个颜色不好看")

        // 明确安全口吃与句首停顿口头禅仍可清理
        XCTAssertEqual(VoiceRulePolisher.polish("你你你别走"), "你别走")
        XCTAssertEqual(VoiceRulePolisher.polish("我我我不知道"), "我不知道")
        XCTAssertEqual(VoiceRulePolisher.polish("那个，今天的会改到三点了"), "今天的会改到三点了")
        XCTAssertEqual(VoiceRulePolisher.polish("那个，我们几点出发"), "我们几点出发")
        XCTAssertEqual(VoiceRulePolisher.polish("我们先去吃饭，不对，先去取票"), "我们先去取票")
        XCTAssertEqual(VoiceRulePolisher.polish("这道题答案是三，不对，是五"), "这道题答案是五")
    }

    /// 「就是说」后面直接跟着「说」的补语或宾语时，「说」是动词，删掉就成了「不清楚」「到做到」「得好听」
    func testJiuShiShuoIsKeptWhenShuoIsAVerb() {
        for sentence in [
            "就是说不清楚", "就是说到做到", "就是说得好听", "就是说了也没用", "就是说过一次", "就是说说而已",
            "就是说给你听听", "就是说好了不许反悔", "就是说错一个字也没事", "就是说什么都不肯来", "就是说太快了听不清",
            "就是说多了没意思", "就是说一声的事", "大家好就是说到哪算哪",
        ] {
            XCTAssertEqual(VoiceRulePolisher.polish(sentence), sentence)
        }
        // 口头禅照删：后面有停顿，或者接着的是一句完整的话
        XCTAssertEqual(VoiceRulePolisher.polish("就是说，不清楚的地方先空着"), "不清楚的地方先空着")
        XCTAssertEqual(VoiceRulePolisher.polish("呃就是说这个需求我们下周再排期"), "这个需求我们下周再排期")
        XCTAssertEqual(VoiceRulePolisher.polish("就是说三点半开会"), "三点半开会")
    }

    /// 严格护栏不允许删「其实」；规则若删掉它，整句的整理会一起作废，口吃就留在原文里了
    func testQiShiNeDoesNotBlockTheRestOfTheCleanup() {
        let raw = "其实呢，我我我也没想好"
        let polished = VoiceRulePolisher.polish(raw)
        XCTAssertEqual(polished, "其实呢，我也没想好")
        XCTAssertTrue(VoicePolishEditGuard.accept(source: raw, polished: polished))
    }

    func testSelfRepairNeedsTheValueToChange() {
        // 前后是同一个数值：在补充说明，不是改口
        for sentence in [
            "他买了两本书，不对，两本是我买的",
            "他说五点到，不对，五点是飞机起飞",
            "我给他转了五百，不对，五百是上个月的",
            "会议室在十二楼，不对，十二楼在装修",
        ] {
            XCTAssertEqual(VoiceRulePolisher.polish(sentence), sentence)
        }
        // 数值变了：是改口，开头几个字相同也要能识别
        XCTAssertEqual(VoiceRulePolisher.polish("体温三十七度五，不对，三十八度五"), "体温三十八度五")
        XCTAssertEqual(VoiceRulePolisher.polish("我们三点二十见，不对，三点四十见"), "我们三点四十见")
        XCTAssertEqual(VoiceRulePolisher.polish("电话是138，不对，是139开头"), "电话是139开头")
        // 「一起」里的「一」不是数值
        XCTAssertEqual(VoiceRulePolisher.polish("一起去吃饭，不对，一起去看电影"), "一起去看电影")
    }
}
