// Windows 专用 ime-llm 垫片。
//
// 与 shim/ime_llm_shim.cpp 导出同一套 C ABI，但不 include llama.h、不链接静态库：
// 运行时用 LoadLibraryA 加载安装包自带的 llama.dll / ggml.dll，并按官方 llama.h
// 的布局声明最小结构体。这样 Windows 安装包无需额外安装头文件即可启用进程内 Nova。

#include "ime_llm_shim.h"

#define WIN32_LEAN_AND_MEAN
#define NOMINMAX
#include <windows.h>
#include <intrin.h>

#include <atomic>
#include <cmath>
#include <cstdio>
#include <cstring>
#include <mutex>
#include <new>
#include <string>
#include <thread>
#include <vector>

namespace {

// 与本机 llama.cpp 0.7.x 的 llama.h 布局一致；enum 统一按 int32_t。
enum llama_load_mode { LLAMA_LOAD_MODE_NONE = 0, LLAMA_LOAD_MODE_MMAP = 1, LLAMA_LOAD_MODE_SYMlinks = 2 };

struct llama_model_params {
    void *devices;
    void *tensor_buft_overrides;
    int32_t n_gpu_layers;
    int32_t split_mode;
    int32_t load_mode;
    int32_t lazy_mode;
    int32_t main_gpu;
    void *tensor_split;
    void *progress_callback;
    void *progress_callback_user_data;
    void *kv_overrides;
    bool vocab_only;
    bool check_tensors;
    bool use_extra_bufts;
    bool no_host;
    bool no_alloc;
    bool load_mtp;
};

struct llama_context_params {
    uint32_t n_ctx;
    uint32_t n_batch;
    uint32_t n_ubatch;
    uint32_t n_seq_max;
    uint32_t n_rs_seq;
    uint32_t n_outputs_max;
    uint32_t n_outputs_max_per_seq;
    int32_t n_threads;
    int32_t n_threads_batch;
    int32_t ctx_type;
    int32_t rope_scaling_type;
    int32_t pooling_type;
    int32_t attention_type;
    int32_t flash_attn_type;
    float rope_freq_base;
    float rope_freq_scale;
    float yarn_ext_factor;
    float yarn_attn_factor;
    float yarn_beta_fast;
    float yarn_beta_slow;
    uint32_t yarn_orig_ctx;
    void *cb_eval;
    void *cb_eval_user_data;
    int32_t type_k;
    int32_t type_v;
    size_t moe_cache_size;
    float moe_cache_cpu_share;
    void *abort_callback;
    void *abort_callback_data;
    bool embeddings;
    bool offload_kqv;
    bool no_perf;
    bool op_offload;
    bool swa_full;
    bool kv_unified;
    void *samplers;
    size_t n_samplers;
    void *ctx_other;
};

struct llama_batch {
    int32_t n_tokens;
    int32_t *token;
    float *embd;
    int32_t *pos;
    int32_t *n_seq_id;
    int64_t **seq_id;
    int8_t *logits;
};

using log_callback_fn = void (*)(int32_t level, const char *text, void *user);
using model_default_params_fn = llama_model_params (*)();
using context_default_params_fn = llama_context_params (*)();
using model_load_fn = void *(*)(const char *, llama_model_params);
using model_get_vocab_fn = void *(*)(const void *);
using vocab_n_tokens_fn = int32_t (*)(const void *);
using init_from_model_fn = void *(*)(const void *, llama_context_params);
using batch_init_fn = llama_batch (*)(int32_t, int32_t, int32_t);
using batch_free_fn = void (*)(llama_batch);
using decode_fn = int32_t (*)(void *, llama_batch);
using get_logits_ith_fn = float *(*)(void *, int32_t);
using free_ctx_fn = void (*)(void *);
using free_model_fn = void (*)(void *);
using max_parallel_fn = int32_t (*)();
using log_set_fn = void (*)(log_callback_fn, void *);
using backend_init_fn = void (*)();
using memory_clear_fn = void (*)(void *, bool);
using memory_seq_rm_fn = bool (*)(void *, int32_t, int32_t, int32_t);
using memory_seq_cp_fn = void (*)(void *, int32_t, int32_t, int32_t, int32_t);
using get_memory_fn = void *(*)(void *);
using n_ctx_fn = int32_t (*)(const void *);
using n_batch_fn = int32_t (*)(const void *);
using n_seq_max_fn = int32_t (*)(const void *);
using tokenize_fn = int32_t (*)(const void *, const char *, int32_t, int32_t *, int32_t, bool, bool);
using version_fn = const char *(*)();
using ggml_backend_load_fn = int32_t (*)(const char *);

static HMODULE g_ggml = nullptr;
static HMODULE g_llama = nullptr;
static bool g_ready = false;
static std::string g_init_error;
static std::once_flag g_once;

static model_default_params_fn fn_model_default_params = nullptr;
static context_default_params_fn fn_context_default_params = nullptr;
static model_load_fn fn_model_load = nullptr;
static model_get_vocab_fn fn_model_get_vocab = nullptr;
static vocab_n_tokens_fn fn_vocab_n_tokens = nullptr;
static init_from_model_fn fn_init_from_model = nullptr;
static batch_init_fn fn_batch_init = nullptr;
static batch_free_fn fn_batch_free = nullptr;
static decode_fn fn_decode = nullptr;
static get_logits_ith_fn fn_get_logits_ith = nullptr;
static free_ctx_fn fn_free_ctx = nullptr;
static free_model_fn fn_free_model = nullptr;
static max_parallel_fn fn_max_parallel = nullptr;
static log_set_fn fn_log_set = nullptr;
static backend_init_fn fn_backend_init = nullptr;
static memory_clear_fn fn_memory_clear = nullptr;
static memory_seq_rm_fn fn_memory_seq_rm = nullptr;
static memory_seq_cp_fn fn_memory_seq_cp = nullptr;
static get_memory_fn fn_get_memory = nullptr;
static n_ctx_fn fn_n_ctx = nullptr;
static n_batch_fn fn_n_batch = nullptr;
static n_seq_max_fn fn_n_seq_max = nullptr;
static tokenize_fn fn_tokenize = nullptr;
static version_fn fn_version = nullptr;
static ggml_backend_load_fn fn_ggml_backend_load = nullptr;

static std::atomic<ime_llm_abort_fn> g_abort_fn{nullptr};
static std::atomic<void *> g_abort_user{nullptr};

template <typename T>
static bool bind_symbol(HMODULE mod, const char *name, T &out) {
    FARPROC p = GetProcAddress(mod, name);
    if (p == nullptr) {
        return false;
    }
    std::memcpy(&out, &p, sizeof(out));
    return true;
}

static std::string join_path(const std::string &dir, const char *name) {
    if (dir.empty()) {
        return name;
    }
    char last = dir.back();
    if (last == '\\' || last == '/') {
        return dir + name;
    }
    return dir + "\\" + name;
}

static std::string module_directory() {
    HMODULE self = nullptr;
    GetModuleHandleExA(
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        reinterpret_cast<LPCSTR>(&ime_llm_abi_version),
        &self);
    char path[MAX_PATH] = {0};
    if (self == nullptr || GetModuleFileNameA(self, path, MAX_PATH) == 0) {
        return {};
    }
    std::string s(path);
    size_t pos = s.find_last_of("\\/");
    return pos == std::string::npos ? std::string() : s.substr(0, pos);
}

static std::string exe_directory() {
    char path[MAX_PATH] = {0};
    DWORD n = GetModuleFileNameA(nullptr, path, MAX_PATH);
    if (n == 0 || n >= MAX_PATH) {
        return {};
    }
    std::string s(path);
    size_t pos = s.find_last_of("\\/");
    return pos == std::string::npos ? std::string() : s.substr(0, pos);
}

static std::string local_llm_directory() {
    char buf[MAX_PATH] = {0};
    DWORD n = GetEnvironmentVariableA("LOCALAPPDATA", buf, MAX_PATH);
    if (n == 0 || n >= MAX_PATH) {
        return {};
    }
    return join_path(join_path(buf, "RustAiPinyinIME"), "local_llm");
}

static std::string find_file(const std::vector<std::string> &dirs, const char *name) {
    for (const auto &dir : dirs) {
        if (dir.empty()) {
            continue;
        }
        std::string p = join_path(dir, name);
        DWORD attr = GetFileAttributesA(p.c_str());
        if (attr != INVALID_FILE_ATTRIBUTES && !(attr & FILE_ATTRIBUTE_DIRECTORY)) {
            return p;
        }
    }
    return {};
}

static std::string preferred_cpu_backend() {
    char override[MAX_PATH] = {0};
    DWORD n = GetEnvironmentVariableA("IME_LLM_CPU_BACKEND", override, MAX_PATH);
    if (n > 0 && n < MAX_PATH) {
        return override;
    }

    int regs[4] = {0};
    __cpuid(regs, 0);
    int max_leaf = regs[0];
    __cpuid(regs, 1);
    bool fma = (regs[2] & (1 << 12)) != 0;
    bool sse42 = (regs[2] & (1 << 20)) != 0;
    bool avx = (regs[2] & (1 << 28)) != 0;
    bool avx2 = false;
    if (max_leaf >= 7) {
        __cpuidex(regs, 7, 0);
        avx2 = (regs[1] & (1 << 5)) != 0;
    }
    // 选择保守但覆盖现代 CPU 的变体；需要更高性能可用 IME_LLM_CPU_BACKEND 覆盖。
    if (avx2 && fma) {
        return "ggml-cpu-haswell.dll";
    }
    if (avx && sse42) {
        return "ggml-cpu-sandybridge.dll";
    }
    if (sse42) {
        return "ggml-cpu-sse42.dll";
    }
    return "ggml-cpu-x64.dll";
}

static void log_callback(int32_t level, const char *text, void *) {
    if (text != nullptr && (level == 4 || level == 5)) {
        fputs(text, stderr);
    }
}

static void ensure_loaded() {
    std::call_once(g_once, [] {
        std::vector<std::string> dirs = {module_directory(), exe_directory(), local_llm_directory()};

        std::string ggml_path = find_file(dirs, "ggml.dll");
        std::string llama_path = find_file(dirs, "llama.dll");
        if (ggml_path.empty() || llama_path.empty()) {
            g_init_error = "找不到 ggml.dll 或 llama.dll";
            return;
        }

        g_ggml = LoadLibraryExA(ggml_path.c_str(), nullptr, LOAD_WITH_ALTERED_SEARCH_PATH);
        if (g_ggml == nullptr) {
            g_init_error = "加载 ggml.dll 失败";
            return;
        }
        g_llama = LoadLibraryExA(llama_path.c_str(), nullptr, LOAD_WITH_ALTERED_SEARCH_PATH);
        if (g_llama == nullptr) {
            g_init_error = "加载 llama.dll 失败";
            return;
        }

        bool ok = true;
        ok &= bind_symbol(g_llama, "llama_model_default_params", fn_model_default_params);
        ok &= bind_symbol(g_llama, "llama_context_default_params", fn_context_default_params);
        ok &= bind_symbol(g_llama, "llama_model_load_from_file", fn_model_load);
        ok &= bind_symbol(g_llama, "llama_model_get_vocab", fn_model_get_vocab);
        ok &= bind_symbol(g_llama, "llama_vocab_n_tokens", fn_vocab_n_tokens);
        ok &= bind_symbol(g_llama, "llama_init_from_model", fn_init_from_model);
        ok &= bind_symbol(g_llama, "llama_batch_init", fn_batch_init);
        ok &= bind_symbol(g_llama, "llama_batch_free", fn_batch_free);
        ok &= bind_symbol(g_llama, "llama_decode", fn_decode);
        ok &= bind_symbol(g_llama, "llama_get_logits_ith", fn_get_logits_ith);
        ok &= bind_symbol(g_llama, "llama_free", fn_free_ctx);
        ok &= bind_symbol(g_llama, "llama_model_free", fn_free_model);
        ok &= bind_symbol(g_llama, "llama_max_parallel_sequences", fn_max_parallel);
        ok &= bind_symbol(g_llama, "llama_log_set", fn_log_set);
        ok &= bind_symbol(g_llama, "llama_backend_init", fn_backend_init);
        ok &= bind_symbol(g_llama, "llama_memory_clear", fn_memory_clear);
        ok &= bind_symbol(g_llama, "llama_memory_seq_rm", fn_memory_seq_rm);
        ok &= bind_symbol(g_llama, "llama_memory_seq_cp", fn_memory_seq_cp);
        ok &= bind_symbol(g_llama, "llama_get_memory", fn_get_memory);
        ok &= bind_symbol(g_llama, "llama_n_ctx", fn_n_ctx);
        ok &= bind_symbol(g_llama, "llama_n_batch", fn_n_batch);
        ok &= bind_symbol(g_llama, "llama_n_seq_max", fn_n_seq_max);
        ok &= bind_symbol(g_llama, "llama_tokenize", fn_tokenize);
        ok &= bind_symbol(g_llama, "llama_version", fn_version);
        ok &= bind_symbol(g_ggml, "ggml_backend_load", fn_ggml_backend_load);
        if (!ok) {
            g_init_error = "llama.dll / ggml.dll 缺少必要导出函数";
            return;
        }

        std::string cpu = preferred_cpu_backend();
        std::string cpu_path = find_file(dirs, cpu.c_str());
        if (cpu_path.empty() || fn_ggml_backend_load(cpu_path.c_str()) == 0) {
            std::string fallback = find_file(dirs, "ggml-cpu-x64.dll");
            if (fallback.empty() || fn_ggml_backend_load(fallback.c_str()) == 0) {
                g_init_error = "无法加载 ggml CPU backend";
                return;
            }
        }

        fn_log_set(log_callback, nullptr);
        fn_backend_init();
        g_ready = true;
    });
}

static void write_err(char *err, int32_t cap, const std::string &msg);

static bool ensure_ready(char *err, int32_t cap) {
    ensure_loaded();
    if (!g_ready) {
        write_err(err, cap, g_init_error.empty() ? "llama 后端未就绪" : g_init_error);
        return false;
    }
    return true;
}

static void write_err(char *err, int32_t cap, const std::string &msg) {
    if (err == nullptr || cap <= 0) {
        return;
    }
    size_t n = msg.size();
    if (n > static_cast<size_t>(cap - 1)) {
        n = static_cast<size_t>(cap - 1);
    }
    std::memcpy(err, msg.data(), n);
    err[n] = '\0';
}

int32_t auto_threads() {
    int32_t n = static_cast<int32_t>(std::thread::hardware_concurrency() / 2);
    if (n < 1) {
        n = 1;
    }
    if (n > 4) {
        n = 4;
    }
    return n;
}

bool abort_trampoline(void *) {
    ime_llm_abort_fn fn = g_abort_fn.load(std::memory_order_acquire);
    if (fn == nullptr) {
        return false;
    }
    return fn(g_abort_user.load(std::memory_order_acquire));
}

void row_norm(const float *row, int32_t n, float &mx_out, double &lse_out) {
    float mx = row[0];
    for (int32_t i = 1; i < n; i++) {
        if (row[i] > mx) {
            mx = row[i];
        }
    }
    double sum = 0.0;
    for (int32_t i = 0; i < n; i++) {
        sum += std::exp(static_cast<double>(row[i] - mx));
    }
    mx_out = mx;
    lse_out = std::log(sum);
}

void resolve_limits(int32_t n_ctx, int32_t &n_seq_max, int32_t &n_outputs_max) {
    int32_t seq_cap = 256;
    if (fn_max_parallel != nullptr) {
        seq_cap = fn_max_parallel();
    }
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

} // namespace

struct ime_llm {
    void *model = nullptr;
    void *ctx = nullptr;
    void *vocab = nullptr;
    void *mem = nullptr;
    llama_batch batch{};
    bool batch_ready = false;
    int32_t n_vocab = 0;
    int32_t n_ctx = 0;
    int32_t n_batch = 0;
    int32_t n_seq_max = 0;
    int32_t n_outputs_max = 0;
    int32_t n_threads = 0;
    std::vector<uint8_t> last_want;
    llama_context_params cparams{};
};

namespace {

void release_context(ime_llm *h) {
    if (h == nullptr) {
        return;
    }
    if (h->batch_ready && fn_batch_free != nullptr) {
        fn_batch_free(h->batch);
        h->batch = llama_batch{};
        h->batch_ready = false;
    }
    if (h->ctx != nullptr && fn_free_ctx != nullptr) {
        fn_free_ctx(h->ctx);
        h->ctx = nullptr;
    }
    h->mem = nullptr;
    std::vector<uint8_t>().swap(h->last_want);
}

bool create_context(ime_llm *h, std::string &why) {
    h->ctx = fn_init_from_model(h->model, h->cparams);
    if (h->ctx == nullptr) {
        why = "llama_init_from_model failed";
        return false;
    }
    h->mem = fn_get_memory(h->ctx);
    h->n_ctx = fn_n_ctx(h->ctx);
    h->n_batch = fn_n_batch(h->ctx);
    h->n_seq_max = fn_n_seq_max(h->ctx);
    if (h->mem == nullptr || h->n_batch <= 0) {
        why = "model has no usable memory/vocab";
        release_context(h);
        return false;
    }
    h->batch = fn_batch_init(h->n_batch, 0, 1);
    h->batch_ready = true;
    return true;
}

void destroy(ime_llm *h) {
    if (h == nullptr) {
        return;
    }
    release_context(h);
    if (h->model != nullptr && fn_free_model != nullptr) {
        fn_free_model(h->model);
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
    if (!ensure_ready(err, err_cap)) {
        return nullptr;
    }

    ime_llm *h = nullptr;
    try {
        resolve_limits(n_ctx, n_seq_max, n_outputs_max);
        if (n_threads <= 0) {
            n_threads = auto_threads();
        }
        h = new ime_llm();

        llama_model_params mp = fn_model_default_params();
        mp.n_gpu_layers = n_gpu_layers;
        mp.load_mode = (flags & IME_LLM_FLAG_NO_MMAP) ? LLAMA_LOAD_MODE_NONE : LLAMA_LOAD_MODE_MMAP;
        mp.use_extra_bufts = (flags & IME_LLM_FLAG_REPACK) != 0;
        static void *no_devices[1] = {nullptr};
        if (n_gpu_layers == 0) {
            mp.devices = no_devices;
        }
        h->model = fn_model_load(model_path, mp);
        if (h->model == nullptr) {
            write_err(err, err_cap, "llama_model_load_from_file failed");
            destroy(h);
            return nullptr;
        }

        llama_context_params cp = fn_context_default_params();
        cp.n_ctx = static_cast<uint32_t>(n_ctx);
        cp.n_batch = static_cast<uint32_t>(n_ctx);
        cp.n_ubatch = static_cast<uint32_t>(n_ctx);
        cp.n_seq_max = static_cast<uint32_t>(n_seq_max);
        // n_outputs_max / n_outputs_max_per_seq / kv_unified 保持 llama.cpp 默认值：
        // 与 PC 上跑出 81.67% 的 ctypes 原型一致。显式改这些字段会触发
        // llama-context.cpp 的 `n_outputs_max <= cparams.n_outputs_max` 断言。
        cp.n_threads = n_threads;
        cp.n_threads_batch = n_threads;
        cp.no_perf = true;
        cp.abort_callback = reinterpret_cast<void *>(&abort_trampoline);
        cp.abort_callback_data = h;
        h->cparams = cp;

        h->vocab = fn_model_get_vocab(h->model);
        h->n_vocab = fn_vocab_n_tokens(h->vocab);
        h->n_outputs_max = n_outputs_max;
        h->n_threads = n_threads;
        if (h->n_vocab <= 0) {
            write_err(err, err_cap, "model has no usable vocab");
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
    try {
        destroy(h);
    } catch (...) {
    }
}

void ime_llm_release_context(ime_llm *h) {
    try {
        release_context(h);
    } catch (...) {
    }
}

int32_t ime_llm_restore_context(ime_llm *h, char *err, int32_t err_cap) {
    if (h == nullptr) {
        write_err(err, err_cap, "invalid arguments");
        return IME_LLM_ERR_ARGS;
    }
    if (h->ctx != nullptr) {
        return 0;
    }
    if (!ensure_ready(err, err_cap)) {
        return IME_LLM_ERR_CONTEXT;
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
int32_t ime_llm_n_outputs_max(const ime_llm *h) { return h ? h->n_outputs_max : 0; }
int32_t ime_llm_n_threads(const ime_llm *h) { return h ? h->n_threads : 0; }

void ime_llm_set_abort_callback(ime_llm *h, ime_llm_abort_fn cb, void *user) {
    if (h == nullptr) {
        return;
    }
    g_abort_fn.store(nullptr, std::memory_order_release);
    g_abort_user.store(user, std::memory_order_release);
    g_abort_fn.store(cb, std::memory_order_release);
}

int32_t ime_llm_tokenize(const ime_llm *h, const char *text, int32_t text_len, int32_t *out, int32_t cap) {
    if (h == nullptr || text == nullptr || text_len < 0 || cap < 0 || (out == nullptr && cap > 0)) {
        return INT32_MIN;
    }
    try {
        return fn_tokenize(h->vocab, text, text_len, out, cap, false, false);
    } catch (...) {
        return INT32_MIN;
    }
}

void ime_llm_kv_clear(ime_llm *h) {
    if (h == nullptr || h->mem == nullptr) {
        return;
    }
    try {
        fn_memory_clear(h->mem, false);
        h->last_want.clear();
    } catch (...) {
    }
}

int32_t ime_llm_kv_seq_rm(ime_llm *h, int32_t seq, int32_t p0, int32_t p1) {
    if (h == nullptr || seq < 0 || seq >= h->n_seq_max) {
        return 0;
    }
    if (h->mem == nullptr) {
        return 1;
    }
    try {
        return fn_memory_seq_rm(h->mem, seq, p0, p1) ? 1 : 0;
    } catch (...) {
        return 0;
    }
}

void ime_llm_kv_seq_cp(ime_llm *h, int32_t src, int32_t dst, int32_t p0, int32_t p1) {
    if (h == nullptr || h->mem == nullptr || src < 0 || dst < 0 || src >= h->n_seq_max || dst >= h->n_seq_max ||
        src == dst) {
        return;
    }
    try {
        fn_memory_seq_cp(h->mem, src, dst, p0, p1);
    } catch (...) {
    }
}

int32_t ime_llm_decode(ime_llm *h, const int32_t *tokens, const int32_t *pos, const int32_t *seq,
                       const uint8_t *want, int32_t n) {
    if (h == nullptr || tokens == nullptr || pos == nullptr || seq == nullptr || want == nullptr) {
        return IME_LLM_ERR_ARGS;
    }
    if (h->ctx == nullptr && ime_llm_restore_context(h, nullptr, 0) != 0) {
        return IME_LLM_ERR_CONTEXT;
    }
    if (n <= 0 || n > h->n_batch) {
        return IME_LLM_ERR_ARGS;
    }
    int32_t n_want = 0;
    for (int32_t i = 0; i < n; i++) {
        if (tokens[i] < 0 || tokens[i] >= h->n_vocab || pos[i] < 0 || seq[i] < 0 || seq[i] >= h->n_seq_max) {
            return IME_LLM_ERR_ARGS;
        }
        n_want += want[i] != 0;
    }
    if (n_want > h->n_outputs_max) {
        return IME_LLM_ERR_ARGS;
    }
    try {
        h->last_want.clear();
        llama_batch &b = h->batch;
        b.n_tokens = n;
        for (int32_t i = 0; i < n; i++) {
            b.token[i] = tokens[i];
            b.pos[i] = pos[i];
            b.n_seq_id[i] = 1;
            b.seq_id[i][0] = seq[i];
            b.logits[i] = want[i] != 0;
        }
        int32_t r = fn_decode(h->ctx, b);
        if (r == 0) {
            h->last_want.assign(want, want + n);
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
    if (batch_index < 0 || static_cast<size_t>(batch_index) >= h->last_want.size() ||
        h->last_want[static_cast<size_t>(batch_index)] == 0) {
        return IME_LLM_ERR_ARGS;
    }
    for (int32_t k = 0; k < n_targets; k++) {
        if (targets[k] < 0 || targets[k] >= h->n_vocab) {
            return IME_LLM_ERR_ARGS;
        }
    }
    try {
        const float *row = fn_get_logits_ith(h->ctx, batch_index);
        if (row == nullptr) {
            return IME_LLM_ERR_ARGS;
        }
        float mx = 0.0f;
        double lse = 0.0;
        row_norm(row, h->n_vocab, mx, lse);
        for (int32_t k = 0; k < n_targets; k++) {
            out[k] = static_cast<double>(row[targets[k]]) - static_cast<double>(mx) - lse;
        }
        return 0;
    } catch (...) {
        return IME_LLM_ERR_EXCEPTION;
    }
}

uint64_t ime_llm_phys_footprint(void) { return 0; }

} // extern "C"
