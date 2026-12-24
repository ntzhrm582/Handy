import { Fragment, useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { api } from "./api";
import { keycaps } from "./text";

interface KeyEvent {
  modifiers: string[];
  key: string | null;
  is_key_down: boolean;
  hotkey_string: string;
}

/** The dictation shortcut, large; click it to record a new one. */
export function Shortcut(props: {
  binding: string;
  ready: boolean;
  onChanged: () => void;
  onError: (message: string) => void;
}) {
  const { binding, ready, onChanged, onError } = props;
  const [capturing, setCapturing] = useState(false);
  const [partial, setPartial] = useState("");

  useEffect(() => {
    if (!capturing) return;
    let done = false;
    let combo = "";
    let hasKey = false;

    const finish = async (next?: string) => {
      if (done) return;
      done = true;
      try {
        if (next) {
          const result = await api.setShortcut(next);
          if (!result.success) onError(result.error ?? "这个快捷键用不了");
        }
      } catch (e) {
        onError(String(e));
      }
      await api.endCapture().catch(console.error);
      setCapturing(false);
      onChanged();
    };

    const unlisten = listen<KeyEvent>("handy-keys-event", ({ payload }) => {
      if (done) return;
      const { key, is_key_down, hotkey_string, modifiers } = payload;
      if (is_key_down && hotkey_string) {
        if (hotkey_string.toLowerCase() === "escape") return void finish();
        // Once a real key is down, a later bare modifier doesn't replace it.
        if (key || !hasKey) combo = hotkey_string;
        hasKey ||= key !== null;
        setPartial(combo);
      } else if (!is_key_down && combo) {
        if (key || (!hasKey && modifiers.length === 0)) finish(combo);
      }
    });
    const cancel = () => finish();
    window.addEventListener("blur", cancel);
    window.addEventListener("mousedown", cancel);
    return () => {
      window.removeEventListener("blur", cancel);
      window.removeEventListener("mousedown", cancel);
      unlisten.then((off) => off());
      finish();
    };
    // One capture per click.
  }, [capturing]);

  const start = async () => {
    try {
      await api.captureShortcut();
      setPartial("");
      setCapturing(true);
    } catch (e) {
      onError(String(e));
    }
  };

  const shown = capturing ? partial : binding;
  return (
    <header>
      <button
        className={capturing ? "shortcut capturing" : "shortcut"}
        onClick={capturing ? undefined : start}
        title="点击更换快捷键"
      >
        {shown ? (
          keycaps(shown).map((key, i) => (
            <Fragment key={i}>
              {i > 0 && <i>+</i>}
              <kbd>{key}</kbd>
            </Fragment>
          ))
        ) : (
          <kbd>请按新的快捷键</kbd>
        )}
      </button>
      <p>
        {capturing
          ? "按 Esc 取消"
          : ready
            ? "按住说话，松开出字。轻按一下可以一直录，再按一下结束。"
            : "先在下面填好 API Key，就能开始说话了。"}
      </p>
    </header>
  );
}
