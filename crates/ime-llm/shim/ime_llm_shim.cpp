// ime-llm 垫片层实现，见 ime_llm_shim.h。
//
// 内存配置依据（iPhone 键盘扩展实测）：
//   - mmap + use_extra_bufts=false + 纯 CPU 是唯一能让权重不计入 phys_footprint 的组合
//   - 不向 llama.cpp 传任何 GPU 设备（devices = {NULL}），避免初始化 Metal
//   - n_outputs_max 要小：logits 输出缓冲 = n_outputs_max * n_vocab * 4 字节
//     （n_outputs_max 取收敛后的值，不小于并行序列数，见 resolve_limits）
#include "ime_llm_shim.h"

#include "ggml-backend.h"
#include "ggml-cpu.h"
#include "llama.h"

#include <algorithm>
#include <atomic>
#include <cmath>
#include <cstdio>
#include <cstring>
#include <mutex>
#include <new>
#include <string>
#include <thread>
#include <utility>
#include <vector>

#if defined(__APPLE__)
#include <mach/mach.h>
#include <malloc/malloc.h>
#include <pthread/qos.h>
#include <sys/mman.h>
#include <sys/sysctl.h>
#if !defined(IME_LLM_NO_ACCELERATE)
#include <Accelerate/Accelerate.h>
#define IME_LLM_USE_ACCELERATE 1
#endif
#endif

// 文本生成用的上下文、LoRA，以及已经算进 KV 的固定开头（系统提示词）。
// 真机上一次 0.7 秒的语音整理有一多半花在重算这段开头上，所以调用方给了固定开头就留着，下次接着用。
// 和打分上下文绝不同时存在：打分重建上下文、释放上下文、卸载模型之前都先关掉它
struct generation_session {
    llama_context *ctx = nullptr;
    llama_adapter_lora *lora = nullptr;
    llama_batch batch{};
    bool batch_ready = false;
    int32_t n_ctx = 0;
    int32_t chunk = 0; // 每次最多算多少个 token
    std::string lora_path;
    float lora_scale = 0.0f;
    std::vector<llama_token> prefix; // KV 里位置 [0, prefix.size()) 的内容
};

struct ime_llm {
    llama_model *model = nullptr;
    llama_context *ctx = nullptr;
    const llama_vocab *vocab = nullptr;
    llama_memory_t mem = nullptr;
    llama_batch batch{};
    bool batch_ready = false;
    int32_t n_vocab = 0;
    int32_t n_ctx = 0;
    int32_t n_batch = 0;
    int32_t n_seq_max = 0;
    int32_t n_outputs_max = 0;
    int32_t n_threads = 0;
    // 最近一次成功 decode 的 want 标记，用于校验 ime_llm_logprobs 的行号
    std::vector<uint8_t> last_want;
    std::vector<float> scratch;
    // 最近一次 decode 里每个输出 token 在输出层之前的向量（n_embd 个数一行，共 out_rows 行，拿不到时为 0 行），
    // 以及输出层的权重，由 capture_output 抄下
    int32_t n_embd = 0;
    std::vector<float> out_input;
    int64_t out_rows = 0;
    const ggml_tensor *out_weight = nullptr;
    // ime_llm_row_keep 留下的概率分布，每个序列号一格：向量（转成权重点乘时用的类型）和 row_norm 的两个结果
    // （没留过的，第二个是 NaN）
    size_t row_bytes = 0;
    std::vector<uint8_t> rows;
    std::vector<std::pair<float, double>> row_norms;
    std::vector<uint8_t> moving; // ime_llm_kv_seq_move 倒手用
    // 中止回调：decode 期间只读；设置发生在两次 decode 之间（同一把 Rust 锁内）
    std::atomic<ime_llm_abort_fn> abort_fn{nullptr};
    std::atomic<void *> abort_user{nullptr};
    // 创建上下文用的参数：ime_llm_release_context 之后按它原样重建
    llama_context_params cparams{};
    generation_session gen;
};

namespace {

std::mutex g_log_mutex;
std::string g_last_error; // 最近的 ERROR 级日志，用于拼装加载失败原因
std::atomic<bool> g_verbose{false};
std::once_flag g_backend_once;

void log_callback(enum ggml_log_level level, const char *text, void *) {
    if (text == nullptr) {
        return;
    }
    if (g_verbose.load(std::memory_order_relaxed)) {
        fputs(text, stderr);
    }
    if (level == GGML_LOG_LEVEL_ERROR) {
        std::lock_guard<std::mutex> lock(g_log_mutex);
        if (g_last_error.size() < 600) {
            g_last_error.append(text);
        }
    }
}

void write_err(char *err, int32_t cap, const std::string &msg) {
    if (err == nullptr || cap <= 0) {
        return;
    }
    size_t n = msg.size();
    if (n > (size_t)cap - 1) {
        n = (size_t)cap - 1;
    }
    memcpy(err, msg.data(), n);
    err[n] = '\0';
}

std::string take_last_error() {
    std::lock_guard<std::mutex> lock(g_log_mutex);
    std::string s = g_last_error;
    g_last_error.clear();
    while (!s.empty() && (s.back() == '\n' || s.back() == ' ')) {
        s.pop_back();
    }
    return s;
}

int32_t auto_threads() {
    int32_t n = 0;
#if defined(__APPLE__)
    int32_t perf = 0;
    size_t len = sizeof(perf);
    if (sysctlbyname("hw.perflevel0.physicalcpu", &perf, &len, nullptr, 0) == 0 && perf > 0) {
        n = perf;
    }
#endif
    if (n <= 0) {
        n = (int32_t)(std::thread::hardware_concurrency() / 2);
    }
    if (n < 1) {
        n = 1;
    }
    if (n > 4) {
        n = 4;
    }
    return n;
}

bool abort_trampoline(void *data) {
    ime_llm *h = (ime_llm *)data;
    ime_llm_abort_fn fn = h->abort_fn.load(std::memory_order_acquire);
    if (fn == nullptr) {
        return false;
    }
    return fn(h->abort_user.load(std::memory_order_acquire));
}

// 对一行 logits 求 (max, log(sum(exp(x - max))))，于是 log p(t) = x[t] - max - lse
void row_norm(const float *row, int32_t n, std::vector<float> &scratch, float &mx_out, double &lse_out) {
#if defined(IME_LLM_USE_ACCELERATE)
    float mx = 0.0f;
    vDSP_maxv(row, 1, &mx, (vDSP_Length)n);
    float neg = -mx;
    scratch.resize((size_t)n);
    vDSP_vsadd(row, 1, &neg, scratch.data(), 1, (vDSP_Length)n);
    int cnt = n;
    vvexpf(scratch.data(), scratch.data(), &cnt);
    // 分段累加到 double，避免 15 万项单精度求和的舍入误差
    double sum = 0.0;
    const int32_t block = 4096;
    for (int32_t i = 0; i < n; i += block) {
        float part = 0.0f;
        vDSP_sve(scratch.data() + i, 1, &part, (vDSP_Length)((n - i) < block ? (n - i) : block));
        sum += (double)part;
    }
    mx_out = mx;
    lse_out = std::log(sum);
#else
    (void)scratch;
    float mx = row[0];
    for (int32_t i = 1; i < n; i++) {
        if (row[i] > mx) {
            mx = row[i];
        }
    }
    double sum = 0.0;
    for (int32_t i = 0; i < n; i++) {
        sum += std::exp((double)(row[i] - mx));
    }
    mx_out = mx;
    lse_out = std::log(sum);
#endif
}

// 计算图的最后一步是「输出层权重 x 每个输出 token 的向量 = logits」。算完这一步时把那些向量抄下来，
// ime_llm_row_keep 用它代替整行 logits。只对最后一步感兴趣，所以整张图照样一次算完，也照样能中途中止
bool capture_output(ggml_tensor *t, bool ask, void *data) {
    if (ask) {
        return strcmp(t->name, "result_output") == 0;
    }
    ime_llm *h = (ime_llm *)data;
    const ggml_tensor *weight = t->src[0];
    const ggml_tensor *input = t->src[1];
    const auto in_plain_memory = [](const ggml_tensor *x) {
        const ggml_backend_buffer_t buffer = x->view_src != nullptr ? x->view_src->buffer : x->buffer;
        return x->data != nullptr && buffer != nullptr && ggml_backend_buffer_is_host(buffer);
    };
    if (t->op == GGML_OP_MUL_MAT && weight->ne[0] == h->n_embd && weight->ne[1] == h->n_vocab &&
        input->type == GGML_TYPE_F32 && ggml_is_contiguous(input) && in_plain_memory(weight) &&
        in_plain_memory(input) && h->out_rows + ggml_nrows(input) <= h->n_outputs_max) {
        memcpy(h->out_input.data() + h->out_rows * h->n_embd, input->data, ggml_nbytes(input));
        h->out_rows += ggml_nrows(input);
        h->out_weight = weight;
    }
    return true;
}

// 把请求的并行序列数与 logits 行数收敛到 llama.cpp 能接受的组合：
//   n_seq_max <= min(llama.cpp 序列数上限的一半, n_ctx)，且 n_seq_max <= n_outputs_max <= n_ctx。
// 序列号的另一半留给引擎占住 KV 单元用，见 ime_llm_n_seq_ids。
// llama.cpp 创建上下文时按 max(n_outputs_max, n_seq_max) 行预留输出缓冲，并断言它不超过 n_outputs_max；
// 所以必须先把 n_seq_max 压到 n_ctx 以内，再抬高 n_outputs_max，否则 n_ctx < n_seq_max 时
// n_outputs_max 被压回 n_ctx 后小于 n_seq_max，断言失败会直接 abort 整个进程。
void resolve_limits(int32_t n_ctx, int32_t &n_seq_max, int32_t &n_outputs_max) {
    const int32_t seq_cap = (int32_t)llama_max_parallel_sequences() / 2;
    if (n_seq_max > seq_cap) {
        n_seq_max = seq_cap;
    }
    if (n_seq_max > n_ctx) {
        n_seq_max = n_ctx;
    }
    if (n_outputs_max < n_seq_max) {
        n_outputs_max = n_seq_max;
    }
    if (n_outputs_max > n_ctx) {
        n_outputs_max = n_ctx;
    }
}

void relieve_malloc_pressure() {
#if defined(__APPLE__)
    malloc_zone_pressure_relief(nullptr, 0);
#endif
}

void close_generation(ime_llm *h) {
    generation_session &g = h->gen;
    if (g.batch_ready) {
        llama_batch_free(g.batch);
    }
    if (g.ctx != nullptr) {
        llama_free(g.ctx);
    }
    if (g.lora != nullptr) {
        llama_adapter_lora_free(g.lora);
    }
    g = generation_session{};
}

// 释放打分上下文及其附属缓冲（KV、计算缓冲、logits、批缓冲、打分草稿区），保留模型
void release_context(ime_llm *h) {
    if (h->batch_ready) {
        llama_batch_free(h->batch);
        h->batch = llama_batch{};
        h->batch_ready = false;
    }
    if (h->ctx != nullptr) {
        llama_free(h->ctx);
        h->ctx = nullptr;
    }
    h->mem = nullptr;
    std::vector<uint8_t>().swap(h->last_want);
    std::vector<float>().swap(h->scratch);
    std::vector<float>().swap(h->out_input);
    std::vector<uint8_t>().swap(h->rows);
    std::vector<std::pair<float, double>>().swap(h->row_norms);
    std::vector<uint8_t>().swap(h->moving);
    h->out_rows = 0;
}

// 按 h->cparams 创建上下文。失败时不留下半成品，原因写入 why
bool create_context(ime_llm *h, std::string &why) {
    close_generation(h);
    take_last_error();
    h->ctx = llama_init_from_model(h->model, h->cparams);
    if (h->ctx == nullptr) {
        why = take_last_error();
        if (why.empty()) {
            why = "llama_init_from_model failed";
        }
        return false;
    }
    h->mem = llama_get_memory(h->ctx);
    h->n_ctx = (int32_t)llama_n_ctx(h->ctx);
    h->n_batch = (int32_t)llama_n_batch(h->ctx);
    h->n_seq_max = (int32_t)llama_n_seq_max(h->ctx);
    if (h->mem == nullptr || h->n_batch <= 0) {
        why = "model has no usable memory/vocab";
        release_context(h);
        return false;
    }
    h->batch = llama_batch_init(h->n_batch, 0, h->n_seq_max);
    h->batch_ready = true;
    h->scratch.reserve((size_t)h->n_vocab);
    h->out_input.resize((size_t)h->n_outputs_max * (size_t)h->n_embd);
    return true;
}

void destroy(ime_llm *h) {
    if (h == nullptr) {
        return;
    }
    release_context(h);
    close_generation(h);
    if (h->model != nullptr) {
        llama_model_free(h->model);
    }
    delete h;
}

} // namespace

extern "C" {

int32_t ime_llm_abi_version(void) { return IME_LLM_ABI_VERSION; }

ime_llm *ime_llm_load(const char *model_path, int32_t n_ctx, int32_t n_threads, int32_t n_gpu_layers,
                      int32_t n_seq_max, int32_t n_outputs_max, uint32_t flags, char *err, int32_t err_cap) {
    if (model_path == nullptr || n_ctx <= 0 || n_seq_max <= 0 || n_outputs_max <= 0) {
        write_err(err, err_cap, "invalid arguments");
        return nullptr;
    }
    ime_llm *h = nullptr;
    try {
        g_verbose.store((flags & IME_LLM_FLAG_VERBOSE) != 0, std::memory_order_relaxed);
        std::call_once(g_backend_once, [] {
            llama_log_set(log_callback, nullptr);
            llama_backend_init();
        });
        take_last_error();

        resolve_limits(n_ctx, n_seq_max, n_outputs_max);
        if (n_threads <= 0) {
            n_threads = auto_threads();
        }

        h = new ime_llm();

        llama_model_params mp = llama_model_default_params();
        mp.n_gpu_layers = n_gpu_layers;
        mp.load_mode = (flags & IME_LLM_FLAG_NO_MMAP) ? LLAMA_LOAD_MODE_NONE : LLAMA_LOAD_MODE_MMAP;
        mp.use_extra_bufts = (flags & IME_LLM_FLAG_REPACK) != 0;
        static ggml_backend_dev_t no_devices[1] = {nullptr};
        if (n_gpu_layers == 0) {
            mp.devices = no_devices; // 纯 CPU：连 GPU 设备都不初始化
        }
        h->model = llama_model_load_from_file(model_path, mp);
        if (h->model == nullptr) {
            std::string why = take_last_error();
            write_err(err, err_cap, why.empty() ? std::string("llama_model_load_from_file failed") : why);
            destroy(h);
            return nullptr;
        }

        // 引擎要按位置把一个序列拆开、拼起来，循环结构的状态拆不开：llama.cpp 不报错，但分数是错的
        if (llama_model_is_recurrent(h->model) || llama_model_is_hybrid(h->model)) {
            write_err(err, err_cap, "recurrent and hybrid models are not supported");
            destroy(h);
            return nullptr;
        }

        llama_context_params cp = llama_context_default_params();
        cp.n_ctx = (uint32_t)n_ctx;
        cp.n_batch = (uint32_t)n_ctx;
        cp.n_ubatch = (uint32_t)n_ctx;
        cp.n_seq_max = (uint32_t)n_seq_max;
        cp.kv_unified = true; // 所有候选分支共用 n_ctx 个 KV 单元，共享前缀只存一份
        cp.n_outputs_max = (uint32_t)n_outputs_max;
        cp.n_threads = n_threads;
        cp.n_threads_batch = n_threads;
        cp.no_perf = true;
        cp.abort_callback = abort_trampoline;
        cp.abort_callback_data = h;
        cp.cb_eval = capture_output;
        cp.cb_eval_user_data = h;
        h->cparams = cp;
        h->vocab = llama_model_get_vocab(h->model);
        h->n_embd = llama_model_n_embd(h->model);
        h->n_vocab = llama_vocab_n_tokens(h->vocab);
        h->n_outputs_max = n_outputs_max;
        h->n_threads = n_threads;
        if (h->n_vocab <= 0) {
            write_err(err, err_cap, "model has no usable memory/vocab");
            destroy(h);
            return nullptr;
        }
        std::string why;
        if (!create_context(h, why)) {
            write_err(err, err_cap, why);
            destroy(h);
            return nullptr;
        }
        return h;
    } catch (const std::exception &e) {
        write_err(err, err_cap, std::string("exception: ") + e.what());
    } catch (...) {
        write_err(err, err_cap, "unknown exception");
    }
    try {
        destroy(h);
    } catch (...) {
    }
    return nullptr;
}

int32_t ime_llm_resolve_limits(int32_t n_ctx, int32_t *n_seq_max, int32_t *n_outputs_max) {
    if (n_ctx <= 0 || n_seq_max == nullptr || n_outputs_max == nullptr || *n_seq_max <= 0 || *n_outputs_max <= 0) {
        return 0;
    }
    try {
        resolve_limits(n_ctx, *n_seq_max, *n_outputs_max);
        return 1;
    } catch (...) {
        return 0;
    }
}

void ime_llm_free(ime_llm *h) {
    if (h == nullptr) {
        return;
    }
    try {
        destroy(h);
    } catch (...) {
    }
    // 词表与上下文缓冲释放后留在 libsystem_malloc 的缓存区里仍计入 phys_footprint，
    // 主动归还空闲页，避免 iOS 键盘扩展（177MB 上限）后续换模型或重连时误判剩余内存不足
    relieve_malloc_pressure();
}

void ime_llm_release_context(ime_llm *h) {
    if (h == nullptr || (h->ctx == nullptr && h->gen.ctx == nullptr)) {
        return;
    }
    try {
        release_context(h);
        close_generation(h);
    } catch (...) {
    }
    relieve_malloc_pressure();
}

int32_t ime_llm_restore_context(ime_llm *h, char *err, int32_t err_cap) {
    if (h == nullptr) {
        write_err(err, err_cap, "invalid arguments");
        return IME_LLM_ERR_ARGS;
    }
    if (h->ctx != nullptr) {
        return 0;
    }
    try {
        std::string why;
        if (create_context(h, why)) {
            return 0;
        }
        write_err(err, err_cap, why);
    } catch (const std::exception &e) {
        release_context(h);
        write_err(err, err_cap, std::string("exception: ") + e.what());
    } catch (...) {
        release_context(h);
        write_err(err, err_cap, "unknown exception");
    }
    return IME_LLM_ERR_CONTEXT;
}

int32_t ime_llm_context_released(const ime_llm *h) { return (h != nullptr && h->ctx == nullptr) ? 1 : 0; }

int32_t ime_llm_n_vocab(const ime_llm *h) { return h ? h->n_vocab : 0; }
int32_t ime_llm_n_ctx(const ime_llm *h) { return h ? h->n_ctx : 0; }
int32_t ime_llm_n_batch(const ime_llm *h) { return h ? h->n_batch : 0; }
int32_t ime_llm_n_seq_max(const ime_llm *h) { return h ? h->n_seq_max : 0; }
int32_t ime_llm_n_seq_ids(const ime_llm *h) { return h ? (int32_t)llama_max_parallel_sequences() : 0; }
int32_t ime_llm_n_outputs_max(const ime_llm *h) { return h ? h->n_outputs_max : 0; }
int32_t ime_llm_n_threads(const ime_llm *h) { return h ? h->n_threads : 0; }

void ime_llm_set_abort_callback(ime_llm *h, ime_llm_abort_fn cb, void *user) {
    if (h == nullptr) {
        return;
    }
    // 先撤掉旧回调再换 user，避免旧回调读到新 user
    h->abort_fn.store(nullptr, std::memory_order_release);
    h->abort_user.store(user, std::memory_order_release);
    h->abort_fn.store(cb, std::memory_order_release);
}

int32_t ime_llm_tokenize(const ime_llm *h, const char *text, int32_t text_len, int32_t *out, int32_t cap) {
    if (h == nullptr || text == nullptr || text_len < 0 || cap < 0 || (out == nullptr && cap > 0)) {
        return INT32_MIN;
    }
    try {
        return llama_tokenize(h->vocab, text, text_len, out, cap, /*add_special*/ false, /*parse_special*/ false);
    } catch (...) {
        return INT32_MIN;
    }
}

void ime_llm_kv_clear(ime_llm *h) {
    if (h == nullptr || h->mem == nullptr) {
        return;
    }
    try {
        // data = false：只清元数据，不必把 KV 数据区清零
        llama_memory_clear(h->mem, false);
        h->last_want.clear();
    } catch (...) {
    }
}

int32_t ime_llm_kv_seq_rm(ime_llm *h, int32_t seq, int32_t p0, int32_t p1) {
    if (h == nullptr || seq < 0 || seq >= ime_llm_n_seq_ids(h)) {
        return 0;
    }
    if (h->mem == nullptr) {
        return 1; // 上下文已释放：缓存本来就是空的
    }
    try {
        return llama_memory_seq_rm(h->mem, seq, p0, p1) ? 1 : 0;
    } catch (...) {
        return 0;
    }
}

void ime_llm_kv_seq_cp(ime_llm *h, int32_t src, int32_t dst, int32_t p0, int32_t p1) {
    const int32_t n_ids = ime_llm_n_seq_ids(h);
    if (h == nullptr || h->mem == nullptr || src < 0 || dst < 0 || src >= n_ids || dst >= n_ids || src == dst) {
        return;
    }
    try {
        llama_memory_seq_cp(h->mem, src, dst, p0, p1);
    } catch (...) {
    }
}

int32_t ime_llm_kv_seq_move(ime_llm *h, int32_t src, int32_t dst) {
    const int32_t n_ids = ime_llm_n_seq_ids(h);
    if (h == nullptr || h->mem == nullptr || src <= 0 || dst <= 0 || src >= n_ids || dst >= n_ids || src == dst) {
        return IME_LLM_ERR_ARGS;
    }
    try {
        // llama.cpp 保存序列时只认解码用的序列号，所以借序列 0 倒一下手
        llama_memory_seq_cp(h->mem, src, 0, -1, -1);
        h->moving.resize(llama_state_seq_get_size(h->ctx, 0));
        const size_t size = llama_state_seq_get_data(h->ctx, h->moving.data(), h->moving.size(), 0);
        llama_memory_seq_rm(h->mem, 0, -1, -1);
        llama_memory_seq_rm(h->mem, src, -1, -1);
        if (size == 0 || llama_state_seq_set_data(h->ctx, h->moving.data(), size, 0) != size) {
            return IME_LLM_ERR_STATE;
        }
        llama_memory_seq_cp(h->mem, 0, dst, -1, -1);
        llama_memory_seq_rm(h->mem, 0, -1, -1);
        if (!h->rows.empty()) {
            memcpy(h->rows.data() + (size_t)dst * h->row_bytes, h->rows.data() + (size_t)src * h->row_bytes, h->row_bytes);
            h->row_norms[(size_t)dst] = h->row_norms[(size_t)src];
        }
        return 0;
    } catch (...) {
        return IME_LLM_ERR_EXCEPTION;
    }
}

int32_t ime_llm_decode(ime_llm *h, const int32_t *tokens, const int32_t *pos, const int32_t *seq,
                       const int32_t *n_seq, const uint8_t *want, int32_t n) {
    if (h == nullptr || tokens == nullptr || pos == nullptr || seq == nullptr || n_seq == nullptr || want == nullptr) {
        return IME_LLM_ERR_ARGS;
    }
    // 上下文被 ime_llm_release_context 释放过：按原参数重建（n_batch 等与释放前相同）
    if (h->ctx == nullptr && ime_llm_restore_context(h, nullptr, 0) != 0) {
        return IME_LLM_ERR_CONTEXT;
    }
    // 下列条件在 llama.cpp 内部是断言（失败即 abort 整个进程），必须在这里拦住
    if (n <= 0 || n > h->n_batch) {
        return IME_LLM_ERR_ARGS;
    }
    int32_t n_want = 0;
    for (int32_t i = 0; i < n; i++) {
        if (tokens[i] < 0 || tokens[i] >= h->n_vocab || pos[i] < 0 || seq[i] < 0 || n_seq[i] < 1 ||
            seq[i] > h->n_seq_max - n_seq[i]) {
            return IME_LLM_ERR_ARGS;
        }
        n_want += want[i] != 0;
    }
    if (n_want > h->n_outputs_max) {
        return IME_LLM_ERR_ARGS;
    }
    try {
        h->last_want.clear();
        h->out_rows = 0;
        llama_batch &b = h->batch;
        b.n_tokens = n;
        for (int32_t i = 0; i < n; i++) {
            b.token[i] = tokens[i];
            b.pos[i] = pos[i];
            b.n_seq_id[i] = n_seq[i];
            for (int32_t k = 0; k < n_seq[i]; k++) {
                b.seq_id[i][k] = seq[i] + k;
            }
            b.logits[i] = want[i] != 0;
        }
        int32_t r = llama_decode(h->ctx, b);
        if (r == 0) {
            h->last_want.assign(want, want + n);
        } else if (r == IME_LLM_DECODE_ABORTED) {
            // llama.cpp 只替每个 token 的其中一个序列撤掉这一批，几个序列共用的要在这里撤干净
            for (int32_t i = 0; i < n; i++) {
                for (int32_t k = 0; k < n_seq[i]; k++) {
                    llama_memory_seq_rm(h->mem, seq[i] + k, pos[i], -1);
                }
            }
        }
        return r;
    } catch (...) {
        return IME_LLM_ERR_EXCEPTION;
    }
}

int32_t ime_llm_logprobs(ime_llm *h, int32_t batch_index, const int32_t *targets, int32_t n_targets, double *out) {
    if (h == nullptr || targets == nullptr || out == nullptr || n_targets < 0) {
        return IME_LLM_ERR_ARGS;
    }
    if (batch_index < 0 || (size_t)batch_index >= h->last_want.size() || h->last_want[(size_t)batch_index] == 0) {
        return IME_LLM_ERR_ARGS;
    }
    for (int32_t k = 0; k < n_targets; k++) {
        if (targets[k] < 0 || targets[k] >= h->n_vocab) {
            return IME_LLM_ERR_ARGS;
        }
    }
    try {
        const float *row = llama_get_logits_ith(h->ctx, batch_index);
        if (row == nullptr) {
            return IME_LLM_ERR_ARGS;
        }
        float mx = 0.0f;
        double lse = 0.0;
        row_norm(row, h->n_vocab, h->scratch, mx, lse);
        for (int32_t k = 0; k < n_targets; k++) {
            out[k] = (double)row[targets[k]] - (double)mx - lse;
        }
        return 0;
    } catch (...) {
        return IME_LLM_ERR_EXCEPTION;
    }
}

int32_t ime_llm_row_keep(ime_llm *h, int32_t batch_index, int32_t seq) {
    if (h == nullptr || batch_index < 0 || (size_t)batch_index >= h->last_want.size() ||
        h->last_want[(size_t)batch_index] == 0 || seq < 0 || seq >= ime_llm_n_seq_ids(h)) {
        return IME_LLM_ERR_ARGS;
    }
    const int64_t output = std::count_if(h->last_want.begin(), h->last_want.begin() + batch_index,
                                         [](uint8_t want) { return want != 0; });
    if (output >= h->out_rows) {
        return 0;
    }
    try {
        const ggml_type_traits_cpu *dot = ggml_get_type_traits_cpu(h->out_weight->type);
        if (dot == nullptr || dot->vec_dot == nullptr) {
            return 0;
        }
        // 转换用的函数在「点乘时另一边的类型」那里，和 llama.cpp 算矩阵乘法时一样
        const ggml_from_float_t from_float = ggml_get_type_traits_cpu(dot->vec_dot_type)->from_float;
        if (from_float == nullptr && dot->vec_dot_type != GGML_TYPE_F32) {
            return 0;
        }
        const float *logits = llama_get_logits_ith(h->ctx, batch_index);
        if (logits == nullptr) {
            return IME_LLM_ERR_ARGS;
        }
        if (h->rows.empty()) {
            h->row_bytes = ggml_row_size(dot->vec_dot_type, h->n_embd);
            h->rows.resize(h->row_bytes * (size_t)ime_llm_n_seq_ids(h));
            h->row_norms.assign((size_t)ime_llm_n_seq_ids(h), {0.0f, std::nan("")});
        }
        auto &[mx, lse] = h->row_norms[(size_t)seq];
        row_norm(logits, h->n_vocab, h->scratch, mx, lse);
        const float *input = h->out_input.data() + output * h->n_embd;
        uint8_t *row = h->rows.data() + (size_t)seq * h->row_bytes;
        if (from_float != nullptr) {
            from_float(input, row, h->n_embd);
        } else {
            memcpy(row, input, h->row_bytes);
        }
        return 1;
    } catch (...) {
        return IME_LLM_ERR_EXCEPTION;
    }
}

int32_t ime_llm_row_logprobs(const ime_llm *h, int32_t seq, const int32_t *targets, int32_t n_targets, double *out) {
    if (h == nullptr || targets == nullptr || out == nullptr || n_targets < 0 || seq < 0 ||
        (size_t)seq >= h->row_norms.size() || std::isnan(h->row_norms[(size_t)seq].second)) {
        return IME_LLM_ERR_ARGS;
    }
    const auto &[mx, lse] = h->row_norms[(size_t)seq];
    const ggml_tensor *w = h->out_weight;
    const ggml_vec_dot_t vec_dot = ggml_get_type_traits_cpu(w->type)->vec_dot;
    const uint8_t *row = h->rows.data() + (size_t)seq * h->row_bytes;
    for (int32_t k = 0; k < n_targets; k++) {
        if (targets[k] < 0 || targets[k] >= h->n_vocab) {
            return IME_LLM_ERR_ARGS;
        }
        float logit = 0.0f;
        vec_dot(h->n_embd, &logit, 0, (const char *)w->data + (size_t)targets[k] * w->nb[1], 0, row, 0, 1);
        out[k] = (double)logit - (double)mx - lse;
    }
    return 0;
}

namespace {

// 把截断位置对齐到完整 UTF-8 字符边界（不保留尾部不完整多字节序列）
size_t valid_utf8_prefix_len(const std::string &s, size_t max_len) {
    size_t n = s.size() < max_len ? s.size() : max_len;
    if (n == 0) {
        return 0;
    }
    // 1) 若截断落在多字节序列中间，退回到前一个首字节之前
    if (n < s.size() && ((uint8_t)s[n] & 0xC0u) == 0x80u) {
        while (n > 0 && ((uint8_t)s[n - 1] & 0xC0u) == 0x80u) {
            n--;
        }
        if (n > 0) {
            n--;
        }
    }
    // 2) 检查末尾字符本身是否被 max_tokens 截断为不完整 UTF-8 序列
    size_t tail = n;
    while (tail > 0 && ((uint8_t)s[tail - 1] & 0xC0u) == 0x80u) {
        tail--;
    }
    if (tail > 0) {
        uint8_t lead = (uint8_t)s[tail - 1];
        size_t expected = 1;
        if ((lead & 0x80u) == 0x00u) {
            expected = 1;
        } else if ((lead & 0xE0u) == 0xC0u) {
            expected = 2;
        } else if ((lead & 0xF0u) == 0xE0u) {
            expected = 3;
        } else if ((lead & 0xF8u) == 0xF0u) {
            expected = 4;
        } else {
            // 非法首字节：回退掉它
            return tail - 1;
        }
        if (n - (tail - 1) < expected) {
            n = tail - 1;
        }
    }
    return n;
}

// parse_special：识别 <|im_start|> / <|im_end|> 等对话模板控制符
bool tokenize_into(const ime_llm *h, const char *text, int32_t len, bool parse_special, std::vector<llama_token> &out) {
    out.resize((size_t)len + 16);
    int32_t n = llama_tokenize(h->vocab, text, len, out.data(), (int32_t)out.size(), /*add_special*/ false,
                               parse_special);
    if (n < 0 && n != INT32_MIN) {
        out.resize((size_t)(-n));
        n = llama_tokenize(h->vocab, text, len, out.data(), (int32_t)out.size(), false, parse_special);
    }
    if (n < 0) {
        return false;
    }
    out.resize((size_t)n);
    return true;
}

// 每一步最多检查草稿的几个 token。iPhone 上 2 个最划算：再多，猜错白算的就超过猜对省下的
constexpr int32_t DRAFT_TOKENS = 2;

// 准备好生成会话：参数和留着的那个一样就直接用，否则重开。返回 0 或 IME_LLM_GEN_ERR_*
int32_t open_generation(ime_llm *h, int32_t n_ctx, const char *lora_path, float lora_scale, std::string &why) {
    generation_session &g = h->gen;
    const std::string lora = lora_path != nullptr ? lora_path : "";
    const float scale = lora_scale > 0.0f ? lora_scale : 1.0f;
    if (g.ctx != nullptr && g.n_ctx == n_ctx && g.lora_path == lora && g.lora_scale == scale) {
        return 0;
    }
    close_generation(h);
    take_last_error();

    // 与打分器保持 <= 63 token 分块，既避开 Q_TILE_SZ 内核切换也压低计算缓冲峰值
    const int32_t chunk = n_ctx < 63 ? n_ctx : 63;
    llama_context_params gp = llama_context_default_params();
    gp.n_ctx = (uint32_t)n_ctx;
    gp.n_batch = (uint32_t)chunk;
    gp.n_ubatch = (uint32_t)chunk;
    gp.n_seq_max = 1;
    gp.kv_unified = true;
    gp.n_outputs_max = DRAFT_TOKENS + 1;
    gp.n_threads = h->n_threads;
    gp.n_threads_batch = h->n_threads;
    gp.no_perf = true;
    gp.abort_callback = abort_trampoline;
    gp.abort_callback_data = h;
    g.ctx = llama_init_from_model(h->model, gp);
    if (g.ctx == nullptr) {
        why = take_last_error();
        if (why.empty()) {
            why = "llama_init_from_model failed";
        }
        return IME_LLM_GEN_ERR_CONTEXT;
    }
    if (!lora.empty()) {
        take_last_error();
        g.lora = llama_adapter_lora_init(h->model, lora.c_str());
        llama_adapter_lora *adapters[1] = {g.lora};
        float scales[1] = {scale};
        if (g.lora == nullptr || llama_set_adapters_lora(g.ctx, adapters, 1, scales) != 0) {
            why = take_last_error();
            if (why.empty()) {
                why = "failed to load or apply the LoRA adapter";
            }
            return IME_LLM_GEN_ERR_LORA;
        }
    }
    g.batch = llama_batch_init(chunk, 0, 1);
    g.batch_ready = true;
    g.chunk = chunk;
    g.n_ctx = n_ctx;
    g.lora_path = lora;
    g.lora_scale = scale;
    return 0;
}

// 把 tokens 从位置 pos 起分块算进生成会话的 KV，要最后 rows 个 token 的 logits：它们一定落在最后一块里，
// first_row 返回其中第一个在那一块里的下标。前面的块各要末 token 的 1 行，省得多一种计算图布局、多占计算缓冲。
// 返回 llama_decode 的返回值
int32_t decode_for_generation(ime_llm *h, const std::vector<llama_token> &tokens, int32_t pos, int32_t rows,
                              int32_t &first_row) {
    generation_session &g = h->gen;
    const int32_t n = (int32_t)tokens.size();
    for (int32_t off = 0; off < n;) {
        if (abort_trampoline(h)) {
            return IME_LLM_DECODE_ABORTED;
        }
        const int32_t left = n - off;
        const int32_t count = left <= g.chunk ? left : std::min(g.chunk, left - rows);
        const bool last = count == left;
        g.batch.n_tokens = count;
        for (int32_t i = 0; i < count; i++) {
            g.batch.token[i] = tokens[(size_t)(off + i)];
            g.batch.pos[i] = pos + off + i;
            g.batch.n_seq_id[i] = 1;
            g.batch.seq_id[i][0] = 0;
            g.batch.logits[i] = i >= count - (last ? rows : 1);
        }
        const int32_t r = llama_decode(g.ctx, g.batch);
        if (r != 0) {
            return r;
        }
        first_row = count - rows;
        off += count;
    }
    return abort_trampoline(h) ? IME_LLM_DECODE_ABORTED : 0;
}

// 最近一次解码里第 row 个 token 之后，模型最想写的 token；读不到 logits 时返回 LLAMA_TOKEN_NULL
llama_token greedy_token(ime_llm *h, int32_t row) {
    const float *logits = llama_get_logits_ith(h->gen.ctx, row);
    if (logits == nullptr) {
        return LLAMA_TOKEN_NULL;
    }
    return (llama_token)(std::max_element(logits, logits + h->n_vocab) - logits);
}

void append_piece(const ime_llm *h, llama_token token, std::string &output) {
    char buf[64];
    int32_t n = llama_token_to_piece(h->vocab, token, buf, (int32_t)sizeof(buf), 0, /*special*/ false);
    if (n > 0) {
        output.append(buf, (size_t)n);
    } else if (n < 0) {
        std::vector<char> big((size_t)(-n));
        n = llama_token_to_piece(h->vocab, token, big.data(), (int32_t)big.size(), 0, /*special*/ false);
        if (n > 0) {
            output.append(big.data(), (size_t)n);
        }
    }
}

// token 是否只由标点和空白组成
bool is_punctuation(const ime_llm *h, llama_token token) {
    static const std::string MARKS = "，。！？；：、…—“”‘’（）《》,.!?;:\"'() \n";
    std::string piece;
    append_piece(h, token, piece);
    for (size_t i = 0, n = 0; i < piece.size(); i += n) {
        for (n = 1; i + n < piece.size() && ((uint8_t)piece[i + n] & 0xC0u) == 0x80u; n++) {
        }
        if (MARKS.find(piece.substr(i, n)) == std::string::npos) {
            return false;
        }
    }
    return !piece.empty();
}

} // namespace

int32_t ime_llm_draft_advance(const int32_t *draft, int32_t n_draft, int32_t at, int32_t token, int32_t is_punct) {
    if (draft == nullptr || at < 0 || at >= n_draft) {
        return n_draft;
    }
    if (draft[at] == token) {
        return at + 1;
    }
    if (is_punct != 0) {
        return at;
    }
    const int32_t end = n_draft - at > 13 ? at + 13 : n_draft;
    for (int32_t i = at + 1; i < end; i++) {
        if (draft[i] == token) {
            return i + 1;
        }
    }
    return at;
}

int32_t ime_llm_generate(ime_llm *h, const char *fixed_prefix, int32_t fixed_prefix_len, const char *prompt,
                         int32_t prompt_len, const char *draft, int32_t draft_len, int32_t n_ctx, int32_t max_tokens,
                         const char *stop_str, const char *lora_path, float lora_scale, char *out_utf8, int32_t out_cap,
                         char *err, int32_t err_cap) {
    if (out_utf8 != nullptr && out_cap > 0) {
        out_utf8[0] = '\0';
    }
    const bool has_prefix = fixed_prefix != nullptr && fixed_prefix_len > 0;
    const bool has_prompt = prompt != nullptr && prompt_len > 0;
    if (h == nullptr || h->model == nullptr || h->vocab == nullptr || (!has_prefix && !has_prompt) || max_tokens <= 0 ||
        out_utf8 == nullptr || out_cap <= 0) {
        write_err(err, err_cap, "invalid arguments");
        return IME_LLM_GEN_ERR_ARGS;
    }

    // 只有给了固定开头、并且没有出错（被取消不算出错）时才留下会话，其余情况离开函数就关掉
    struct SessionGuard {
        ime_llm *h;
        bool keep = false;
        ~SessionGuard() {
            if (!keep) {
                close_generation(h);
                relieve_malloc_pressure();
            }
        }
    } session{h};

    try {
        // 先释放打分上下文，避免「打分上下文 + 生成上下文」叠加抬高 iOS 键盘扩展峰值内存
        if (h->ctx != nullptr) {
            release_context(h);
            relieve_malloc_pressure();
        }
        auto fail = [&](int32_t decode_result, const char *what) -> int32_t {
            if (decode_result == IME_LLM_DECODE_ABORTED) {
                session.keep = has_prefix;
                write_err(err, err_cap, "aborted");
                return IME_LLM_GEN_ERR_ABORTED;
            }
            write_err(err, err_cap, what);
            return IME_LLM_GEN_ERR_DECODE;
        };
        if (abort_trampoline(h)) {
            return fail(IME_LLM_DECODE_ABORTED, nullptr);
        }

        std::vector<llama_token> prefix_tokens, prompt_tokens, draft_tokens;
        if ((has_prefix && !tokenize_into(h, fixed_prefix, fixed_prefix_len, true, prefix_tokens)) ||
            (has_prompt && !tokenize_into(h, prompt, prompt_len, true, prompt_tokens)) ||
            (draft != nullptr && draft_len > 0 && !tokenize_into(h, draft, draft_len, false, draft_tokens))) {
            write_err(err, err_cap, "llama_tokenize failed");
            return IME_LLM_GEN_ERR_ARGS;
        }
        // 草稿抄完以后，接下来该是结束符
        const llama_token end_of_turn = llama_vocab_eot(h->vocab);
        if (!draft_tokens.empty() && end_of_turn != LLAMA_TOKEN_NULL) {
            draft_tokens.push_back(end_of_turn);
        }
        const int32_t n_prefix = (int32_t)prefix_tokens.size();
        const int32_t n_total = n_prefix + (int32_t)prompt_tokens.size();
        if (n_total <= 0) {
            write_err(err, err_cap, "empty prompt tokens");
            return IME_LLM_GEN_ERR_ARGS;
        }

        int32_t gen_n_ctx = n_ctx <= 0 ? 768 : n_ctx;
        gen_n_ctx = gen_n_ctx < 256 ? 256 : (gen_n_ctx > 2048 ? 2048 : gen_n_ctx);
        if (n_total + 1 >= gen_n_ctx) {
            session.keep = has_prefix;
            write_err(err, err_cap, "prompt exceeds generation context window");
            return IME_LLM_GEN_ERR_OVERFLOW;
        }
        std::string why;
        const int32_t opened = open_generation(h, gen_n_ctx, lora_path, lora_scale, why);
        if (opened != 0) {
            write_err(err, err_cap, why);
            return opened;
        }
        generation_session &g = h->gen;
        const int32_t effective_ctx = (int32_t)llama_n_ctx(g.ctx);
        if (n_total + 1 >= effective_ctx) {
            write_err(err, err_cap, "prompt exceeds effective generation context");
            return IME_LLM_GEN_ERR_OVERFLOW;
        }

        // 1) 固定开头：KV 里已经有就只清掉它后面的内容。
        //    开头和后面的提示词总是分开算，所以留没留着会话，结果逐位相同
        int32_t row = 0;
        llama_memory_t mem = llama_get_memory(g.ctx);
        if (g.prefix.empty() || g.prefix != prefix_tokens || !llama_memory_seq_rm(mem, 0, n_prefix, -1)) {
            g.prefix.clear();
            llama_memory_clear(mem, false);
            const int32_t r = decode_for_generation(h, prefix_tokens, 0, 1, row);
            if (r != 0) {
                return fail(r, "llama_decode failed during prefill");
            }
            g.prefix = prefix_tokens;
        }
        if (prompt_tokens.empty()) {
            session.keep = true;
            return 0;
        }

        // 2) 其余提示词，然后逐步贪心生成。每一步把已经确定的 token（第一步是提示词，以后是上一步选的那个）
        //    连同几个草稿 token 一起算；草稿和模型自己选的相同就收下、接着看下一行，不同就从那里退回
        const std::string stop = (stop_str != nullptr) ? std::string(stop_str) : std::string();
        const int32_t limit = std::min(max_tokens, effective_ctx - n_total);
        std::string output;
        output.reserve((size_t)(limit * 3));
        std::vector<llama_token> step = prompt_tokens;
        int32_t pos = n_prefix;    // step 的第一个 token 的位置
        int32_t generated = 0;     // 已经选了几个 token
        int32_t draft_at = 0;      // 草稿里接下来该猜第几个
        const int32_t n_draft = (int32_t)draft_tokens.size();

        while (true) {
            const int32_t known = (int32_t)step.size();
            const int32_t guesses = std::min({DRAFT_TOKENS, limit - generated - 1, n_draft - draft_at});
            step.insert(step.end(), draft_tokens.begin() + draft_at, draft_tokens.begin() + draft_at + guesses);
            const int32_t r = decode_for_generation(h, step, pos, guesses + 1, row);
            if (r != 0) {
                return fail(r, "llama_decode failed during generation");
            }

            llama_token token = LLAMA_TOKEN_NULL;
            int32_t accepted = 0;
            bool done = false;
            for (;; accepted++) {
                token = greedy_token(h, row + accepted);
                if (token == LLAMA_TOKEN_NULL) {
                    return fail(IME_LLM_GEN_ERR_DECODE, "llama_get_logits_ith returned null");
                }
                if (llama_vocab_is_eog(h->vocab, token)) {
                    done = true;
                    break;
                }
                append_piece(h, token, output);
                generated++;
                const size_t stop_at = stop.empty() ? std::string::npos : output.find(stop);
                if (stop_at != std::string::npos) {
                    output.resize(stop_at);
                    done = true;
                    break;
                }
                if ((int32_t)output.size() >= out_cap - 1 + (int32_t)stop.size() || generated >= limit) {
                    done = true;
                    break;
                }
                if (n_draft > 0) {
                    draft_at = ime_llm_draft_advance(draft_tokens.data(), n_draft, draft_at, token,
                                                     is_punctuation(h, token));
                }
                if (accepted == guesses || step[(size_t)(known + accepted)] != token) {
                    break;
                }
            }
            if (done) {
                break;
            }
            pos += known + accepted;
            if (accepted < guesses && !llama_memory_seq_rm(mem, 0, pos, -1)) {
                return fail(IME_LLM_GEN_ERR_DECODE, "llama_memory_seq_rm failed during generation");
            }
            step.assign(1, token);
        }

        const size_t written = valid_utf8_prefix_len(output, (size_t)(out_cap - 1));
        if (written > 0) {
            memcpy(out_utf8, output.data(), written);
        }
        out_utf8[written] = '\0';
        session.keep = has_prefix;
        return (int32_t)written;
    } catch (const std::exception &e) {
        write_err(err, err_cap, std::string("exception: ") + e.what());
        return IME_LLM_GEN_ERR_EXCEPTION;
    } catch (...) {
        write_err(err, err_cap, "unknown exception");
        return IME_LLM_GEN_ERR_EXCEPTION;
    }
}

uint64_t ime_llm_phys_footprint(void) {
#if defined(__APPLE__)
    task_vm_info_data_t info;
    mach_msg_type_number_t count = TASK_VM_INFO_COUNT;
    if (task_info(mach_task_self(), TASK_VM_INFO, (task_info_t)&info, &count) == KERN_SUCCESS) {
        return (uint64_t)info.phys_footprint;
    }
#endif
    return 0;
}

} // extern "C"
