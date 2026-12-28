// GPT-2, Llama, Qwen2, Qwen3 (prefix-tree) and Qwen3.5 (hybrid sequential) scorer on ggml CPU/GPU backends.
//
// Dense architectures (gpt2, llama, qwen2, qwen3): every tree node is one token with one KV cell; a node
// attends to its ancestor chain only, so candidates that share a prefix share its computation. flush() runs,
// in one batch, only the nodes added since the last flush. Scores come from the parent's final hidden state:
// log p(tok | ancestors) = output[tok] . h(parent) + output_bias[tok] - lse(parent).
//
// Hybrid architecture (qwen35, Gated DeltaNet + Gated Full Attention): recurrent layers cannot share state
// per tree node, so set_hybrid_context() + score_hybrid_candidates() cache the context and longest common
// candidate prefix in host snapshots (~3 copies of recurrent state) and evaluate each candidate suffix once.
#pragma once

#include <cstdlib>
#include <filesystem>
#ifndef _WIN32
#include <dlfcn.h>
#include <fcntl.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>
#else
#include <windows.h>
#endif
#ifdef __APPLE__
#include <Accelerate/Accelerate.h>
#endif
#include <ggml-alloc.h>
#include <ggml-backend.h>
#include <ggml.h>
#include <gguf.h>

#include <algorithm>
#include <cmath>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <map>
#include <stdexcept>
#include <string>
#include <utility>
#include <vector>

namespace nova_lm {

struct Head {
  ggml_tensor *fc1 = nullptr, *fb1 = nullptr, *fc2 = nullptr, *fb2 = nullptr;
  int layer = 0, h = 0, nout = 0;
  bool ok = false;
};

class TreeLM {
 public:
  TreeLM() = default;
  TreeLM(const TreeLM &) = delete;
  TreeLM &operator=(const TreeLM &) = delete;

  ~TreeLM() {
    if (galloc_) ggml_gallocr_free(galloc_);
    release_mmap();
    for (auto *b : {kbuf_, wbuf_, rbuf_, lbuf_})
      if (b) ggml_backend_buffer_free(b);
    for (auto *c : {kctx_, wctx_, rctx_, mctx_, lctx_})
      if (c) ggml_free(c);
    if (be_) ggml_backend_free(be_);
  }

  // cap = number of KV cells (tree nodes, context included) kept at once.
  // backend_dir: where the ggml backend libraries are (libggml-cpu-*.so / libggml-metal.so / ggml-vulkan.dll);
  // empty means ggml's built-in search path.
  // prefer_gpu: try GPU backend first (Metal / CUDA / Vulkan) and automatically fall back to CPU.
  bool load(const std::string &path, int threads, int cap, const std::string &backend_dir = "", bool want_ent = false,
            bool want_seg = false, bool allow_repack = true, bool prefer_gpu = false, bool use_mmap = true) {
    if (be_ || threads <= 0 || cap <= 0) return false;
    // The CPU backend runs on libomp, whose workers busy-wait 200 ms after each parallel region by default.
    // In an input method that burns several cores after every key. 0 is slower (a graph wakes
    // the workers many times); 5 ms keeps them warm within one key: 400 typed sentences give
    // p50/p99 3.5/7.2 ms against 4.2/10.0 at 200 and 8.0/12.3 at 0. Read when libomp starts;
    // a setting already in the environment wins.
#ifndef _WIN32
    setenv("KMP_BLOCKTIME", "5", 0);
#endif
    is_gpu_ = false;
    if (prefer_gpu) {
      load_gpu_backend(backend_dir);
      be_ = ggml_backend_init_by_type(GGML_BACKEND_DEVICE_TYPE_GPU, nullptr);
      if (be_) is_gpu_ = true;
    }
    if (!be_) {
      load_cpu_backend(backend_dir);
      be_ = ggml_backend_init_by_type(GGML_BACKEND_DEVICE_TYPE_CPU, nullptr);
    }
    if (!be_) return false;
    backend_name_ = ggml_backend_name(be_) ? ggml_backend_name(be_) : (is_gpu_ ? "GPU" : "CPU");
    ggml_backend_buffer_type_t repack = nullptr;
    if (!is_gpu_) {
      auto set_threads = (ggml_backend_set_n_threads_t)ggml_backend_reg_get_proc_address(
          ggml_backend_dev_backend_reg(ggml_backend_get_device(be_)), "ggml_backend_set_n_threads");
      if (set_threads) set_threads(be_, threads);
      // Matmul weights go to the CPU "repack" buffer (interleaved Q8_0 for the i8mm GEMM kernels),
      // everything else (embeddings for get_rows, norms, biases) to the plain buffer.
      ggml_backend_dev_t dev = ggml_backend_get_device(be_);
      auto reg = ggml_backend_dev_backend_reg(dev);
      if (auto fx = (ggml_backend_dev_get_extra_bufts_t)ggml_backend_reg_get_proc_address(
              reg, "ggml_backend_dev_get_extra_bufts"))
        for (auto *b = fx(dev); b && *b; b++)
          if (strstr(ggml_backend_buft_name(*b), "REPACK")) repack = *b;
      // ggml repacks Q8_0 only for ARM (NEON with i8mm or dotprod). On x86 a Q8_0 tensor in the repack buffer gets no
      // traits (extra == nullptr), and loading it or the first matmul then dereferences null. Use the buffer only where
      // ggml has a layout for the weights.
      if (!allow_repack) repack = nullptr;
      if (repack) {
        bool neon = false, i8mm_or_dot = false;
        if (auto gf = (ggml_backend_get_features_t)ggml_backend_reg_get_proc_address(reg, "ggml_backend_get_features"))
          for (auto *ft = gf(reg); ft && ft->name; ft++) {
            if (!strcmp(ft->name, "NEON")) neon = true;
            if (!strcmp(ft->name, "MATMUL_INT8") || !strcmp(ft->name, "DOTPROD")) i8mm_or_dot = true;
          }
        if (!(neon && i8mm_or_dot)) repack = nullptr;
      }
    }

    ggml_context *meta = nullptr;
    gguf_init_params gp{true, &meta};
    gguf_context *g = gguf_init_from_file(path.c_str(), gp);
    if (!g) return false;
    auto u32 = [&](const char *k) {
      int64_t id = gguf_find_key(g, k);
      return id < 0 ? 0 : (int)gguf_get_val_u32(g, id);
    };
    auto f32 = [&](const char *k, float fallback) {
      int64_t id = gguf_find_key(g, k);
      return id < 0 ? fallback : gguf_get_val_f32(g, id);
    };
    int64_t ak = gguf_find_key(g, "general.architecture");
    arch_ = ak < 0 ? "" : gguf_get_val_str(g, ak);
    if (arch_ != "gpt2" && arch_ != "llama" && arch_ != "qwen2" && arch_ != "qwen3" && arch_ != "qwen35" &&
        arch_ != "gemma3") {
      gguf_free(g);
      ggml_free(meta);
      return false;
    }
    const bool is_gpt2 = arch_ == "gpt2";
    const bool is_gemma3 = arch_ == "gemma3";
    is_hybrid_ = arch_ == "qwen35";
    auto key = [&](const char *suffix) { return arch_ + "." + suffix; };
    L_ = u32(key("block_count").c_str());
    D_ = u32(key("embedding_length").c_str());
    NH_ = u32(key("attention.head_count").c_str());
    NKV_ = is_gpt2 ? NH_ : u32(key("attention.head_count_kv").c_str());
    if (!NKV_) NKV_ = NH_;
    HD_ = is_gpt2 ? (NH_ > 0 ? D_ / NH_ : 0) : u32(key("attention.key_length").c_str());
    if (!HD_ && NH_ > 0) HD_ = D_ / NH_;
    q_dim_ = NH_ * HD_;
    kv_dim_ = NKV_ * HD_;
    npos_ = u32(key("context_length").c_str());
    rms_eps_ = f32(key("attention.layer_norm_rms_epsilon").c_str(), is_gemma3 ? 1e-6f : 1e-5f);
    const float default_base =
        arch_ == "qwen35" ? 10000000.f : (arch_ == "qwen2" || arch_ == "qwen3" || is_gemma3 ? 1000000.f : 10000.f);
    rope_freq_base_ = f32(key("rope.freq_base").c_str(), default_base);
    rope_freq_base_local_ = is_gemma3 ? f32("gemma3.rope.freq_base_local", 10000.f) : rope_freq_base_;
    swa_pat_ = is_gemma3 ? u32("gemma3.attention.sliding_window_pattern") : 0;
    if (is_gemma3 && !swa_pat_) swa_pat_ = 6;
    rope_dim_ = is_gpt2 ? 0 : u32(key("rope.dimension_count").c_str());
    if (!is_gpt2 && !rope_dim_) rope_dim_ = HD_;
    rope_type_ = arch_ == "llama" ? GGML_ROPE_TYPE_NORMAL : GGML_ROPE_TYPE_NEOX;
    if (int64_t rtk = gguf_find_key(g, "nova.rope.type"); rtk >= 0 && gguf_get_kv_type(g, rtk) == GGUF_TYPE_STRING) {
      std::string rt = gguf_get_val_str(g, rtk);
      if (rt == "neox") rope_type_ = GGML_ROPE_TYPE_NEOX;
      else if (rt == "normal") rope_type_ = GGML_ROPE_TYPE_NORMAL;
    }
    int64_t tk = gguf_find_key(g, "tokenizer.ggml.tokens");
    if (L_ <= 0 || D_ <= 0 || NH_ <= 0 || NKV_ <= 0 || HD_ <= 0 || NH_ % NKV_ ||
        (is_gpt2 && D_ % NH_) ||
        (!is_gpt2 && (npos_ <= 0 || HD_ % 2 || rope_dim_ <= 0 || rope_dim_ > HD_ || rope_dim_ % 2)) ||
        tk < 0) {
      gguf_free(g);
      ggml_free(meta);
      return false;
    }
    is_recr_.assign(L_, false);
    if (is_hybrid_) {
      ssm_d_conv_ = u32("qwen35.ssm.conv_kernel");
      ssm_d_inner_ = u32("qwen35.ssm.inner_size");
      ssm_d_state_ = u32("qwen35.ssm.state_size");
      ssm_n_group_ = u32("qwen35.ssm.group_count");
      ssm_dt_rank_ = u32("qwen35.ssm.time_step_rank");
      if (ssm_d_conv_ < 2 || ssm_d_state_ <= 0 || ssm_n_group_ <= 0 || ssm_dt_rank_ <= 0 ||
          ssm_dt_rank_ % ssm_n_group_ != 0 || ssm_d_inner_ != ssm_d_state_ * ssm_dt_rank_) {
        gguf_free(g);
        ggml_free(meta);
        return false;
      }
      ssm_conv_dim_ = 2 * ssm_d_state_ * ssm_n_group_ + ssm_d_inner_;
      int64_t rk = gguf_find_key(g, "qwen35.attention.recurrent_layers");
      if (rk >= 0 && gguf_get_kv_type(g, rk) == GGUF_TYPE_ARRAY && (int)gguf_get_arr_n(g, rk) >= L_) {
        auto at = gguf_get_arr_type(g, rk);
        const void *arr = gguf_get_arr_data(g, rk);
        for (int l = 0; l < L_; ++l) {
          if (at == GGUF_TYPE_BOOL) is_recr_[l] = static_cast<const int8_t *>(arr)[l] != 0;
          else if (at == GGUF_TYPE_UINT32) is_recr_[l] = static_cast<const uint32_t *>(arr)[l] != 0;
          else if (at == GGUF_TYPE_INT32) is_recr_[l] = static_cast<const int32_t *>(arr)[l] != 0;
        }
      } else {
        int interval = u32("qwen35.full_attention_interval");
        if (interval <= 0) interval = 4;
        for (int l = 0; l < L_; ++l) is_recr_[l] = ((l + 1) % interval != 0);
      }
    }
    for (size_t i = 0, n = gguf_get_arr_n(g, tk); i < n; i++) tokens_.push_back(gguf_get_arr_str(g, tk, i));
    {
      auto bflag = [&](const char *k) {
        int64_t id = gguf_find_key(g, k);
        if (id < 0) return false;
        auto tp = gguf_get_kv_type(g, id);
        if (tp == GGUF_TYPE_BOOL) return gguf_get_val_bool(g, id);
        if (tp == GGUF_TYPE_UINT32) return gguf_get_val_u32(g, id) != 0;
        return false;
      };
      pinyin_cond_ = bflag("nova.pinyin_cond");
      pinyin_sep_id_ = gguf_find_key(g, "nova.pinyin_sep_token") >= 0 ? u32("nova.pinyin_sep_token") : -1;
      gen_sep_id_ = gguf_find_key(g, "nova.gen_sep_token") >= 0 ? u32("nova.gen_sep_token") : -1;
    }
    // Entity head (nova.ent.*) and segmentation head (nova.seg.*), see probs(); a file without one, or with one this
    // code does not know, just has no such head.
    bool ent_meta = false, seg_meta = false;
    if (arch_ == "gpt2" || arch_ == "llama") {
      int64_t et = gguf_find_key(g, "nova.ent.tags");
      static const char *kTags[] = {"O", "B-PER", "I-PER", "B-LOC", "I-LOC"};
      ent_meta = et >= 0 && gguf_get_arr_n(g, et) == 5;
      for (int i = 0; ent_meta && i < 5; i++) ent_meta = !strcmp(gguf_get_arr_str(g, et, i), kTags[i]);
      ent_.layer = u32("nova.ent.layer");
      ent_.h = u32("nova.ent.hidden");
      ent_.nout = 5;
      ent_meta = ent_meta && u32("nova.ent.window") == 3;
      seg_.layer = u32("nova.seg.layer");
      seg_.h = u32("nova.seg.hidden");
      seg_.nout = 2;
      seg_meta = u32("nova.seg.window") == 3;
    }

    int64_t nt = gguf_get_n_tensors(g);
    ggml_init_params ip{ggml_tensor_overhead() * (nt + 2 * L_ + 4), nullptr, true};
    wctx_ = ggml_init(ip);
    rctx_ = ggml_init(ip);
    mctx_ = ggml_init(ip);
    const char *no_mmap_env = std::getenv("NOVA_LM_NO_MMAP");
    if (use_mmap && !(no_mmap_env && no_mmap_env[0] && no_mmap_env[0] != '0')) {
      map_file_readonly(path);
    }
    if (mmap_ptr_) {
      size_t max_tensor = 0;
      for (int64_t i = 0; i < nt; i++) {
        ggml_tensor *src = ggml_get_tensor(meta, gguf_get_tensor_name(g, i));
        if (src) max_tensor = std::max(max_tensor, ggml_nbytes(src));
      }
      ggml_backend_dev_t dev = ggml_backend_get_device(be_);
      ggml_backend_dev_props props{};
      ggml_backend_dev_get_props(dev, &props);
      if (props.caps.buffer_from_host_ptr) {
        mbuf_ = ggml_backend_dev_buffer_from_host_ptr(dev, mmap_ptr_, mmap_size_, max_tensor);
      }
      if (!mbuf_ && !is_gpu_) {
        mbuf_ = ggml_backend_cpu_buffer_from_ptr(mmap_ptr_, mmap_size_);
      }
    }
    auto is_mm = [](const char *n) {
      for (const char *s : {"attn_qkv.weight", "attn_qkv_gate.weight", "attn_gate.weight",
                            "attn_q.weight", "attn_k.weight", "attn_v.weight", "attn_output.weight",
                            "ffn_gate.weight", "ffn_up.weight", "ffn_down.weight",
                            "ssm_beta_alpha.weight", "ssm_beta.weight", "ssm_alpha.weight", "ssm_out.weight"})
        if (strstr(n, s)) return true;
      return false;
    };
    // Validate the file's original tensors before replacing any group with a fused tensor.
    auto *embedding = ggml_get_tensor(meta, "token_embd.weight");
    V_ = embedding ? (int)embedding->ne[1] : 0;
    if (is_gpt2) {
      auto *positions = ggml_get_tensor(meta, "position_embd.weight");
      npos_ = positions ? (int)positions->ne[1] : 0;
    }
    if ((int)tokens_.size() != V_ || !validate_weights(meta)) {
      gguf_free(g);
      ggml_free(meta);
      return false;
    }
    struct Upload {
      ggml_tensor *tensor = nullptr, *tied = nullptr;
      std::vector<int64_t> parts;
    };
    std::vector<Upload> uploads;
    std::vector<bool> fused(nt, false);
    std::map<ggml_type, size_t> type_bytes;
    // GGUF stores contiguous rows. Concatenating rows preserves quantization blocks verbatim;
    // the fused tensor is uploaded once, which is also required by the CPU repack buffer.
    auto fuse = [&](const std::string &prefix, const char *name, std::initializer_list<const char *> suffixes) {
      std::vector<int64_t> parts;
      ggml_tensor *first = nullptr;
      int64_t rows = 0;
      for (const char *suffix : suffixes) {
        int64_t id = gguf_find_tensor(g, (prefix + suffix).c_str());
        if (id < 0) return;
        auto *t = ggml_get_tensor(meta, gguf_get_tensor_name(g, id));
        if (!ggml_is_contiguous(t) || (first && (t->type != first->type || t->ne[0] != first->ne[0] ||
                                                 t->nb[1] != first->nb[1])))
          return;
        first = first ? first : t;
        rows += t->ne[1];
        parts.push_back(id);
      }
      ggml_tensor probe = *first;
      probe.ne[1] = rows;
      probe.nb[2] = probe.nb[3] = rows * probe.nb[1];
      bool rp = can_repack_tensor(&probe, repack);
      auto *t = ggml_new_tensor_2d(rp ? rctx_ : wctx_, first->type, first->ne[0], rows);
      ggml_set_name(t, (prefix + name).c_str());
      if (rp) ++repacked_;
      else ++plain_;
      for (int64_t id : parts) {
        fused[id] = true;
        type_bytes[first->type] += ggml_nbytes(ggml_get_tensor(meta, gguf_get_tensor_name(g, id)));
      }
      uploads.push_back({t, nullptr, std::move(parts)});
    };
    auto fuse_1d = [&](const std::string &prefix, const char *name, std::initializer_list<const char *> suffixes) {
      std::vector<int64_t> parts;
      ggml_tensor *first = nullptr;
      int64_t len = 0;
      for (const char *suffix : suffixes) {
        int64_t id = gguf_find_tensor(g, (prefix + suffix).c_str());
        if (id < 0) return false;
        auto *t = ggml_get_tensor(meta, gguf_get_tensor_name(g, id));
        if (!ggml_is_contiguous(t) || t->ne[1] != 1 || t->ne[2] != 1 || t->ne[3] != 1 ||
            (first && t->type != first->type))
          return false;
        first = first ? first : t;
        len += t->ne[0];
        parts.push_back(id);
      }
      auto *t = ggml_new_tensor_1d(wctx_, first->type, len);
      ggml_set_name(t, (prefix + name).c_str());
      ++plain_;
      for (int64_t id : parts) fused[id] = true;
      uploads.push_back({t, nullptr, std::move(parts)});
      return true;
    };
    if (!is_gpt2) {
      for (int l = 0; l < L_; ++l) {
        const std::string prefix = "blk." + std::to_string(l) + ".";
        if (!is_hybrid_) {
          bool has_qb = gguf_find_tensor(g, (prefix + "attn_q.bias").c_str()) >= 0;
          bool has_kb = gguf_find_tensor(g, (prefix + "attn_k.bias").c_str()) >= 0;
          bool has_vb = gguf_find_tensor(g, (prefix + "attn_v.bias").c_str()) >= 0;
          if (!has_qb && !has_kb && !has_vb) {
            fuse(prefix, "attn_qkv.weight", {"attn_q.weight", "attn_k.weight", "attn_v.weight"});
          } else if (has_qb && has_kb && has_vb) {
            fuse(prefix, "attn_qkv.weight", {"attn_q.weight", "attn_k.weight", "attn_v.weight"});
            fuse_1d(prefix, "attn_qkv.bias", {"attn_q.bias", "attn_k.bias", "attn_v.bias"});
          }
        }
        if (!is_gemma3) fuse(prefix, "ffn_gate_up.weight", {"ffn_gate.weight", "ffn_up.weight"});
      }
    }
    bool has_out = gguf_find_tensor(g, "output.weight") >= 0;
    const size_t data_offset = gguf_get_data_offset(g);
    size_t mmap_weight_bytes = 0;
    for (int64_t i = 0; i < nt; i++) {
      if (fused[i]) continue;
      const char *n = gguf_get_tensor_name(g, i);
      ggml_tensor *src = ggml_get_tensor(meta, n);
      bool rp = is_mm(n) && can_repack_tensor(src, repack);
      bool can_mmap = !rp && mbuf_ != nullptr;
      ggml_tensor *t = ggml_dup_tensor(rp ? rctx_ : (can_mmap ? mctx_ : wctx_), src);
      if (rp) ++repacked_;
      else if (can_mmap) ++mapped_;
      else ++plain_;
      if (is_mm(n)) type_bytes[src->type] += ggml_nbytes(src);
      ggml_set_name(t, n);
      ggml_tensor *tied = nullptr;
      if (!has_out && !strcmp(n, "token_embd.weight") && can_repack_tensor(t, repack)) {
        // get_rows/logp need plain rows; a tied output can separately use repack.
        tied = ggml_dup_tensor(rctx_, t);
        ggml_set_name(tied, "output.weight");
        ++repacked_;
      }
      if (can_mmap) {
        void *addr = static_cast<uint8_t *>(mmap_ptr_) + data_offset + gguf_get_tensor_offset(g, i);
        if (ggml_backend_tensor_alloc(mbuf_, t, addr) != GGML_STATUS_SUCCESS) {
          release_mmap();
          gguf_free(g);
          ggml_free(meta);
          return false;
        }
        mmap_weight_bytes += ggml_nbytes(t);
        if (tied) uploads.push_back({tied, nullptr, {i}});
      } else {
        uploads.push_back({t, tied, {i}});
      }
    }
    if (plain_) wbuf_ = ggml_backend_alloc_ctx_tensors(wctx_, be_);
    if (repacked_) rbuf_ = ggml_backend_alloc_ctx_tensors_from_buft(rctx_, repack);
    if ((plain_ && !wbuf_) || (repacked_ && !rbuf_)) {
      release_mmap();
      gguf_free(g);
      ggml_free(meta);
      return false;
    }
    // Final guard before any repack set_tensor can dereference tensor->extra.
    for (auto &d : uploads)
      if ((rbuf_ && d.tensor->buffer == rbuf_ && !d.tensor->extra) || (d.tied && !d.tied->extra)) {
        release_mmap();
        gguf_free(g);
        ggml_free(meta);
        return false;
      }
    weight_bytes_ = mmap_weight_bytes + (wbuf_ ? ggml_backend_buffer_get_size(wbuf_) : 0) +
                    (rbuf_ ? ggml_backend_buffer_get_size(rbuf_) : 0);
    size_t dominant = 0;
    for (auto &entry : type_bytes)
      if (entry.second > dominant) {
        dominant = entry.second;
        quant_ = ggml_type_name(entry.first);
      }
    FILE *f = mmap_ptr_ ? nullptr : open_file_rb(path);
    bool ok = mmap_ptr_ != nullptr || f != nullptr;
    std::vector<char> tmp;
#ifndef _WIN32
    const size_t page_sz = (size_t)sysconf(_SC_PAGESIZE);
    auto drop_repacked_pages = [&](size_t off, size_t len) {
      if (!mmap_ptr_ || page_sz == 0) return;
      uintptr_t base = reinterpret_cast<uintptr_t>(mmap_ptr_);
      uintptr_t s = (base + off + page_sz - 1) & ~(page_sz - 1);
      uintptr_t e = (base + off + len) & ~(page_sz - 1);
      if (e > s) madvise(reinterpret_cast<void *>(s), e - s, MADV_DONTNEED);
    };
#endif
    for (const auto &upload : uploads) {
      if (!ok) break;
      if (mmap_ptr_ && upload.parts.size() == 1) {
        int64_t id = upload.parts[0];
        size_t off = data_offset + gguf_get_tensor_offset(g, id);
        size_t bytes = ggml_nbytes(upload.tensor);
        const void *src_ptr = static_cast<const uint8_t *>(mmap_ptr_) + off;
        ggml_backend_tensor_set(upload.tensor, src_ptr, 0, bytes);
        if (upload.tied) ggml_backend_tensor_set(upload.tied, src_ptr, 0, bytes);
#ifndef _WIN32
        if (!upload.tied && rbuf_ && upload.tensor->buffer == rbuf_) drop_repacked_pages(off, bytes);
#endif
        continue;
      }
      tmp.resize(ggml_nbytes(upload.tensor));
      size_t offset = 0;
      for (int64_t id : upload.parts) {
        size_t bytes = ggml_nbytes(ggml_get_tensor(meta, gguf_get_tensor_name(g, id)));
        size_t file_off = data_offset + gguf_get_tensor_offset(g, id);
        if (mmap_ptr_) {
          std::memcpy(tmp.data() + offset, static_cast<const uint8_t *>(mmap_ptr_) + file_off, bytes);
        } else {
          ok = fseek(f, (long)file_off, SEEK_SET) == 0 && fread(tmp.data() + offset, 1, bytes, f) == bytes;
          if (!ok) break;
        }
        offset += bytes;
      }
      if (!ok) break;
      ggml_backend_tensor_set(upload.tensor, tmp.data(), 0, tmp.size());
      if (upload.tied) ggml_backend_tensor_set(upload.tied, tmp.data(), 0, tmp.size());
#ifndef _WIN32
      if (mmap_ptr_ && !upload.tied) {
        for (int64_t id : upload.parts) {
          size_t bytes = ggml_nbytes(ggml_get_tensor(meta, gguf_get_tensor_name(g, id)));
          drop_repacked_pages(data_offset + gguf_get_tensor_offset(g, id), bytes);
        }
      }
#endif
    }
    if (f) fclose(f);
    if (mmap_ptr_ && mapped_ == 0) release_mmap();
    gguf_free(g);
    ggml_free(meta);
    if (!ok) {
      release_mmap();
      return false;
    }
    wte_ = W("token_embd.weight");
    wpe_ = W("position_embd.weight");
    out_ = W("output.weight");
    if (!out_) out_ = wte_;
    score_out_ = has_out ? out_ : wte_;
    if (!wte_ || !out_ || (is_gpt2 && !wpe_)) return false;
    V_ = (int)wte_->ne[1];
    if (is_gpt2) npos_ = (int)wpe_->ne[1];
    output_norm_ = W("output_norm.weight");
    output_bias_ = W("output_norm.bias");
    output_head_bias_ = W("output.bias");
    rope_freqs_ = W("rope_freqs.weight");
    head_bias_host_.clear();
    if (output_head_bias_) {
      head_bias_host_.resize(V_);
      ggml_backend_tensor_get(output_head_bias_, head_bias_host_.data(), 0, (size_t)V_ * sizeof(float));
    }
    layers_.resize(L_);
    for (int l = 0; l < L_; ++l) {
      auto &w = layers_[l];
      const std::string prefix = "blk." + std::to_string(l) + ".";
      auto get = [&](const char *suffix) { return W((prefix + suffix).c_str()); };
      w.attn_norm = get("attn_norm.weight");
      w.attn_bias = get("attn_norm.bias");
      w.qkv = get("attn_qkv.weight");
      w.qkv_bias = get("attn_qkv.bias");
      w.q = get("attn_q.weight");
      w.k = get("attn_k.weight");
      w.v = get("attn_v.weight");
      w.q_bias = get("attn_q.bias");
      w.k_bias = get("attn_k.bias");
      w.v_bias = get("attn_v.bias");
      w.q_norm = get("attn_q_norm.weight");
      w.k_norm = get("attn_k_norm.weight");
      w.attn_out = get("attn_output.weight");
      w.attn_out_bias = get("attn_output.bias");
      w.post_attn_norm = is_gemma3 ? get("post_attention_norm.weight") : nullptr;
      w.ffn_norm = is_hybrid_ ? get("post_attention_norm.weight") : get("ffn_norm.weight");
      if (!w.ffn_norm) w.ffn_norm = get("ffn_norm.weight");
      w.ffn_bias = get("ffn_norm.bias");
      w.post_ffw_norm = is_gemma3 ? get("post_ffw_norm.weight") : nullptr;
      w.gate_up = get("ffn_gate_up.weight");
      w.gate = get("ffn_gate.weight");
      w.up = get("ffn_up.weight");
      w.up_bias = get("ffn_up.bias");
      w.down = get("ffn_down.weight");
      w.down_bias = get("ffn_down.bias");
      if (is_hybrid_ && is_recr_[l]) {
        w.qkv_gate = get("attn_qkv_gate.weight");
        w.attn_gate = get("attn_gate.weight");
        w.ssm_conv1d = get("ssm_conv1d.weight");
        w.ssm_dt = get("ssm_dt.bias");
        w.ssm_a = get("ssm_a");
        w.ssm_ba = get("ssm_beta_alpha.weight");
        w.ssm_beta = get("ssm_beta.weight");
        w.ssm_alpha = get("ssm_alpha.weight");
        w.ssm_norm = get("ssm_norm.weight");
        w.ssm_out = get("ssm_out.weight");
      }
    }
    ent_.ok = !is_gpu_ && want_ent && ent_meta && bind(ent_, "ent");
    seg_.ok = !is_gpu_ && want_seg && seg_meta && bind(seg_, "seg");
    // Both heads read the same node vector e: with the two at different layers, the segmentation head goes.
    if (ent_.ok && seg_.ok && seg_.layer != ent_.layer) seg_.ok = false;
    e_layer_ = ent_.ok ? ent_.layer : seg_.ok ? seg_.layer : 0;

    cap_ = cap;
    hybrid_cap_ = is_hybrid_ ? std::min(std::min(cap_, npos_), 512) : 0;
    if (!init_kv()) return false;
    meta_.resize(ggml_tensor_overhead() * (4096 + (size_t)L_ * 256) + ggml_graph_overhead_custom(8192, false));
    row_.resize(D_);
    raw_row_.resize(score_out_->nb[1]);
    ebuf_.resize(V_);
    return true;
  }

  // KV 缓存、注意力掩码与计算图缓冲——权重之外的那部分匿名内存。
  // load() 建一次；release_kv() 之后由 ensure_kv() 按需重建（形状只取决于模块参数与 cap）。
  // 返回值：失败时 false（load 里直接失败退出）。
  bool init_kv() {
    const int kv_cells = is_hybrid_ ? hybrid_cap_ : cap_;
    tv_.reserve(kv_cells);
    pv_.reserve(kv_cells);
    mh_.reserve((size_t)kv_cells * kv_cells);
    ggml_init_params kp{ggml_tensor_overhead() * (4 * L_ + 4), nullptr, true};
    kctx_ = ggml_init(kp);
    kc_.assign(L_, nullptr);
    vc_.assign(L_, nullptr);
    conv_work_.assign(L_, nullptr);
    conv_next_.assign(L_, nullptr);
    ssm_work_.assign(L_, nullptr);
    ssm_next_.assign(L_, nullptr);
    for (int l = 0; l < L_; l++) {
      if (is_hybrid_ && is_recr_[l]) {
        conv_work_[l] = ggml_new_tensor_3d(kctx_, GGML_TYPE_F32, ssm_d_conv_ - 1, ssm_conv_dim_, 1);
        conv_next_[l] = ggml_new_tensor_3d(kctx_, GGML_TYPE_F32, ssm_d_conv_ - 1, ssm_conv_dim_, 1);
        ssm_work_[l] = ggml_new_tensor_4d(kctx_, GGML_TYPE_F32, ssm_d_state_, ssm_d_state_, ssm_dt_rank_, 1);
        ssm_next_[l] = ggml_new_tensor_4d(kctx_, GGML_TYPE_F32, ssm_d_state_, ssm_d_state_, ssm_dt_rank_, 1);
      } else {
        kc_[l] = ggml_new_tensor_2d(kctx_, GGML_TYPE_F16, kv_dim_, kv_cells);  // [kv_dim, cell]
        vc_[l] = ggml_new_tensor_2d(kctx_, GGML_TYPE_F16, kv_dim_, kv_cells);
      }
    }
    kbuf_ = ggml_backend_alloc_ctx_tensors(kctx_, be_);
    if (!kbuf_) {
      ggml_free(kctx_);
      kctx_ = nullptr;
      return false;
    }
    kv_bytes_ = ggml_backend_buffer_get_size(kbuf_);
    if (is_hybrid_) {
      for (int s = 0; s < 2; ++s) {
        conv_snap_[s].resize(L_);
        ssm_snap_[s].resize(L_);
        for (int l = 0; l < L_; ++l) {
          if (!is_recr_[l]) continue;
          conv_snap_[s][l].resize((size_t)(ssm_d_conv_ - 1) * ssm_conv_dim_, 0.f);
          ssm_snap_[s][l].resize((size_t)ssm_d_state_ * ssm_d_state_ * ssm_dt_rank_, 0.f);
        }
      }
    }
    galloc_ = ggml_gallocr_new(ggml_backend_get_default_buffer_type(be_));
    return true;
  }

  // 放掉 KV / 掩码 / 计算缓冲与已算好的节点，权重（只读 mmap）不动。返回释放的字节数（0 = 没放）。
  // 用途：输入法收起键盘要立刻把十几到几十 MB 交还给系统，而重读一遍 GGUF 要几百毫秒；
  // 下次 add/flush 时按 init_kv() 原样重建，代价是那一次要重新算前缀。
  // hybrid（SSM）模型的递归状态与 KV 耦合更紧，不在这里放，仍走整份卸载。
  size_t release_kv() {
    if (is_hybrid_ || !kbuf_) return 0;
    const size_t freed = kv_bytes_;
    truncate(0);  // 节点作废：KV 里存的东西不再有效
    lg_cache_.clear();
    lg_cache_.shrink_to_fit();
    ggml_backend_buffer_free(kbuf_);
    kbuf_ = nullptr;
    ggml_free(kctx_);
    kctx_ = nullptr;
    kc_.clear();
    vc_.clear();
    if (galloc_) {
      ggml_gallocr_free(galloc_);
      galloc_ = nullptr;
    }
    std::vector<int32_t>().swap(tv_);
    std::vector<int32_t>().swap(pv_);
    std::vector<ggml_fp16_t>().swap(mh_);
    kv_bytes_ = 0;
    done_ = 0;
    return freed;
  }

  bool kv_released() const { return !is_hybrid_ && kbuf_ == nullptr; }

  // flush 开头调用：正常路径下 kbuf_ 已在，无开销。
  bool ensure_kv() {
    if (is_hybrid_) return true;
    return kbuf_ != nullptr || init_kv();
  }

  const std::string &arch() const { return arch_; }
  bool is_hybrid() const { return is_hybrid_; }
  bool is_gpu() const { return is_gpu_; }
  const std::string &backend_name() const { return backend_name_; }
  int n_layer() const { return L_; }
  int d_model() const { return D_; }
  int n_head() const { return NH_; }
  int n_kv_head() const { return NKV_; }
  bool has_pinyin_cond() const { return pinyin_cond_ && pinyin_sep_id_ >= 0 && gen_sep_id_ >= 0; }
  int pinyin_sep_id() const { return pinyin_sep_id_; }
  int gen_sep_id() const { return gen_sep_id_; }

  // Sentence-level routed LoRA expert bank (sidecar GGUF: lora.<domain>.blk.<l>.{attn_out,ffn_down}.{a,b}).
  bool load_lora_bank(const std::string &path) {
    if (!be_ || is_hybrid_) return false;
    if (lbuf_) { ggml_backend_buffer_free(lbuf_); lbuf_ = nullptr; }
    if (lctx_) { ggml_free(lctx_); lctx_ = nullptr; }
    lora_experts_.clear();
    active_lora_ = -1;
    ggml_context *meta = nullptr;
    gguf_init_params gp{true, &meta};
    gguf_context *g = gguf_init_from_file(path.c_str(), gp);
    if (!g) return false;
    int64_t dk = gguf_find_key(g, "nova.lora.domains");
    if (dk < 0 || gguf_get_kv_type(g, dk) != GGUF_TYPE_ARRAY) {
      gguf_free(g);
      ggml_free(meta);
      return false;
    }
    int64_t rk = gguf_find_key(g, "nova.lora.rank");
    int64_t ak = gguf_find_key(g, "nova.lora.alpha");
    int rank = rk >= 0 ? (int)gguf_get_val_u32(g, rk) : 16;
    float alpha = ak >= 0 ? gguf_get_val_f32(g, ak) : (float)rank;
    float scale = rank > 0 ? alpha / (float)rank : 1.f;
    size_t nd = gguf_get_arr_n(g, dk);
    std::vector<std::string> domains;
    domains.reserve(nd);
    for (size_t i = 0; i < nd; ++i) domains.emplace_back(gguf_get_arr_str(g, dk, i));

    int64_t n_tensors = gguf_get_n_tensors(g);
    ggml_init_params lp{ggml_tensor_overhead() * (size_t)(n_tensors + 8), nullptr, true};
    lctx_ = ggml_init(lp);
    for (int64_t i = 0; i < n_tensors; ++i) {
      const char *name = gguf_get_tensor_name(g, i);
      ggml_tensor *mt = ggml_get_tensor(meta, name);
      if (!mt) continue;
      ggml_tensor *t = ggml_dup_tensor(lctx_, mt);
      ggml_set_name(t, name);
    }
    lbuf_ = ggml_backend_alloc_ctx_tensors(lctx_, be_);
    if (!lbuf_) {
      gguf_free(g);
      ggml_free(meta);
      ggml_free(lctx_);
      lctx_ = nullptr;
      return false;
    }
    FILE *fp = fopen(path.c_str(), "rb");
    if (!fp) {
      gguf_free(g);
      ggml_free(meta);
      ggml_backend_buffer_free(lbuf_);
      lbuf_ = nullptr;
      ggml_free(lctx_);
      lctx_ = nullptr;
      return false;
    }
    size_t data_off = gguf_get_data_offset(g);
    std::vector<char> tmp;
    for (int64_t i = 0; i < n_tensors; ++i) {
      const char *name = gguf_get_tensor_name(g, i);
      ggml_tensor *t = ggml_get_tensor(lctx_, name);
      if (!t) continue;
      size_t sz = ggml_nbytes(t);
      tmp.resize(sz);
      fseek(fp, (long)(data_off + gguf_get_tensor_offset(g, i)), SEEK_SET);
      if (fread(tmp.data(), 1, sz, fp) != sz) {
        fclose(fp);
        gguf_free(g);
        ggml_free(meta);
        ggml_backend_buffer_free(lbuf_);
        lbuf_ = nullptr;
        ggml_free(lctx_);
        lctx_ = nullptr;
        return false;
      }
      ggml_backend_tensor_set(t, tmp.data(), 0, sz);
    }
    fclose(fp);
    gguf_free(g);
    ggml_free(meta);

    lora_experts_.reserve(domains.size());
    for (const auto &dom : domains) {
      LoraExpert ex;
      ex.name = dom;
      ex.scale = scale;
      ex.layers.resize(L_);
      bool any = false;
      char nm[128];
      for (int l = 0; l < L_; ++l) {
        auto getl = [&](const char *suf) {
          snprintf(nm, sizeof nm, "lora.%s.blk.%d.%s", dom.c_str(), l, suf);
          return ggml_get_tensor(lctx_, nm);
        };
        ex.layers[l].attn_a = getl("attn_out.a");
        ex.layers[l].attn_b = getl("attn_out.b");
        ex.layers[l].ffn_a = getl("ffn_down.a");
        ex.layers[l].ffn_b = getl("ffn_down.b");
        if ((ex.layers[l].attn_a && ex.layers[l].attn_b) || (ex.layers[l].ffn_a && ex.layers[l].ffn_b)) any = true;
      }
      if (any) lora_experts_.push_back(std::move(ex));
    }
    return !lora_experts_.empty();
  }

  int find_lora(const std::string &domain) const {
    for (int i = 0; i < (int)lora_experts_.size(); ++i)
      if (lora_experts_[i].name == domain) return i;
    return -1;
  }

  bool set_active_lora(int id) {
    if (id < -1 || id >= (int)lora_experts_.size()) return false;
    if (id != active_lora_) {
      active_lora_ = id;
      truncate(0);
    }
    return true;
  }

  int active_lora() const { return active_lora_; }
  int lora_count() const { return (int)lora_experts_.size(); }
  int head_dim() const { return HD_; }
  int vocab_size() const { return V_; }
  int repacked_count() const { return repacked_; }
  int plain_count() const { return plain_; }
  size_t weight_bytes() const { return weight_bytes_; }
  size_t kv_bytes() const { return kv_bytes_; }
  const std::string &main_quant_type_name() const { return quant_; }
  static bool can_repack_type(ggml_type t) {
    return t == GGML_TYPE_Q4_0 || t == GGML_TYPE_Q4_K || t == GGML_TYPE_IQ4_XS || t == GGML_TYPE_Q8_0;
  }

  const std::vector<std::string> &tokens() const { return tokens_; }
  bool has_ent() const { return ent_.ok; }
  bool has_seg() const { return seg_.ok; }
  bool ent_probs(const std::vector<int> &chain, std::vector<float> *out) { return probs(ent_, 0, chain, out); }
  // Segmentation head: out[2 * k + 1] is the chance that a block starts at character k (trained for k >= 1).
  bool seg_probs(const std::vector<int> &chain, std::vector<float> *out) { return probs(seg_, 1, chain, out); }

  bool probs(const Head &hd, int slot, const std::vector<int> &chain, std::vector<float> *out) {
    if (!hd.ok) return false;
    const int n = (int)chain.size(), H = hd.h, ld = 3 * D_ + 2, T = hd.nout;
    const float *W1 = (const float *)hd.fc1->data, *b1 = (const float *)hd.fb1->data;
    const float *W2 = (const float *)hd.fc2->data, *b2 = (const float *)hd.fb2->data;
    for (int c : chain) {
      Node &nd = nodes_[c];
      if ((int)nd.e.size() != D_) return false;
      std::vector<float> &proj = nd.proj[slot];
      if (!proj.empty()) continue;
      proj.resize(3 * H);
      for (int j = 0; j < 3; j++)
#ifdef __APPLE__
        cblas_sgemv(CblasRowMajor, CblasNoTrans, H, D_, 1.f, W1 + j * D_, ld, nd.e.data(), 1, 0.f, proj.data() + j * H, 1);
#else
        for (int r = 0; r < H; r++) {
          double acc = 0;
          const float *w = W1 + j * D_ + (size_t)r * ld;
          for (int k = 0; k < D_; k++) acc += (double)w[k] * nd.e[k];
          proj[j * H + r] = (float)acc;
        }
#endif
    }
    out->assign((size_t)n * T, 0.f);
    std::vector<float> pre(H);
    float lg[8];
    for (int k = 0; k < n; k++) {
      const float *p0 = nodes_[chain[k]].proj[slot].data();
      const float *p1 = k + 1 < n ? nodes_[chain[k + 1]].proj[slot].data() + H : nullptr;
      const float *p2 = k + 2 < n ? nodes_[chain[k + 2]].proj[slot].data() + 2 * H : nullptr;
      for (int r = 0; r < H; r++) {
        float v = b1[r] + p0[r];
        if (p1) v += p1[r] + W1[(size_t)r * ld + 3 * D_];
        if (p2) v += p2[r] + W1[(size_t)r * ld + 3 * D_ + 1];
        pre[r] = 0.5f * v * (1.f + std::erf(v * 0.70710678118654752f));
      }
      float mx = -INFINITY, sum = 0;
      for (int t = 0; t < T; t++) {
        lg[t] = b2[t];
        for (int r = 0; r < H; r++) lg[t] += W2[(size_t)t * H + r] * pre[r];
        mx = std::max(mx, lg[t]);
      }
      for (int t = 0; t < T; t++) sum += (lg[t] = std::exp(lg[t] - mx));
      for (int t = 0; t < T; t++) (*out)[(size_t)T * k + t] = lg[t] / sum;
    }
    return true;
  }

  int size() const { return is_hybrid_ ? (int)hybrid_ctx_toks_.size() : (int)nodes_.size(); }
  int max_pos() const { return is_hybrid_ ? hybrid_cap_ : npos_; }

  // Drop every node from `keep` on (their KV cells are reused).
  void truncate(int keep) {
    if (is_hybrid_) {
      if (keep == 0) {
        hybrid_ctx_toks_.clear();
        hybrid_ctx_ready_ = false;
      }
      return;
    }
    if (keep < 0 || keep > size()) throw std::out_of_range("truncate keep");
    nodes_.resize(keep);
    if (done_ > keep) done_ = keep;
    if (lg_cache_n_ > 0 && keep < lg_cache_c0_ + lg_cache_n_) lg_cache_n_ = 0;
  }

  // parent < 0 starts a root. Returns the node id, or -1 when the tree is full (or hybrid).
  int add(int parent, int tok) {
    if (is_hybrid_) return -1;
    if ((int)nodes_.size() >= cap_ || parent >= size() || tok < 0 || tok >= V_) return -1;
    int pos = parent < 0 ? 0 : nodes_[parent].pos + 1;
    if (pos >= npos_) return -1;
    nodes_.push_back({parent, pos, tok, 0.f, {}, {}, {}});
    return (int)nodes_.size() - 1;
  }

  // log p(tok | node and its ancestors). The node must be flushed.
  // On CPU every score comes from score_dot, so a node scores the same whatever keys came before. The flush's own
  // logits (q8 activations) differ from it by a few hundredths of a nat, and which of the two served a node used to
  // depend on whether it was in the last flush: the same sentence at the same key scored differently after a different
  // previous key (双拼简拼混输 on vs off flipped near-tied whole sentences, 刘振 / 陆振). Same per-key time on CPU.
  // On GPU score_dot reads a row back per call, so the last flush's logits are still used there.
  float logp(int node, int tok) {
    if (is_hybrid_ || node < 0 || node >= done_ || tok < 0 || tok >= V_) throw std::out_of_range("logp node/token");
    if (lg_cache_n_ > 0 && node >= lg_cache_c0_ && node < lg_cache_c0_ + lg_cache_n_) {
      return lg_cache_[(size_t)(node - lg_cache_c0_) * V_ + tok] - nodes_[node].lse;
    }
    return score_dot(nodes_[node].h, nodes_[node].lse, tok);
  }

  // Run all nodes added since the last flush (dense architectures only).
  // When only_last_logits is true (e.g. context prefill), skips computing lm_head logits for intermediate nodes
  // and computes hidden state + lse only for the final node (c0 + n - 1).
  void flush(bool only_last_logits = false) {
    if (is_hybrid_) return;
    int c0 = done_, n = (int)nodes_.size() - c0, nkv = (int)nodes_.size();
    if (n <= 0) return;
    // KV 被 release_kv() 放过（输入法收起键盘时）：按原参数重建后从头算，代价只是这一次前缀。
    if (!ensure_kv()) return;
    ggml_init_params cp{meta_.size(), meta_.data(), true};
    ggml_context *ctx = ggml_init(cp);
    ggml_cgraph *gf = ggml_new_graph_custom(ctx, 8192, false);
    ggml_tensor *tok = ggml_new_tensor_1d(ctx, GGML_TYPE_I32, n), *pos = ggml_new_tensor_1d(ctx, GGML_TYPE_I32, n);
    ggml_tensor *mask = ggml_new_tensor_2d(ctx, GGML_TYPE_F16, nkv, n);
    ggml_set_input(tok);
    ggml_set_input(pos);
    ggml_set_input(mask);
    const bool is_gpt2 = arch_ == "gpt2";
    const bool is_gemma3 = arch_ == "gemma3";
    ggml_tensor *x = ggml_get_rows(ctx, wte_, tok);
    if (is_gpt2) x = ggml_add(ctx, x, ggml_get_rows(ctx, wpe_, pos));
    else if (is_gemma3) x = ggml_scale(ctx, x, std::sqrt((float)D_));
    ggml_tensor *ent_x = nullptr;
    for (int l = 0; l < L_; l++) {
      const auto &w = layers_[l];
      if (!is_gpt2) {
        ggml_tensor *h = ggml_mul(ctx, ggml_rms_norm(ctx, x, rms_eps_), w.attn_norm);
        const float layer_rope_base =
            (is_gemma3 && swa_pat_ > 0 && ((l + 1) % swa_pat_ != 0)) ? rope_freq_base_local_ : rope_freq_base_;
        auto rope = [&](ggml_tensor *t) {
          return ggml_rope_ext(ctx, t, pos, rope_freqs_, rope_dim_, rope_type_, npos_,
                               layer_rope_base, 1.f, 0.f, 1.f, 0.f, 0.f);
        };
        ggml_tensor *q, *k, *v;
        if (w.qkv) {
          auto *qkv = ggml_mul_mat(ctx, w.qkv, h);
          if (w.qkv_bias) qkv = ggml_add(ctx, qkv, w.qkv_bias);
          q = ggml_view_3d(ctx, qkv, HD_, NH_, n, (size_t)HD_ * sizeof(float), qkv->nb[1], 0);
          k = ggml_view_3d(ctx, qkv, HD_, NKV_, n, (size_t)HD_ * sizeof(float), qkv->nb[1], (size_t)q_dim_ * sizeof(float));
          v = ggml_view_2d(ctx, qkv, kv_dim_, n, qkv->nb[1], (size_t)(q_dim_ + kv_dim_) * sizeof(float));
        } else {
          ggml_tensor *q2 = ggml_mul_mat(ctx, w.q, h);
          if (w.q_bias) q2 = ggml_add(ctx, q2, w.q_bias);
          q = ggml_reshape_3d(ctx, q2, HD_, NH_, n);
          ggml_tensor *k2 = ggml_mul_mat(ctx, w.k, h);
          if (w.k_bias) k2 = ggml_add(ctx, k2, w.k_bias);
          k = ggml_reshape_3d(ctx, k2, HD_, NKV_, n);
          v = ggml_mul_mat(ctx, w.v, h);
          if (w.v_bias) v = ggml_add(ctx, v, w.v_bias);
        }
        if (w.q_norm) q = ggml_mul(ctx, ggml_rms_norm(ctx, ggml_cont(ctx, q), rms_eps_), w.q_norm);
        if (w.k_norm) k = ggml_mul(ctx, ggml_rms_norm(ctx, ggml_cont(ctx, k), rms_eps_), w.k_norm);
        q = ggml_permute(ctx, rope(q), 0, 2, 1, 3);
        k = ggml_reshape_2d(ctx, rope(k), kv_dim_, n);
        ggml_build_forward_expand(gf, ggml_cpy(ctx, k, ggml_view_2d(ctx, kc_[l], kv_dim_, n, kc_[l]->nb[1], c0 * kc_[l]->nb[1])));
        ggml_build_forward_expand(gf, ggml_cpy(ctx, v, ggml_view_2d(ctx, vc_[l], kv_dim_, n, vc_[l]->nb[1], c0 * vc_[l]->nb[1])));
        ggml_tensor *K = ggml_view_3d(ctx, kc_[l], HD_, nkv, NKV_, kc_[l]->nb[1], (size_t)HD_ * kc_[l]->nb[0], 0);
        ggml_tensor *Vv = ggml_view_3d(ctx, vc_[l], HD_, nkv, NKV_, vc_[l]->nb[1], (size_t)HD_ * vc_[l]->nb[0], 0);
        ggml_tensor *a = ggml_flash_attn_ext(ctx, q, K, Vv, mask, 1.f / std::sqrt((float)HD_), 0.f, 0.f);
        ggml_tensor *a_in = ggml_reshape_2d(ctx, a, q_dim_, n);
        a = ggml_mul_mat(ctx, w.attn_out, a_in);
        if (w.attn_out_bias) a = ggml_add(ctx, a, w.attn_out_bias);
        if (active_lora_ >= 0) {
          const auto &ex = lora_experts_[active_lora_];
          const auto &la = ex.layers[l];
          if (la.attn_a && la.attn_b) {
            ggml_tensor *ld = ggml_mul_mat(ctx, la.attn_b, ggml_mul_mat(ctx, la.attn_a, a_in));
            if (ex.scale != 1.f) ld = ggml_scale(ctx, ld, ex.scale);
            a = ggml_add(ctx, a, ld);
          }
        }
        if (w.post_attn_norm) a = ggml_mul(ctx, ggml_rms_norm(ctx, a, rms_eps_), w.post_attn_norm);
        x = ggml_add(ctx, x, a);
        h = ggml_mul(ctx, ggml_rms_norm(ctx, x, rms_eps_), w.ffn_norm);
        ggml_tensor *gated = is_gemma3
            ? ggml_mul(ctx, ggml_gelu(ctx, ggml_mul_mat(ctx, w.gate, h)), ggml_mul_mat(ctx, w.up, h))
            : (w.gate_up ? ggml_swiglu(ctx, ggml_mul_mat(ctx, w.gate_up, h))
                         : ggml_swiglu_split(ctx, ggml_mul_mat(ctx, w.gate, h), ggml_mul_mat(ctx, w.up, h)));
        h = ggml_mul_mat(ctx, w.down, gated);
        if (active_lora_ >= 0) {
          const auto &ex = lora_experts_[active_lora_];
          const auto &la = ex.layers[l];
          if (la.ffn_a && la.ffn_b) {
            ggml_tensor *ld = ggml_mul_mat(ctx, la.ffn_b, ggml_mul_mat(ctx, la.ffn_a, gated));
            if (ex.scale != 1.f) ld = ggml_scale(ctx, ld, ex.scale);
            h = ggml_add(ctx, h, ld);
          }
        }
        if (w.post_ffw_norm) h = ggml_mul(ctx, ggml_rms_norm(ctx, h, rms_eps_), w.post_ffw_norm);
        x = ggml_add(ctx, x, h);
      } else {
        ggml_tensor *h = ggml_norm(ctx, x, 1e-5f);
        h = ggml_add(ctx, ggml_mul(ctx, h, w.attn_norm), w.attn_bias);
        ggml_tensor *qkv = ggml_add(ctx, ggml_mul_mat(ctx, w.qkv, h), w.qkv_bias);
        ggml_tensor *k = ggml_view_2d(ctx, qkv, D_, n, qkv->nb[1], (size_t)D_ * sizeof(float));
        ggml_tensor *v = ggml_view_2d(ctx, qkv, D_, n, qkv->nb[1], (size_t)2 * D_ * sizeof(float));
        ggml_build_forward_expand(gf, ggml_cpy(ctx, k, ggml_view_2d(ctx, kc_[l], D_, n, kc_[l]->nb[1], c0 * kc_[l]->nb[1])));
        ggml_build_forward_expand(gf, ggml_cpy(ctx, v, ggml_view_2d(ctx, vc_[l], D_, n, vc_[l]->nb[1], c0 * vc_[l]->nb[1])));
        ggml_tensor *q = ggml_permute(ctx, ggml_view_3d(ctx, qkv, HD_, NH_, n, (size_t)HD_ * sizeof(float), qkv->nb[1], 0), 0, 2, 1, 3);
        ggml_tensor *K = ggml_view_3d(ctx, kc_[l], HD_, nkv, NH_, kc_[l]->nb[1], (size_t)HD_ * kc_[l]->nb[0], 0);
        ggml_tensor *Vv = ggml_view_3d(ctx, vc_[l], HD_, nkv, NH_, vc_[l]->nb[1], (size_t)HD_ * vc_[l]->nb[0], 0);
        ggml_tensor *a = ggml_flash_attn_ext(ctx, q, K, Vv, mask, 1.f / std::sqrt((float)HD_), 0.f, 0.f);
        ggml_tensor *a_in = ggml_reshape_2d(ctx, a, D_, n);
        a = ggml_add(ctx, ggml_mul_mat(ctx, w.attn_out, a_in), w.attn_out_bias);
        if (active_lora_ >= 0) {
          const auto &ex = lora_experts_[active_lora_];
          const auto &la = ex.layers[l];
          if (la.attn_a && la.attn_b) {
            ggml_tensor *ld = ggml_mul_mat(ctx, la.attn_b, ggml_mul_mat(ctx, la.attn_a, a_in));
            if (ex.scale != 1.f) ld = ggml_scale(ctx, ld, ex.scale);
            a = ggml_add(ctx, a, ld);
          }
        }
        x = ggml_add(ctx, x, a);
        h = ggml_norm(ctx, x, 1e-5f);
        h = ggml_add(ctx, ggml_mul(ctx, h, w.ffn_norm), w.ffn_bias);
        ggml_tensor *ff_in = ggml_gelu(ctx, ggml_add(ctx, ggml_mul_mat(ctx, w.up, h), w.up_bias));
        h = ggml_add(ctx, ggml_mul_mat(ctx, w.down, ff_in), w.down_bias);
        if (active_lora_ >= 0) {
          const auto &ex = lora_experts_[active_lora_];
          const auto &la = ex.layers[l];
          if (la.ffn_a && la.ffn_b) {
            ggml_tensor *ld = ggml_mul_mat(ctx, la.ffn_b, ggml_mul_mat(ctx, la.ffn_a, ff_in));
            if (ex.scale != 1.f) ld = ggml_scale(ctx, ld, ex.scale);
            h = ggml_add(ctx, h, ld);
          }
        }
        x = ggml_add(ctx, x, h);
      }
      if (e_layer_ && l + 1 == e_layer_) {
        ent_x = ggml_norm(ctx, x, 1e-5f);  // F.layer_norm(h, (768,)): no weight, no bias
        ggml_set_output(ent_x);
      }
    }
    if (!is_gpt2) x = ggml_mul(ctx, ggml_rms_norm(ctx, x, rms_eps_), output_norm_);
    else {
      x = ggml_norm(ctx, x, 1e-5f);
      x = ggml_add(ctx, ggml_mul(ctx, x, output_norm_), output_bias_);
    }
    const bool last_only = only_last_logits && n > 1 && !ent_x;
    const int n_out = last_only ? 1 : n;
    ggml_tensor *x_out = last_only
        ? ggml_cont(ctx, ggml_view_2d(ctx, x, D_, 1, x->nb[1], (size_t)(n - 1) * x->nb[1]))
        : x;
    ggml_tensor *logits = ggml_mul_mat(ctx, out_, x_out);
    if (output_head_bias_) logits = ggml_add(ctx, logits, output_head_bias_);
    ggml_set_output(x_out);
    ggml_set_output(logits);
    ggml_build_forward_expand(gf, x_out);
    ggml_build_forward_expand(gf, logits);
    if (ent_x) ggml_build_forward_expand(gf, ent_x);
    if (!ggml_gallocr_alloc_graph(galloc_, gf)) {
      ggml_free(ctx);
      throw std::runtime_error("graph allocation failed");
    }

    tv_.resize(n);
    pv_.resize(n);
    mh_.resize((size_t)nkv * n);
    std::fill(mh_.begin(), mh_.end(), ggml_fp32_to_fp16(-INFINITY));
    for (int r = 0; r < n; r++) {
      tv_[r] = nodes_[c0 + r].tok;
      pv_[r] = nodes_[c0 + r].pos;
      for (int c = c0 + r; c >= 0; c = nodes_[c].parent) mh_[(size_t)r * nkv + c] = 0;
    }
    ggml_backend_tensor_set(tok, tv_.data(), 0, n * sizeof(int32_t));
    ggml_backend_tensor_set(pos, pv_.data(), 0, n * sizeof(int32_t));
    ggml_backend_tensor_set(mask, mh_.data(), 0, mh_.size() * sizeof(ggml_fp16_t));
    if (ggml_backend_graph_compute(be_, gf) != GGML_STATUS_SUCCESS) {
      ggml_free(ctx);
      throw std::runtime_error("graph compute failed");
    }

    const float *hx = nullptr, *lg = nullptr, *ex = nullptr;
    if (is_gpu_) {
      x_host_.resize((size_t)n_out * D_);
      lg_host_.resize((size_t)n_out * V_);
      ggml_backend_tensor_get(x_out, x_host_.data(), 0, x_host_.size() * sizeof(float));
      ggml_backend_tensor_get(logits, lg_host_.data(), 0, lg_host_.size() * sizeof(float));
      hx = x_host_.data();
      lg = lg_host_.data();
      if (ent_x) {
        ex_host_.resize((size_t)n * D_);
        ggml_backend_tensor_get(ent_x, ex_host_.data(), 0, ex_host_.size() * sizeof(float));
        ex = ex_host_.data();
      }
    } else {
      hx = (const float *)x_out->data;
      lg = (const float *)logits->data;
      if (ent_x) ex = (const float *)ent_x->data;
    }
    if (last_only) {
      Node &nd = nodes_[c0 + n - 1];
      nd.h.assign(hx, hx + D_);
      nd.lse = compute_lse(lg);
      if (is_gpu_ && (size_t)V_ <= 2000000) {  // GPU only, see logp
        lg_cache_c0_ = c0 + n - 1;
        lg_cache_n_ = 1;
        lg_cache_.assign(lg, lg + V_);
      } else {
        lg_cache_n_ = 0;
      }
    } else {
      for (int r = 0; r < n; r++) {
        Node &nd = nodes_[c0 + r];
        nd.h.assign(hx + (size_t)r * D_, hx + (size_t)(r + 1) * D_);
        if (ent_x && ex) {
          nd.e.assign(ex + (size_t)r * D_, ex + (size_t)(r + 1) * D_);
        }
        nd.lse = compute_lse(lg + (size_t)r * V_);
      }
      if (is_gpu_ && (size_t)n * (size_t)V_ <= 2000000) {  // GPU only, see logp
        lg_cache_c0_ = c0;
        lg_cache_n_ = n;
        lg_cache_.assign(lg, lg + (size_t)n * V_);
      } else {
        lg_cache_n_ = 0;
      }
    }
    ggml_free(ctx);
    done_ = nkv;
  }

  // Hybrid sequential API (qwen35).
  // Caches context tokens in snapshot slot 0; idempotent when ctx_toks is unchanged.
  bool set_hybrid_context(const std::vector<int> &ctx_toks) {
    if (!is_hybrid_ || ctx_toks.empty() || (int)ctx_toks.size() >= hybrid_cap_) return false;
    for (int t : ctx_toks)
      if (t < 0 || t >= V_) return false;
    if (hybrid_ctx_ready_ && ctx_toks == hybrid_ctx_toks_) return true;
    zero_hybrid_work();
    std::vector<std::vector<float>> hs;
    std::vector<float> lses;
    if (!run_qwen35_seq(ctx_toks, 0, true, &hs, &lses)) {
      hybrid_ctx_ready_ = false;
      return false;
    }
    save_hybrid_slot(0);
    hybrid_ctx_toks_ = ctx_toks;
    hybrid_ctx_h_ = std::move(hs.back());
    hybrid_ctx_lse_ = lses.back();
    hybrid_ctx_ready_ = true;
    return true;
  }

  // Score each candidate token sequence given the cached hybrid context:
  // out[i] = sum_{k=0..m-1} log p(cands[i][k] | context, cands[i][0..k-1]).
  bool score_hybrid_candidates(const std::vector<std::vector<int>> &cands, std::vector<float> *out) {
    if (!is_hybrid_ || !hybrid_ctx_ready_ || !out) return false;
    out->assign(cands.size(), 0.f);
    if (cands.empty()) return true;
    const int ctx_len = (int)hybrid_ctx_toks_.size();
    for (const auto &c : cands) {
      if (ctx_len + (int)c.size() > hybrid_cap_) return false;
      for (int t : c)
        if (t < 0 || t >= V_) return false;
    }

    // Longest common prefix of tokens that actually need forward steps (i.e. up to min_len - 1).
    size_t lcp_run = 0;
    if (cands.size() >= 2) {
      size_t min_len = cands[0].size();
      for (const auto &c : cands) min_len = std::min(min_len, c.size());
      if (min_len >= 2) {
        size_t limit = min_len - 1;
        while (lcp_run < limit) {
          int t0 = cands[0][lcp_run];
          bool same = true;
          for (size_t i = 1; i < cands.size(); ++i)
            if (cands[i][lcp_run] != t0) { same = false; break; }
          if (!same) break;
          ++lcp_run;
        }
      }
    }

    int base_slot = 0;
    float base_lp = 0.f;
    std::vector<float> base_h = hybrid_ctx_h_;
    float base_lse = hybrid_ctx_lse_;
    if (lcp_run > 0) {
      load_hybrid_slot(0);
      std::vector<int> prefix(cands[0].begin(), cands[0].begin() + lcp_run);
      std::vector<std::vector<float>> hs;
      std::vector<float> lses;
      if (!run_qwen35_seq(prefix, ctx_len, false, &hs, &lses)) return false;
      base_lp += score_dot(hybrid_ctx_h_, hybrid_ctx_lse_, prefix[0]);
      for (size_t k = 1; k < lcp_run; ++k) base_lp += score_dot(hs[k - 1], lses[k - 1], prefix[k]);
      save_hybrid_slot(1);
      base_slot = 1;
      base_h = std::move(hs.back());
      base_lse = lses.back();
    }

    for (size_t i = 0; i < cands.size(); ++i) {
      const auto &c = cands[i];
      if (c.empty()) { (*out)[i] = 0.f; continue; }
      float total = base_lp;
      // Score token at index lcp_run using base_h / base_lse.
      total += score_dot(base_h, base_lse, c[lcp_run]);
      if (c.size() > lcp_run + 1) {
        // Need forward passes for c[lcp_run .. c.size() - 2] to predict c[lcp_run + 1 .. c.size() - 1].
        load_hybrid_slot(base_slot);
        std::vector<int> suffix(c.begin() + lcp_run, c.end() - 1);
        std::vector<std::vector<float>> hs;
        std::vector<float> lses;
        if (!run_qwen35_seq(suffix, ctx_len + (int)lcp_run, false, &hs, &lses)) return false;
        for (size_t k = 0; k < suffix.size(); ++k) total += score_dot(hs[k], lses[k], c[lcp_run + 1 + k]);
      }
      (*out)[i] = total;
    }
    return true;
  }

 private:
  float score_dot(const std::vector<float> &h, float lse, int tok) {
    const char *src = nullptr;
    if (is_gpu_) {
      ggml_backend_tensor_get(score_out_, raw_row_.data(), (size_t)tok * score_out_->nb[1], score_out_->nb[1]);
      src = raw_row_.data();
    } else {
      src = (const char *)score_out_->data + (size_t)tok * score_out_->nb[1];
    }
    if (score_out_->type == GGML_TYPE_F32) memcpy(row_.data(), src, D_ * sizeof(float));
    else ggml_get_type_traits(score_out_->type)->to_float(src, row_.data(), D_);
    float s;
#ifdef __APPLE__
    vDSP_dotpr(row_.data(), 1, h.data(), 1, &s, D_);
#else
    double acc = 0;
    for (int k = 0; k < D_; k++) acc += (double)row_[k] * h[k];
    s = (float)acc;
#endif
    if (!head_bias_host_.empty()) s += head_bias_host_[tok];
    return s - lse;
  }

  float compute_lse(const float *row) {
    float mx, sum, neg;
#ifdef __APPLE__
    vDSP_maxv(row, 1, &mx, V_);
    neg = -mx;
    vDSP_vsadd(row, 1, &neg, ebuf_.data(), 1, V_);
    int nv = V_;
    vvexpf(ebuf_.data(), ebuf_.data(), &nv);
    vDSP_sve(ebuf_.data(), 1, &sum, V_);
#else
    mx = row[0];
    for (int k = 1; k < V_; k++) mx = std::max(mx, row[k]);
    neg = -mx;
    double acc = 0;
    for (int k = 0; k < V_; k++) {
      ebuf_[k] = std::exp(row[k] + neg);
      acc += ebuf_[k];
    }
    sum = (float)acc;
#endif
    return mx + std::log(sum);
  }

  void zero_hybrid_work() {
    for (int l = 0; l < L_; ++l) {
      if (!is_recr_[l]) continue;
      std::fill(conv_snap_[0][l].begin(), conv_snap_[0][l].end(), 0.f);
      std::fill(ssm_snap_[0][l].begin(), ssm_snap_[0][l].end(), 0.f);
      ggml_backend_tensor_set(conv_work_[l], conv_snap_[0][l].data(), 0, ggml_nbytes(conv_work_[l]));
      ggml_backend_tensor_set(ssm_work_[l], ssm_snap_[0][l].data(), 0, ggml_nbytes(ssm_work_[l]));
    }
  }

  void save_hybrid_slot(int slot) {
    for (int l = 0; l < L_; ++l) {
      if (!is_recr_[l]) continue;
      ggml_backend_tensor_get(conv_work_[l], conv_snap_[slot][l].data(), 0, ggml_nbytes(conv_work_[l]));
      ggml_backend_tensor_get(ssm_work_[l], ssm_snap_[slot][l].data(), 0, ggml_nbytes(ssm_work_[l]));
    }
  }

  void load_hybrid_slot(int slot) {
    for (int l = 0; l < L_; ++l) {
      if (!is_recr_[l]) continue;
      ggml_backend_tensor_set(conv_work_[l], conv_snap_[slot][l].data(), 0, ggml_nbytes(conv_work_[l]));
      ggml_backend_tensor_set(ssm_work_[l], ssm_snap_[slot][l].data(), 0, ggml_nbytes(ssm_work_[l]));
    }
  }

  bool run_qwen35_seq(const std::vector<int> &toks, int pos0, bool only_last_logits,
                      std::vector<std::vector<float>> *out_h, std::vector<float> *out_lse) {
    const int n = (int)toks.size();
    const int nkv = pos0 + n;
    if (n <= 0 || nkv > hybrid_cap_) return false;
    ggml_init_params cp{meta_.size(), meta_.data(), true};
    ggml_context *ctx = ggml_init(cp);
    ggml_cgraph *gf = ggml_new_graph_custom(ctx, 8192, false);
    ggml_tensor *tok = ggml_new_tensor_1d(ctx, GGML_TYPE_I32, n);
    ggml_tensor *pos = ggml_new_tensor_1d(ctx, GGML_TYPE_I32, n);
    ggml_tensor *mask = ggml_new_tensor_2d(ctx, GGML_TYPE_F16, nkv, n);
    ggml_set_input(tok);
    ggml_set_input(pos);
    ggml_set_input(mask);

    auto rope = [&](ggml_tensor *t) {
      return ggml_rope_ext(ctx, t, pos, nullptr, rope_dim_, GGML_ROPE_TYPE_NEOX, npos_,
                           rope_freq_base_, 1.f, 0.f, 1.f, 0.f, 0.f);
    };
    const int S = ssm_d_state_, HK = ssm_n_group_, HV = ssm_dt_rank_;
    ggml_tensor *x = ggml_get_rows(ctx, wte_, tok);

    for (int l = 0; l < L_; ++l) {
      const auto &w = layers_[l];
      ggml_tensor *h = ggml_mul(ctx, ggml_rms_norm(ctx, x, rms_eps_), w.attn_norm);
      ggml_tensor *a = nullptr;
      if (is_recr_[l]) {
        ggml_tensor *qkv_mixed = nullptr, *z = nullptr;
        if (w.qkv_gate) {
          ggml_tensor *qkvz = ggml_mul_mat(ctx, w.qkv_gate, h);
          qkv_mixed = ggml_cont(ctx, ggml_view_3d(ctx, qkvz, ssm_conv_dim_, n, 1,
                                                  qkvz->nb[1], qkvz->nb[1] * n, 0));
          z = ggml_cont(ctx, ggml_view_2d(ctx, qkvz, ssm_d_inner_, n,
                                          qkvz->nb[1], (size_t)ssm_conv_dim_ * sizeof(float)));
        } else {
          qkv_mixed = ggml_reshape_3d(ctx, ggml_mul_mat(ctx, w.qkv, h), ssm_conv_dim_, n, 1);
          z = ggml_mul_mat(ctx, w.attn_gate, h);
        }
        ggml_tensor *beta = nullptr, *alpha = nullptr;
        if (w.ssm_ba) {
          ggml_tensor *ba = ggml_mul_mat(ctx, w.ssm_ba, h);
          beta = ggml_cont(ctx, ggml_view_4d(ctx, ba, 1, HV, n, 1,
                                             sizeof(float), ba->nb[1], ba->nb[1] * n, 0));
          alpha = ggml_cont(ctx, ggml_view_3d(ctx, ba, HV, n, 1,
                                              ba->nb[1], ba->nb[1] * n, (size_t)HV * sizeof(float)));
        } else {
          beta = ggml_reshape_4d(ctx, ggml_mul_mat(ctx, w.ssm_beta, h), 1, HV, n, 1);
          alpha = ggml_reshape_3d(ctx, ggml_mul_mat(ctx, w.ssm_alpha, h), HV, n, 1);
        }
        beta = ggml_sigmoid(ctx, beta);
        ggml_tensor *g = ggml_mul(ctx, ggml_softplus(ctx, ggml_add(ctx, alpha, w.ssm_dt)), w.ssm_a);
        g = ggml_reshape_4d(ctx, g, 1, HV, n, 1);

        ggml_tensor *qkv_t = ggml_cont(ctx, ggml_transpose(ctx, qkv_mixed));  // [n, conv_dim, 1]
        ggml_tensor *conv_in = ggml_concat(ctx, conv_work_[l], qkv_t, 0);    // [d_conv - 1 + n, conv_dim, 1]
        ggml_tensor *conv_tail = ggml_view_3d(ctx, conv_in, ssm_d_conv_ - 1, ssm_conv_dim_, 1,
                                              conv_in->nb[1], conv_in->nb[2], (size_t)n * sizeof(float));
        ggml_build_forward_expand(gf, ggml_cpy(ctx, ggml_cont(ctx, conv_tail), conv_next_[l]));

        ggml_tensor *conv_out = ggml_silu(ctx, ggml_ssm_conv(ctx, conv_in, w.ssm_conv1d));  // [conv_dim, n, 1]
        const size_t nb1 = conv_out->nb[1];
        ggml_tensor *q_conv = ggml_cont(ctx, ggml_view_4d(ctx, conv_out, S, HK, n, 1,
                                                          (size_t)S * sizeof(float), nb1, nb1 * n, 0));
        ggml_tensor *k_conv = ggml_cont(ctx, ggml_view_4d(ctx, conv_out, S, HK, n, 1,
                                                          (size_t)S * sizeof(float), nb1, nb1 * n,
                                                          (size_t)S * HK * sizeof(float)));
        ggml_tensor *v_conv = ggml_cont(ctx, ggml_view_4d(ctx, conv_out, S, HV, n, 1,
                                                          (size_t)S * sizeof(float), nb1, nb1 * n,
                                                          (size_t)2 * S * HK * sizeof(float)));
        // L2 norm matching llama.cpp build_gdn_l2_norm: scale(rms_norm(x, eps / S), 1 / sqrt(S)).
        const float l2_eps = rms_eps_ / (float)S;
        const float inv_sqrt_s = 1.f / std::sqrt((float)S);
        q_conv = ggml_scale(ctx, ggml_rms_norm(ctx, q_conv, l2_eps), inv_sqrt_s);
        k_conv = ggml_scale(ctx, ggml_rms_norm(ctx, k_conv, l2_eps), inv_sqrt_s);

        ggml_tensor *gdn = ggml_gated_delta_net(ctx, q_conv, k_conv, v_conv, g, beta, ssm_work_[l], 1);
        ggml_tensor *attn_out = ggml_view_4d(ctx, gdn, S, HV, n, 1,
                                             (size_t)S * sizeof(float),
                                             (size_t)S * HV * sizeof(float),
                                             (size_t)S * HV * n * sizeof(float), 0);
        ggml_tensor *new_state = ggml_view_4d(ctx, gdn, S, S, HV, 1,
                                              (size_t)S * sizeof(float),
                                              (size_t)S * S * sizeof(float),
                                              (size_t)S * S * HV * sizeof(float),
                                              (size_t)S * HV * n * sizeof(float));
        ggml_build_forward_expand(gf, ggml_cpy(ctx, new_state, ssm_next_[l]));

        ggml_tensor *z4 = ggml_reshape_4d(ctx, z, S, HV, n, 1);
        ggml_tensor *normed = ggml_mul(ctx, ggml_rms_norm(ctx, ggml_cont(ctx, attn_out), rms_eps_), w.ssm_norm);
        normed = ggml_mul(ctx, normed, ggml_silu(ctx, z4));
        a = ggml_mul_mat(ctx, w.ssm_out, ggml_reshape_2d(ctx, normed, ssm_d_inner_, n));
      } else {
        ggml_tensor *q_full = nullptr, *k = nullptr, *v = nullptr;
        if (w.qkv) {
          ggml_tensor *qkv = ggml_mul_mat(ctx, w.qkv, h);
          q_full = ggml_cont(ctx, ggml_view_2d(ctx, qkv, 2 * q_dim_, n, qkv->nb[1], 0));
          k = ggml_cont(ctx, ggml_view_2d(ctx, qkv, kv_dim_, n, qkv->nb[1], (size_t)2 * q_dim_ * sizeof(float)));
          v = ggml_cont(ctx, ggml_view_2d(ctx, qkv, kv_dim_, n, qkv->nb[1], (size_t)(2 * q_dim_ + kv_dim_) * sizeof(float)));
        } else {
          q_full = ggml_mul_mat(ctx, w.q, h);
          k = ggml_mul_mat(ctx, w.k, h);
          v = ggml_mul_mat(ctx, w.v, h);
        }
        // q_full packs [q_h(HD), gate_h(HD)] interleaved per head.
        const size_t q_nb1 = (size_t)2 * HD_ * sizeof(float);
        const size_t q_nb2 = (size_t)2 * HD_ * NH_ * sizeof(float);
        ggml_tensor *q = ggml_cont(ctx, ggml_view_3d(ctx, q_full, HD_, NH_, n, q_nb1, q_nb2, 0));
        ggml_tensor *gate = ggml_cont_2d(ctx, ggml_view_3d(ctx, q_full, HD_, NH_, n, q_nb1, q_nb2,
                                                           (size_t)HD_ * sizeof(float)), q_dim_, n);
        q = ggml_mul(ctx, ggml_rms_norm(ctx, q, rms_eps_), w.q_norm);
        k = ggml_mul(ctx, ggml_rms_norm(ctx, ggml_reshape_3d(ctx, k, HD_, NKV_, n), rms_eps_), w.k_norm);
        q = ggml_permute(ctx, rope(q), 0, 2, 1, 3);
        k = ggml_reshape_2d(ctx, rope(k), kv_dim_, n);
        ggml_build_forward_expand(gf, ggml_cpy(ctx, k, ggml_view_2d(ctx, kc_[l], kv_dim_, n, kc_[l]->nb[1], pos0 * kc_[l]->nb[1])));
        ggml_build_forward_expand(gf, ggml_cpy(ctx, v, ggml_view_2d(ctx, vc_[l], kv_dim_, n, vc_[l]->nb[1], pos0 * vc_[l]->nb[1])));
        ggml_tensor *K = ggml_view_3d(ctx, kc_[l], HD_, nkv, NKV_, kc_[l]->nb[1], (size_t)HD_ * kc_[l]->nb[0], 0);
        ggml_tensor *Vv = ggml_view_3d(ctx, vc_[l], HD_, nkv, NKV_, vc_[l]->nb[1], (size_t)HD_ * vc_[l]->nb[0], 0);
        a = ggml_flash_attn_ext(ctx, q, K, Vv, mask, 1.f / std::sqrt((float)HD_), 0.f, 0.f);
        a = ggml_reshape_2d(ctx, a, q_dim_, n);
        a = ggml_mul(ctx, a, ggml_sigmoid(ctx, gate));
        a = ggml_mul_mat(ctx, w.attn_out, a);
      }
      x = ggml_add(ctx, x, a);
      h = ggml_mul(ctx, ggml_rms_norm(ctx, x, rms_eps_), w.ffn_norm);
      ggml_tensor *gated = w.gate_up ? ggml_swiglu(ctx, ggml_mul_mat(ctx, w.gate_up, h)) :
          ggml_swiglu_split(ctx, ggml_mul_mat(ctx, w.gate, h), ggml_mul_mat(ctx, w.up, h));
      x = ggml_add(ctx, x, ggml_mul_mat(ctx, w.down, gated));
    }

    x = ggml_mul(ctx, ggml_rms_norm(ctx, x, rms_eps_), output_norm_);
    const int n_out = only_last_logits ? 1 : n;
    ggml_tensor *x_out = only_last_logits
        ? ggml_cont(ctx, ggml_view_2d(ctx, x, D_, 1, x->nb[1], (size_t)(n - 1) * x->nb[1]))
        : x;
    ggml_tensor *logits = ggml_mul_mat(ctx, out_, x_out);
    ggml_set_output(x_out);
    ggml_set_output(logits);
    ggml_build_forward_expand(gf, x_out);
    ggml_build_forward_expand(gf, logits);
    if (!ggml_gallocr_alloc_graph(galloc_, gf)) {
      ggml_free(ctx);
      return false;
    }

    tv_.resize(n);
    pv_.resize(n);
    mh_.resize((size_t)nkv * n);
    std::fill(mh_.begin(), mh_.end(), ggml_fp32_to_fp16(-INFINITY));
    for (int r = 0; r < n; ++r) {
      tv_[r] = toks[r];
      pv_[r] = pos0 + r;
      for (int c = 0; c <= pos0 + r; ++c) mh_[(size_t)r * nkv + c] = 0;
    }
    ggml_backend_tensor_set(tok, tv_.data(), 0, n * sizeof(int32_t));
    ggml_backend_tensor_set(pos, pv_.data(), 0, n * sizeof(int32_t));
    ggml_backend_tensor_set(mask, mh_.data(), 0, mh_.size() * sizeof(ggml_fp16_t));
    if (ggml_backend_graph_compute(be_, gf) != GGML_STATUS_SUCCESS) {
      ggml_free(ctx);
      return false;
    }

    // Advance recurrent working states from output buffers.
    for (int l = 0; l < L_; ++l) {
      if (!is_recr_[l]) continue;
      ggml_backend_tensor_copy(conv_next_[l], conv_work_[l]);
      ggml_backend_tensor_copy(ssm_next_[l], ssm_work_[l]);
    }

    out_h->resize(n_out);
    out_lse->resize(n_out);
    const float *hx = nullptr, *lg = nullptr;
    if (is_gpu_) {
      x_host_.resize((size_t)n_out * D_);
      lg_host_.resize((size_t)n_out * V_);
      ggml_backend_tensor_get(x_out, x_host_.data(), 0, x_host_.size() * sizeof(float));
      ggml_backend_tensor_get(logits, lg_host_.data(), 0, lg_host_.size() * sizeof(float));
      hx = x_host_.data();
      lg = lg_host_.data();
    } else {
      hx = (const float *)x_out->data;
      lg = (const float *)logits->data;
    }
    for (int r = 0; r < n_out; ++r) {
      (*out_h)[r].assign(hx + (size_t)r * D_, hx + (size_t)(r + 1) * D_);
      (*out_lse)[r] = compute_lse(lg + (size_t)r * V_);
    }
    ggml_free(ctx);
    return true;
  }

  static std::vector<std::filesystem::path> backend_search_dirs(const std::string &backend_dir) {
    namespace fs = std::filesystem;
    std::vector<fs::path> dirs;
    if (!backend_dir.empty()) {
#ifdef _WIN32
      int n = MultiByteToWideChar(CP_UTF8, 0, backend_dir.c_str(),
                                  static_cast<int>(backend_dir.size()), nullptr, 0);
      if (n > 0) {
        std::wstring wdir(static_cast<size_t>(n), L'\0');
        MultiByteToWideChar(CP_UTF8, 0, backend_dir.c_str(),
                            static_cast<int>(backend_dir.size()), wdir.data(), n);
        dirs.emplace_back(std::move(wdir));
      } else {
        dirs.emplace_back(backend_dir);
      }
#else
      dirs.emplace_back(backend_dir);
#endif
    } else {
#ifndef _WIN32
      Dl_info info{};
      if (dladdr(reinterpret_cast<void *>(&ggml_backend_load), &info) && info.dli_fname) {
        auto lib = fs::path(info.dli_fname).parent_path();
        dirs.push_back(lib);
        dirs.push_back(lib / "../libexec");  // Homebrew's CPU/Metal variants
      }
#endif
      std::error_code ec;
      auto cwd = fs::current_path(ec);
      if (!ec) dirs.push_back(cwd);
    }
    return dirs;
  }

  static void load_gpu_backend(const std::string &backend_dir) {
    if (ggml_backend_dev_by_type(GGML_BACKEND_DEVICE_TYPE_GPU)) return;
    namespace fs = std::filesystem;
    auto dirs = backend_search_dirs(backend_dir);
    // Priority order across platforms: Metal (macOS) -> CUDA -> Vulkan -> Kompute.
    static const char *kGpuPrefixes[] = {
#ifdef __APPLE__
        "libggml-metal", "ggml-metal",
#endif
        "ggml-cuda", "libggml-cuda",
        "ggml-vulkan", "libggml-vulkan",
        "ggml-kompute", "libggml-kompute",
    };
    for (const char *want : kGpuPrefixes) {
      for (const auto &dir : dirs) {
        std::error_code ec;
        fs::directory_iterator it(dir, ec), end;
        for (; !ec && it != end; it.increment(ec)) {
          const auto path = it->path();
          const auto name = path.stem().string(), ext = path.extension().string();
          if (name != want || (ext != ".so" && ext != ".dylib" && ext != ".dll")) continue;
          ggml_backend_load(path.string().c_str());
          if (ggml_backend_dev_by_type(GGML_BACKEND_DEVICE_TYPE_GPU)) return;
        }
      }
    }
    if (backend_dir.empty()) {
#ifdef __APPLE__
      ggml_backend_load("libggml-metal.so");
#elif defined(_WIN32)
      ggml_backend_load("ggml-cuda.dll");
      if (!ggml_backend_dev_by_type(GGML_BACKEND_DEVICE_TYPE_GPU)) ggml_backend_load("ggml-vulkan.dll");
#else
      ggml_backend_load("libggml-cuda.so");
      if (!ggml_backend_dev_by_type(GGML_BACKEND_DEVICE_TYPE_GPU)) ggml_backend_load("libggml-vulkan.so");
#endif
    }
  }

  static void load_cpu_backend(const std::string &backend_dir) {
    if (ggml_backend_dev_by_type(GGML_BACKEND_DEVICE_TYPE_CPU)) return;
    namespace fs = std::filesystem;
    auto dirs = backend_search_dirs(backend_dir);
    fs::path best, base;
    int best_score = 0;
    for (const auto &dir : dirs) {
      std::error_code ec;
      fs::directory_iterator it(dir, ec), end;
      for (; !ec && it != end; it.increment(ec)) {
        const auto path = it->path();
        const auto name = path.stem().string(), ext = path.extension().string();
        if ((name != "libggml-cpu" && name != "ggml-cpu" && name.find("libggml-cpu-") != 0 &&
             name.find("ggml-cpu-") != 0) || (ext != ".so" && ext != ".dylib" && ext != ".dll")) continue;
        if (name == "libggml-cpu" || name == "ggml-cpu") { if (base.empty()) base = path; continue; }
#ifndef _WIN32
        void *handle = dlopen(path.c_str(), RTLD_NOW | RTLD_LOCAL);
        auto score = handle ? reinterpret_cast<int (*)()>(dlsym(handle, "ggml_backend_score")) : nullptr;
#else
        auto handle = LoadLibraryW(path.c_str());
        auto score = handle ? reinterpret_cast<int (*)()>(GetProcAddress(handle, "ggml_backend_score")) : nullptr;
#endif
        if (score) {
          int value = score();
          if (value > best_score) { best_score = value; best = path; }
        }
#ifndef _WIN32
        if (handle) dlclose(handle);
#else
        if (handle) FreeLibrary(handle);
#endif
      }
    }
    if (!best.empty()) ggml_backend_load(best.string().c_str());
    else if (!base.empty()) ggml_backend_load(base.string().c_str());
    else if (backend_dir.empty()) {
#ifdef _WIN32
      ggml_backend_load("ggml-cpu.dll");
#else
      ggml_backend_load("libggml-cpu.so");
#endif
    }
  }

  static bool can_repack_tensor(const ggml_tensor *src, ggml_backend_buffer_type_t buft) {
    if (!buft || !can_repack_type(src->type)) return false;
    auto probe_buf = ggml_backend_buft_alloc_buffer(buft, 64);
    if (!probe_buf) return false;
    ggml_tensor probe = *src;
    probe.extra = nullptr;
    const bool ok = ggml_backend_buffer_init_tensor(probe_buf, &probe) == GGML_STATUS_SUCCESS && probe.extra;
    ggml_backend_buffer_free(probe_buf);
    return ok;
  }

  bool validate_weights(ggml_context *meta) const {
    auto get = [&](const char *name) { return ggml_get_tensor(meta, name); };
    auto *output = get("output.weight");
    if (!output) output = get("token_embd.weight");
    auto shape = [&](const std::string &name, int64_t a, int64_t b = 1) {
      auto *t = get(name.c_str());
      return t && t->ne[0] == a && t->ne[1] == b && t->ne[2] == 1 && t->ne[3] == 1;
    };
    auto opt_shape = [&](const std::string &name, int64_t a, int64_t b = 1) {
      auto *t = get(name.c_str());
      return !t || (t->ne[0] == a && t->ne[1] == b && t->ne[2] == 1 && t->ne[3] == 1);
    };
    if (!shape("token_embd.weight", D_, V_) || !output || output->ne[0] != D_ || output->ne[1] != V_ ||
        !shape("output_norm.weight", D_) || !opt_shape("output.bias", V_)) return false;
    if (arch_ == "gpt2" && (!shape("position_embd.weight", D_, npos_) || !shape("output_norm.bias", D_))) return false;
    if (auto *rf = get("rope_freqs.weight");
        rf && (arch_ == "gpt2" || is_hybrid_ || rf->type != GGML_TYPE_F32 || !shape("rope_freqs.weight", rope_dim_ / 2)))
      return false;
    for (int l = 0; l < L_; ++l) {
      std::string p = "blk." + std::to_string(l) + ".";
      if (!shape(p + "attn_norm.weight", D_)) return false;
      if (arch_ == "gpt2" && !shape(p + "attn_norm.bias", D_)) return false;
      const bool has_post = get((p + "post_attention_norm.weight").c_str()) != nullptr;
      const std::string ffn_norm = is_hybrid_ && has_post ? "post_attention_norm" : "ffn_norm";
      if (!shape(p + ffn_norm + ".weight", D_)) return false;
      if (arch_ == "gpt2" && !shape(p + "ffn_norm.bias", D_)) return false;

      auto *up = get((p + "ffn_up.weight").c_str());
      if (!up || !shape(p + "ffn_up.weight", D_, up->ne[1]) ||
          !shape(p + "ffn_down.weight", up->ne[1], D_)) return false;

      if (arch_ == "gpt2") {
        if (!shape(p + "attn_output.weight", D_, D_) || !shape(p + "attn_qkv.weight", D_, 3 * D_) ||
            !shape(p + "attn_qkv.bias", 3 * D_) || !shape(p + "attn_output.bias", D_) ||
            !shape(p + "ffn_up.bias", up->ne[1]) || !shape(p + "ffn_down.bias", D_)) return false;
      } else if (is_hybrid_) {
        if (!shape(p + "ffn_gate.weight", D_, up->ne[1])) return false;
        if (is_recr_[l]) {
          bool ok_qkvz = shape(p + "attn_qkv_gate.weight", D_, ssm_conv_dim_ + ssm_d_inner_) ||
                         (shape(p + "attn_qkv.weight", D_, ssm_conv_dim_) &&
                          shape(p + "attn_gate.weight", D_, ssm_d_inner_));
          bool ok_ba = shape(p + "ssm_beta_alpha.weight", D_, 2 * ssm_dt_rank_) ||
                       (shape(p + "ssm_beta.weight", D_, ssm_dt_rank_) &&
                        shape(p + "ssm_alpha.weight", D_, ssm_dt_rank_));
          auto *conv = get((p + "ssm_conv1d.weight").c_str());
          auto *dt = get((p + "ssm_dt.bias").c_str());
          auto *a = get((p + "ssm_a").c_str());
          auto *sn = get((p + "ssm_norm.weight").c_str());
          if (!ok_qkvz || !ok_ba ||
              !shape(p + "ssm_conv1d.weight", ssm_d_conv_, ssm_conv_dim_) ||
              !shape(p + "ssm_dt.bias", ssm_dt_rank_) || !shape(p + "ssm_a", ssm_dt_rank_) ||
              !shape(p + "ssm_norm.weight", ssm_d_state_) || !shape(p + "ssm_out.weight", ssm_d_inner_, D_) ||
              conv->type != GGML_TYPE_F32 || dt->type != GGML_TYPE_F32 || a->type != GGML_TYPE_F32 ||
              sn->type != GGML_TYPE_F32) return false;
        } else {
          bool ok_qkv = shape(p + "attn_qkv.weight", D_, 2 * q_dim_ + 2 * kv_dim_) ||
                        (shape(p + "attn_q.weight", D_, 2 * q_dim_) &&
                         shape(p + "attn_k.weight", D_, kv_dim_) &&
                         shape(p + "attn_v.weight", D_, kv_dim_));
          if (!ok_qkv || !shape(p + "attn_output.weight", q_dim_, D_) ||
              !shape(p + "attn_q_norm.weight", HD_) || !shape(p + "attn_k_norm.weight", HD_)) return false;
        }
      } else {
        // llama, qwen2, qwen3
        bool ok_qkv = shape(p + "attn_qkv.weight", D_, q_dim_ + 2 * kv_dim_) ||
                      (shape(p + "attn_q.weight", D_, q_dim_) &&
                       shape(p + "attn_k.weight", D_, kv_dim_) &&
                       shape(p + "attn_v.weight", D_, kv_dim_));
        if (!ok_qkv || !shape(p + "attn_output.weight", q_dim_, D_) ||
            !shape(p + "ffn_gate.weight", D_, up->ne[1]) ||
            !opt_shape(p + "attn_q.bias", q_dim_) || !opt_shape(p + "attn_k.bias", kv_dim_) ||
            !opt_shape(p + "attn_v.bias", kv_dim_) || !opt_shape(p + "attn_output.bias", D_)) return false;
        if ((arch_ == "qwen3" || arch_ == "gemma3") &&
            (!shape(p + "attn_q_norm.weight", HD_) || !shape(p + "attn_k_norm.weight", HD_)))
          return false;
        if (arch_ == "gemma3" &&
            (!shape(p + "post_attention_norm.weight", D_) || !shape(p + "post_ffw_norm.weight", D_)))
          return false;
      }
    }
    return true;
  }

  ggml_tensor *W(const char *n) const {
    if (ggml_tensor *t = ggml_get_tensor(rctx_, n)) return t;
    if (ggml_tensor *t = ggml_get_tensor(mctx_, n)) return t;
    return ggml_get_tensor(wctx_, n);
  }

#ifdef _WIN32
  static std::wstring utf8_to_wide(const std::string &s) {
    if (s.empty()) return {};
    int n = MultiByteToWideChar(CP_UTF8, 0, s.data(), (int)s.size(), nullptr, 0);
    if (n <= 0) return {};
    std::wstring w(n, L'\0');
    MultiByteToWideChar(CP_UTF8, 0, s.data(), (int)s.size(), w.data(), n);
    return w;
  }
#endif

  static FILE *open_file_rb(const std::string &path) {
#ifdef _WIN32
    std::wstring wp = utf8_to_wide(path);
    return wp.empty() ? nullptr : _wfopen(wp.c_str(), L"rb");
#else
    return fopen(path.c_str(), "rb");
#endif
  }

  void map_file_readonly(const std::string &path) {
#ifdef _WIN32
    std::wstring wp = utf8_to_wide(path);
    if (wp.empty()) return;
    HANDLE hFile = CreateFileW(wp.c_str(), GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_DELETE,
                               nullptr, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, nullptr);
    if (hFile == INVALID_HANDLE_VALUE) return;
    LARGE_INTEGER sz{};
    if (!GetFileSizeEx(hFile, &sz) || sz.QuadPart <= 0) {
      CloseHandle(hFile);
      return;
    }
    HANDLE hMap = CreateFileMappingW(hFile, nullptr, PAGE_READONLY, 0, 0, nullptr);
    CloseHandle(hFile);
    if (!hMap) return;
    void *p = MapViewOfFile(hMap, FILE_MAP_READ, 0, 0, 0);
    CloseHandle(hMap);
    if (!p) return;
    mmap_ptr_ = p;
    mmap_size_ = static_cast<size_t>(sz.QuadPart);
#else
    int fd = open(path.c_str(), O_RDONLY);
    if (fd < 0) return;
    struct stat st{};
    if (fstat(fd, &st) == 0 && st.st_size > 0) {
      void *p = mmap(nullptr, static_cast<size_t>(st.st_size), PROT_READ, MAP_SHARED, fd, 0);
      if (p != MAP_FAILED) {
        mmap_ptr_ = p;
        mmap_size_ = static_cast<size_t>(st.st_size);
      }
    }
    close(fd);
#endif
  }

  void release_mmap() {
    if (mbuf_) {
      ggml_backend_buffer_free(mbuf_);
      mbuf_ = nullptr;
    }
    if (mmap_ptr_) {
#ifdef _WIN32
      UnmapViewOfFile(mmap_ptr_);
#else
      munmap(mmap_ptr_, mmap_size_);
#endif
      mmap_ptr_ = nullptr;
      mmap_size_ = 0;
    }
  }

  struct LayerWeights {
    ggml_tensor *attn_norm = nullptr;
    ggml_tensor *attn_bias = nullptr;
    ggml_tensor *qkv = nullptr;
    ggml_tensor *qkv_bias = nullptr;
    ggml_tensor *q = nullptr, *k = nullptr, *v = nullptr;
    ggml_tensor *q_bias = nullptr, *k_bias = nullptr, *v_bias = nullptr;
    ggml_tensor *q_norm = nullptr, *k_norm = nullptr;
    ggml_tensor *attn_out = nullptr;
    ggml_tensor *attn_out_bias = nullptr;
    ggml_tensor *post_attn_norm = nullptr;
    ggml_tensor *ffn_norm = nullptr;
    ggml_tensor *ffn_bias = nullptr;
    ggml_tensor *post_ffw_norm = nullptr;
    ggml_tensor *gate_up = nullptr, *gate = nullptr;
    ggml_tensor *up = nullptr;
    ggml_tensor *up_bias = nullptr;
    ggml_tensor *down = nullptr;
    ggml_tensor *down_bias = nullptr;
    // qwen35 recurrent (Gated DeltaNet) weights
    ggml_tensor *qkv_gate = nullptr, *attn_gate = nullptr;
    ggml_tensor *ssm_conv1d = nullptr, *ssm_dt = nullptr, *ssm_a = nullptr;
    ggml_tensor *ssm_ba = nullptr, *ssm_beta = nullptr, *ssm_alpha = nullptr;
    ggml_tensor *ssm_norm = nullptr, *ssm_out = nullptr;
  };
  struct Node {
    int parent, pos, tok;
    float lse;
    std::vector<float> h;
    std::vector<float> e;        // heads: layer-norm'd residual stream after e_layer_ blocks
    std::vector<float> proj[2];  // its three projections per head (0 entity, 1 segmentation), lazy
  };
  bool bind(Head &hd, const char *pre) {
    char nm[32];
    auto get = [&](const char *s) { snprintf(nm, sizeof nm, "%s.%s", pre, s); return W(nm); };
    hd.fc1 = get("fc1.w"); hd.fb1 = get("fc1.bias"); hd.fc2 = get("fc2.w"); hd.fb2 = get("fc2.bias");
    return hd.fc1 && hd.fb1 && hd.fc2 && hd.fb2 && hd.layer >= 1 && hd.layer < L_ && hd.h > 0 && hd.nout <= 8 &&
           hd.fc1->type == GGML_TYPE_F32 && hd.fc2->type == GGML_TYPE_F32 && hd.fb1->type == GGML_TYPE_F32 &&
           hd.fb2->type == GGML_TYPE_F32 && hd.fc1->ne[0] == 3 * D_ + 2 && hd.fc1->ne[1] == hd.h &&
           hd.fc2->ne[0] == hd.h && hd.fc2->ne[1] == hd.nout && hd.fb1->ne[0] == hd.h && hd.fb2->ne[0] == hd.nout;
  }

  struct LoraLayer {
    ggml_tensor *attn_a = nullptr, *attn_b = nullptr;
    ggml_tensor *ffn_a = nullptr, *ffn_b = nullptr;
  };
  struct LoraExpert {
    std::string name;
    float scale = 1.f;
    std::vector<LoraLayer> layers;
  };
  int L_ = 0, D_ = 0, NH_ = 0, NKV_ = 0, HD_ = 0, q_dim_ = 0, kv_dim_ = 0, rope_dim_ = 0, rope_type_ = GGML_ROPE_TYPE_NEOX;
  int swa_pat_ = 0;
  int V_ = 0, npos_ = 0, cap_ = 0, hybrid_cap_ = 0, done_ = 0;
  int ssm_d_conv_ = 0, ssm_d_inner_ = 0, ssm_d_state_ = 0, ssm_n_group_ = 0, ssm_dt_rank_ = 0, ssm_conv_dim_ = 0;
  bool is_hybrid_ = false, is_gpu_ = false, pinyin_cond_ = false;
  int pinyin_sep_id_ = -1, gen_sep_id_ = -1;
  std::vector<bool> is_recr_;
  std::string arch_, quant_ = "unknown", backend_name_ = "CPU";
  float rms_eps_ = 1e-5f, rope_freq_base_ = 10000.f, rope_freq_base_local_ = 10000.f;
  int repacked_ = 0, plain_ = 0, mapped_ = 0;
  size_t weight_bytes_ = 0, kv_bytes_ = 0;
  ggml_backend_t be_ = nullptr;
  ggml_context *wctx_ = nullptr, *rctx_ = nullptr, *mctx_ = nullptr, *kctx_ = nullptr, *lctx_ = nullptr;
  ggml_backend_buffer_t wbuf_ = nullptr, rbuf_ = nullptr, mbuf_ = nullptr, kbuf_ = nullptr, lbuf_ = nullptr;
  void *mmap_ptr_ = nullptr;
  size_t mmap_size_ = 0;
  ggml_gallocr_t galloc_ = nullptr;
  ggml_tensor *wte_ = nullptr, *wpe_ = nullptr, *out_ = nullptr, *score_out_ = nullptr, *rope_freqs_ = nullptr;
  ggml_tensor *output_norm_ = nullptr, *output_bias_ = nullptr, *output_head_bias_ = nullptr;
  std::vector<LayerWeights> layers_;
  std::vector<LoraExpert> lora_experts_;
  int active_lora_ = -1;
  std::vector<int32_t> tv_, pv_;
  std::vector<ggml_fp16_t> mh_;
  Head ent_, seg_;
  int e_layer_ = 0;
  std::vector<ggml_tensor *> kc_, vc_;
  std::vector<ggml_tensor *> conv_work_, conv_next_, ssm_work_, ssm_next_;
  std::vector<std::vector<float>> conv_snap_[2], ssm_snap_[2];
  std::vector<int> hybrid_ctx_toks_;
  std::vector<float> hybrid_ctx_h_;
  float hybrid_ctx_lse_ = 0.f;
  bool hybrid_ctx_ready_ = false;
  std::vector<Node> nodes_;
  std::vector<std::string> tokens_;
  std::vector<char> meta_;
  std::vector<float> row_, ebuf_, head_bias_host_, x_host_, lg_host_, ex_host_, lg_cache_;
  int lg_cache_c0_ = 0, lg_cache_n_ = 0;
  std::vector<char> raw_row_;
};

}  // namespace nova_lm
