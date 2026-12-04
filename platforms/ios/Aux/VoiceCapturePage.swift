import Foundation

/// 隐藏 WKWebView 加载的内联音频采集页。
///
/// 严格设置 `default-src 'none'; script-src 'unsafe-inline'` CSP，确保全程零网络请求；
/// 通过标准 `getUserMedia` + `AudioContext` 采集单声道 Int16 PCM 帧并回传给原生端侧语音识别管线。
enum VoiceCapturePage {
    static let originHost = "aipinyin.local"
    static let baseURL = URL(string: "https://aipinyin.local/")!

    static let html = """
    <!doctype html>
    <html>
    <head>
    <meta charset="utf-8">
    <meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'">
    </head>
    <body>
    <script>
    (function() {
      const post = (m) => {
        try {
          window.webkit.messageHandlers.voice.postMessage(m);
        } catch (_) {}
      };

      let stream = null;
      let ctx = null;
      let source = null;
      let processor = null;
      let wakeLock = null;
      let active = false;

      async function acquireWakeLock() {
        if (!active || wakeLock) return;
        try {
          if (navigator.wakeLock && navigator.wakeLock.request) {
            const sentinel = await navigator.wakeLock.request('screen');
            if (!active) {
              try { await sentinel.release(); } catch (_) {}
              return;
            }
            wakeLock = sentinel;
            sentinel.addEventListener('release', () => {
              if (wakeLock === sentinel) wakeLock = null;
            });
          }
        } catch (_) {}
      }

      function releaseWakeLock() {
        if (!wakeLock) return;
        const holding = wakeLock;
        wakeLock = null;
        try { holding.release().catch(() => {}); } catch (_) {}
      }

      document.addEventListener('visibilitychange', () => {
        if (active && document.visibilityState === 'visible') {
          acquireWakeLock();
        }
      });

      function encodeBase64(bytes) {
        const chunkSize = 0x8000;
        let binary = '';
        for (let i = 0; i < bytes.length; i += chunkSize) {
          const slice = bytes.subarray(i, i + chunkSize);
          binary += String.fromCharCode.apply(null, slice);
        }
        return btoa(binary);
      }

      function cleanup() {
        active = false;
        releaseWakeLock();
        if (processor) {
          try { processor.onaudioprocess = null; } catch (_) {}
          try { processor.disconnect(); } catch (_) {}
          processor = null;
        }
        if (source) {
          try { source.disconnect(); } catch (_) {}
          source = null;
        }
        if (stream) {
          try { stream.getTracks().forEach((t) => t.stop()); } catch (_) {}
          stream = null;
        }
        if (ctx) {
          const closing = ctx;
          ctx = null;
          try { closing.close().catch(() => {}); } catch (_) {}
        }
      }

      window.__aipyStop = function() {
        cleanup();
        post({ t: 'stopped' });
      };

      window.__aipyStart = async function() {
        cleanup();
        try {
          if (!navigator.mediaDevices || !navigator.mediaDevices.getUserMedia) {
            throw { name: 'NotSupportedError', message: 'mediaDevices.getUserMedia unavailable' };
          }
          stream = await navigator.mediaDevices.getUserMedia({
            audio: {
              channelCount: 1,
              echoCancellation: true,
              noiseSuppression: true,
              autoGainControl: true
            },
            video: false
          });
          stream.getAudioTracks().forEach((t) => {
            t.onended = function() {
              if (active) {
                cleanup();
                post({ t: 'ended' });
              }
            };
          });
          const AudioCtx = window.AudioContext || window.webkitAudioContext;
          ctx = new AudioCtx();
          if (ctx.state !== 'running') {
            await ctx.resume();
          }
          source = ctx.createMediaStreamSource(stream);
          processor = ctx.createScriptProcessor(2048, 1, 1);
          active = true;
          acquireWakeLock();
          processor.onaudioprocess = function(e) {
            if (!active || !ctx) return;
            const input = e.inputBuffer.getChannelData(0);
            const len = input.length;
            const pcm = new Int16Array(len);
            let sumSq = 0;
            for (let i = 0; i < len; i++) {
              let s = input[i];
              if (s > 1) s = 1;
              else if (s < -1) s = -1;
              sumSq += s * s;
              pcm[i] = s < 0 ? Math.round(s * 0x8000) : Math.round(s * 0x7FFF);
            }
            const rms = len > 0 ? Math.sqrt(sumSq / len) : 0;
            const b64 = encodeBase64(new Uint8Array(pcm.buffer));
            post({ t: 'pcm', d: b64, r: ctx.sampleRate, l: rms });
          };
          source.connect(processor);
          processor.connect(ctx.destination);
          post({ t: 'started', rate: ctx.sampleRate });
        } catch (err) {
          cleanup();
          post({
            t: 'error',
            name: (err && err.name) ? String(err.name) : 'Error',
            msg: (err && err.message) ? String(err.message) : String(err)
          });
        }
      };

      post({ t: 'ready' });
    })();
    </script>
    </body>
    </html>
    """
}
