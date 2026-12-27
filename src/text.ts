/** What each backend notice says: a short title, and what to do about it. */
export const NOTICES: Record<string, [title: string, help: string]> = {
  NoApiKey: ["还没填 API Key", "填好上面的 API Key 就能开始用了。"],
  NoLocalModel: ["本地模型还没下载", "在上面点“下载”，下完就能用。"],
  TranscriptionFailed: ["识别失败", "录音已保存，可以在下面的记录里重试。"],
  FileTranscriptionFailed: ["重试失败", ""],
  PasteFailed: ["没能粘贴", "文字在下面的记录里，可以手动复制。"],
  PasteBlockedElevated: [
    "无法粘贴到管理员程序",
    "这个程序以管理员身份运行。文字在下面的记录里，可以手动复制。",
  ],
  NoMicrophone: ["没找到麦克风", "请插上麦克风或耳机再试。"],
  MicrophoneSilent: ["麦克风没有声音", "请检查是否静音，或换一个麦克风。"],
  MicPermissionDenied: [
    "麦克风被禁用",
    "请在 Windows 设置里允许桌面应用使用麦克风。",
  ],
  RecordingFailed: ["录音没能开始", ""],
};

const KEYS: Record<string, string> = {
  ctrl: "Ctrl",
  shift: "Shift",
  alt: "Alt",
  super: "Win",
  win: "Win",
  space: "空格",
  enter: "回车",
  escape: "Esc",
  capslock: "Caps Lock",
};

/** `ctrl_left+space` → `["左 Ctrl", "空格"]` */
export const keycaps = (binding: string) =>
  binding.split("+").map((key) => {
    const [, base, side] = key.match(/^(.+?)(?:_(left|right))?$/) ?? [];
    const label =
      KEYS[base] ??
      (base.length <= 3
        ? base.toUpperCase()
        : base[0].toUpperCase() + base.slice(1));
    return side ? `${side === "left" ? "左" : "右"} ${label}` : label;
  });
