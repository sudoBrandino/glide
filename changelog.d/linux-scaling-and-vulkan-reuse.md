### Changed

- **Linux host:** multi-threads RGB-to-YUV scaling (`swscale`), cutting scaled 4K frame conversion time by ~4–7× on multi-core CPUs.
- **Linux viewer:** reuses the verified hardware decoder device context (Vulkan/NVDEC/VA-API) from startup probing instead of re-initializing it on first connect, avoiding initial frame queue overflows; `--viewer --bench` now benchmarks the detected hardware decoder on Linux.
