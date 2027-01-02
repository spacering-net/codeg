"use client"

import { useState } from "react"
import { useTranslations } from "next-intl"

import {
  openClawGatewayChange,
  openClawGatewayOf,
  type OpenClawGateway,
} from "../openclaw"
import { useAgentPage } from "../use-agents"
import { WayDialog, WaySecret, WayText, type WayProps } from "./way-dialog"

export function OpenClawWay({ onClose }: WayProps) {
  const t = useTranslations("AcpAgentSettings")
  const { agent, writeEnv } = useAgentPage()
  const stored = openClawGatewayOf(agent)
  const [form, setForm] = useState(stored)
  const set = (patch: Partial<OpenClawGateway>) =>
    setForm({ ...form, ...patch })
  const store = (next: OpenClawGateway) =>
    writeEnv(agent.agent_type, openClawGatewayChange(next), false)

  return (
    <WayDialog
      title="OpenClaw Gateway"
      description={t("openClaw.gatewayDescription")}
      form={form}
      onSave={() => store(form)}
      onRemove={
        Object.values(stored).some(Boolean)
          ? () => store({ url: "", token: "", sessionKey: "" })
          : undefined
      }
      onClose={onClose}
    >
      <WayText
        label="Gateway URL"
        variable="OPENCLAW_GATEWAY_URL"
        hint={t("openClaw.gatewayUrlHint")}
        value={form.url}
        onChange={(url) => set({ url })}
        placeholder="wss://gateway-host:18789"
      />
      <WaySecret
        label="Gateway Token"
        variable="OPENCLAW_GATEWAY_TOKEN"
        hint={t("openClaw.gatewayTokenHint")}
        value={form.token}
        stored={stored.token}
        onChange={(token) => set({ token })}
        placeholder={t("openClaw.gatewayTokenPlaceholder")}
      />
      <WayText
        label="Session Key"
        variable="OPENCLAW_SESSION_KEY"
        hint={t("openClaw.sessionKeyHint")}
        value={form.sessionKey}
        onChange={(sessionKey) => set({ sessionKey })}
        placeholder="agent:main:main"
      />
    </WayDialog>
  )
}
