// ime-ffi：输入法引擎（ime-session）的 C 接口，给 iOS 键盘扩展等非 Rust 宿主用。
//
// 约定：
// - 除 ime_engine_free 之外，所有函数都可以在任意线程调用，引擎内部自己加锁。
//   ime_engine_free 不能与同一个引擎上的任何其他调用并发，调用之后也不能再用这个引擎。
//   回调可能发生在引擎的后台线程上，回调里不要再调用本接口（会死锁），把事情转到自己的线程去做。
// - 返回 char * 的函数返回一段 UTF-8 JSON，用完必须交给 ime_string_free。
//   出错时也返回合法 JSON（{"action":"pass"}、空闲视图或空的候选列表），不会返回 NULL，除非 engine 本身是 NULL。
// - 按键类函数返回「信封」：
//       {"action":"update","view":{…}}                        引擎吃掉了按键，按新视图刷新
//       {"action":"commit","text":"你好","ghost":null,"view":{…}}  把 text 写进输入框，再按 view 刷新
//       {"action":"pass"}                                     引擎不处理，按键交还给键盘
//   view 的字段见 crates/ime-ffi/src/view.rs（CandidateWindowViewModel 的精简版）。
// - 分页：触屏键盘的候选栏是一条可以一直滚动的列表，高亮的始终是全部候选里的第 0 个，所以让引擎停在第 0 页：
//   「加载更多」用 ime_engine_candidates（不改引擎状态），不要用 IME_KEY_PAGE_DOWN。
//   IME_KEY_PAGE_UP / IME_KEY_PAGE_DOWN 只移动视图里 visible_candidates 所在的那一页；
//   IME_KEY_SPACE 和 ime_engine_refresh_after_ai 都会先回到第 0 页。
// - 正在输入（ime_engine_is_composing）时，IME_KEY_SPACE、IME_KEY_ENTER、ime_engine_commit_full_sentence
//   都不会返回 pass，其中后两个一定返回 commit。
#ifndef IME_FFI_H
#define IME_FFI_H

#include <stdbool.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

// 2：新增 ime_engine_candidates、ime_engine_reload_user_dict；空格和 refresh_after_ai 先回到第 0 页；
//    正在输入时整句上屏一定上屏、光标键不再 pass；load_llm 先卸载已有模型；拼音串有长度上限
// 3：新增 ime_engine_voice_vocabulary、ime_engine_correct_voice_text
// 4：新增桌面键码、ime_engine_set_english、ime_engine_refresh_after_ai_desktop、个人记忆删除
// 5：新增 ime_local_llm_generate / cancel_generate、星语进程内 Nova 整句生成
// 6：新增九宫格（T9）输入模式与空闲联想 ime_engine_predict_next；视图 JSON 新增 candidate_blocks
// 7：新增 ime_engine_add_user_word / remove_user_word / list_user_words（键盘「添加词条」入口）
// 8：新增 ime_engine_reset_nova_tree（上屏/取消亦会自动清 Nova 前缀树）
// 9：ime_engine_load_nova 增加 tree_cap 参数
// 9：新增 ime_engine_can_forget_candidate（纯增量，兼容旧版，不升版本号）
#define IME_FFI_ABI_VERSION 9

typedef struct ime_engine ime_engine;

// ime_engine_key 的 kind
enum {
    // value 是 Unicode 码点。中文模式下：小写字母进拼音串；大写字母在输入中途进拼音串（中英混输的词边界），
    // 空闲时 pass；单引号 ' 在输入中途是分词符（返回 update），空闲时 pass；其他字符（数字、标点、非 ASCII、
    // 非法码点）一律 pass。英文模式下全部 pass。
    // 拼音串最长 100 字节：到了上限，再来的字母和分词符被吃掉（返回 update，视图不变）。
    IME_KEY_CHAR = 0,
    // 提交全部候选里的第 0 个（先回到第 0 页，与之前有没有翻页无关）。第 0 个若只覆盖前一部分拼音，
    // 返回 update，剩下的继续选；没有任何候选时与 IME_KEY_ENTER 相同。空闲时 pass。
    IME_KEY_SPACE = 1,
    IME_KEY_ENTER = 2,          // 已选定的词 + 剩余字母原样上屏；空闲时 pass
    IME_KEY_BACKSPACE = 3,
    IME_KEY_TOGGLE_ENGLISH = 4, // 切换中 / 英文；输入中途切换会先把原样字母上屏
    IME_KEY_ESCAPE = 5,
    IME_KEY_PAGE_UP = 6,        // 这两个只移动视图里返回的那一页（见上面「分页」）
    IME_KEY_PAGE_DOWN = 7,
    IME_KEY_CURSOR_LEFT = 8,    // 拼音光标按音节左移。正在输入时这两个键一定返回 update，空闲时 pass
    IME_KEY_CURSOR_RIGHT = 9,   // 拼音光标按音节右移，移过最后一个音节回到整句
    IME_KEY_UP = 10,            // 桌面端：上一个候选（位于第 1 页首项时移至「整句」行）
    IME_KEY_DOWN = 11,          // 桌面端：下一个候选（位于「整句」行时回到首项）
    IME_KEY_DIGIT = 12,         // 桌面端：value 为 1..=9，提交当前页第 value 个候选
    IME_KEY_DELETE = 13,        // 桌面端：前向删除光标右侧字母
    IME_KEY_TAB = 14,           // 桌面端：整句模式切到下一个候选词块；空闲时采纳 Ghost Text，经典模式选第一个英文候选
    IME_KEY_HOME = 15,          // 桌面端：拼音光标跳至首个音节
    IME_KEY_END = 16,           // 桌面端：拼音光标回到句尾整句模式
    IME_KEY_CURSOR_RIGHT_CHAR = 17, // 桌面端：拼音光标逐字母右移（便于音节内部改错）
    IME_KEY_SPACE_SELECTED = 18,    // 桌面端：提交当前页高亮候选（或已选中的整句行），不强制回第 0 页
    IME_KEY_SHIFT_TAB = 19,     // 桌面端：整句模式切到下一个单字音节的编码（显示该字备选）
};

int32_t ime_ffi_abi_version(void);

// 创建引擎。lexicon_path 是 AIMELX03 词库文件（只读 mmap，不占进程内存配额）。
// user_dict_path 可为 NULL（个人词频只留在内存里）；否则从该文件读取，每次输入结束后由后台线程写回
// （先写同目录下的临时文件再改名；写入失败只在标准错误上报告一次，输入不受影响）。
// 两个路径都必须是 UTF-8；user_dict_path 非 NULL 却不是 UTF-8 时创建失败，不会悄悄当成 NULL。
// 失败返回 NULL，*error_out（可为 NULL）得到一段说明，用 ime_string_free 释放。
ime_engine *ime_engine_new(const char *lexicon_path, const char *user_dict_path, char **error_out);
// 销毁引擎（会等个人词库写完，最多 2 秒）。不能与这个引擎上的任何其他调用并发；
// 调用时不得有别的线程正在使用它，之后也不能再用。返回后两个回调都不会再被调用。
void ime_engine_free(ime_engine *engine);

char *ime_engine_key(ime_engine *engine, int32_t kind, uint32_t value);
// 点选候选，global_index 是全部候选里的下标（与 ime_engine_candidates 的下标一致）
char *ime_engine_select_candidate(ime_engine *engine, uint32_t global_index);
// 选整句面板里某个词块的备选：visible_index 是当前页内候选下标，start/end 是词块在整句里的字符区间，
// from 是备选起始字符下标（引擎夹到 start..end），alt_text 是 UTF-8 备选文字。
// 覆盖整段输入时直接上屏，否则锁住这一段继续组句。返回动作信封 JSON。
char *ime_engine_pick_nova_choice(ime_engine *engine, uint32_t visible_index,
                                  uint32_t start, uint32_t end, uint32_t from,
                                  const char *alt_text);
// 按词块音节区间 [start_syl, end_syl) 现算完整备选池（对齐星语 all_alternatives），
// 返回 [{"text":…,"confidence":…,"from":…}, …] JSON 数组（用 ime_string_free 释放）。
// 点开任意词块都实时查询，保证改词后备选栏刷新且包含被替换掉的原词。
char *ime_engine_nova_block_alt_pool(ime_engine *engine, uint32_t start_syl, uint32_t end_syl);
// 点击预编辑栏的第 index 个音节；再点一次同一个音节回到整句。
// 在点的音节上选字之后回到整句（选到句尾且整句都已选定时直接上屏）；点着已选定的音节按退格，撤销那里的选字
char *ime_engine_tap_syllable(ime_engine *engine, uint32_t index);
// 九宫格音节筛选栏点选音节：锁定（或再次点选解锁）输入串字节区间 [start, end) 为指定拼音音节 syllable，返回动作信封 JSON
char *ime_engine_select_t9_syllable(ime_engine *engine, const char *syllable, uint32_t start, uint32_t end);
// 空闲态结合当前光标前上文（Bigram + 个人习惯 + 高频词）返回至多 limit 条下一词联想 JSON 数组（如 ["天气","晚上"]）
char *ime_engine_predict_next(const ime_engine *engine, uint32_t limit);
// 忘掉第 visible_index 个当前页内候选对应的个人记忆（桌面上 Shift+Delete、触屏上长按删词）：
// 连同它的词频、自造词、上文改选、搭配加成一起清掉，然后按新词库重算候选。
// 返回 {"deleted":true,"view":{…}}（用 ime_string_free 释放）；deleted 为 false 表示没有个人记忆可删
// （系统词库自带的词删不掉，deleted 永远是 false，候选也不变）。不在组合中时返回 deleted=false + 当前视图。
char *ime_engine_forget_candidate(ime_engine *engine, uint32_t visible_index);
// 星语整句：只读判断词块 / 备选 [start_syl, end_syl) + text 是否有个人记忆可删，返回 {"ok":true/false}；
// 以及删掉该词块 / 备选的个人记忆并重算候选，返回 {"deleted":bool,"view":{…}}（用 ime_string_free 释放）。
char *ime_engine_can_forget_nova_block(ime_engine *engine, uint32_t start_syl, uint32_t end_syl,
                                       const char *text);
char *ime_engine_forget_nova_block(ime_engine *engine, uint32_t start_syl, uint32_t end_syl,
                                   const char *text);
// 只读判断第 visible_index 个当前页候选能否删掉个人记忆（长按候选先问「能不能删」），
// 返回 {"ok":true/false}（用 ime_string_free 释放）。不修改引擎状态。
char *ime_engine_can_forget_candidate(ime_engine *engine, uint32_t visible_index);
// 清空全部个人记忆（词频、自造词、搭配、上文改选）并重算候选，返回新视图 JSON（用 ime_string_free 释放）。
// 系统词库不受影响；正在输入的拼音会按清空后的词库重算。
char *ime_engine_clear_user_dict(ime_engine *engine);
// 手动添加一条个人词条（键盘「添加词条」入口）。code 是敲击编码（英文如 github），
// text 保留原样大小写（如 GitHub，不会被改成小写）。按主动改选权重写入并立即落盘。
// 返回 {"ok":true} 或 {"ok":false,"error":…}（编码为空、或纯小写英文回显被过滤时），用 ime_string_free 释放。
// 两个参数必须 NUL 结尾的 UTF-8。
char *ime_engine_add_user_word(ime_engine *engine, const char *code, const char *text);
// 删除一条个人词条，返回 {"ok":true,"removed":bool}，删完立即落盘。
char *ime_engine_remove_user_word(ime_engine *engine, const char *code, const char *text);
// 列出手动添加的全部个人词条（打字学来的不列），按最近使用倒序，返回
//   {"words":[{"code":…,"text":…,"count":…},…]}
char *ime_engine_list_user_words(ime_engine *engine);
// 把当前整句预览上屏；没有输入时返回 pass。正在输入时一定返回 commit：解码不出整句时
// （在已选定的片段里再次改选之后可能没有任何候选），上屏的是「已选定的词 + 剩余字母原样」，与 IME_KEY_ENTER 相同
char *ime_engine_commit_full_sentence(ime_engine *engine);

// 当前视图（只有 view 对象，没有信封）
char *ime_engine_view(ime_engine *engine);
// 不改变引擎分页状态地取全部候选里的 [offset, offset + count)。返回
//   {"total":86,"offset":30,"candidates":[{"text":…,"preedit":…,"consumed_len":…,"tag":…,"ai_boosted":…},…]}
// 没有输入时 total 为 0、candidates 为空。键盘的候选栏用它「加载更多」，引擎始终停在第 0 页。
// candidates 里的对象与视图 visible_candidates 里的相同；offset 原样返回，超出 total 时 candidates 为空；
// count 超过 200 按 200 算。
char *ime_engine_candidates(ime_engine *engine, uint32_t offset, uint32_t count);
// 异步 AI 结果到达后调用：重排候选，返回新视图。引擎先回到第 0 页再重排，所以返回的总是第 0 页，
// 宿主此前用 PAGE_DOWN 翻到后面也照常应用结果。光标停在某个音节上时列表是该音节的候选，不受影响
char *ime_engine_refresh_after_ai(ime_engine *engine);
// 桌面端版本：仅在用户尚未翻页、未移动高亮项、未切到「整句」行时应用异步 AI 重排，避免数字选词错位
char *ime_engine_refresh_after_ai_desktop(ime_engine *engine);
// 幂等设置中/英直通模式：状态不变时无副作用；正在输入中切到英文会先把已锁定词块与剩余字母原样上屏
char *ime_engine_set_english(ime_engine *engine, bool english);
// 当前个人词库已学习的词条总数；engine 为 NULL 返回 0
uint32_t ime_engine_user_dict_count(const ime_engine *engine);

// 光标前的文本，作为解码和 AI 选词的上文。NULL 表示拿不到（退回引擎自己的上屏历史）
void ime_engine_set_context(ime_engine *engine, const char *text_before_cursor);
// 放弃当前输入，不上屏
void ime_engine_reset(ime_engine *engine);
// 导出当前未完成组合的快照 JSON（用 ime_string_free 释放）；当前没有未上屏输入或 engine 为 NULL 时返回 NULL。
// 供宿主在切换应用、截图或键盘收起前暂存，回到同一输入框时用 ime_engine_restore_snapshot 恢复继续选字
char *ime_engine_snapshot(const ime_engine *engine);
// 从快照 JSON 恢复未完成组合，返回动作信封 JSON（恢复成功为 update，快照为空或无法解析时为 pass；用 ime_string_free 释放）
char *ime_engine_restore_snapshot(ime_engine *engine, const char *snapshot_json);
bool ime_engine_is_composing(const ime_engine *engine);
bool ime_engine_is_english(const ime_engine *engine);
// 最近一次按键是否还在等本地模型 / 宿主选词的结果。以下情况变回 false：结果被采纳（随即 ai_notify 回调）、
// 本地模型打分失败、宿主答复 NULL 或答复不在候选里、请求作废（新的按键不需要结果、ime_engine_reset、上屏、
// 加载 / 卸载模型；等的是宿主选词时，安装 / 卸载选词器也会作废它）；宿主选词请求发出后超过 4 秒还没有答复，
// 也变回 false。同一输入之后再重排（ime_engine_refresh_after_ai、移动光标）会重新发出请求，又变回 true。
// 超过 4 秒才送达的答复一律丢弃：这次请求还登记着时得到 IME_CHOICE_TIMED_OUT；同一输入重新发出了请求、
// 输入变了 / 结束了（或者上面其他作废的情况）之后，旧请求作废，宿主收到它的作废通知（request_json 为 NULL），
// 此后再送达的答复得到 IME_CHOICE_STALE。engine 为 NULL 返回 false。
// 界面用不着它（等 ai_notify 回调即可）；评测和测试用它判断什么时候读结果
bool ime_engine_ai_pending(const ime_engine *engine);

// 应用设置。JSON 里的字段都可省略：
//   {"fuzzy":{"z_zh":true,"c_ch":true,"s_sh":true,"n_l":false,"f_h":false,
//             "in_ing":true,"en_eng":true,"an_ang":true,"typo_correction":true},
//    "page_size":30,
//    "scene":"General",          General | CodeEditor | Chat | Academic | Document
//    "context_memory":true,      用户在某段上文下主动改选过的词，下次同样的上文直接排首位（默认开）
//    "emoji":true,               常用词候选（中文词，和英文词库里的 ok、lol 等）后面跟上对应的表情
//                                （默认开；表情候选的 tag 是 "[表情]"，选中只上屏表情）
//    "memory_blocks_model":false, 个人记忆首选是否连本地模型也不问（默认否：记忆与模型分数一起裁决）
//    "chooser_memory":"taught",  个人记忆首选遇到宿主选词器时：blocked = 不问，contested = 候选里至少两个词
//                                  都有近期个人记忆才问，always = 有上文就问，taught = 首选曾被主动改选过、
//                                  记忆强度仍在门槛以上、而且没有争议时不问，其余有上文就问（默认）
//    "touch_syllable_editing":true, 触屏音节改写语义（iOS 默认 true；macOS 桌面端设为 false）
//    "ghost_text":false,         是否开启上屏后 Tab 续写预测（默认 false）
//    "t9_mode":false,            九宫格（T9 2–9 数字键）中文拼音模式（默认 false）
//    "shuangpin":"none"          双拼方案：none（全拼）/ xiaohe / ziranma / mspy / sogou / ziguang / abc / pyjj
//   }
// 成功返回 0，JSON 解析失败返回 -1（设置保持不变）。
int32_t ime_engine_configure(ime_engine *engine, const char *settings_json);

// 个人词库文件若被别的键盘进程改过（修改时间或大小与本引擎上次读写时不同）就重新读入。
// 返回 1 = 重新读入了，0 = 没有变化或没有启用持久化，-1 = 读取失败（保留内存里的词库）。键盘每次出现时调用。
// 在调用线程上做文件 I/O：通常只是一次 stat；真要重新读入时，20,000 条记录的词库约 15 ms。
// 本引擎已经交给后台线程的写入会先写完再比较；文件被删掉按「变成空词库」重新读入（返回 1）；
// 正在输入时按新词库重算候选（之后用 ime_engine_view 取视图）。engine 为 NULL 返回 -1。
int32_t ime_engine_reload_user_dict(ime_engine *engine);

// 导出个人词库中用于语音识别偏置的词表 JSON 数组（如 ["王方","晓彤"]），max_words 上限 500；
// 返回的字符串用 ime_string_free 释放；engine 为 NULL 时返回 NULL。
char *ime_engine_voice_vocabulary(const ime_engine *engine, uint32_t max_words);

// 用个人词库与系统词库对语音识别结果做保守同音词纠错，返回纠错后的 UTF-8 字符串（用 ime_string_free 释放）；
// engine 或 text 为 NULL，或 text 不是合法 UTF-8 时返回 NULL。
char *ime_engine_correct_voice_text(const ime_engine *engine, const char *text);

// ---------------------------------------------------------------------------
// AI 选词。规则重排始终开启、同步完成；下面两种「大模型」后端的结果异步到达，二选一：
//   本地模型：llama.cpp 在本进程内给候选打分（ime_engine_load_llm）
//   宿主选词：引擎把上文、拼音、候选交给宿主去选（ime_engine_set_chooser），iOS 上接 Apple 的端侧模型
// 两个都装上时只用本地模型。
// ---------------------------------------------------------------------------

// 异步 AI 结果就绪时回调。本地模型的结果在引擎的后台线程上触发，宿主选词的结果在调用
// ime_engine_deliver_choice 的线程上触发；不要依赖具体是哪个线程，收到后转到自己的线程调用
// ime_engine_refresh_after_ai。只有当前输入还在等这个结果时才回调（见 IME_CHOICE_ACCEPTED）。
// callback 传 NULL 取消。本函数返回后，旧回调保证不会再被调用。
typedef void (*ime_notify_callback)(void *user);
void ime_engine_set_ai_notify(ime_engine *engine, ime_notify_callback callback, void *user);

// 这个构建是否包含本地模型支持
bool ime_llm_supported(void);
// 加载 GGUF 模型（只读 mmap，权重不占进程内存配额）。在调用线程上完成，耗时几十到几百毫秒，
// 不要在主线程调用；加载期间不占引擎的锁，按键不受影响。threads <= 0 表示自动。
// 已经装有模型时，先卸载并释放旧的再加载新的，两份模型不会同时驻留（Mac 上实测：单个模型约 66 MiB，
// 以前先加载后替换时切换瞬间约 134 MiB）。所以加载失败之后引擎里没有模型（ime_engine_llm_loaded 为 false），
// 不会留着旧的。旧模型若正在打分，最多等 2 秒让它放手。并发的加载排队执行。
// 成功返回 0；失败返回 -1，*error_out（可为 NULL）得到说明，用 ime_string_free 释放。
int32_t ime_engine_load_llm(ime_engine *engine, const char *model_path, int32_t threads, char **error_out);
// 卸载本地模型（正在进行的打分会被取消）。可以在主线程调用：释放在引擎的锁之外进行，约几到十几毫秒。
// 释放的是模型的上下文和缓冲区；若此刻正有一次打分在进行，要等它注意到取消之后才在后台线程上释放
// （Mac 上实测：卸载返回时 84–88 MiB，0.5–2 秒后回落）。
// phys_footprint 不会回到加载前：Mac 上实测基线 3–6 MiB，加载后约 63 MiB，第一次卸载后约 17 MiB，
// 反复加载 / 卸载几轮后稳定在约 41–46 MiB；留下的内存下次加载会复用，不会无限增长。
void ime_engine_unload_llm(ime_engine *engine);
bool ime_engine_llm_loaded(const ime_engine *engine);

// 星语式进程内 Nova 整句生成：逐字 beam + 全词表精确 logprob + 读音先验，不依赖 llama-server。
// 与本地模型打分（LlmScorer）互斥占用同一本地模型槽位（iOS 内存放不下两个 backend）：
// 加载 Nova 会先卸掉 LlmScorer，加载 LlmScorer 也会先卸掉 Nova；二者不会同时驻留。
// 需要 libs 编译时启用 llama / llama-dlopen 特性，否则 ime_llm_supported() 为 false，加载返回错误。
//   model_path    GPT-2 / Nova GGUF（如内置 nova-1-gpt2.gguf）
//   charmap_path  双拼码→汉字表（nova-gpt2-v1-charmap.tsv）
//   beam_width    束宽，0 用默认 20，范围 1..32
//   tree_cap      tree_lm 前缀树节点上限；0 用平台默认（iOS 1024 / PC 4096）。
//                 挡位切换必须先 unload_nova，再以新 cap 调用本接口。
// 与 load_llm 一样在调用线程上完成、期间不占引擎锁，不要在主线程调用。
// 成功返回 0；失败返回 -1，*error_out（可为 NULL）得到说明，用 ime_string_free 释放。
int32_t ime_engine_load_nova(ime_engine *engine, const char *model_path, const char *charmap_path,
                             int32_t beam_width, int32_t tree_cap, char **error_out);
void ime_engine_unload_nova(ime_engine *engine);
bool ime_engine_nova_loaded(const ime_engine *engine);
// 等后台整句生成结束后截掉 Nova 前缀树，清掉跨句累积的节点。普通上屏 / 取消无需调用，
// 引擎内部已经异步清过；宿主只在手动重启 / 切模型等需要同步确认的场景使用。
void ime_engine_reset_nova_tree(ime_engine *engine);

// 宿主选词器。request_json 非 NULL 时是一次请求：
//     {"id":7,"context":"上文","pinyin":"shiyan","candidates":["实验","誓言"]}
// 候选的第 0 项是当前首选。宿主选好后调用 ime_engine_deliver_choice(engine, id, 选中的文本)，
// 选不出来就传 NULL。request_json 为 NULL 表示编号 id 的请求已经作废，可以中止对应的计算。
// 回调在引擎的后台线程上执行；作废通知（request_json 为 NULL）也可能在调用 ime_engine_set_chooser、
// ime_engine_load_llm 的线程上、在那次调用返回之前执行。request_json 只在回调期间有效。
// 作废通知可能先于同一编号的请求到达（请求发出的瞬间恰好被作废）：那个请求的答复只会得到 IME_CHOICE_STALE。
// callback 传 NULL 卸载；传新的回调是替换：等待中的请求作废，作废通知发给旧回调，新回调只收到之后的请求。
// 本函数返回后，旧回调保证不会再被调用。
typedef void (*ime_chooser_callback)(void *user, uint64_t id, const char *request_json);
void ime_engine_set_chooser(ime_engine *engine, ime_chooser_callback callback, void *user);

enum {
    // 采纳：结果已记下。当前输入若还在等它，触发 ai_notify 回调，候选在随后的 ime_engine_refresh_after_ai 里重排；
    // 输入已经变了或结束了则不回调，结果留在缓存里，下次同样的上文和拼音直接用上
    IME_CHOICE_ACCEPTED = 0,
    IME_CHOICE_NO_ANSWER = 1,   // 宿主没有结果
    IME_CHOICE_IMPLAUSIBLE = 2, // 文本不在这次请求的候选里，丢弃
    IME_CHOICE_STALE = 3,       // 不是当前等待中的请求（已被新的请求取代、已经作废或答复过），丢弃
    IME_CHOICE_TIMED_OUT = 4,   // 超过 4 秒才送达、这次请求还登记着，丢弃（已经作废的请求得到 STALE）
};
int32_t ime_engine_deliver_choice(ime_engine *engine, uint64_t id, const char *text);

// 当前进程的 phys_footprint（字节），也就是 iOS 用来判定键盘扩展是否超限的那个数。非 Apple 平台返回 0
uint64_t ime_phys_footprint(void);

// 立即释放进程级本地模型缓存并向系统归还空闲堆页（用于 iOS 内存警告或键盘退入后台防 Jetsam 强杀）
void ime_release_memory_caches(void);

// 只释放进程内常驻本地模型的推理上下文（KV 缓存、计算缓冲、logits 缓冲），保留模型本体，并归还空闲堆页。
// 键盘全部收起时调用：挂起期间的常驻内存降到只剩模型本体；下一次打分时在引擎后台线程上自动重建上下文
// （Mac 实测 2–3 ms），不需要重新解析 GGUF，打分结果与释放前逐位相同。会等正在进行的打分取消退出，
// 应在后台线程调用。进程里没有加载本地模型时只归还空闲堆页。
void ime_trim_local_model_context(void);

// 查询进程级本地模型共享缓存（SHARED_LLM）：
// - model_path 为 NULL：只要进程缓存里当前驻留着任意本地模型就返回 true；
// - model_path 非 NULL：进程缓存里驻留着该路径对应的同一份模型文件（规范路径、大小、修改时间一致）时返回 true。
bool ime_is_local_model_cached(const char *model_path);

// 用本地 GGUF 模型执行单序列贪心文本生成（可选临时挂载 LoRA GGUF 适配器），供语音整理等端侧任务使用。
// - 若进程共享缓存 SHARED_LLM 已驻留同一份 model_path，直接复用已 mmap 的模型权重不重复加载；
//   生成期间先释放原打分上下文以压低峰值内存，结束后立即释放生成上下文与 LoRA 并归还空闲堆页。
// - 若未命中 SHARED_LLM，则以最小单序列参数临时加载模型并在本次生成结束后立即释放。
// - lora_path / stop_str 均可为 NULL（不挂载 LoRA / 仅遇 EOG 停止）；lora_scale <= 0 默认 1.0；
//   n_ctx <= 0 默认 768；max_tokens <= 0 默认 160。
// - 成功返回生成的 UTF-8 字符串（用 ime_string_free 释放）；失败或取消返回 NULL，*error_out（可为 NULL）写入原因。
// - 耗时操作，绝不可在主线程调用。
char *ime_local_llm_generate(
    const char *model_path,
    const char *lora_path,
    float lora_scale,
    const char *prompt,
    int32_t n_ctx,
    int32_t max_tokens,
    const char *stop_str,
    char **error_out
);

// 取消正在进行的 ime_local_llm_generate；可在任意线程随时调用，不阻塞。
void ime_local_llm_cancel_generate(void);

void ime_string_free(char *string);

#ifdef __cplusplus
}
#endif

#endif // IME_FFI_H
