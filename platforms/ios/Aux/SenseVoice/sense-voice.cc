//
// Created by lovemefan on 2024/7/19.
//
#include "sense-voice.h"
#include "common.h"
#include "sense-voice-cmvn.h"
#include "sense-voice-decoder.h"
#include "sense-voice-encoder.h"
#include "silero-vad.h"
#include <cassert>
#include <cstdlib>
#include <fcntl.h>
#include <functional>
#include <sys/mman.h>
#include <sys/stat.h>
#include <thread>
#include <unistd.h>
#ifdef GGML_USE_METAL
#include "ggml-metal.h"
#endif

#define SENSE_VOICE_MAX_NODES 8192
#define SENSE_VOICE_MAX_DECODERS 8
#define SENSE_VOICE_CHUNK_SIZE 20
#define SENSE_VOICE_FEATURES_DIM 560

int sense_voice_lang_id(const char *lang) {
    if (!g_lang.count(lang)) {
        for (const auto &kv: g_lang) {
            if (kv.second.second == lang) {
                return kv.second.first;
            }
        }

        SENSE_VOICE_LOG_ERROR("%s: unknown language '%s'\n", __func__, lang);
        return -1;
    }
    return g_lang.at(lang).first;
}

const char *sense_voice_lang_str(int id) {
    for (const auto &kv: g_lang) {
        if (kv.second.first == id) {
            return kv.first.c_str();
        }
    }

    SENSE_VOICE_LOG_ERROR("%s: unknown language id %d\n", __func__, id);
    return nullptr;
}

[[maybe_unused]] static ggml_backend_buffer_type_t sense_voice_default_buffer_type(const sense_voice_context_params &params) {
    if (!params.use_gpu) {
        return ggml_backend_cpu_buffer_type();
    }
    for (size_t i = 0; i < ggml_backend_dev_count(); ++i) {
        ggml_backend_dev_t dev = ggml_backend_dev_get(i);
        if (ggml_backend_dev_type(dev) == GGML_BACKEND_DEVICE_TYPE_GPU) {
            SENSE_VOICE_LOG_INFO("%s: using device %s (%s)\n", __func__, ggml_backend_dev_name(dev), ggml_backend_dev_description(dev));
            return ggml_backend_dev_buffer_type(dev);
        }
    }

    return ggml_backend_cpu_buffer_type();
}

static ggml_backend_t sense_voice_backend_init_gpu(const sense_voice_context_params &params) {
    ggml_backend_t result = nullptr;

    if (params.use_gpu) {
        for (size_t i = 0; i < ggml_backend_dev_count(); ++i) {
            ggml_backend_dev_t dev = ggml_backend_dev_get(i);
            if (ggml_backend_dev_type(dev) == GGML_BACKEND_DEVICE_TYPE_GPU) {
                SENSE_VOICE_LOG_INFO("%s: using %s backend\n", __func__, ggml_backend_dev_name(dev));
                ggml_backend_t result = ggml_backend_dev_init(dev, nullptr);
                if (!result) {
                    SENSE_VOICE_LOG_ERROR("%s: failed to initialize %s backend\n", __func__, ggml_backend_dev_name(dev));
                }
                return result;
            }
        }
    }

    return result;
}

// load the model from a gguf file
// see the convert-pt-to-ggml.py script for details
bool sense_voice_model_load(const char *path_model, sense_voice_context &sctx) {

    struct gguf_init_params gguf_params = {
            /*.no_alloc = */ true,
            /*.ctx      = */ &sctx.model.ctx,
    };
    struct gguf_context *gguf_ctx = gguf_init_from_file(path_model, gguf_params);
    if (!gguf_ctx) {
        SENSE_VOICE_LOG_ERROR("%s: failed to parse gguf file '%s'\n", __func__, path_model);
        return false;
    }

    struct GgufGuard {
        struct gguf_context *ctx;
        explicit GgufGuard(struct gguf_context *c) : ctx(c) {}
        ~GgufGuard() {
            if (ctx) {
                gguf_free(ctx);
            }
        }
        void release() {
            if (ctx) {
                gguf_free(ctx);
                ctx = nullptr;
            }
        }
    } gguf_guard(gguf_ctx);

    if (gguf_get_n_kv(gguf_ctx) <= 0 || gguf_get_kv_type(gguf_ctx, 0) != GGUF_TYPE_STRING) {
        SENSE_VOICE_LOG_ERROR("%s: invalid gguf kv header in '%s'\n", __func__, path_model);
        return false;
    }

    SENSE_VOICE_LOG_INFO("%s: loading model\n", __func__);

    const int64_t t_start_ms = ggml_time_ms();

    sctx.t_start_ms = t_start_ms;

    auto &vad_model = sctx.vad_model;
    auto &sense_voice = sctx.model;
    auto &vocab = sctx.vocab;
    auto &hparams = sense_voice.hparams;
    sense_voice.model_type = gguf_get_val_str(gguf_ctx, 0);

    auto read_req_i32 = [&](const char *key, int32_t &out) -> bool {
        const int64_t idx = gguf_find_key(gguf_ctx, key);
        if (idx < 0 || gguf_get_kv_type(gguf_ctx, idx) != GGUF_TYPE_INT32) {
            SENSE_VOICE_LOG_ERROR("%s: missing or invalid int32 key '%s'\n", __func__, key);
            return false;
        }
        out = gguf_get_val_i32(gguf_ctx, idx);
        return true;
    };

    // load hparams
    {
        const int64_t ft_idx = gguf_find_key(gguf_ctx, "general.file_type");
        if (ft_idx >= 0 && gguf_get_kv_type(gguf_ctx, ft_idx) == GGUF_TYPE_UINT32) {
            hparams.ftype = static_cast<int32_t>(gguf_get_val_u32(gguf_ctx, ft_idx));
        }
        if (!read_req_i32("tokenizer.vocab_size", hparams.n_vocab) ||
            !read_req_i32("encoder.output_size", hparams.n_encoder_hidden_state) ||
            !read_req_i32("encoder.linear_units", hparams.n_encoder_linear_units) ||
            !read_req_i32("encoder.attention_heads", hparams.n_encoder_attention_heads) ||
            !read_req_i32("encoder.num_blocks", hparams.n_encoder_layers) ||
            !read_req_i32("encoder.tp_blocks", hparams.n_tp_encoder_layers)) {
            return false;
        }
        if (hparams.n_vocab <= 0 || hparams.n_encoder_layers < 1 || hparams.n_tp_encoder_layers < 0) {
            SENSE_VOICE_LOG_ERROR("%s: invalid SenseVoice architecture dimensions\n", __func__);
            return false;
        }

        if (sense_voice.model_type == "SenseVoiceLarge") {
            if (!read_req_i32("model.inner_dim", hparams.n_decoder_hidden_state) ||
                !read_req_i32("decoder.linear_units", hparams.n_decoder_linear_units) ||
                !read_req_i32("decoder.attention_heads", hparams.n_decoder_attention_heads) ||
                !read_req_i32("decoder.num_blocks", hparams.n_decoder_layers)) {
                return false;
            }
        }

        // for the big tensors, we have the option to store the data in 16-bit
        // floats or quantized in order to save memory and also to speed up the
        // computation
        sctx.wtype = ggml_ftype_to_ggml_type((ggml_ftype) (sense_voice.hparams.ftype));
        if (sctx.wtype == GGML_TYPE_COUNT) {
            SENSE_VOICE_LOG_INFO("%s: invalid model (bad ftype value %d)\n", __func__,
                                 sense_voice.hparams.ftype);
            return false;
        }

        SENSE_VOICE_LOG_INFO("%s: n_vocab = %d\n", __func__, hparams.n_vocab);
        SENSE_VOICE_LOG_INFO("%s: n_encoder_hidden_state = %d\n", __func__,
                             hparams.n_encoder_hidden_state);
        SENSE_VOICE_LOG_INFO("%s: n_encoder_linear_units = %d\n", __func__,
                             hparams.n_encoder_linear_units);
        SENSE_VOICE_LOG_INFO("%s: n_encoder_attention_heads  = %d\n", __func__,
                             hparams.n_encoder_attention_heads);
        SENSE_VOICE_LOG_INFO("%s: n_encoder_layers = %d\n", __func__,
                             hparams.n_encoder_layers);

        if (sense_voice.model_type == "SenseVoiceLarge") {
            SENSE_VOICE_LOG_INFO("%s: n_decoder_hidden_state  = %d\n", __func__,
                                 hparams.n_decoder_hidden_state);
            SENSE_VOICE_LOG_INFO("%s: n_decoder_linear_units  = %d\n", __func__,
                                 hparams.n_decoder_linear_units);
            SENSE_VOICE_LOG_INFO("%s: n_decoder_attention_heads   = %d\n", __func__,
                                 hparams.n_decoder_attention_heads);
            SENSE_VOICE_LOG_INFO("%s: n_decoder_layers  = %d\n", __func__,
                                 hparams.n_decoder_layers);
        }
        SENSE_VOICE_LOG_INFO("%s: n_mels  = %d\n", __func__, hparams.n_mels);
        SENSE_VOICE_LOG_INFO("%s: ftype  = %d\n", __func__,
                             sense_voice.hparams.ftype);
    }

    // load vocab
    {
        std::string word;

        const int64_t token_idx = gguf_find_key(gguf_ctx, "tokenizer.ggml.tokens");
        if (token_idx < 0 || gguf_get_kv_type(gguf_ctx, token_idx) != GGUF_TYPE_ARRAY ||
            gguf_get_arr_type(gguf_ctx, token_idx) != GGUF_TYPE_STRING) {
            SENSE_VOICE_LOG_ERROR("%s: missing tokenizer.ggml.tokens array\n", __func__);
            return false;
        }
        const int n_vocab = static_cast<int>(gguf_get_arr_n(gguf_ctx, token_idx));
        if (n_vocab <= 0) {
            return false;
        }

        if (n_vocab != sense_voice.hparams.n_vocab) {
            SENSE_VOICE_LOG_ERROR(
                    "%s: vocabulary loaded from model file error - vocabulary size is "
                    "%d, but got %d .\n",
                    __func__, sense_voice.hparams.n_vocab, n_vocab);
        }
        std::vector<const char *> tokens;
        tokens.resize(n_vocab);
        for (int i = 0; i < n_vocab; i++) {
            word = gguf_get_arr_str(gguf_ctx, token_idx, i);
            vocab.token_to_id[word] = i;
            vocab.id_to_token[i] = word;
        }

        SENSE_VOICE_LOG_INFO("%s: vocab[%d] loaded\n", __func__, n_vocab);
    }

    vocab.n_vocab = sense_voice.hparams.n_vocab;


    {
        // iOS 键盘扩展硬内存红线约 177 MiB：强制使用只读 mmap 映射权重页（洁净文件页不计入 phys_footprint）
        int fd = open(path_model, O_RDONLY);
        if (fd < 0) {
            SENSE_VOICE_LOG_ERROR("%s: failed to open %s for mmap\n", __func__, path_model);
            return false;
        }
        struct stat st{};
        if (fstat(fd, &st) != 0 || st.st_size <= 0) {
            close(fd);
            SENSE_VOICE_LOG_ERROR("%s: fstat failed for %s\n", __func__, path_model);
            return false;
        }
        const size_t file_size = static_cast<size_t>(st.st_size);
        void *mapped = mmap(nullptr, file_size, PROT_READ, MAP_SHARED, fd, 0);
        close(fd);
        if (mapped == MAP_FAILED) {
            SENSE_VOICE_LOG_ERROR("%s: mmap failed for %s\n", __func__, path_model);
            return false;
        }

        sctx.model.mmap_addr = mapped;
        sctx.model.mmap_size = file_size;
        sctx.model.buffer = ggml_backend_cpu_buffer_from_ptr(mapped, file_size);
        if (!sctx.model.buffer) {
            munmap(mapped, file_size);
            sctx.model.mmap_addr = nullptr;
            sctx.model.mmap_size = 0;
            SENSE_VOICE_LOG_ERROR("%s: failed to create mmap backend buffer\n", __func__);
            return false;
        }

        const int64_t n_tensors = gguf_get_n_tensors(gguf_ctx);
        const size_t data_offset = gguf_get_data_offset(gguf_ctx);
        for (int64_t i = 0; i < n_tensors; ++i) {
            const std::string name = gguf_get_tensor_name(gguf_ctx, i);
            struct ggml_tensor *cur = ggml_get_tensor(sctx.model.ctx, name.c_str());
            if (!cur) {
                SENSE_VOICE_LOG_ERROR("%s: missing tensor %s\n", __func__, name.c_str());
                return false;
            }
            const size_t offset = data_offset + gguf_get_tensor_offset(gguf_ctx, i);
            const size_t nbytes = ggml_nbytes(cur);
            if (offset > file_size || nbytes > file_size - offset) {
                SENSE_VOICE_LOG_ERROR("%s: tensor %s out of file bounds\n", __func__, name.c_str());
                return false;
            }
            sense_voice.tensors[name] = cur;
            cur->buffer = sctx.model.buffer;
            cur->data = static_cast<uint8_t *>(mapped) + offset;
        }
        ggml_backend_buffer_set_usage(sctx.model.buffer, GGML_BACKEND_BUFFER_USAGE_WEIGHTS);
        gguf_guard.release();
    }

    {
        // build model
        vad_model.model = new struct silero_vad;
        vad_model.model->encoders_layer = std::vector<silero_vad_encoder_layer>(hparams.n_vad_encoder_layers);

        sense_voice.vad_model = vad_model.model;
        sense_voice.model = new struct sense_voice;
        sense_voice.model->encoder = new struct sense_voice_encoder;
        sense_voice.model->encoder->encoders_layer = std::vector<sense_voice_layer_encoder>(hparams.n_encoder_layers - 1);
        sense_voice.model->encoder->tp_encoders_layer = std::vector<sense_voice_layer_encoder>(hparams.n_tp_encoder_layers);

        // load vad model
        {
            vad_model.model->stft.forward_basis_buffer = sense_voice.tensors["_model.stft.forward_basis_buffer.weight"];
            for (int i = 0; i < hparams.n_vad_encoder_layers; i++) {
                vad_model.model->encoders_layer[i].reparam_conv_w = sense_voice.tensors["_model.encoder." + std::to_string(i) + ".reparam_conv.weight"];
                vad_model.model->encoders_layer[i].reparam_conv_b = sense_voice.tensors["_model.encoder." + std::to_string(i) + ".reparam_conv.bias"];
            }
            vad_model.model->decoder.lstm_weight_ih = sense_voice.tensors["_model.decoder.rnn.weight_ih"];
            vad_model.model->decoder.lstm_weight_hh = sense_voice.tensors["_model.decoder.rnn.weight_hh"];
            vad_model.model->decoder.lstm_bias_ih = sense_voice.tensors["_model.decoder.rnn.bias_ih"];
            vad_model.model->decoder.lstm_bias_hh = sense_voice.tensors["_model.decoder.rnn.bias_hh"];
            vad_model.model->decoder.decoder_conv_w = sense_voice.tensors["_model.decoder.decoder.2.weight"];
            vad_model.model->decoder.decoder_conv_b = sense_voice.tensors["_model.decoder.decoder.2.bias"];
        }

        // load encoder weights, multi layers of EncoderLayerSANM
        {
            sense_voice.model->embedding = sense_voice.tensors["embed.weight"];
            std::vector<sense_voice_layer_encoder> tmp_encoder0;
            tmp_encoder0.push_back(sense_voice.model->encoder->encoder0);
            set_sense_voice_encoder_layer_sanm(tmp_encoder0, sense_voice.tensors, 1, "encoders0");
            sense_voice.model->encoder->encoder0 = tmp_encoder0[0];
            set_sense_voice_encoder_layer_sanm(sense_voice.model->encoder->encoders_layer, sense_voice.tensors, hparams.n_encoder_layers - 1, "encoders");
            set_sense_voice_encoder_layer_sanm(sense_voice.model->encoder->tp_encoders_layer, sense_voice.tensors, hparams.n_tp_encoder_layers, "tp_encoders");

            sense_voice.model->encoder->e_after_norm_w = sense_voice.tensors["encoder.after_norm.weight"];
            sense_voice.model->encoder->e_after_norm_b = sense_voice.tensors["encoder.after_norm.bias"];

            sense_voice.model->encoder->e_tp_norm_w = sense_voice.tensors["encoder.tp_norm.weight"];
            sense_voice.model->encoder->e_tp_norm_b = sense_voice.tensors["encoder.tp_norm.bias"];

            sense_voice.model->ctc_out_linear_weight = sense_voice.tensors["ctc.ctc_lo.weight"];
            sense_voice.model->ctc_out_linear_bias = sense_voice.tensors["ctc.ctc_lo.bias"];
            if (!sense_voice.model->embedding ||
                !sense_voice.model->encoder->e_after_norm_w ||
                !sense_voice.model->encoder->e_after_norm_b ||
                !sense_voice.model->encoder->e_tp_norm_w ||
                !sense_voice.model->encoder->e_tp_norm_b ||
                !sense_voice.model->ctc_out_linear_weight ||
                !sense_voice.model->ctc_out_linear_bias) {
                SENSE_VOICE_LOG_ERROR("%s: missing required SenseVoice core tensors\n", __func__);
                return false;
            }
        }
    }


    // decoder layers
    if (sense_voice.model_type == "SenseVoiceLarge") {
    }

    sctx.t_load_ms = ggml_time_ms() - t_start_ms;
    SENSE_VOICE_LOG_INFO("%s: load %s takes %f second \n", __func__, sense_voice.model_type.c_str(),
                         sctx.t_load_ms * 1.0 / 1000);
    return true;
}

struct sense_voice_context *sense_voice_init_with_params_no_state(
        const char *path_model, sense_voice_context_params params) {
    ggml_time_init();

    SENSE_VOICE_LOG_INFO("%s: use gpu    = %d\n", __func__, params.use_gpu);
    SENSE_VOICE_LOG_INFO("%s: flash attn = %d\n", __func__, params.flash_attn);
    SENSE_VOICE_LOG_INFO("%s: gpu_device = %d\n", __func__, params.gpu_device);
    SENSE_VOICE_LOG_INFO("%s: devices    = %zu\n", __func__, ggml_backend_dev_count());
    SENSE_VOICE_LOG_INFO("%s: backends   = %zu\n", __func__, ggml_backend_reg_count());

    auto *ctx = new struct sense_voice_context;

    ctx->params = params;

    if (!sense_voice_model_load(path_model, *ctx)) {
        SENSE_VOICE_LOG_ERROR("%s: failed to load model\n", __func__);
        sense_voice_free(ctx);
        return nullptr;
    }

    return ctx;
}


struct sense_voice_context *sense_voice_small_init_from_file_with_params_no_state(const char *path_model, struct sense_voice_context_params params) {
    SENSE_VOICE_LOG_INFO("%s: loading model from '%s'\n", __func__, path_model);


    auto ctx = sense_voice_init_with_params_no_state(path_model, params);

    if (ctx) {
        ctx->path_model = path_model;
    }

    return ctx;
}

static std::vector<ggml_backend_t> sense_voice_backend_init(
        const sense_voice_context_params &params) {
    std::vector<ggml_backend_t> result;

    ggml_backend_t backend_gpu = sense_voice_backend_init_gpu(params);

    if (backend_gpu) {
        result.push_back(backend_gpu);
    }

    for (size_t i = 0; i < ggml_backend_dev_count(); ++i) {
        ggml_backend_dev_t dev = ggml_backend_dev_get(i);
        if (ggml_backend_dev_type(dev) == GGML_BACKEND_DEVICE_TYPE_ACCEL || ggml_backend_dev_type(dev) == GGML_BACKEND_DEVICE_TYPE_CPU) {
            SENSE_VOICE_LOG_INFO("%s: using %s backend\n", __func__, ggml_backend_dev_name(dev));
            ggml_backend_t backend = ggml_backend_dev_init(dev, nullptr);
            if (!backend) {
                SENSE_VOICE_LOG_ERROR("%s: failed to initialize %s backend\n", __func__, ggml_backend_dev_name(dev));
                continue;
            }
            result.push_back(backend);
        }
    }

    GGML_UNUSED(params);

    return result;
}

static bool sense_voice_kv_cache_init(
        struct sense_voice_kv_cache &cache,
        ggml_backend_t backend,
        ggml_type wtype,
        int64_t n_text_state,
        int64_t n_text_layer,
        int n_ctx) {
    const int64_t n_mem = n_text_layer * n_ctx;
    const int64_t n_elements = n_text_state * n_mem;

    struct ggml_init_params params = {
            /*.mem_size   =*/2 * ggml_tensor_overhead(),
            /*.mem_buffer =*/nullptr,
            /*.no_alloc   =*/true,
    };

    cache.head = 0;
    cache.size = n_ctx;

    cache.cells.clear();
    cache.cells.resize(n_ctx);

    cache.ctx = ggml_init(params);

    if (!cache.ctx) {
        SENSE_VOICE_LOG_ERROR("%s: failed to allocate memory for the kv cache context\n", __func__);
        return false;
    }

    cache.k = ggml_new_tensor_1d(cache.ctx, wtype, n_elements);
    cache.v = ggml_new_tensor_1d(cache.ctx, wtype, n_elements);

    cache.buffer = ggml_backend_alloc_ctx_tensors(cache.ctx, backend);
    if (!cache.buffer) {
        SENSE_VOICE_LOG_ERROR("%s: failed to allocate memory for the kv cache\n", __func__);
        return false;
    }

    ggml_backend_buffer_clear(cache.buffer, 0);

    return true;
}

static void sense_voice_kv_cache_free(struct sense_voice_kv_cache &cache) {
    ggml_free(cache.ctx);
    ggml_backend_buffer_free(cache.buffer);
    cache.ctx = nullptr;
}

// measure the memory usage of a graph and prepare the allocr's internal data
// buffer
static bool sense_voice_sched_graph_init(
        struct sense_voice_sched &allocr, std::vector<ggml_backend_t> backends,
        std::function<struct ggml_cgraph *()> &&get_graph) {
    auto &sched = allocr.sched;
    auto &meta = allocr.meta;

    sched = ggml_backend_sched_new(backends.data(), nullptr, static_cast<int>(backends.size()), SENSE_VOICE_MAX_NODES, false, true);

    meta.resize(ggml_tensor_overhead() * SENSE_VOICE_MAX_NODES +
                ggml_graph_overhead());

    // since there are dependencies between the different graphs,
    // we need to allocate them instead of only reserving to get the correct compute buffer size
    if (!ggml_backend_sched_alloc_graph(sched, get_graph())) {
        // failed to allocate the compute buffer
        SENSE_VOICE_LOG_ERROR("%s: failed to allocate the compute buffer\n", __func__);
        return false;
    }
    ggml_backend_sched_reset(sched);

    return true;
}

void sense_voice_free_state(struct sense_voice_state *state) {
    if (state) {
        sense_voice_kv_cache_free(state->kv_pad);
        {

            {
                ggml_free(state->feature.ctx);
                ggml_free(state->vad_ctx);
                ggml_backend_buffer_free(state->feature.buffer);
                ggml_backend_buffer_free(state->vad_lstm_hidden_state_buffer);
                ggml_backend_buffer_free(state->vad_lstm_context_buffer);
                state->feature.ctx = nullptr;
                state->feature.tensor = nullptr;
                state->feature.buffer = nullptr;
            }

            state->encoder_out = nullptr;
        }

#ifdef SENSE_VOICE_USE_COREML
        if (state->ctx_coreml != nullptr) {
            sense_voice_coreml_free(state->ctx_coreml);
            state->ctx_coreml = nullptr;
        }
#endif

#ifdef SENSE_VOICE_USE_OPENVINO
        if (state->ctx_openvino != nullptr) {
            sense_voice_openvino_free(state->ctx_openvino);
            state->ctx_openvino = nullptr;
        }
#endif

        ggml_backend_sched_free(state->sched_encode.sched);
        ggml_backend_sched_free(state->sched_decode.sched);

        for (auto &backend: state->backends) {
            ggml_backend_free(backend);
        }
        delete state;
    }
}

static size_t sense_voice_sched_size(struct sense_voice_sched &sched) {
    size_t size = sched.meta.size();
    for (int i = 0; i < ggml_backend_sched_get_n_backends(sched.sched); ++i) {
        ggml_backend_t backend = ggml_backend_sched_get_backend(sched.sched, i);
        size += ggml_backend_sched_get_buffer_size(sched.sched, backend);
    }
    return size;
}

struct sense_voice_state *sense_voice_init_state(sense_voice_context *ctx) {
    ctx->state = new sense_voice_state;
    auto state = ctx->state;
    state->backends = sense_voice_backend_init(ctx->params);
    if (state->backends.empty()) {
        SENSE_VOICE_LOG_ERROR("%s: sense_voice_backend_init() failed\n", __func__);
        sense_voice_free_state(state);
        return nullptr;
    }

    // 只有 flash attention 的编码图用得到这一块（约 3.7 MB），关着时不分配
    if (ctx->params.flash_attn) {
        if (!sense_voice_kv_cache_init(state->kv_pad, state->backends[0], ctx->itype,
                                       ctx->model.hparams.n_encoder_hidden_state,
                                       1,
                                       GGML_PAD(ctx->model.hparams.n_audio_ctx, 256))) {
            SENSE_VOICE_LOG_ERROR("%s: sense_voice_kv_cache_init() failed for self-attention cache\n", __func__);
            sense_voice_free_state(state);
            return nullptr;
        }

        const size_t memory_size = ggml_nbytes(state->kv_pad.k) + ggml_nbytes(state->kv_pad.v);
        SENSE_VOICE_LOG_INFO("%s: kv pad  size  = %7.2f MB\n", __func__, memory_size / 1e6);
    }

    // set input
    {
        // init features
        state->feature.n_len = SENSE_VOICE_CHUNK_SIZE;
        state->feature.ctx = ggml_init({ggml_tensor_overhead(), nullptr, true});
        state->feature.tensor = ggml_new_tensor_2d(state->feature.ctx,
                                                   GGML_TYPE_F32,
                                                   SENSE_VOICE_FEATURES_DIM,
                                                   state->feature.n_len);
    }


    // state->logits_id.reserve(ctx->model.hparams.n_vocab);

    // 不分配 Silero VAD 计算图（约 3.1 MiB）：短句直出 + 能量谷底分段已由 Swift 侧处理，
    // 既避免 Silero VAD 切掉字头，又省下键盘扩展珍贵的物理内存。

    // encoder allocator
    {
        bool ok = sense_voice_sched_graph_init(
                state->sched_encode, state->backends,
                [&]() { return sense_voice_build_graph_encoder(*ctx, *state); });

        if (!ok) {
            SENSE_VOICE_LOG_ERROR("%s: failed to init encode allocator\n", __func__);
            sense_voice_free_state(state);
            return nullptr;
        }

        SENSE_VOICE_LOG_INFO("%s: compute buffer (encoder)   = %7.2f MB\n", __func__,
                             sense_voice_sched_size(state->sched_encode) / 1e6);
    }


    {
        bool ok = sense_voice_sched_graph_init(
                state->sched_decode, state->backends,
                [&]() { return sense_voice_build_graph_ctc_decoder(*ctx, *state); });

        if (!ok) {
            SENSE_VOICE_LOG_ERROR("%s: failed to init encode allocator\n", __func__);
            sense_voice_free_state(state);
            return nullptr;
        }

        SENSE_VOICE_LOG_INFO("%s: compute buffer (decoder)   = %7.2f MB\n", __func__,
                             sense_voice_sched_size(state->sched_decode) / 1e6);
    }

    return state;
}

//  500 -> 00:05.000
// 6000 -> 01:00.000
[[maybe_unused]] static std::string to_timestamp(int64_t t, bool comma = false) {
    int64_t msec = t * 10;
    int64_t hr = msec / (1000 * 60 * 60);
    msec = msec - hr * (1000 * 60 * 60);
    int64_t min = msec / (1000 * 60);
    msec = msec - min * (1000 * 60);
    int64_t sec = msec / 1000;
    msec = msec - sec * 1000;

    char buf[32];
    snprintf(buf, sizeof(buf), "%02d:%02d:%02d%s%03d", (int) hr, (int) min, (int) sec, comma ? "," : ".", (int) msec);

    return std::string(buf);
}

void sense_voice_free(struct sense_voice_context *ctx) {
    if (!ctx) return;
    sense_voice_free_state(ctx->state);
    ctx->state = nullptr;

    if (ctx->model.buffer) {
        ggml_backend_buffer_free(ctx->model.buffer);
        ctx->model.buffer = nullptr;
    }
    if (ctx->vad_model.buffer) {
        ggml_backend_buffer_free(ctx->vad_model.buffer);
        ctx->vad_model.buffer = nullptr;
    }
    if (ctx->model.mmap_addr && ctx->model.mmap_size > 0) {
        munmap(ctx->model.mmap_addr, ctx->model.mmap_size);
        ctx->model.mmap_addr = nullptr;
        ctx->model.mmap_size = 0;
    }
    if (ctx->model.ctx) {
        ggml_free(ctx->model.ctx);
        ctx->model.ctx = nullptr;
    }
    if (ctx->model.model) {
        delete ctx->model.model->encoder;
        ctx->model.model->encoder = nullptr;
        delete ctx->model.model;
        ctx->model.model = nullptr;
    }
    if (ctx->vad_model.model) {
        delete ctx->vad_model.model;
        ctx->vad_model.model = nullptr;
    }
    delete ctx;
}

struct sense_voice_context *sense_voice_small_init_from_file_with_params(const char *path_model, struct sense_voice_context_params params) {
    sense_voice_context *ctx = sense_voice_small_init_from_file_with_params_no_state(path_model, params);
    if (!ctx) {
        return nullptr;
    }

    ctx->state = sense_voice_init_state(ctx);
    if (!ctx->state) {
        sense_voice_free(ctx);
        return nullptr;
    }

    return ctx;
}


int sense_voice_pcm_to_feature_with_state(struct sense_voice_context *ctx,
                                          struct sense_voice_state *state,
                                          std::vector<double> &pcmf32,
                                          bool /*debug*/,
                                          int n_threads) {
    const int64_t t_start_us = ggml_time_us();

    struct sense_voice_cmvn cmvn;
    cmvn.cmvn_means = std::vector<float>(CMVN_MEANS, CMVN_MEANS + cmvn_length);
    cmvn.cmvn_vars = std::vector<float>(CMVN_VARS, CMVN_VARS + cmvn_length);
    if (!fbank_lfr_cmvn_feature(pcmf32, static_cast<int>(pcmf32.size()),
                                state->feature.frame_size,
                                state->feature.frame_step,
                                state->feature.n_mel,
                                n_threads, false, cmvn, state->feature) ||
        state->feature.data.empty()) {
        return -1;
    }

    state->t_feature_us = ggml_time_us() - t_start_us;

    // set input
    {
        // 释放之前的资源以防止内存泄漏
        if (state->feature.ctx) {
            ggml_free(state->feature.ctx);
            state->feature.ctx = nullptr;
        }
        if (state->feature.buffer) {
            ggml_backend_buffer_free(state->feature.buffer);
            state->feature.buffer = nullptr;
        }
        state->feature.tensor = nullptr;
        
        // init features
        state->feature.n_len = static_cast<int>(state->feature.data.size() / (state->feature.n_mel * state->feature.lfr_m));
        state->feature.ctx = ggml_init({ggml_tensor_overhead(), nullptr, true});
        state->feature.tensor = ggml_new_tensor_2d(state->feature.ctx,
                                                   GGML_TYPE_F32,
                                                   state->feature.lfr_m * state->feature.n_mel,
                                                   state->feature.n_len);
        state->feature.buffer = ggml_backend_alloc_buffer(state->backends[0],
                                                          ggml_nbytes(state->feature.tensor) + ggml_backend_get_alignment(state->backends[0]));
        auto alloc = ggml_tallocr_new(state->feature.buffer);
        ggml_tallocr_alloc(&alloc, state->feature.tensor);

        auto &feature = state->feature.tensor;

        assert(state->feature.n_mel == ctx->model.hparams.n_mels);

        ggml_backend_tensor_set(feature, state->feature.data.data(), 0,
                                ggml_nbytes(feature));

        //        state->feature.tensor = ggml_transpose(state->feature.ctx, state->feature.tensor);
    }
    SENSE_VOICE_LOG_DEBUG("%s: calculate fbank and cmvn takes %.3f ms\n", __func__,
                          state->t_feature_us / 1000.0);
    return 0;
}

int sense_voice_full_with_state(
        struct sense_voice_context *ctx,
        struct sense_voice_state *state,
        struct sense_voice_full_params params,
        std::vector<double> pcmf32,
        int n_samples) {
    // compute features (fbank + cmvn)
    if (n_samples <= 0) {
        return -1;
    }
    if (sense_voice_pcm_to_feature_with_state(ctx, state, pcmf32, params.debug_mode, params.n_threads) != 0) {
        return -1;
    }
    // initialize the decoders
    int n_decoders = 1;

    switch (params.strategy) {
        case SENSE_VOICE_SAMPLING_GREEDY: {
            n_decoders = params.greedy.best_of;
        } break;
        case SENSE_VOICE_SAMPLING_BEAM_SEARCH: {
            n_decoders = std::max(params.greedy.best_of, params.beam_search.beam_size);
        } break;
    };

    if (n_decoders > SENSE_VOICE_MAX_DECODERS) {
        SENSE_VOICE_LOG_ERROR("%s: too many decoders requested (%d), max = %d\n", __func__, n_decoders, SENSE_VOICE_MAX_DECODERS);
        return -4;
    }

    // overwrite audio_ctx, max allowed is hparams.n_audio_ctx
    if (params.audio_ctx > ctx->model.hparams.n_audio_ctx) {
        SENSE_VOICE_LOG_ERROR("%s: audio_ctx is larger than the maximum allowed (%d > %d)\n", __func__, params.audio_ctx, ctx->model.hparams.n_audio_ctx);
        return -5;
    }
    state->exp_n_audio_ctx = params.audio_ctx;

    // encode audio features starting at offset seek
    if (!sense_voice_encode_internal(*ctx, *state, params.n_threads)) {
        SENSE_VOICE_LOG_ERROR("%s: failed to encode\n", __func__);
        return -6;
    }
    // encode audio features starting at offset seek
    if (!sense_voice_decode_internal(*ctx, *state, params.n_threads)) {
        SENSE_VOICE_LOG_ERROR("%s: failed to decode\n", __func__);
        return -6;
    }

    SENSE_VOICE_LOG_DEBUG("\n%s: decoder audio use %f s, rtf is %f. \n\n",
                          __func__,
                          (state->t_encode_us + state->t_decode_us) / 1e6,
                          (state->t_encode_us + state->t_decode_us) / (1e6 * state->duration));

    return 0;
}

int sense_voice_full_parallel(struct sense_voice_context *ctx,
                              sense_voice_full_params &params,
                              std::vector<double> &pcmf32,
                              int n_samples,
                              int /*n_processors*/) {
    return sense_voice_full_with_state(ctx, ctx->state, params, pcmf32, n_samples);
}

void sense_voice_print_output(struct sense_voice_context *ctx, bool need_prefix, bool /*use_itn*/, bool refresh_self) {
    for (size_t i = (need_prefix ? 0 : 4); i < ctx->state->ids.size(); i++) {
        int id = ctx->state->ids[i];
        if (i > 0 && ctx->state->ids[i - 1] == ctx->state->ids[i])
            continue;
        if (id)
            printf("%s", ctx->vocab.id_to_token[id].c_str());
    }
    if (!refresh_self) printf("\n");
}

int sense_voice_batch_pcm_to_feature_with_state(struct sense_voice_context *ctx,
                                                struct sense_voice_state *state,
                                                bool /*debug*/,
                                                int n_threads) {
    const int64_t t_start_us = ggml_time_us();
    struct sense_voice_cmvn cmvn;
    cmvn.cmvn_means = std::vector<float>(CMVN_MEANS, CMVN_MEANS + cmvn_length);
    cmvn.cmvn_vars = std::vector<float>(CMVN_VARS, CMVN_VARS + cmvn_length);
    state->feature.input_data.clear();
    size_t max_len = 0;
    for (size_t segmentID: state->segmentIDs)
        max_len = std::max(max_len, state->result_all[segmentID].samples.size());
    for (size_t segmentID: state->segmentIDs)
    {
        std::vector<float>& pcmf32 = state->result_all[segmentID].samples;
        if(pcmf32.size() < max_len) {
            pcmf32.insert(pcmf32.end(), max_len - pcmf32.size(), 0);
        }
        // 这里实际上可以const。
        fbank_lfr_cmvn_feature(pcmf32, static_cast<int>(pcmf32.size()),
                               state->feature.frame_size,
                               state->feature.frame_step,
                               state->feature.n_mel,
                               n_threads, false, cmvn, state->feature);
        state->feature.input_data.insert(state->feature.input_data.end(), state->feature.data.begin(), state->feature.data.end());
    }

    state->t_feature_us += ggml_time_us() - t_start_us;

    // set input
    {
        // 释放之前的资源以防止内存泄漏
        if (state->feature.ctx) {
            ggml_free(state->feature.ctx);
            state->feature.ctx = nullptr;
        }
        if (state->feature.buffer) {
            ggml_backend_buffer_free(state->feature.buffer);
            state->feature.buffer = nullptr;
        }
        state->feature.tensor = nullptr;
        
        // init features
        state->feature.n_len = static_cast<int>(state->feature.data.size() / (state->feature.n_mel * state->feature.lfr_m));
        state->feature.ctx = ggml_init({ggml_tensor_overhead(), nullptr, true});
        state->feature.tensor = ggml_new_tensor_3d(state->feature.ctx,
                                                   GGML_TYPE_F32,
                                                   state->feature.lfr_m * state->feature.n_mel,
                                                   state->feature.n_len,
                                                   state->segmentIDs.size());// Batch size
        state->feature.buffer = ggml_backend_alloc_buffer(state->backends[0],
                                                          ggml_nbytes(state->feature.tensor) + ggml_backend_get_alignment(state->backends[0]));
        auto alloc = ggml_tallocr_new(state->feature.buffer);
        ggml_tallocr_alloc(&alloc, state->feature.tensor);

        auto &feature = state->feature.tensor;

        assert(state->feature.n_mel == ctx->model.hparams.n_mels);

        ggml_backend_tensor_set(feature, state->feature.input_data.data(), 0,
                                ggml_nbytes(feature));

        //        state->feature.tensor = ggml_transpose(state->feature.ctx, state->feature.tensor);
    }
    SENSE_VOICE_LOG_DEBUG("%s: calculate fbank and cmvn takes %.3f ms\n", __func__,
                          state->t_feature_us / 1000.0);
    return 0;
}

int sense_voice_batch_full(struct sense_voice_context *ctx, const sense_voice_full_params &params) {
    sense_voice_state *state = ctx->state;
    // compute features (fbank + cmvn)
    sense_voice_batch_pcm_to_feature_with_state(ctx, state, params.debug_mode, params.n_threads);
    // initialize the decoders
    int n_decoders = 1;

    switch (params.strategy) {
        case SENSE_VOICE_SAMPLING_GREEDY: {
            n_decoders = params.greedy.best_of;
        } break;
        case SENSE_VOICE_SAMPLING_BEAM_SEARCH: {
            n_decoders = std::max(params.greedy.best_of, params.beam_search.beam_size);
        } break;
    };

    if (n_decoders > SENSE_VOICE_MAX_DECODERS) {
        SENSE_VOICE_LOG_ERROR("%s: too many decoders requested (%d), max = %d\n", __func__, n_decoders, SENSE_VOICE_MAX_DECODERS);
        return -4;
    }

    // overwrite audio_ctx, max allowed is hparams.n_audio_ctx
    if (params.audio_ctx > ctx->model.hparams.n_audio_ctx) {
        SENSE_VOICE_LOG_ERROR("%s: audio_ctx is larger than the maximum allowed (%d > %d)\n", __func__, params.audio_ctx, ctx->model.hparams.n_audio_ctx);
        return -5;
    }
    state->exp_n_audio_ctx = params.audio_ctx;

    // encode audio features starting at offset seek
    if (!sense_voice_encode_internal(*ctx, *state, params.n_threads)) {
        SENSE_VOICE_LOG_ERROR("%s: failed to encode\n", __func__);
        return -6;
    }
    //
    //
    //    // encode audio features starting at offset seek
    if (!sense_voice_decode_internal(*ctx, *state, params.n_threads)) {
        SENSE_VOICE_LOG_ERROR("%s: failed to decode\n", __func__);
        return -6;
    }

    SENSE_VOICE_LOG_DEBUG("\n%s: decoder audio use %f s, rtf is %f. \n\n",
                          __func__,
                          (state->t_encode_us + state->t_decode_us) / 1e6,
                          (state->t_encode_us + state->t_decode_us) / (1e6 * state->duration));

    return 0;
}

int sense_voice_batch_pcmf(struct sense_voice_context *ctx, const sense_voice_full_params &params, std::vector<std::vector<float>> &pcmf32,
                           size_t max_batch_len, size_t max_batch_cnt,
                           bool use_prefix, bool use_itn) 
{
    // 还是要有ctx，重复生成会重复读取模型，有点耗性能
    // ctx中的参数需要在外面赋值，外面的参数形态各异，带不进来
    // pcmf32是vector<vecotr>，因此不需要split
    for(size_t segmentID = 0; segmentID < pcmf32.size(); segmentID++)
    {
        sense_voice_segment pcmf_tmp;
        pcmf_tmp.t0 = pcmf_tmp.t1 = 0;
        pcmf_tmp.samples = pcmf32[segmentID];
        ctx->state->result_all.push_back(pcmf_tmp);
    }
    size_t max_len = 0, batch_L = ctx->state->result_all.size();
    for (size_t i = 0; i < ctx->state->result_all.size(); i++) {
        if (batch_L >= ctx->state->result_all.size()) {
            batch_L = i;
            max_len = ctx->state->result_all[i].samples.size();
            ctx->state->segmentIDs.push_back(i);
            continue;// 这里可以直接推进，收拢到下一个循环处理[batch_L, i]之间的关系
        }
        max_len = std::max(max_len, ctx->state->result_all[i].samples.size());
        // 这里确保了i>batch_L
        if (max_len * (i - batch_L + 1) > max_batch_len || i - batch_L >= max_batch_cnt) {
            sense_voice_batch_full(ctx, params);
            sense_voice_batch_print_output(ctx, use_prefix, use_itn);
            batch_L = i;
            max_len = ctx->state->result_all[i].samples.size();
            ctx->state->segmentIDs.clear();
        }
        ctx->state->segmentIDs.push_back(i);
    }
    // 最后一组
    if (batch_L < ctx->state->result_all.size()) {
        // 识别全部即可
        sense_voice_batch_full(ctx, params);
        sense_voice_batch_print_output(ctx, use_prefix, use_itn);
        ctx->state->segmentIDs.clear();
        batch_L = ctx->state->result_all.size();
        max_len = 0;
    }
    return 0;
}

void sense_voice_batch_print_output(struct sense_voice_context *ctx, bool need_prefix, bool /*use_itn*/, bool refresh_self) {
    SENSE_VOICE_LOG_INFO("=======================================\n");
    SENSE_VOICE_LOG_INFO("batch size: %ld\n", ctx->state->segmentIDs.size());
    for (size_t i = 0; i < ctx->state->segmentIDs.size(); i++) {
        const size_t resultID = ctx->state->segmentIDs[i];
        const sense_voice_segment &result = ctx->state->result_all[resultID];
        printf("[%.2f-%.2f]", result.t0 * 1.0 / SENSE_VOICE_SAMPLE_RATE, result.t1 * 1.0 / SENSE_VOICE_SAMPLE_RATE);
        for (size_t j = (need_prefix ? 0 : 4); j < result.tokens.size(); j++) {
            int id = result.tokens[j];
            if (!id || (j > 0 && result.tokens[j - 1] == id))
                continue;
            printf("%s", ctx->vocab.id_to_token[id].c_str());
        }
        if (!refresh_self) printf("\n");
    }
}
