# Handy Cloud

Windows 语音输入。边说边出字，每说完一句自动打进光标所在的输入框，中英文可以混着说。

**[下载安装包](../../releases/latest)**

## 使用

1. 安装后打开，填入 [谷歌 API Key](https://aistudio.google.com/apikey)。
2. 光标放进任意输入框，按一下 `Ctrl + 空格` 开始说话，再按一下结束。正在说的话显示在光标旁边，按 `Esc` 取消。一分钟没人说话会自动结束。

识别用谷歌 Gemini Transcribe Live 1。也可以换成 ElevenLabs Scribe v3，但要说完才出字。

## 隐私

录音会上传给你选的识别服务。API Key、录音和文字记录只存在你的电脑上，API Key 没有加密。

## 开发

需要 [Rust](https://rustup.rs) 和 [Bun](https://bun.sh)。

```
bun install
bun run tauri dev
```

改掉 `src-tauri/tauri.conf.json` 里的版本号并推送到 `main`，就会自动发布新版本。

## 致谢

基于 [Handy](https://github.com/cjpais/Handy) 改造，MIT 许可证。
