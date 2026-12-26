"use client"

import { useState } from "react"
import { useTranslations } from "next-intl"
import { ExternalLink } from "lucide-react"

import { BrowserLink } from "@/components/ui/browser-link"

import {
  GEMINI_VERTEX_MODES,
  geminiVertexChange,
  geminiVertexConfigured,
  geminiVertexOf,
  type GeminiVertex,
  type GeminiVertexMode,
} from "../gemini"
import { useAgentPage } from "../use-agents"
import { useSettingsFile } from "../use-settings-file"
import {
  WayDialog,
  WaySecret,
  WaySelect,
  WayText,
  type WayProps,
} from "./way-dialog"

const DOCS_URL = "https://geminicli.com/docs/get-started/authentication/"

const MODE_LABEL = {
  vertex_adc: "ways.gemini.adc",
  vertex_service_account: "ways.gemini.serviceAccount",
  vertex_api_key: "ways.gemini.apiKey",
} as const satisfies Record<GeminiVertexMode, string>

const MODE_HINT = {
  vertex_adc: "gemini.hint.vertexAdc",
  vertex_service_account: "gemini.hint.vertexServiceAccount",
  vertex_api_key: "gemini.hint.vertexApiKey",
} as const satisfies Record<GeminiVertexMode, string>

export function GeminiVertexWay({ onClose }: WayProps) {
  const t = useTranslations("AcpAgentSettings")
  const { agent } = useAgentPage()
  const change = useSettingsFile()
  const stored = geminiVertexOf(agent)
  const [form, setForm] = useState(stored)
  const set = (patch: Partial<GeminiVertex>) => setForm({ ...form, ...patch })

  return (
    <WayDialog
      title="Vertex AI"
      description={
        <BrowserLink
          href={DOCS_URL}
          className="inline-flex items-center gap-1 text-primary hover:underline"
        >
          {t("gemini.viewAuthDoc")}
          <ExternalLink className="size-3" aria-hidden="true" />
        </BrowserLink>
      }
      problem={
        form.mode === "vertex_api_key" && !form.apiKey.trim()
          ? t("ways.needsKey")
          : form.mode === "vertex_service_account" && !form.credentials.trim()
            ? t("ways.gemini.needsCredentials")
            : null
      }
      form={form}
      onSave={() => change((now) => geminiVertexChange(now, form), false)}
      onRemove={
        geminiVertexConfigured(agent)
          ? () => change((now) => geminiVertexChange(now, null), false)
          : undefined
      }
      onClose={onClose}
    >
      <WaySelect
        label={t("ways.gemini.mode")}
        hint={t(MODE_HINT[form.mode])}
        value={form.mode}
        options={GEMINI_VERTEX_MODES.map((mode) => ({
          value: mode,
          label: t(MODE_LABEL[mode]),
        }))}
        onChange={(mode) => set({ mode: mode as GeminiVertexMode })}
      />
      {form.mode === "vertex_api_key" ? (
        <WaySecret
          label={t("ways.key")}
          variable="GOOGLE_API_KEY"
          value={form.apiKey}
          stored={stored.apiKey}
          onChange={(apiKey) => set({ apiKey })}
          clearable={false}
        />
      ) : null}
      {form.mode === "vertex_service_account" ? (
        <WayText
          label={t("ways.gemini.credentials")}
          variable="GOOGLE_APPLICATION_CREDENTIALS"
          value={form.credentials}
          onChange={(credentials) => set({ credentials })}
          placeholder="/path/to/service-account.json"
        />
      ) : null}
      <WayText
        label={t("ways.project")}
        variable="GOOGLE_CLOUD_PROJECT"
        value={form.project}
        onChange={(project) => set({ project })}
        placeholder="my-gcp-project-id"
      />
      <WayText
        label={t("ways.location")}
        variable="GOOGLE_CLOUD_LOCATION"
        value={form.location}
        onChange={(location) => set({ location })}
        placeholder="global / us-central1"
      />
    </WayDialog>
  )
}
