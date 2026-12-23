// ime-llm 垫片层：把 llama.cpp 的 C API 收窄成一组稳定的 C ABI。
//
// 约定：
//   - 只出现定宽整数、float、指针和一个不透明句柄；Rust 一侧不声明 llama.cpp 的任何结构体，
//     因此升级 llama.cpp（其参数结构体经常变动）只需重新编译本垫片
//   - 所有函数都不会抛出 C++ 异常；会触发 llama.cpp 内部断言的输入在垫片里提前拦截并返回错误码
//   - 同一个句柄不可并发调用（由 Rust 一侧加锁保证）；中止回调可在任意线程被读取
//   - 修改任何已有函数的签名或语义时必须递增 IME_LLM_ABI_VERSION
#ifndef IME_LLM_SHIM_H
#define IME_LLM_SHIM_H

#include <stdbool.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#if defined(__GNUC__) || defined(__clang__)
#define IME_LLM_API __attribute__((visibility("default")))
#else
#define IME_LLM_API
#endif

#define IME_LLM_ABI_VERSION 6

// ime_llm_load 的 flags 位
#define IME_LLM_FLAG_VERBOSE 1u // 输出 llama.cpp 日志到 stderr（默认静默）
#define IME_LLM_FLAG_NO_MMAP 2u // 不使用 mmap（默认 mmap，权重页不计入 phys_footprint）
#define IME_LLM_FLAG_REPACK  4u // 允许权重重排 use_extra_bufts（默认关闭；开启会把权重复制进匿名内存）

// ime_llm_decode 的返回值
#define IME_LLM_DECODE_OK        0
#define IME_LLM_DECODE_NO_SLOT   1    // KV 缓存放不下本批（状态已恢复到调用前）
#define IME_LLM_DECODE_ABORTED   2    // 被中止回调打断（本批写入的位置已被移除）
#define IME_LLM_DECODE_BAD_INPUT (-1) // llama.cpp 判定输入批非法（状态未变）
#define IME_LLM_ERR_ARGS         (-100) // 垫片层参数检查未通过（状态未变）
#define IME_LLM_ERR_EXCEPTION    (-101) // 捕获到 C++ 异常（状态未知，调用方应清空 KV）
#define IME_LLM_ERR_CONTEXT      (-102) // 上下文已释放且重建失败（状态未变，调用方应清空 KV 后重试）
#define IME_LLM_ERR_STATE        (-103) // ime_llm_kv_seq_move 没搬成（这个序列已经没了，调用方应清空 KV）
// 其余负值为 llama.cpp 的致命错误（状态未知，调用方应清空 KV）

// ime_llm_generate 的负值错误码（>= 0 表示写入 out_utf8 的有效 UTF-8 字节数，不含 NUL）
#define IME_LLM_GEN_ERR_ARGS      (-100) // 参数不合法
#define IME_LLM_GEN_ERR_EXCEPTION (-101) // 捕获到 C++ 异常
#define IME_LLM_GEN_ERR_CONTEXT   (-102) // 创建临时生成上下文失败
#define IME_LLM_GEN_ERR_ABORTED   (-103) // 被中止回调取消
#define IME_LLM_GEN_ERR_OVERFLOW  (-104) // prompt 超出本次生成的 n_ctx 上限
#define IME_LLM_GEN_ERR_LORA      (-105) // 加载或应用 LoRA 适配器失败
#define IME_LLM_GEN_ERR_DECODE    (-106) // llama_decode 失败

typedef struct ime_llm ime_llm;

// 返回 true 表示请求中止当前的 ime_llm_decode
typedef bool (*ime_llm_abort_fn)(void *user);

IME_LLM_API int32_t ime_llm_abi_version(void);

// 加载模型并创建上下文。失败返回 NULL，并把以 NUL 结尾的错误说明写入 err（最多 err_cap 字节）。
//   n_ctx          上下文长度（所有并行序列共用，kv_unified）
//   n_threads      线程数；<= 0 表示自动（性能核数量，上限 4）
//   n_gpu_layers   放到 GPU 的层数；0 = 纯 CPU（此时不初始化任何 GPU 设备）
//   n_seq_max      并行序列数上限
//   n_outputs_max  单次 decode 可请求 logits 的 token 数上限（每行占 n_vocab * 4 字节）
// n_seq_max 与 n_outputs_max 先按 ime_llm_resolve_limits 的规则收敛，实际生效的值用下面的查询函数读取。
IME_LLM_API ime_llm *ime_llm_load(const char *model_path, int32_t n_ctx, int32_t n_threads, int32_t n_gpu_layers,
                                  int32_t n_seq_max, int32_t n_outputs_max, uint32_t flags, char *err, int32_t err_cap);

// ime_llm_load 对并行序列数与 logits 行数的收敛规则（不需要模型，可单独调用）：
//   *n_seq_max     不超过 llama.cpp 序列数上限的一半（另一半见 ime_llm_n_seq_ids），也不超过 n_ctx
//   *n_outputs_max 不小于收敛后的 *n_seq_max，也不超过 n_ctx
// 于是总有 *n_seq_max <= *n_outputs_max <= n_ctx；输出缓冲为 *n_outputs_max * n_vocab * 4 字节。
// 三个值都必须为正；参数不合法返回 0（不修改输出），成功返回 1。
IME_LLM_API int32_t ime_llm_resolve_limits(int32_t n_ctx, int32_t *n_seq_max, int32_t *n_outputs_max);
IME_LLM_API void ime_llm_free(ime_llm *h);

// 释放推理上下文（KV 缓存、计算缓冲、logits 输出缓冲、批缓冲）和 ime_llm_generate 留着的生成会话，
// 保留已加载的模型（mmap 权重与词表）。
// 之后 KV 缓存视为空：kv_clear / kv_seq_rm / kv_seq_cp 是无操作，logprobs 返回错误，
// 下一次 ime_llm_decode 会按 ime_llm_load 时的参数自动重建上下文（也可先调用 ime_llm_restore_context 提前重建）。
// 已经释放时什么也不做。
IME_LLM_API void ime_llm_release_context(ime_llm *h);
// 按 ime_llm_load 时的参数重建上下文。上下文已存在时直接返回 0；失败返回非 0 并把错误说明写入 err（可为 NULL）。
IME_LLM_API int32_t ime_llm_restore_context(ime_llm *h, char *err, int32_t err_cap);
// 上下文当前是否已释放（1 = 已释放，0 = 存在）
IME_LLM_API int32_t ime_llm_context_released(const ime_llm *h);

// 实际生效的参数
IME_LLM_API int32_t ime_llm_n_vocab(const ime_llm *h);
IME_LLM_API int32_t ime_llm_n_ctx(const ime_llm *h);
IME_LLM_API int32_t ime_llm_n_batch(const ime_llm *h);
IME_LLM_API int32_t ime_llm_n_seq_max(const ime_llm *h);
// ime_llm_kv_* 和 ime_llm_row_* 接受的序列号是 0..n_seq_ids，多于 ime_llm_decode 能用的 0..n_seq_max。
// 多出来的序列号不增加任何缓冲，只用来占住 KV 单元：一个单元要等所有序列都不要它了才释放
IME_LLM_API int32_t ime_llm_n_seq_ids(const ime_llm *h);
IME_LLM_API int32_t ime_llm_n_outputs_max(const ime_llm *h);
IME_LLM_API int32_t ime_llm_n_threads(const ime_llm *h);

// 设置中止回调（NULL 取消）。回调会在 decode 的计算过程中被反复调用，必须足够轻且不得抛出异常/恐慌。
IME_LLM_API void ime_llm_set_abort_callback(ime_llm *h, ime_llm_abort_fn cb, void *user);

// 分词（add_special = false, parse_special = false）。
// 返回 token 数；若 cap 不足返回所需数量的相反数（此时 out 内容未定义）；INT32_MIN 表示失败。
IME_LLM_API int32_t ime_llm_tokenize(const ime_llm *h, const char *text, int32_t text_len, int32_t *out, int32_t cap);

// KV 缓存操作，语义同 llama_memory_clear / llama_memory_seq_rm / llama_memory_seq_cp
// （p0 < 0 表示从 0 开始，p1 < 0 表示到末尾）。seq_rm 返回 1 成功、0 失败。
IME_LLM_API void ime_llm_kv_clear(ime_llm *h);
IME_LLM_API int32_t ime_llm_kv_seq_rm(ime_llm *h, int32_t seq, int32_t p0, int32_t p1);
IME_LLM_API void ime_llm_kv_seq_cp(ime_llm *h, int32_t src, int32_t dst, int32_t p0, int32_t p1);
// 把序列 src 改成序列 dst：它的 KV 单元搬到最前面的空位（内容原样抄过去，不重算），留着的概率分布也跟着走。
// dst 和序列 0 必须是空的，src 的单元不能和别的序列共用；src、dst 都不能是 0。成功返回 0，负值为错误
IME_LLM_API int32_t ime_llm_kv_seq_move(ime_llm *h, int32_t src, int32_t dst);

// 解码一批 token：第 i 个 token 为 tokens[i]，位置 pos[i]，由序列 seq[i] 起的 n_seq[i] 个序列共用（至少 1 个；
// 只算一次、只占一个 KV 单元，这几个序列在它之前的内容必须完全相同），want[i] != 0 表示需要它的 logits。
// 返回值见 IME_LLM_DECODE_*。
IME_LLM_API int32_t ime_llm_decode(ime_llm *h, const int32_t *tokens, const int32_t *pos, const int32_t *seq,
                                   const int32_t *n_seq, const uint8_t *want, int32_t n);

// 读取最近一次 decode 中第 batch_index 个 token（必须 want != 0）之后的下一 token 对数概率：
// 对整个词表做精确 log-softmax，out[k] = log P(targets[k])。成功返回 0。
IME_LLM_API int32_t ime_llm_logprobs(ime_llm *h, int32_t batch_index, const int32_t *targets, int32_t n_targets, double *out);

// 把这一行概率分布留到以后用，记在序列号 seq 名下（一个序列号留一行，覆盖原来的）。整行 logits 有 n_vocab 个数，
// 这里只存输出层之前的那个向量和归一化常数（Qwen2.5-0.5B 每行约 1 KB），读的时候再和要查的那几个 token 的权重相乘。
// 返回 1 表示存好了；0 表示这个模型或这种权重布局做不到（输出层不是一次单纯的矩阵乘法、权重不在普通内存里），
// 只能用 ime_llm_logprobs 现读；负值为错误。释放上下文后全部作废
IME_LLM_API int32_t ime_llm_row_keep(ime_llm *h, int32_t batch_index, int32_t seq);
// 读留在序列号 seq 名下的那一行，含义同 ime_llm_logprobs
IME_LLM_API int32_t ime_llm_row_logprobs(const ime_llm *h, int32_t seq, const int32_t *targets, int32_t n_targets, double *out);

// 用已加载的同一个模型执行单序列贪心文本生成（可选挂载 LoRA 适配器）。
// 为控制 iOS 键盘扩展（177 MiB 上限）峰值内存：进入前先释放原打分上下文，使用独立的轻量单序列上下文
// （n_seq_max = 1, n_outputs_max = 3, n_batch <= 63）推理，原打分上下文留待下次打分按需重建。
// 完整提示词是 fixed_prefix 接 prompt（parse_special = true，支持 <|im_start|>/<|im_end|> 等控制符）：
//   fixed_prefix         每次都一样的开头（系统提示词），可为 NULL。给了它，生成上下文、LoRA 和这段开头的 KV
//                        会留到下次调用直接接着用，直到打分、ime_llm_release_context 或 ime_llm_free 时释放；
//                        不给则结束后立即释放并归还空闲堆页。两段分开分词，应在控制符或换行处断开
//   prompt               每次不同的部分；为空时只把 fixed_prefix 准备好，返回 0
//   draft                预计输出会大段照抄的文字（语音整理时就是还没整理的原话），可为 NULL。每一步顺带检查它接下来的
//                        2 个 token，和模型自己选的相同就直接收下，不同就丢掉，所以输出仍由模型决定。一次算几个
//                        token 会让 logits 有零点几 nat 的出入，所以两种写法分数接近时（实测相差 0.31 nat 以内）
//                        可能和不给草稿时选得不一样
//   n_ctx                生成上下文长度（<= 0 默认 768，夹紧到 [256, 2048]）
//   max_tokens           最多生成 token 数（必须 > 0）
//   stop_str             可选停止串（NULL 或空串表示仅遇 EOG token 停止）
//   lora_path            可选 LoRA GGUF 路径（NULL 或空串表示不挂载）
//   lora_scale           LoRA 缩放系数（<= 0 默认 1.0）
//   out_utf8 / out_cap   输出缓冲（总容量含末尾 NUL，必须 >= 1；按 UTF-8 字符边界安全截断）
//   err / err_cap        可选错误说明缓冲
// 返回 >= 0 表示写入 out_utf8 的有效字节数（不含 NUL）；负值见 IME_LLM_GEN_ERR_*。
IME_LLM_API int32_t ime_llm_generate(ime_llm *h, const char *fixed_prefix, int32_t fixed_prefix_len, const char *prompt,
                                     int32_t prompt_len, const char *draft, int32_t draft_len, int32_t n_ctx,
                                     int32_t max_tokens, const char *stop_str, const char *lora_path, float lora_scale,
                                     char *out_utf8, int32_t out_cap, char *err, int32_t err_cap);

// ime_llm_generate 怎样跟着草稿走（不需要模型，可单独调用）：草稿里接下来该猜第 at 个 token，模型刚写了 token，返回新的位置。
//   - 正是草稿的下一个：前进一个
//   - 不是，而且只由标点组成（is_punct != 0）：算模型自己加的或换的，不动
//   - 其余：到后面 12 个里找相同的，找到就从它后面接着猜（模型删掉了中间的口头禅）；找不到就不动（模型换了个字）
// 返回值在 0..n_draft 之间，n_draft 表示草稿用完了；参数不合法时返回 n_draft（不再猜）。
IME_LLM_API int32_t ime_llm_draft_advance(const int32_t *draft, int32_t n_draft, int32_t at, int32_t token,
                                          int32_t is_punct);

// 当前进程的 phys_footprint（字节）；非 Apple 平台返回 0。
IME_LLM_API uint64_t ime_llm_phys_footprint(void);

#ifdef __cplusplus
}
#endif

#endif // IME_LLM_SHIM_H
