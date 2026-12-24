import { useEffect, useState } from "react";
import ReactDOM from "react-dom/client";
import { listen } from "@tauri-apps/api/event";
import { api, type Notice } from "../api";
import { NOTICES } from "../text";
import "./overlay.css";

const BARS = 9;

/** The small pill at the bottom of the screen while recording. */
function Overlay() {
  const [visible, setVisible] = useState(false);
  const [state, setState] = useState("recording");
  const [ready, setReady] = useState(false);
  const [levels, setLevels] = useState<number[]>(Array(BARS).fill(0));
  const [notice, setNotice] = useState<Notice | null>(null);

  useEffect(() => {
    const listeners = [
      listen<Notice>("overlay-notice", ({ payload }) => setNotice(payload)),
      listen<string>("show-overlay", ({ payload }) => {
        setState(payload);
        setVisible(true);
        if (payload === "recording") {
          setReady(false);
          setLevels(Array(BARS).fill(0));
        }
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

  return (
    <div className={visible ? "pill visible" : "pill"}>
      {state === "notice" && notice ? (
        <button className="notice" onClick={() => api.dismissOverlay()}>
          {NOTICES[notice.code]?.[0] ?? notice.code}
        </button>
      ) : (
        <>
          {state === "recording" ? (
            <div className={ready ? "wave ready" : "wave"}>
              {levels.map((v, i) => (
                <i
                  key={i}
                  style={{ height: Math.min(18, 3 + Math.pow(v, 0.7) * 15) }}
                />
              ))}
            </div>
          ) : (
            <span className="working">正在识别</span>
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
