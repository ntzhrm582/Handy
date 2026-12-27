//! What the tray menu and its notices say.

#[derive(Debug, Clone, Copy)]
pub struct TrayStrings {
    pub settings: &'static str,
    pub copy_last_transcript: &'static str,
    pub cancel: &'static str,
    pub quit: &'static str,
    pub transcription_failed_title: &'static str,
    pub paste_failed_title: &'static str,
    pub paste_blocked_elevated_title: &'static str,
    pub no_input_device_title: &'static str,
    pub microphone_silent_title: &'static str,
    pub mic_permission_denied_title: &'static str,
    pub recording_failed_title: &'static str,
    pub no_api_key_title: &'static str,
    pub no_local_model_title: &'static str,
    pub file_transcription_failed_title: &'static str,
}

pub const TRAY_STRINGS: TrayStrings = TrayStrings {
    settings: "打开",
    copy_last_transcript: "复制上一条",
    cancel: "取消",
    quit: "退出",
    transcription_failed_title: "识别失败",
    paste_failed_title: "没能粘贴",
    paste_blocked_elevated_title: "无法粘贴到管理员程序",
    no_input_device_title: "没找到麦克风",
    microphone_silent_title: "麦克风没有声音",
    mic_permission_denied_title: "麦克风被禁用",
    recording_failed_title: "录音没能开始",
    no_api_key_title: "还没填 API Key",
    no_local_model_title: "本地模型还没下载",
    file_transcription_failed_title: "重试失败",
};
