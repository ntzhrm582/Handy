# Handy Cloud

Windows 语音输入。按住快捷键说话，松开后文字自动出现在光标处，中英文可以混着说。

**[下载安装包](../../releases/latest)**

## 使用

1. 安装后打开，填入 [谷歌 API Key](https://aistudio.google.com/apikey)。
2. 在任何输入框里按住 `Ctrl + 空格` 说话，松开出字。轻按一下可以一直录，再按一下结束。

识别用谷歌 Gemini Transcribe 1，也可以切换到 ElevenLabs Scribe v3。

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
