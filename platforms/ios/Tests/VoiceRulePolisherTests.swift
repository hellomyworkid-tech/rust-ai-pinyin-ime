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

    /// 先否定、再改口：前半句留着「不、没、别」，接上新说法正好说反。照原话，不替用户猜
    func testRepairAfterANegationKeepsTheOriginalWords() {
        for sentence in [
            "今天不加班了，不对，还是加班吧", "明天不用开会了，不对，还是开会吧", "你别告诉他这件事，不对，还是告诉他吧",
            "我没有收到快递，不对，还是收到了", "我明天不过去上海了，不对，还是去上海吧", "我要不放辣椒的，不对，还是放辣椒的吧",
            "今天不是周三，不对，是周四", "价格不是三百，不对，是五百", "会议不是三点，不对，是四点",
            "不要发给张三，不对，发给李四", "我不想去北京，不对，想去上海", "我没买三张票，不对，买了四张",
        ] {
            XCTAssertEqual(VoiceRulePolisher.polish(sentence), sentence)
        }
        // 否定在换掉的那一截里、在前一句里，或者这几个字并不表示否定：照常改
        for (raw, expected) in [
            ("价格不是三百，不对，不是五百", "价格不是五百"),
            ("他不在公司，文件发给张三，不对，发给李四", "他不在公司，文件发给李四"),
            ("今天不去了，改到周三，不对，周四", "今天不去了，改到周四"),
            ("你能不能把文件发给张三，不对，发给李四", "你能不能把文件发给李四"),
            ("是不是约在周三，不对，约在周四", "是不是约在周四"),
            ("不过我们约在三点，不对，约在四点", "不过我们约在四点"),
            ("不好意思我约的是三点，不对，四点", "不好意思我约的是四点"),
            ("差不多要三天，不对，五天", "差不多要五天"),
            ("特别是周三，不对，周四", "特别是周四"),
            ("取消发给张三，不对，发给李四", "取消发给李四"),
        ] {
            let polished = VoiceRulePolisher.polish(raw)
            XCTAssertEqual(polished, expected)
            XCTAssertTrue(VoicePolishEditGuard.accept(source: raw, polished: polished), raw)
        }
    }

    /// 「还是」说的是改了主意：前半句留着的「取消、拒绝、懒得」接上新说法，也正好说反
    func testChangingOnesMindKeepsTheOriginalWords() {
        for sentence in [
            "今天取消开会了，不对，还是开会吧", "我拒绝参加了，不对，还是参加吧", "我放弃报名了，不对，还是报名吧",
            "我懒得去健身房了，不对，还是去健身房吧", "那个别发给他了，不对，还是发给他吧", "广告别发给客户了，不对，还是发给客户吧",
            // 新说法比原来长，也还是同一件事：前面那个「暂停」不能留着
            "暂停续费，不对，还是续费一年吧", "我们暂停直播，不对，还是直播一场吧", "推迟体检，不对，还是体检一次吧",
            "暂停给客户发货，不对，还是给客户先发一批吧", "推迟给员工发工资，不对，还是给员工按时发工资吧", "我怕打扰老师，不对，还是打扰一下老师吧",
            "禁止给孩子吃糖，不对，还是给孩子吃一颗吧", "避免给客户打电话，不对，还是给客户打一个吧", "你少给孩子吃糖，不对，还是给孩子吃一颗吧",
            // 没说「还是」，句尾的「吧」也是改了主意
            "我懒得给他打电话，不对，给他打一个吧", "反对给他加薪，不对，给他加一点吧",
            // 没料到的说法：前后说的是同一件事，就看得出来
            "我抵触加班，不对，还是加班两小时吧", "我忍住买包，不对，还是买包一个吧",
        ] {
            XCTAssertEqual(VoiceRulePolisher.polish(sentence), sentence)
        }
        // 推迟的还是推迟，换的只是日子
        for (raw, expected) in [
            ("会议推迟到周三，不对，周四吧", "会议推迟到周四吧"),
            ("把聚会推迟到周六，不对，还是推迟到周日吧", "把聚会推迟到周日吧"),
            ("你少放点盐，不对，少放点糖吧", "你少放点糖吧"),
            ("会议定在三点，不对，还是定在三点半吧", "会议定在三点半吧"),
            ("把戒指放在盒子里，不对，还是放在抽屉里吧", "把戒指放在抽屉里吧"),
        ] {
            XCTAssertEqual(VoiceRulePolisher.polish(raw), expected)
        }
    }

    /// 「把这件事做了，不对，这件事怎样怎样」「开车去，不对，开车去太累了」：后半句是在评说，接上去不通
    func testStatementsAboutTheSameThingAreNotAppended() {
        for sentence in [
            "把窗户打开，不对，窗户坏了", "把空调关了，不对，空调本来就没开", "通知家长开会，不对，家长已经知道了", "叫王师傅来修水管，不对，王师傅今天不在",
            "我打算开车去上海，不对，开车去太累了", "我想坐高铁去北京，不对，坐高铁去太贵了", "我想出去玩，不对，出去太冷了",
            "明天能赶到上海，不对，赶到都十点了", "我把钱还给他，不对，还给不了", "我想去北京玩，不对，北京有机会再去",
            "小王住在三楼，不对，住在四楼的是小王", "张三坐在李四旁边，不对，坐在张三旁边的是王五",
        ] {
            XCTAssertEqual(VoiceRulePolisher.polish(sentence), sentence)
        }
    }

    /// 新说法的开头碰巧是「会、可、肯、太、正、有、都」：是「会议室、可乐、肯德基」，不是在评说前面那件事
    func testWordsThatOnlyLookLikeRemarksAreCorrected() {
        for (raw, expected) in [
            ("文件送到前台，不对，送到会议室", "文件送到会议室"),
            ("发票交给财务，不对，交给会计", "发票交给会计"),
            ("中午我们去吃麦当劳，不对，去吃肯德基", "中午我们去吃肯德基"),
            ("我想喝雪碧，不对，想喝可乐", "我想喝可乐"),
            ("把车停在后门，不对，停在正门", "把车停在正门"),
            ("把这个礼物送给我妈，不对，送给太太", "把这个礼物送给太太"),
            ("帮我预订餐厅，不对，预订会议室", "帮我预订会议室"),
            ("你把书放到桌上，不对，放到正中间", "你把书放到正中间"),
            ("他是做销售的，不对，是做会计的", "他是做会计的"),
            // 前后说到同一样东西，换的是「放在、改到、发给」后面的
            ("快递放在门口，不对，放在快递柜", "快递放在快递柜"),
            ("会议改到三楼，不对，改到二楼会议室", "会议改到二楼会议室"),
            ("合同发给小王，不对，发给合同部", "合同发给合同部"),
            ("张三的快递放在前台，不对，放在张三的工位上", "张三的快递放在张三的工位上"),
            // 几号里的「十二」和前面的「十二月、十二栋」不是一回事
            ("体检约在十二月九号，不对，应该是十二号", "体检约在十二月十二号"),
            ("我住十二栋三号，不对，十二号", "我住十二栋十二号"),
        ] {
            let polished = VoiceRulePolisher.polish(raw)
            XCTAssertEqual(polished, expected)
            XCTAssertTrue(VoicePolishEditGuard.accept(source: raw, polished: polished), raw)
        }
    }

    /// 「不对」后面重复的那个词，前半句里不是同一个用法：接起来就成了另一件事
    func testRepeatedWordsMayNotSwapWhoDoesWhat() {
        for sentence in [
            "小王送小李回家，不对，小李送小王回家", "小王送小李回家，不对，还是小李送小王回家",
            "我把钥匙给小王了，不对，小王说没收到", "帮我把文件发给张三，不对，文件还没写完", "跟张三说一声，不对，张三已经知道了",
        ] {
            XCTAssertEqual(VoiceRulePolisher.polish(sentence), sentence)
        }
        // 换的只是说错的那一截：照常改
        for (raw, expected) in [
            ("我约了三点，不对，四点，我先开会", "我约了四点，我先开会"),
            ("你把文件发给张三，不对，发给李四，你抄送一下王五", "你把文件发给李四，你抄送一下王五"),
            ("把我的文件发给我爸，不对，发给我妈", "把我的文件发给我妈"),
            ("你帮我发给张三，不对，发给我同事李四", "你帮我发给我同事李四"),
            ("至少要三个，不对，五个", "至少要五个"),
            // 新说的数以原来的开头，还是另一个数
            ("我们三点，不对，三点半开会", "我们三点半开会"),
            ("押金是三千，不对，三千五", "押金是三千五"),
        ] {
            let polished = VoiceRulePolisher.polish(raw)
            XCTAssertEqual(polished, expected)
            XCTAssertTrue(VoicePolishEditGuard.accept(source: raw, polished: polished), raw)
        }
    }

    /// 「还是」后面只说了后半句时，前半句的主语还要用
    func testHaiShiKeepsTheSubject() {
        for sentence in [
            "我觉得他是对的，不对，还是错的",
            "今天是周五，不对，还是周四",
            "这个方案有问题，不对，还是有道理的",
            "要两本书，不对，还是两本吧",
        ] {
            XCTAssertEqual(VoiceRulePolisher.polish(sentence), sentence)
        }
        for (raw, expected) in [
            ("先去北京，不对不对，还是先去上海吧", "还是先去上海吧"),
            ("我们先去北京，不对，还是先去上海吧", "我们先去上海吧"),
        ] {
            XCTAssertEqual(VoiceRulePolisher.polish(raw), expected)
            XCTAssertTrue(VoicePolishEditGuard.accept(source: raw, polished: expected), raw)
        }
    }

    func testCountingThingsIsNotStuttering() {
        for sentence in ["我要这个、这个和那个", "我要这个，这个，还有那个"] {
            XCTAssertEqual(VoiceRulePolisher.polish(sentence), sentence)
        }
        XCTAssertEqual(VoiceRulePolisher.polish("我觉得这个，这个方案不行"), "我觉得这个方案不行")
        XCTAssertEqual(VoiceRulePolisher.polish("这个这个和上次一样"), "这个和上次一样")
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
