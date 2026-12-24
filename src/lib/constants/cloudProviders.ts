import type { CloudProvider } from "@/bindings";

/** The services in `src-tauri/src/cloud_stt`. */
export const CLOUD_PROVIDERS: Record<
  CloudProvider,
  { name: string; model: string; keyUrl: string }
> = {
  gemini: {
    name: "Google Gemini Transcribe 1",
    model: "Gemini Transcribe 1",
    keyUrl: "https://aistudio.google.com/apikey",
  },
  elevenlabs: {
    name: "ElevenLabs Scribe v3",
    model: "Scribe v3",
    keyUrl: "https://elevenlabs.io/app/settings/api-keys",
  },
};
