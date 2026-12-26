"use client"

import type { ComponentType } from "react"

import type { AgentType, BuiltinAgentType } from "@/lib/types"

import { AntigravityDefaults } from "./antigravity"
import { ClaudeDefaults } from "./claude"
import { ClineDefaults } from "./cline"
import { CodexDefaults } from "./codex"
import { CursorDefaults } from "./cursor"
import { DeepSeekDefaults } from "./deepseek"
import { GeminiDefaults } from "./gemini"
import { GrokDefaults } from "./grok"
import { HermesDefaults } from "./hermes"
import { KiroDefaults } from "./kiro"
import { OpenCodeDefaults } from "./opencode"

/** What a new session of each agent starts with. An agent that isn't here has
 *  nothing of its own to set: its model and mode are picked in the composer. */
const DEFAULTS: Partial<Record<BuiltinAgentType, ComponentType>> = {
  antigravity: AntigravityDefaults,
  claude_code: ClaudeDefaults,
  cline: ClineDefaults,
  codex: CodexDefaults,
  cursor: CursorDefaults,
  deepseek: DeepSeekDefaults,
  gemini: GeminiDefaults,
  grok: GrokDefaults,
  hermes: HermesDefaults,
  kiro: KiroDefaults,
  open_code: OpenCodeDefaults,
}

export function hasDefaults(agentType: AgentType): boolean {
  return agentType in DEFAULTS
}

export function AgentDefaults({ agentType }: { agentType: AgentType }) {
  const Defaults = DEFAULTS[agentType as BuiltinAgentType]
  return Defaults ? <Defaults /> : null
}
