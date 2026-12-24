import React, { useEffect, useLayoutEffect } from "react";
import { useTranslation } from "react-i18next";
import { commands, type ChineseScript } from "@/bindings";
import { useSettings } from "@/hooks/useSettings";
import {
  clearOnboardingProgress,
  useOnboardingStore,
  type OnboardingStep,
} from "./onboardingStore";
import { usePermissions } from "./usePermissions";
import type { ChineseScriptChoice } from "@/lib/utils/languageSuggestions";
import { isChinese } from "@/lib/utils/languageSuggestions";
import { Welcome } from "./screens/Welcome";
import { Permissions } from "./screens/Permissions";
import "./screenTransitions.css";

interface OnboardingFlowProps {
  /** Debug preview: inert (no prompts or setting writes). */
  preview?: boolean;
  /** The screen a preview opens on. */
  previewStep?: OnboardingStep;
  /** Called after the last screen, to show Settings. */
  onComplete: () => void;
}

// The backend's chinese_script values for the script picked on Welcome.
const SCRIPT_SETTING: Record<ChineseScriptChoice, ChineseScript> = {
  "zh-Hans": "simplified",
  "zh-Hant": "traditional_tw",
  "zh-HK": "traditional_hk",
};

/**
 * First-run onboarding: languages, then the microphone. It ends on Settings,
 * where the API key goes; nothing works before that.
 */
export const OnboardingFlow: React.FC<OnboardingFlowProps> = ({
  preview = false,
  previewStep,
  onComplete,
}) => {
  const { i18n } = useTranslation();
  const store = useOnboardingStore();
  const { updateSetting } = useSettings();
  const permissions = usePermissions(preview);

  // Before first paint so a preview never shows the saved step.
  useLayoutEffect(() => {
    store.reset(preview);
    if (preview && previewStep) store.set({ step: previewStep });
    return () => {
      if (preview) store.reset(false);
    };
    // Once per mount.
  }, []);

  // Restore the UI language a preview may have changed on Welcome.
  useEffect(() => {
    if (!preview) return;
    const before = i18n.language;
    return () => {
      if (i18n.language !== before) i18n.changeLanguage(before);
    };
  }, [preview]);

  if (!permissions.checked) return null;

  const steps: OnboardingStep[] =
    permissions.needed || store.welcomeBack
      ? ["welcome", "permissions"]
      : ["welcome"];
  const step = steps.includes(store.step) ? store.step : steps[0];
  const progress = { index: steps.indexOf(step), count: steps.length };

  const finish = async () => {
    if (!preview) await commands.completeOnboarding();
    onComplete();
    // After Settings replaces the flow, so Welcome doesn't flash.
    if (!preview) clearOnboardingProgress();
  };

  const next = () => {
    const following = steps[steps.indexOf(step) + 1];
    if (following) store.set({ step: following });
    else finish();
  };

  const saveLanguages = async () => {
    if (preview) return;
    const { languages, script } = useOnboardingStore.getState();
    await updateSetting("spoken_languages", languages);
    if (languages.some(isChinese))
      await updateSetting("chinese_script", SCRIPT_SETTING[script]);
  };

  if (step === "permissions") {
    return (
      <Permissions
        permissions={permissions}
        progress={progress}
        onBack={() => store.set({ step: "welcome" })}
        onContinue={next}
      />
    );
  }
  return (
    <Welcome
      progress={progress}
      onContinue={async () => {
        await saveLanguages();
        next();
      }}
    />
  );
};
