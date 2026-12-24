import { useCallback, useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { api, type HistoryEntry, type JobStatus } from "./api";

const when = (seconds: number) => {
  const date = new Date(seconds * 1000);
  const today = new Date().toDateString() === date.toDateString();
  return date.toLocaleString("zh-CN", {
    ...(today ? {} : { month: "numeric", day: "numeric" }),
    hour: "2-digit",
    minute: "2-digit",
  });
};

export function History(props: {
  onCopy: (text: string) => Promise<void>;
  onError: (message: string) => void;
}) {
  const { onCopy, onError } = props;
  const [entries, setEntries] = useState<HistoryEntry[]>([]);
  const [busy, setBusy] = useState<number[]>([]);
  const [copied, setCopied] = useState<number | null>(null);

  const load = useCallback(
    () =>
      api.history().then(
        (page) => setEntries(page.entries),
        (e) => onError(String(e)),
      ),
    [onError],
  );

  useEffect(() => {
    load();
    const listeners = [
      listen("history-update-payload", load),
      listen<{ entry_id: number; status: JobStatus }>(
        "transcription-job",
        ({ payload: { entry_id, status } }) =>
          setBusy((ids) => {
            const others = ids.filter((id) => id !== entry_id);
            const active =
              status.state === "queued" || status.state === "running";
            return active ? [...others, entry_id] : others;
          }),
      ),
    ];
    return () => listeners.forEach((l) => l.then((off) => off()));
  }, [load]);

  const run = (action: Promise<unknown>) =>
    action.catch((e) => onError(String(e)));

  const copy = async (entry: HistoryEntry) => {
    await run(onCopy(entry.transcription_text));
    setCopied(entry.id);
    setTimeout(() => setCopied(null), 1500);
  };

  return (
    <section className="history">
      <h2>最近说的话</h2>
      {entries.length === 0 && <p className="empty">还没有记录</p>}
      <ul>
        {entries.map((entry) => (
          <li key={entry.id}>
            <time>{when(entry.timestamp)}</time>
            <p>
              {busy.includes(entry.id)
                ? "正在重新识别…"
                : entry.transcription_text || "没有识别出文字"}
            </p>
            <div>
              {entry.transcription_text && (
                <button onClick={() => copy(entry)}>
                  {copied === entry.id ? "已复制" : "复制"}
                </button>
              )}
              <button
                disabled={busy.includes(entry.id)}
                onClick={() => run(api.retryEntry(entry.id))}
                title="用保存的录音重新识别"
              >
                重试
              </button>
              <button onClick={() => run(api.deleteEntry(entry.id)).then(load)}>
                删除
              </button>
            </div>
          </li>
        ))}
      </ul>
    </section>
  );
}
