"use client"

import { useState, type ComponentType, type ReactNode } from "react"
import { useTranslations } from "next-intl"

import type { OtherWay } from "@/components/settings/agents/sources"
import type { AgentType, BuiltinAgentType } from "@/lib/types"

import { useAgentPage } from "../use-agents"
import { AntigravityKeyWay } from "./antigravity"
import { ClineWay } from "./cline"
import { GeminiVertexWay } from "./gemini"
import { GrokEndpointWay } from "./grok"
import { HermesWay } from "./hermes"
import { KimiWay } from "./kimi"
import { OpenClawWay } from "./open-claw"
import { OpenCodeWay } from "./open-code"
import { PiWay } from "./pi"
import type { WayProps } from "./way-dialog"

type T = ReturnType<typeof useTranslations<"AcpAgentSettings">>

/** What the agent's own editor is called; `name` is the agent's. */
const ownProviders = (t: T, name: string) => t("ways.ownProviders", { name })

/** The ways of connecting only one agent has, set up in its own files. */
const WAYS: Partial<
  Record<
    BuiltinAgentType,
    { label: (t: T, name: string) => string; Editor: ComponentType<WayProps> }
  >
> = {
  antigravity: {
    label: (t) => t("ways.antigravity.title"),
    Editor: AntigravityKeyWay,
  },
  cline: { label: ownProviders, Editor: ClineWay },
  gemini: { label: () => "Vertex AI", Editor: GeminiVertexWay },
  grok: { label: (t) => t("ways.grok.title"), Editor: GrokEndpointWay },
  hermes: { label: ownProviders, Editor: HermesWay },
  kimi_code: { label: ownProviders, Editor: KimiWay },
  open_claw: { label: () => "OpenClaw Gateway", Editor: OpenClawWay },
  open_code: { label: ownProviders, Editor: OpenCodeWay },
  pi: { label: ownProviders, Editor: PiWay },
}

function wayOf(agentType: AgentType) {
  return WAYS[agentType as BuiltinAgentType]
}

/** The agent's own ways, for "Other ways" and the details of what they set
 *  up; `editor` is the one that is open. */
export function useOtherWays(): { ways: OtherWay[]; editor: ReactNode } {
  const t = useTranslations("AcpAgentSettings")
  const { agent } = useAgentPage()
  const [open, setOpen] = useState(false)
  const way = wayOf(agent.agent_type)
  if (!way) return { ways: [], editor: null }
  const { Editor } = way
  return {
    ways: [
      {
        id: agent.agent_type,
        label: way.label(t, agent.name),
        open: () => setOpen(true),
      },
    ],
    editor: open ? <Editor onClose={() => setOpen(false)} /> : null,
  }
}
