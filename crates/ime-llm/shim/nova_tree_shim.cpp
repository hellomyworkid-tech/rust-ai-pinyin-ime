// tree_lm shim implementation. See nova_tree_shim.h for the ABI contract.
#include "nova_tree_shim.h"

#include "tree_lm.h"

#include <atomic>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <exception>
#include <mutex>
#include <string>
#include <thread>
#include <unordered_map>
#include <vector>

struct nova_tree_model {
    nova_lm::TreeLM lm;
    // `TreeLM` 内部（节点表、KV 指针）没有任何锁：以前靠「同一个 worker 顺序调用」隐含串行。
    // 现在键盘收起会从别的线程调 `nova_tree_release_context` 释放 KV，必须显式串行化，
    // 否则可能正好撞上一次 flush（读到刚被释放的 kbuf_ → 崩溃）。
    mutable std::recursive_mutex mtx;
    std::atomic<bool> cancel{false};
    int cap = 0;
    uint64_t epoch = 0;
    // Root nodes of seen base-token sequences. TreeLM node ids are global and stay valid until
    // truncate/reset, so a session may expose them directly and Rust can reuse beam states
    // across keystrokes instead of rebuilding the unchanged prefix.
    std::unordered_map<std::string, int> base_nodes;
    // Same idea as Nova's token_prefixes_.child(): adding an existing (parent, token) again would
    // create a duplicate KV cell and exhaust `cap` after a few keystrokes. Reuse the child instead.
    std::unordered_map<uint64_t, int> child_nodes;
};

struct nova_tree_session {
    nova_tree_model *model = nullptr;
    int root = -1;
};

namespace {

void write_err(char *err, int32_t cap, const std::string &msg) {
    if (!err || cap <= 0) return;
    size_t n = msg.size();
    if (n >= (size_t)cap) n = cap - 1;
    memcpy(err, msg.data(), n);
    err[n] = '\0';
}

uint64_t child_key(int parent, int tok) {
    return (uint64_t)(uint32_t)(parent + 1) << 32 | (uint32_t)tok;
}

int add_or_reuse(nova_tree_model *m, int parent, int tok) {
    const uint64_t key = child_key(parent, tok);
    auto it = m->child_nodes.find(key);
    if (it != m->child_nodes.end()) return it->second;
    int node = m->lm.add(parent, tok);
    if (node >= 0) m->child_nodes.emplace(key, node);
    return node;
}

void clear_tree(nova_tree_model *m) {
    const int before = m->lm.size();
    if (std::getenv("NOVA_TREE_DEBUG")) {
        std::fprintf(stderr, "[nova_tree] truncate size=%d epoch=%llu -> %llu\n", before,
                     (unsigned long long)m->epoch, (unsigned long long)(m->epoch + 1));
    }
    m->lm.truncate(0);
    m->base_nodes.clear();
    m->child_nodes.clear();
    ++m->epoch;
}

}  // namespace

extern "C" {

int32_t nova_tree_abi_version(void) { return NOVA_TREE_ABI_VERSION; }

nova_tree_model *nova_tree_load(const char *model_path, int32_t threads, int32_t cap,
                                const char *backend_dir, char *err, int32_t err_cap) {
    try {
        if (!model_path || threads < 0 || cap <= 0) {
            write_err(err, err_cap, "bad arguments");
            return nullptr;
        }
        // Rust 侧沿用 llama.cpp 的约定：threads=0 表示自动选择 CPU 核数。
        if (threads == 0) {
            unsigned n = std::thread::hardware_concurrency();
            threads = n > 0 ? (int)n : 1;
        }
        auto *m = new nova_tree_model();
        m->cap = cap;
        std::string dir = backend_dir ? backend_dir : "";
        // ARM 上 ggml 会把 Q8_0 矩阵权重 repack 到堆上的 REPACK buffer：Lite 的 ~66 MB
        // 还能塞进键盘扩展内存上限，但完整 v1 的 ~110 MB 权重再叠加 KV/计算缓冲会被 Jetsam
        // 杀掉，表现就是「一呼出键盘就切回系统输入法」。保留 mmap、关闭 repack 可让权重
        // 继续走文件映射，常驻匿名内存只剩 KV 与计算缓冲。
        bool allow_repack = true;
        if (const char *v = std::getenv("NOVA_TREE_NO_REPACK");
            v && v[0] && v[0] != '0') {
            allow_repack = false;
        }
        if (!m->lm.load(model_path, threads, cap, dir,
                        /*want_ent=*/true, /*want_seg=*/true,
                        /*allow_repack=*/allow_repack,
                        /*prefer_gpu=*/false, /*use_mmap=*/true)) {
            write_err(err, err_cap, "tree_lm load failed");
            delete m;
            return nullptr;
        }
        return m;
    } catch (const std::exception &e) {
        write_err(err, err_cap, e.what());
        return nullptr;
    } catch (...) {
        write_err(err, err_cap, "unknown exception in nova_tree_load");
        return nullptr;
    }
}

void nova_tree_free(nova_tree_model *m) { delete m; }

int64_t nova_tree_epoch(const nova_tree_model *m) { return m ? (int64_t)m->epoch : 0; }

void nova_tree_reset(nova_tree_model *m) {
    if (!m) return;
    std::lock_guard<std::recursive_mutex> guard(m->mtx);
    clear_tree(m);
}

// 释放 KV / 掩码 / 计算缓冲，保留权重（只读 mmap）。返回释放的字节数，0 表示没放
// （本来就没建，或 hybrid 模型不支持就地裁剪——那种情况调用方应当整份卸载）。
// 释放后第一次 append 会按原参数重建（`TreeLM::ensure_kv`），已经算过的前缀要重算一遍。
int64_t nova_tree_release_context(nova_tree_model *m) {
    try {
        if (!m) return 0;
        std::lock_guard<std::recursive_mutex> guard(m->mtx);
        // 先清树：节点 id 会从头开始，epoch 自增让 Rust 侧的 beam 缓存与 base_nodes 一起作废。
        clear_tree(m);
        return (int64_t)m->lm.release_kv();
    } catch (...) {
        return 0;
    }
}

int32_t nova_tree_vocab_size(const nova_tree_model *m) { return m ? m->lm.vocab_size() : 0; }
int32_t nova_tree_head_dim(const nova_tree_model *m) { return m ? m->lm.head_dim() : 0; }
int32_t nova_tree_max_pos(const nova_tree_model *m) { return m ? m->lm.max_pos() : 0; }

int32_t nova_tree_token(const nova_tree_model *m, int32_t id, char *out, int32_t cap) {
    if (!m || !out || cap <= 0 || id < 0 || id >= m->lm.vocab_size()) return 0;
    const std::string &t = m->lm.tokens()[id];
    size_t n = t.size();
    if (n >= (size_t)cap) n = cap - 1;
    memcpy(out, t.data(), n);
    out[n] = '\0';
    return (int32_t)n;
}

int32_t nova_tree_token_id(const nova_tree_model *m, const char *token) {
    if (!m || !token) return -1;
    const auto &tokens = m->lm.tokens();
    for (size_t i = 0; i < tokens.size(); ++i)
        if (tokens[i] == token) return (int32_t)i;
    return -1;
}

nova_tree_session *nova_tree_begin(nova_tree_model *m, const int32_t *base_tokens, int32_t n_base,
                                   char *err, int32_t err_cap) {
    try {
        if (!m || n_base <= 0 || !base_tokens) {
            write_err(err, err_cap, "bad arguments");
            return nullptr;
        }
        std::lock_guard<std::recursive_mutex> guard(m->mtx);
        std::string key;
        key.reserve((size_t)n_base * sizeof(int32_t));
        for (int i = 0; i < n_base; ++i) {
            const char *bytes = reinterpret_cast<const char *>(&base_tokens[i]);
            key.append(bytes, sizeof(int32_t));
        }
        // One generation needs roughly beam*sentence + 24*sentence nodes. Recycle at every
        // generation boundary once free space drops below that budget -- not only when the
        // base prefix is new. A stable base prefix across keystrokes otherwise keeps the old
        // (already near-full) tree alive, and append() fails mid-beam on a long sentence.
        if (m->cap > 0) {
            // Worst case for one full generation: 12 char-beam nodes + 24 word-candidate
            // nodes per syllable, and max_syllables is 24 -> ~864 nodes plus the base prefix.
            // On iOS (cap 1024) reserve cap-128 = 896 so even the longest configured sentence
            // fits without an append failure; PC (cap 4096) keeps the cheaper 700 reserve.
            const int reserve = m->cap <= 1100 ? (m->cap > 128 ? m->cap - 128 : m->cap) : 700;
            if (m->lm.size() + reserve > m->cap) {
                clear_tree(m);
            }
        }
        auto it = m->base_nodes.find(key);
        int root = -1;
        if (it != m->base_nodes.end()) {
            root = it->second;
        } else {
            for (int i = 0; i < n_base; ++i) {
                root = add_or_reuse(m, root < 0 ? -1 : root, base_tokens[i]);
                if (root < 0) {
                    write_err(err, err_cap, "tree full while adding base tokens");
                    return nullptr;
                }
            }
            m->lm.flush();
            m->base_nodes.emplace(std::move(key), root);
        }
        if (std::getenv("NOVA_TREE_DEBUG")) {
            std::fprintf(stderr, "[nova_tree] begin size=%d cap=%d root=%d\n",
                         m->lm.size(), m->cap, root);
        }
        auto *s = new nova_tree_session();
        s->model = m;
        s->root = root;
        return s;
    } catch (const std::exception &e) {
        write_err(err, err_cap, e.what());
        return nullptr;
    } catch (...) {
        write_err(err, err_cap, "unknown exception in nova_tree_begin");
        return nullptr;
    }
}

int32_t nova_tree_root(const nova_tree_session *s) { return s ? s->root : -1; }

void nova_tree_free_session(nova_tree_session *s) { delete s; }

int32_t nova_tree_append(nova_tree_session *s, const int32_t *parents, const int32_t *tokens,
                         int32_t n, int32_t *out_nodes) {
    try {
        if (!s || n < 0 || (n > 0 && (!parents || !tokens || !out_nodes))) return -1;
        if (s->model->cancel.load(std::memory_order_relaxed)) return NOVA_TREE_ABORTED;
        std::lock_guard<std::recursive_mutex> guard(s->model->mtx);
        for (int i = 0; i < n; ++i) {
            int parent = parents[i];
            if (parent < -1 || parent >= s->model->lm.size()) return -1;
            int node = add_or_reuse(s->model, parent, tokens[i]);
            if (node < 0) return -1;
            out_nodes[i] = node;
        }
        s->model->lm.flush();
        return 0;
    } catch (...) {
        return -1;
    }
}

int32_t nova_tree_logprob(nova_tree_session *s, int32_t node, const int32_t *targets,
                          int32_t n_targets, double *out) {
    try {
        if (!s || node < 0 || node >= s->model->lm.size() || n_targets < 0 ||
            (n_targets > 0 && (!targets || !out)))
            return -1;
        std::lock_guard<std::recursive_mutex> guard(s->model->mtx);
        for (int i = 0; i < n_targets; ++i)
            out[i] = (double)s->model->lm.logp(node, targets[i]);
        return 0;
    } catch (...) {
        return -1;
    }
}

int32_t nova_tree_has_ent(const nova_tree_model *m) { return m && m->lm.has_ent() ? 1 : 0; }
int32_t nova_tree_has_seg(const nova_tree_model *m) { return m && m->lm.has_seg() ? 1 : 0; }
void nova_tree_set_cancel(nova_tree_model *m, bool cancel) {
    if (m) m->cancel.store(cancel, std::memory_order_relaxed);
}

}  // extern "C"
