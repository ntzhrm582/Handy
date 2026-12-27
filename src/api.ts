import { invoke } from "@tauri-apps/api/core";

export type Provider = "gemini" | "elevenlabs" | "local";

export interface LocalModel {
  state: "missing" | "downloading" | "checking" | "ready";
  percent: number;
  device: string | null;
  gpu: boolean;
  error: string | null;
}

export interface Settings {
  cloud_provider: Provider;
  cloud_api_keys: Partial<Record<Provider, string>>;
  custom_words: string[];
  selected_microphone: string | null;
  launch_at_login: boolean;
  bindings: Record<string, { current_binding: string }>;
}

export interface HistoryEntry {
  id: number;
  timestamp: number;
  transcription_text: string;
}

export interface Notice {
  code: string;
  source: string;
  detail: string | null;
}

export type JobStatus =
  | { state: "queued" | "finished" }
  | { state: "running"; percent: number }
  | { state: "failed"; error: string };

export const api = {
  settings: () => invoke<Settings>("get_app_settings"),
  start: async () => {
    await invoke("initialize_enigo");
    await invoke("initialize_shortcuts");
  },
  cancel: () => invoke("cancel_operation"),

  setProvider: (provider: Provider) =>
    invoke("change_cloud_provider_setting", { provider }),
  setApiKey: (provider: Provider, apiKey: string) =>
    invoke("change_cloud_api_key_setting", { provider, apiKey }),
  localModel: () => invoke<LocalModel>("get_local_model_status"),
  downloadModel: () => invoke("download_local_model"),
  pauseDownload: () => invoke("pause_local_model_download"),
  deleteModel: () => invoke("delete_local_model"),
  setWords: (words: string[]) => invoke("update_custom_words", { words }),

  setLaunchAtLogin: (enabled: boolean) =>
    invoke("change_launch_at_login_setting", { enabled }),

  microphones: () =>
    invoke<{ index: string; name: string }[]>("get_available_microphones"),
  setMicrophone: (deviceName: string) =>
    invoke("set_selected_microphone", { deviceName }),
  microphoneAccess: () =>
    invoke<{ supported: boolean; overall_access: string }>(
      "get_windows_microphone_permission_status",
    ),
  openMicrophoneSettings: () => invoke("open_microphone_privacy_settings"),

  captureShortcut: () =>
    invoke("start_handy_keys_recording", { bindingId: "transcribe" }),
  endCapture: () => invoke("stop_handy_keys_recording"),
  setShortcut: (binding: string) =>
    invoke<{ success: boolean; error: string | null }>("change_binding", {
      id: "transcribe",
      binding,
    }),

  history: () =>
    invoke<{ entries: HistoryEntry[] }>("get_history_entries", {
      cursor: null,
      limit: 100,
    }),
  deleteEntry: (id: number) => invoke("delete_history_entry", { id }),
  retryEntry: (id: number) =>
    invoke("retry_history_entry_transcription", { id }),

  notices: () => invoke<Notice[]>("get_active_notices"),
  dismissNotice: ({ source, code }: Notice) =>
    invoke("dismiss_notice", { source, code }),
  dismissOverlay: () => invoke("dismiss_overlay_notice"),
};
