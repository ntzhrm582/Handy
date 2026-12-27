# Handy Cloud

Windows 语音输入。边说边出字，每说完一句自动打进光标所在的输入框，中英文可以混着说。

**[下载安装包](../../releases/latest)**

## 使用

1. 安装后打开，填入 [谷歌 API Key](https://aistudio.google.com/apikey)。
2. 光标放进任意输入框，按一下 `Ctrl + 空格` 开始说话，再按一下结束。正在说的话显示在光标旁边，按 `Esc` 取消。一分钟没人说话会自动结束。

识别服务可以在软件里切换：

- 谷歌 Gemini Transcribe Live 1：边说边出字，需要 API Key。
- 本地 Qwen3-ASR 1.7B：在自己电脑上运行，不联网。先下载约 2.2 GB 的模型，建议有 4 GB 以上显存的显卡。
- ElevenLabs Scribe v3：说完才出字，需要 API Key。

## 隐私

选谷歌或 ElevenLabs 时，录音会上传给它们。选本地模型时，录音不离开你的电脑。API Key、录音和文字记录只存在你的电脑上，API Key 没有加密。

## 开发

需要 [Rust](https://rustup.rs)、[Bun](https://bun.sh)、CMake 和 [Vulkan SDK](https://vulkan.lunarg.com)，环境准备见 `.github/workflows/release.yml`。

```
bun install
bun run tauri dev
```

改掉 `src-tauri/tauri.conf.json` 里的版本号并推送到 `main`，就会自动发布新版本。

## 致谢

基于 [Handy](https://github.com/cjpais/Handy) 改造，MIT 许可证。本地识别用 [transcribe.cpp](https://github.com/handy-computer/transcribe.cpp) 和 [Qwen3-ASR](https://huggingface.co/Qwen/Qwen3-ASR-1.7B)（Apache 2.0）。
