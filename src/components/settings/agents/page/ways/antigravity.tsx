"use client"

import { useState } from "react"
import { useTranslations } from "next-intl"

import {
  ANTIGRAVITY_KEYS_REMOVED,
  antigravityKeyMethodOf,
  antigravityKeysChange,
  antigravityKeysMissing,
  antigravityKeysOf,
  type AntigravityKeyMethod,
  type AntigravityKeys,
} from "../antigravity"
import { useAgentPage } from "../use-agents"
import {
  WayDialog,
  WaySecret,
  WaySelect,
  WayText,
  type WayProps,
} from "./way-dialog"

export function AntigravityKeyWay({ onClose }: WayProps) {
  const t = useTranslations("AcpAgentSettings")
  const { agent, writeEnv } = useAgentPage()
  const stored = antigravityKeysOf(agent)
  const [form, setForm] = useState(stored)
  const set = (patch: Partial<AntigravityKeys>) =>
    setForm({ ...form, ...patch })
  const missing = antigravityKeysMissing(form)
  const byKey = form.googleKey.trim() !== ""

  return (
    <WayDialog
      title={t("ways.antigravity.title")}
      form={form}
      problem={missing ? t(`antigravity.${missing}`) : null}
      onSave={() =>
        writeEnv(agent.agent_type, antigravityKeysChange(form), false)
      }
      onRemove={
        antigravityKeyMethodOf(agent)
          ? () => writeEnv(agent.agent_type, ANTIGRAVITY_KEYS_REMOVED, false)
          : undefined
      }
      onClose={onClose}
    >
      <WaySelect
        label={t("ways.antigravity.kind")}
        hint={t(`antigravity.methodHints.${form.method}`)}
        value={form.method}
        options={[
          {
            value: "gemini-api-key",
            label: t("antigravity.methods.gemini-api-key"),
          },
          {
            value: "agent-platform",
            label: t("antigravity.methods.agent-platform"),
          },
        ]}
        onChange={(method) => set({ method: method as AntigravityKeyMethod })}
      />
      {form.method === "gemini-api-key" ? (
        <WaySecret
          label={t("antigravity.geminiApiKeyLabel")}
          variable="GEMINI_API_KEY"
          value={form.geminiKey}
          stored={stored.geminiKey}
          onChange={(geminiKey) => set({ geminiKey })}
          clearable={false}
        />
      ) : (
        <>
          <WaySecret
            label={t("antigravity.googleApiKeyLabel")}
            variable="GOOGLE_API_KEY"
            hint={t("antigravity.googleApiKeyHint")}
            value={form.googleKey}
            stored={stored.googleKey}
            onChange={(googleKey) => set({ googleKey })}
          />
          <WayText
            label={t("antigravity.gcpProjectLabel")}
            variable="GOOGLE_CLOUD_PROJECT"
            value={form.project}
            onChange={(project) => set({ project })}
            placeholder="my-gcp-project-id"
            disabled={byKey}
          />
          <WayText
            label={t("antigravity.gcpLocationLabel")}
            variable="GOOGLE_CLOUD_LOCATION"
            value={form.location}
            onChange={(location) => set({ location })}
            placeholder="global / us-central1"
            disabled={byKey}
          />
        </>
      )}
    </WayDialog>
  )
}
