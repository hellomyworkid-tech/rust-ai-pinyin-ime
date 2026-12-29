# deps — 本机外部 C++ 依赖（不入库）

Windows 打包 `nova_tree_shim.dll` 需要：

- `deps/ggml/include/`：ggml 头文件（至少含 `gguf.h`、`ggml.h` 等）
- `deps/ggml/lib/`：`ggml.lib`、`ggml-base.lib`、`ggml-cpu.lib`
- `deps/nova-lm/`（可选）：星语 `tree_lm.h`；不放时回退 `..\nova-macos\nova-lm`

未放置时回退旧约定 `..\ggml\include`、`..\ggml\build\src`，也可用环境变量
`GGML_INCLUDE_DIR` / `GGML_LIB_DIR` / `NOVA_LM_DIR` 或 `NOVA_GGML_DIR`（含 `include/` 和 `lib/`）覆盖。
`scripts/build_installer.ps1` 在没有重新编出垫片时会提示是“复用旧 dll”还是“缺失”。
