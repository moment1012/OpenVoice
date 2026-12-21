# OpenVoice 0.4.8

Copyright 2026 OpenVoice contributors

本项目自有代码使用 [Apache License 2.0](LICENSE)。第三方组件及模型分别遵循其原许可证。

## DPDFNet

CEVA / Ceva-IP，DPDFNet‑2 48 kHz HR，Apache License 2.0。附 [英文许可全文](docs/DPDFNet-Apache-2.0.txt) 和 [对应版本的模型卡](https://huggingface.co/Ceva-IP/DPDFNet/blob/3b0a4ee55df845f6afd6be7e3253cdf5dbcfe634/README.md)。

- 原始文件 [dpdfnet2_48khz_hr.onnx](https://huggingface.co/Ceva-IP/DPDFNet/blob/3b0a4ee55df845f6afd6be7e3253cdf5dbcfe634/onnx/dpdfnet2_48khz_hr.onnx) 的 SHA-256 为 `0b399f8a58dc4d70d8cd97541f5c39869406145193b957d00a03b66070944928`。本地转换源经 sherpa-onnx 获取，摘要与上述历史版本的 LFS 标识一致。
- 本项目将网络裁剪到所需的状态与掩码路径，重排矩阵，部分投影量化为 INT8，复用中间缓冲区，并在 Rust 流式管线中使用 30 ms 前瞻。B4 Focused 是本项目的处理配置名。
- 转换产物 `voice-client/src/b4/focused.bin` 的 SHA-256 为 `3e2e01fe6df12c200d31f91542ceaf23a05330009362943018e9ddb1f9b6ff7b`。用 Python 3、NumPy、ONNX 和 ONNX Runtime 运行 `sh scripts/model/check.sh /path/to/dpdfnet2_48khz_hr.onnx`，可逐字节复核。构建和运行不依赖 Python。请勿将其他图或权重直接替换进固定偏移推理器。

## 编解码与其他依赖

Opus 通过 opus1 0.3.0 实现。原始版权、许可条件与免责声明见 voice-client/Opus-COPYING.txt。二进制包收录 third-party/DEPENDENCIES.tsv 和上游附带的许可文件，包含构建、测试及可选依赖的超集。源码包提供 scripts/notices.py 用于从 Cargo 缓存重新提取。视频通过 Windows Media Foundation 和系统驱动处理。未附第三方音频素材、测试录音或显卡驱动。
