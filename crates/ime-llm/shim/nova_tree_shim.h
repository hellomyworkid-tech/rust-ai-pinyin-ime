// tree_lm shim: narrow C ABI over Nova's prefix-tree LM (GGUF direct reader).
//
// Contract:
//   - only fixed-width ints, floats, pointers and opaque handles cross the ABI
//   - no C++ exceptions escape; failures return error codes / NULL
//   - a session handle must not be called concurrently
//   - bump NOVA_TREE_ABI_VERSION whenever a signature or semantic changes
#ifndef NOVA_TREE_SHIM_H
#define NOVA_TREE_SHIM_H

#include <stdbool.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

// AIPinyinAux.framework 编译时带 GCC_SYMBOLS_PRIVATE_EXTERN=YES（默认隐藏符号）；
// Rust 侧从 RTLD_DEFAULT 按名字解析，必须显式把这些 C ABI 导出为默认可见。
#if defined(__GNUC__) || defined(__clang__)
#define NOVA_TREE_API __attribute__((visibility("default")))
#else
// Windows 由 nova_tree_shim.def 导出，不需要 dllexport。
#define NOVA_TREE_API
#endif

#define NOVA_TREE_ABI_VERSION 4

typedef struct nova_tree_model nova_tree_model;
typedef struct nova_tree_session nova_tree_session;

// Returns ABI version.
NOVA_TREE_API int32_t nova_tree_abi_version(void);

// Load a GGUF model. `backend_dir` may be NULL (default ggml backend search).
// `threads` <= 0 selects CPU count; `cap` is the number of tree nodes (KV cells).
// On failure returns NULL and writes a NUL-terminated message into err (up to err_cap bytes).
NOVA_TREE_API nova_tree_model *nova_tree_load(const char *model_path, int32_t threads, int32_t cap,
                                              const char *backend_dir, char *err, int32_t err_cap);
NOVA_TREE_API void nova_tree_free(nova_tree_model *m);
// Clear all cached prefix nodes. Call once at the start of one whole-sentence generation.
NOVA_TREE_API void nova_tree_reset(nova_tree_model *m);

// Release the KV / mask / compute buffers but keep the weights (read-only mmap), so a keyboard
// that is being dismissed can hand the anonymous memory back without re-reading the GGUF.
// Also clears the prefix tree and bumps the epoch (cached node handles become invalid).
// Returns the number of bytes freed; 0 means nothing was released (already released, or a hybrid
// model — those must be unloaded as a whole). The next append rebuilds the buffers and recomputes
// the prefix from the root. Safe to call from another thread than the one scoring.
NOVA_TREE_API int64_t nova_tree_release_context(nova_tree_model *m);

// Model info.
// Incremented whenever the prefix tree is truncated; cached node handles are invalid after it changes.
NOVA_TREE_API int64_t nova_tree_epoch(const nova_tree_model *m);
NOVA_TREE_API int32_t nova_tree_vocab_size(const nova_tree_model *m);
NOVA_TREE_API int32_t nova_tree_head_dim(const nova_tree_model *m);
NOVA_TREE_API int32_t nova_tree_max_pos(const nova_tree_model *m);
// Copy token `id` as UTF-8 into out (up to cap bytes incl. NUL). Returns bytes written.
NOVA_TREE_API int32_t nova_tree_token(const nova_tree_model *m, int32_t id, char *out, int32_t cap);
// Find token id by exact UTF-8 string; -1 when absent.
NOVA_TREE_API int32_t nova_tree_token_id(const nova_tree_model *m, const char *token);

// Begin a scoring session rooted at `base_tokens` (already flushed before return).
// The root handle is global and stays valid until nova_tree_reset/free; obtain it with nova_tree_root.
NOVA_TREE_API nova_tree_session *nova_tree_begin(nova_tree_model *m, const int32_t *base_tokens,
                                                  int32_t n_base, char *err, int32_t err_cap);
NOVA_TREE_API int32_t nova_tree_root(const nova_tree_session *s);
NOVA_TREE_API void nova_tree_free_session(nova_tree_session *s);

// Append one token after each parent node, batching all new nodes into one forward pass.
// Returns 0 on success; fills out_nodes[i] with the new node handle.
NOVA_TREE_API int32_t nova_tree_append(nova_tree_session *s, const int32_t *parents,
                                       const int32_t *tokens, int32_t n, int32_t *out_nodes);

// Exact log p(tok | node and its ancestors) for each target token.
// Returns 0 on success.
NOVA_TREE_API int32_t nova_tree_logprob(nova_tree_session *s, int32_t node, const int32_t *targets,
                                        int32_t n_targets, double *out);

// Check whether the model carries the entity / segmentation heads.
NOVA_TREE_API int32_t nova_tree_has_ent(const nova_tree_model *m);
NOVA_TREE_API int32_t nova_tree_has_seg(const nova_tree_model *m);

// Abort flag: the scorer sets it; append checks it and returns NOVA_TREE_ABORTED.
#define NOVA_TREE_ABORTED (-8)
NOVA_TREE_API void nova_tree_set_cancel(nova_tree_model *m, bool cancel);

#ifdef __cplusplus
}
#endif

#endif // NOVA_TREE_SHIM_H
