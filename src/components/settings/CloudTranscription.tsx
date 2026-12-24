import React from "react";
import { useTranslation } from "react-i18next";
import { openUrl } from "@tauri-apps/plugin-opener";
import type { CloudProvider } from "@/bindings";
import { useSettings } from "@/hooks/useSettings";
import { useSettingsStore } from "@/stores/settingsStore";
import { CLOUD_PROVIDERS } from "@/lib/constants/cloudProviders";
import { Button } from "../ui/Button";
import { Dropdown } from "../ui/Dropdown";
import { SettingContainer } from "../ui/SettingContainer";
import { ApiKeyField } from "./PostProcessingSettingsApi/ApiKeyField";

/** Which service transcribes, and its API key. */
export const CloudTranscription: React.FC = () => {
  const { t } = useTranslation();
  const { getSetting, updateSetting, isUpdating } = useSettings();
  const setCloudApiKey = useSettingsStore((s) => s.setCloudApiKey);
  const provider = getSetting("cloud_provider") ?? "gemini";
  const savedKey = getSetting("cloud_api_keys")?.[provider] ?? "";

  return (
    <>
      <SettingContainer
        title={t("settings.cloud.provider.title")}
        description={t("settings.cloud.provider.description")}
        grouped
      >
        <Dropdown
          options={Object.entries(CLOUD_PROVIDERS).map(([value, { name }]) => ({
            value,
            label: name,
          }))}
          selectedValue={provider}
          onSelect={(value) =>
            updateSetting("cloud_provider", value as CloudProvider)
          }
          disabled={isUpdating("cloud_provider")}
        />
      </SettingContainer>
      <SettingContainer
        title={t("settings.cloud.apiKey.title")}
        description={t("settings.cloud.apiKey.description")}
        descriptionMode="inline"
        layout="stacked"
        grouped
      >
        <div className="flex items-center gap-2">
          {/* Remounts per provider, so one key never shows under the other. */}
          <ApiKeyField
            key={provider}
            value={savedKey}
            onBlur={(value) => {
              if (value.trim() !== savedKey) setCloudApiKey(provider, value);
            }}
            placeholder={t("settings.cloud.apiKey.placeholder")}
            disabled={isUpdating("cloud_api_keys")}
          />
          <Button
            variant="secondary"
            size="md"
            onClick={() => openUrl(CLOUD_PROVIDERS[provider].keyUrl)}
          >
            {t("settings.cloud.apiKey.get")}
          </Button>
        </div>
      </SettingContainer>
    </>
  );
};
