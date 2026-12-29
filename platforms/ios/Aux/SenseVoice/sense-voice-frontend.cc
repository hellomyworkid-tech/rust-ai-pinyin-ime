// Copyright  2024  lovemefan
// Created by lovemefan on 2023/10/3.
//

#include "sense-voice-frontend.h"
#include <algorithm>
#include <cassert>
#include "ThreadPool.h"
#include "log-mel-filter-bank.h"

#define M_2PI 6.283185307179586476925286766559005
#define SIN_COS_N_COUNT 512

// see fftsg.cc
void rdft(int n, int isgn, double *a, int *ip, double *w);

static void rfft(std::vector<double> &in, std::vector<int> &ip, std::vector<double> &w) {
  int n = static_cast<int>(in.size());
  rdft(n, 1, in.data(), ip.data(), w.data());
}

inline int round_to_nearest_power_two(int n) {
  // copied from kaldi/src/base/kaldi-math.cc
  n--;
  n |= n >> 1;
  n |= n >> 2;
  n |= n >> 4;
  n |= n >> 8;
  n |= n >> 16;
  return n + 1;
}

static bool hamming_window(int length, bool periodic,
                           std::vector<double> &output) {
  if (output.size() < static_cast<size_t>(length)) {
    output.resize(length);
  }
  int offset = -1;
  if (periodic) {
    offset = 0;
  }
  for (int i = 0; i < length; i++) {
    output[i] = 0.54 - 0.46 * cosf((M_2PI * i) / (length + offset));
  }

  return true;
}


static void fbank_feature_worker_thread(int ith,
                                        const std::vector<double> &hamming,
                                        const std::vector<double> &samples,
                                        int n_samples, int frame_size,
                                        int frame_step, int n_threads,
                                        sense_voice_feature &mel) {
  // make sure n_fft == 1 + (sense_voice_N_FFT / 2), bin_0 to bin_nyquist
  int i = ith;

  std::vector<double> window;
  const int padded_window_size = round_to_nearest_power_two(frame_size);
  window.resize(padded_window_size);
  // 每条工作线程持有独立的 FFT 工作表，彻底避免多线程首帧并发写全局 ip_/w_ 引发的数据竞争
  std::vector<int> fft_ip(2 + static_cast<size_t>(std::sqrt(padded_window_size / 2.0)), 0);
  std::vector<double> fft_w(static_cast<size_t>(padded_window_size / 2), 0.0);

  // calculate FFT only when fft_in are not all zero
  int n_fft = std::min(n_samples / frame_step + 1, mel.n_len);
  for (; i < n_fft; i += n_threads) {
    const int offset = i * frame_step;

    std::copy(samples.begin() + offset, samples.begin() + offset + frame_size,
              window.begin());

    {
        // init window default 0, initialization values may result in NaN on arm cpu.
        for (size_t k = static_cast<size_t>(frame_size); k < window.size(); k++) {
            window[k] = 0;
        }
    }
    // remove dc offset
    {
      double sum = 0;
      for (int32_t k = 0; k < frame_size; ++k) {
        sum += window[k];
      }
      double mean = sum / frame_size;
      for (int32_t k = 0; k < frame_size; ++k) {
        window[k] -= mean;
      }
    }
    // pre-emphasis
    {
      for (int32_t k = frame_size - 1; k > 0; --k) {
        window[k] -= PREEMPH_COEFF * window[k - 1];
      }
      window[0] -= PREEMPH_COEFF * window[0];
    }

    // apply Hamming window
    {
      for (int j = 0; j < frame_size; j++) {
        window[j] *= hamming[j];
      }
    }

    // FFT
    // window is input and output
    rfft(window, fft_ip, fft_w);


    // Calculate modulus^2 of complex numbers，Power Spectrum
    // Use pow(fft_out[2 * j + 0], 2) + pow(fft_out[2 * j + 1], 2) causes
    // inference quality problem? Interesting.
    for (int j = 0; j < padded_window_size / 2; j++) {
      window[j] = (window[2 * j + 0] * window[2 * j + 0] +
                   window[2 * j + 1] * window[2 * j + 1]);
    }

    // log-Mel filter bank energies aka: "fbank"
    {
      auto num_fft_bins = padded_window_size / 2;
      int n_mel = mel.n_mel;
      for (int j = 0; j < n_mel; j++) {
        double sum = 0.0;
        for (int k = 0; k < num_fft_bins; k++) {
          sum += window[k] * LogMelFilterMelArray[j * num_fft_bins + k];
        }

        sum = log(sum > 1.19e-7 ? sum : 1.19e-7);

        mel.data[i * n_mel + j] = static_cast<float>(sum);
      }
    }
  }
}

bool fbank_lfr_cmvn_feature(const std::vector<double> &samples,
                            const int n_samples, const int frame_size,
                            const int frame_step, const int n_feats,
                            const int n_threads, const bool debug,
                            sense_voice_cmvn &cmvn, sense_voice_feature &feats) {
  (void)debug;
  const int32_t n_frames_per_ms = SENSE_VOICE_SAMPLE_RATE / 1000;
  const int32_t win_samples = frame_size * n_frames_per_ms;
  const int32_t step_samples = frame_step * n_frames_per_ms;
  if (n_samples < win_samples || win_samples <= 0 || step_samples <= 0 || n_feats <= 0) {
    feats.n_len = 0;
    feats.data.clear();
    return false;
  }

  feats.n_mel = n_feats;
  feats.n_len = 1 + ((n_samples - win_samples) / step_samples);
  feats.data.assign(static_cast<size_t>(feats.n_mel) * static_cast<size_t>(feats.n_len), 0.0f);

  std::vector<double> hamming;
  hamming_window(win_samples, true, hamming);

  {
    if (n_threads > 1 && feats.n_len > 1) {
        ThreadPool pool(n_threads);
        for (int iw = 0; iw < n_threads - 1; ++iw) {
            pool.enqueue(fbank_feature_worker_thread, iw + 1, std::cref(hamming),
                         samples, n_samples, win_samples,
                         step_samples, n_threads, std::ref(feats));
        }
    }

    // main thread
    fbank_feature_worker_thread(0, hamming, samples, n_samples,
                                win_samples,
                                step_samples, n_threads, feats);
  }

  // Apply LFR (Low Frame Rate): merge lfr_m frames per window with stride lfr_n,
  // left-padding with frame 0 and right-padding with the last frame via index clamping.
  const int T_orig = feats.n_len;
  const int lfr_m = feats.lfr_m;  // 7
  const int lfr_n = feats.lfr_n;  // 6
  const int T_lfr = static_cast<int>(std::ceil(1.0 * T_orig / lfr_n));
  const int left_pad = (lfr_m - 1) / 2;
  const int feat_dim = lfr_m * n_feats;

  std::vector<float> lfr_cmvn(static_cast<size_t>(T_lfr) * static_cast<size_t>(feat_dim));
  for (int i = 0; i < T_lfr; ++i) {
    float *dst_row = lfr_cmvn.data() + static_cast<size_t>(i) * static_cast<size_t>(feat_dim);
    for (int m = 0; m < lfr_m; ++m) {
      int src_frame = i * lfr_n - left_pad + m;
      if (src_frame < 0) src_frame = 0;
      else if (src_frame >= T_orig) src_frame = T_orig - 1;
      const float *src = feats.data.data() + static_cast<size_t>(src_frame) * static_cast<size_t>(n_feats);
      const int col_offset = m * n_feats;
      for (int k = 0; k < n_feats; ++k) {
        const int j = col_offset + k;
        dst_row[j] = (src[k] + cmvn.cmvn_means[j]) * cmvn.cmvn_vars[j];
      }
    }
  }
  feats.data.swap(lfr_cmvn);
  return true;
}

bool load_wav_file(const char *filename, int32_t *sampling_rate,
                   std::vector<double> &data) {
  struct WaveHeader header {};

  std::ifstream is(filename, std::ifstream::binary);
  is.read(reinterpret_cast<char *>(&header), sizeof(header));
  if (!is) {
    std::cout << "Failed to read " << filename;
    return false;
  }

  if (!header.Validate()) {
    return false;
  }

  header.SeekToDataChunk(is);
  if (!is) {
    return false;
  }

  *sampling_rate = header.sample_rate;
  // header.subchunk2_size contains the number of bytes in the data.
  // As we assume each sample contains two bytes, so it is divided by 2 here
  auto speech_len = header.subchunk2_size / 2;
  data.resize(speech_len);

  auto speech_buff = (int16_t *)malloc(sizeof(int16_t) * speech_len);

  if (speech_buff) {
    memset(speech_buff, 0, sizeof(int16_t) * speech_len);
    is.read(reinterpret_cast<char *>(speech_buff), header.subchunk2_size);
    if (!is) {
      std::cout << "Failed to read " << filename;
      return false;
    }

//    float scale = 32768;
    float scale = 1.0;
    for (int32_t i = 0; i != speech_len; ++i) {
      data[i] = (double)speech_buff[i] / scale;
    }
    free(speech_buff);
    return true;
  } else {
    free(speech_buff);
    return false;
  }

}


// Float version of fbank_feature_worker_thread
static void fbank_feature_worker_thread_float(int ith,
                                        const std::vector<double> &hamming,
                                        const std::vector<float> &samples,
                                        int n_samples, int frame_size,
                                        int frame_step, int n_threads,
                                        sense_voice_feature &mel) {
  // make sure n_fft == 1 + (sense_voice_N_FFT / 2), bin_0 to bin_nyquist
  int i = ith;

  std::vector<double> window;
  const int padded_window_size = round_to_nearest_power_two(frame_size);
  window.resize(padded_window_size);
  // 每条工作线程持有独立的 FFT 工作表，彻底避免多线程首帧并发写全局 ip_/w_ 引发的数据竞争
  std::vector<int> fft_ip(2 + static_cast<size_t>(std::sqrt(padded_window_size / 2.0)), 0);
  std::vector<double> fft_w(static_cast<size_t>(padded_window_size / 2), 0.0);

  // calculate FFT only when fft_in are not all zero
  int n_fft = std::min(n_samples / frame_step + 1, mel.n_len);
  for (; i < n_fft; i += n_threads) {
    const int offset = i * frame_step;

    // Convert float to double for processing
    for (int j = 0; j < frame_size; j++) {
        window[j] = static_cast<double>(samples[offset + j]);
    }

    {
        // init window default 0, initialization values may result in NaN on arm cpu.
        for (size_t k = static_cast<size_t>(frame_size); k < window.size(); k++) {
            window[k] = 0;
        }
    }
    // remove dc offset
    {
      double sum = 0;
      for (int32_t k = 0; k < frame_size; ++k) {
        sum += window[k];
      }
      double mean = sum / frame_size;
      for (int32_t k = 0; k < frame_size; ++k) {
        window[k] -= mean;
      }
    }
    // pre-emphasis
    {
      for (int32_t k = frame_size - 1; k > 0; --k) {
        window[k] -= PREEMPH_COEFF * window[k - 1];
      }
      window[0] -= PREEMPH_COEFF * window[0];
    }

    // apply Hamming window
    {
      for (int j = 0; j < frame_size; j++) {
        window[j] *= hamming[j];
      }
    }

    // FFT
    // window is input and output
    rfft(window, fft_ip, fft_w);

    // Calculate modulus^2 of complex numbers，Power Spectrum
    // Use pow(fft_out[2 * j + 0], 2) + pow(fft_out[2 * j + 1], 2) causes
    // inference quality problem? Interesting.
    for (int j = 0; j < padded_window_size / 2; j++) {
      window[j] = (window[2 * j + 0] * window[2 * j + 0] +
                   window[2 * j + 1] * window[2 * j + 1]);
    }

    // log-Mel filter bank energies aka: "fbank"
    {
      auto num_fft_bins = padded_window_size / 2;
      int n_mel = mel.n_mel;
      for (int j = 0; j < n_mel; j++) {
        double sum = 0.0;
        for (int k = 0; k < num_fft_bins; k++) {
          sum += window[k] * LogMelFilterMelArray[j * num_fft_bins + k];
        }

        sum = log(sum > 1.19e-7 ? sum : 1.19e-7);

        mel.data[i * n_mel + j] = static_cast<float>(sum);
      }
    }
  }
}

// Float version of fbank_lfr_cmvn_feature
bool fbank_lfr_cmvn_feature(const std::vector<float> &samples,
                            const int n_samples, const int frame_size,
                            const int frame_step, const int n_feats,
                            const int n_threads, const bool debug,
                            sense_voice_cmvn &cmvn, sense_voice_feature &feats) {
  (void)debug;
  const int32_t n_frames_per_ms = SENSE_VOICE_SAMPLE_RATE / 1000;
  const int32_t win_samples = frame_size * n_frames_per_ms;
  const int32_t step_samples = frame_step * n_frames_per_ms;
  if (n_samples < win_samples || win_samples <= 0 || step_samples <= 0 || n_feats <= 0) {
    feats.n_len = 0;
    feats.data.clear();
    return false;
  }

  feats.n_mel = n_feats;
  feats.n_len = 1 + ((n_samples - win_samples) / step_samples);
  feats.data.assign(static_cast<size_t>(feats.n_mel) * static_cast<size_t>(feats.n_len), 0.0f);

  std::vector<double> hamming;
  hamming_window(win_samples, true, hamming);

  {
    if (n_threads > 1 && feats.n_len > 1) {
        ThreadPool pool(n_threads);
        for (int iw = 0; iw < n_threads - 1; ++iw) {
            pool.enqueue(fbank_feature_worker_thread_float, iw + 1, std::cref(hamming),
                         samples, n_samples, win_samples,
                         step_samples, n_threads, std::ref(feats));
        }
    }

    // main thread
    fbank_feature_worker_thread_float(0, hamming, samples, n_samples,
                                win_samples,
                                step_samples, n_threads, feats);
  }

  const int T_orig = feats.n_len;
  const int lfr_m = feats.lfr_m;  // 7
  const int lfr_n = feats.lfr_n;  // 6
  const int T_lfr = static_cast<int>(std::ceil(1.0 * T_orig / lfr_n));
  const int left_pad = (lfr_m - 1) / 2;
  const int feat_dim = lfr_m * n_feats;

  std::vector<float> lfr_cmvn(static_cast<size_t>(T_lfr) * static_cast<size_t>(feat_dim));
  for (int i = 0; i < T_lfr; ++i) {
    float *dst_row = lfr_cmvn.data() + static_cast<size_t>(i) * static_cast<size_t>(feat_dim);
    for (int m = 0; m < lfr_m; ++m) {
      int src_frame = i * lfr_n - left_pad + m;
      if (src_frame < 0) src_frame = 0;
      else if (src_frame >= T_orig) src_frame = T_orig - 1;
      const float *src = feats.data.data() + static_cast<size_t>(src_frame) * static_cast<size_t>(n_feats);
      const int col_offset = m * n_feats;
      for (int k = 0; k < n_feats; ++k) {
        const int j = col_offset + k;
        dst_row[j] = (src[k] + cmvn.cmvn_means[j]) * cmvn.cmvn_vars[j];
      }
    }
  }
  feats.data.swap(lfr_cmvn);
  return true;
}
