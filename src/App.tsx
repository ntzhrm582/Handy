import { useCallback, useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { openUrl } from "@tauri-apps/plugin-opener";
import {
  api,
  type LocalModel,
  type Notice,
  type Provider,
  type Settings,
} from "./api";
import { History } from "./History";
import { Shortcut } from "./Shortcut";
import { NOTICES } from "./text";

const PROVIDERS: Record<Provider, { name: string; keyUrl?: string }> = {
  gemini: {
    name: "谷歌 Gemini Transcribe（边说边出字）",
    keyUrl: "https://aistudio.google.com/apikey",
  },
  elevenlabs: {
    name: "ElevenLabs Scribe v3（说完再出字）",
    keyUrl: "https://elevenlabs.io/app/settings/api-keys",
  },
  local: { name: "本地 Qwen3-ASR 1.7B（不联网）" },
};

export default function App() {
  const [settings, setSettings] = useState<Settings | null>(null);
  const [notices, setNotices] = useState<Notice[]>([]);
  const [model, setModel] = useState<LocalModel | null>(null);
  const [micDenied, setMicDenied] = useState(false);
  const [error, setError] = useState("");
  const started = useRef(false);

  const refresh = useCallback(
    () => api.settings().then(setSettings, (e) => setError(String(e))),
    [],
  );
  /** Runs a change, then shows what was really saved. */
  const save = useCallback(
    async (change: Promise<unknown>) => {
      setError("");
      await change.catch((e) => setError(String(e)));
      await refresh();
    },
    [refresh],
  );

  useEffect(() => {
    if (started.current) return;
    started.current = true;
    refresh();
    api.start().catch((e) => setError(String(e)));
    api.notices().then(setNotices, console.error);
    api.localModel().then(setModel, console.error);
    listen<LocalModel>("local-model", ({ payload }) => setModel(payload));
    listen<{ notices: Notice[] }>("notices-changed", ({ payload }) =>
      setNotices(payload.notices),
    );
  }, [refresh]);

  useEffect(() => {
    const check = () =>
      api
        .microphoneAccess()
        .then((s) => setMicDenied(s.supported && s.overall_access === "denied"))
        .catch(console.error);
    check();
    window.addEventListener("focus", check);
    return () => window.removeEventListener("focus", check);
  }, []);

  if (!settings) return error ? <p className="alert">{error}</p> : null;

  const provider = settings.cloud_provider;
  const key = settings.cloud_api_keys[provider] ?? "";
  const { keyUrl } = PROVIDERS[provider];
  const todo = keyUrl
    ? !key && "先在下面填好 API Key，就能开始说话了。"
    : model?.state !== "ready" && "先在下面下载模型，就能开始说话了。";

  return (
    <main>
      <Shortcut
        binding={settings.bindings.transcribe.current_binding}
        todo={todo || ""}
        onChanged={refresh}
        onError={setError}
      />

      {error && (
        <div className="alert">
          <p>{error}</p>
          <button onClick={() => setError("")}>知道了</button>
        </div>
      )}
      {micDenied && (
        <div className="alert">
          <p>
            <b>麦克风被禁用</b>
            {NOTICES.MicPermissionDenied[1]}
          </p>
          <button onClick={() => api.openMicrophoneSettings()}>打开设置</button>
        </div>
      )}
      {notices
        // The page already says these.
        .filter((n) => n.code !== "NoApiKey" && n.code !== "NoLocalModel")
        .filter((n) => !(micDenied && n.code === "MicPermissionDenied"))
        .map((notice) => {
          const [title, help] = NOTICES[notice.code] ?? [notice.code, ""];
          return (
            <div className="alert" key={notice.source}>
              <p>
                <b>{title}</b>
                {help}
                {notice.detail && <small>{notice.detail}</small>}
              </p>
              <button onClick={() => api.dismissNotice(notice)}>知道了</button>
            </div>
          );
        })}

      <section className="settings">
        <label>
          <span>识别服务</span>
          <select
            value={provider}
            onChange={(e) => save(api.setProvider(e.target.value as Provider))}
          >
            {Object.entries(PROVIDERS).map(([id, { name }]) => (
              <option key={id} value={id}>
                {name}
              </option>
            ))}
          </select>
        </label>
        {keyUrl ? (
          <ApiKey
            key={provider}
            saved={key}
            keyUrl={keyUrl}
            onSave={(value) => save(api.setApiKey(provider, value))}
          />
        ) : (
          model && <Model model={model} onError={setError} />
        )}
        <Microphone
          selected={settings.selected_microphone}
          onSelect={(name) => save(api.setMicrophone(name))}
        />
        <Words
          saved={settings.custom_words}
          onSave={(words) => save(api.setWords(words))}
        />
        <label>
          <span>开机启动</span>
          <input
            type="checkbox"
            checked={settings.launch_at_login}
            onChange={(e) => save(api.setLaunchAtLogin(e.target.checked))}
          />
        </label>
      </section>

      <History onCopy={writeText} onError={setError} />
    </main>
  );
}

function Model(props: {
  model: LocalModel;
  onError: (message: string) => void;
}) {
  const { state, percent, device, gpu, error } = props.model;
  const [asking, setAsking] = useState(false);
  const run = (action: Promise<unknown>) =>
    action.catch((e) => props.onError(String(e)));

  const text = {
    missing: error ?? "约 2.2 GB，下载一次就行",
    downloading: `正在下载 ${percent}%`,
    checking: "正在检查文件",
    ready: device
      ? gpu
        ? `用显卡运行：${device}`
        : "用处理器运行，会比较慢"
      : "已下载",
  }[state];

  return (
    <div className="row">
      <span>模型</span>
      <div className="model">
        <div>
          <p>{text}</p>
          {state === "downloading" && <progress max={100} value={percent} />}
        </div>
        {state === "missing" && (
          <button onClick={() => run(api.downloadModel())}>
            {percent > 0 ? "继续下载" : "下载"}
          </button>
        )}
        {state === "downloading" && (
          <button onClick={() => run(api.pauseDownload())}>暂停</button>
        )}
        {state === "ready" && (
          <button
            onBlur={() => setAsking(false)}
            onClick={() => {
              if (asking) run(api.deleteModel());
              setAsking(!asking);
            }}
          >
            {asking ? "确定删除？" : "删除"}
          </button>
        )}
      </div>
    </div>
  );
}

function ApiKey(props: {
  saved: string;
  keyUrl: string;
  onSave: (key: string) => void;
}) {
  const [value, setValue] = useState(props.saved);
  const commit = () => {
    if (value.trim() !== props.saved) props.onSave(value.trim());
  };
  return (
    <div className="row">
      <label htmlFor="key">API Key</label>
      <div className="key">
        <input
          id="key"
          type="password"
          value={value}
          placeholder="粘贴到这里"
          autoComplete="off"
          onChange={(e) => setValue(e.target.value)}
          onBlur={commit}
          onKeyDown={(e) => e.key === "Enter" && e.currentTarget.blur()}
        />
        {!props.saved && (
          <button onClick={() => openUrl(props.keyUrl)}>去获取</button>
        )}
      </div>
    </div>
  );
}

function Microphone(props: {
  selected: string | null;
  onSelect: (name: string) => void;
}) {
  const [names, setNames] = useState<string[]>([]);
  const load = () =>
    api
      .microphones()
      .then((all) =>
        setNames(all.filter((d) => d.index !== "default").map((d) => d.name)),
      )
      .catch(console.error);
  useEffect(() => {
    load();
  }, []);

  const { selected } = props;
  return (
    <label>
      <span>麦克风</span>
      <select
        value={selected ?? "default"}
        onFocus={load}
        onChange={(e) => props.onSelect(e.target.value)}
      >
        <option value="default">跟随系统</option>
        {selected && !names.includes(selected) && (
          <option value={selected}>{selected}（未连接）</option>
        )}
        {[...new Set(names)].map((name) => (
          <option key={name}>{name}</option>
        ))}
      </select>
    </label>
  );
}

function Words(props: { saved: string[]; onSave: (words: string[]) => void }) {
  const [value, setValue] = useState(props.saved.join("，"));
  const commit = () => {
    const words = [
      ...new Set(
        value
          .split(/[,，、\n]/)
          .map((word) => word.trim())
          .filter(Boolean),
      ),
    ];
    setValue(words.join("，"));
    if (words.join("\n") !== props.saved.join("\n")) props.onSave(words);
  };
  return (
    <label>
      <span>常用词</span>
      <textarea
        rows={2}
        value={value}
        placeholder="人名、产品名等容易认错的词，用逗号隔开"
        onChange={(e) => setValue(e.target.value)}
        onBlur={commit}
      />
    </label>
  );
}
