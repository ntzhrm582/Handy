import { useEffect, useRef, useState } from "react";
import ReactDOM from "react-dom/client";
import { listen } from "@tauri-apps/api/event";
import { api, type Notice } from "../api";
import { NOTICES } from "../text";
import "./overlay.css";

const BARS = 9;

interface LiveText {
  text: string;
  offline: boolean;
}

/** The pill at the bottom of the screen while recording. */
function Overlay() {
  const [visible, setVisible] = useState(false);
  const [state, setState] = useState("recording");
  const [ready, setReady] = useState(false);
  const [levels, setLevels] = useState<number[]>(Array(BARS).fill(0));
  const [notice, setNotice] = useState<Notice | null>(null);
  const [live, setLive] = useState<LiveText>({ text: "", offline: false });
  const words = useRef<HTMLParagraphElement>(null);

  // Two lines at most: keep the newest words in view.
  useEffect(() => {
    const box = words.current;
    if (box) box.scrollTop = box.scrollHeight;
  }, [live]);

  useEffect(() => {
    const listeners = [
      listen<Notice>("overlay-notice", ({ payload }) => setNotice(payload)),
      listen<string>("show-overlay", ({ payload }) => {
        setState(payload);
        setVisible(true);
        if (payload === "recording" || payload === "live") {
          setLive({ text: "", offline: false });
          setReady(false);
          setLevels(Array(BARS).fill(0));
        }
      }),
      listen<LiveText>("live-text", ({ payload }) => setLive(payload)),
      listen<string>("overlay-anchor", ({ payload }) => {
        document.body.className = payload;
      }),
      listen("hide-overlay", () => setVisible(false)),
      listen("recording-ready", () => setReady(true)),
      listen<number[]>("mic-level", ({ payload }) =>
        setLevels((previous) =>
          previous.map((v, i) => v * 0.7 + (payload[i] ?? 0) * 0.3),
        ),
      ),
    ];
    return () => listeners.forEach((l) => l.then((off) => off()));
  }, []);

  const recording = state === "recording" || state === "live";
  const message = live.offline
    ? "没连上实时识别，说完后一起出字"
    : live.text || (recording ? "" : "正在识别");

  return (
    <div className={visible ? "pill visible" : "pill"}>
      {state === "notice" && notice ? (
        <button className="notice" onClick={() => api.dismissOverlay()}>
          {NOTICES[notice.code]?.[0] ?? notice.code}
        </button>
      ) : (
        <>
          {recording && (
            <div className={ready ? "wave ready" : "wave"}>
              {levels.map((v, i) => (
                <i
                  key={i}
                  style={{ height: Math.min(18, 3 + Math.pow(v, 0.7) * 15) }}
                />
              ))}
            </div>
          )}
          {message && (
            <p
              ref={words}
              className={recording || live.text ? undefined : "working"}
            >
              {message}
            </p>
          )}
          <button aria-label="取消" onClick={() => api.cancel()}>
            ×
          </button>
        </>
      )}
    </div>
  );
}

window.addEventListener("contextmenu", (e) => e.preventDefault());
ReactDOM.createRoot(document.getElementById("root")!).render(<Overlay />);
