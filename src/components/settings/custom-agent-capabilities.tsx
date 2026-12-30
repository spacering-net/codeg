"use client"

/**
 * What a custom agent can do with ACP, declared on its settings page. codeg
 * cannot detect either from the outside, so the user says.
 *
 * MCP (a row of the page's first card): codeg injects its built-in codeg-mcp
 * companion into `session/new`'s `mcpServers` — that is what backs delegation,
 * live feedback and the task tools. Most ACP agents accept it, but some reject
 * any entry in that field and fail session creation outright, so the agent
 * cannot be connected to at all until the injection stops (OpenClaw is the
 * built-in precedent, where the same flag is a compile-time constant).
 *
 * Client capabilities (a group of their own): see `client-capability-rows`.
 *
 * Like the skills declarations these live on the stored definition
 * (`supports_mcp`, `client_capabilities`), so a change re-saves the whole
 * definition and re-hydrates the launch registry. It takes effect on the next
 * connection — a session already running keeps what it was started with.
 */

import { useCallback, useEffect, useRef, useState } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { ClientCapabilityRows } from "@/components/settings/client-capability-rows"
import {
  SettingCard,
  SettingGroup,
  SettingRow,
} from "@/components/shared/setting-card"
import { Switch } from "@/components/ui/switch"
import {
  acpListCustomAgents,
  acpPatchCustomAgent,
  withClientCapabilities,
  type CustomAgentInfo,
} from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"

const MCP_SWITCH_ID = "custom-agent-mcp-supported"

type DeclarationPatch = Parameters<typeof acpPatchCustomAgent>[1]

/** The stored definition, and a save for one declaration of it. */
function useDeclarations(registryId: string) {
  const [info, setInfo] = useState<CustomAgentInfo | null>(null)
  const [saving, setSaving] = useState(false)
  const mountedRef = useRef(true)

  useEffect(() => {
    mountedRef.current = true
    let cancelled = false
    acpListCustomAgents()
      .then((list) => {
        if (cancelled) return
        setInfo(list.find((a) => a.registryId === registryId) ?? null)
      })
      .catch(() => {
        // Leave the rows out; the surrounding page already surfaces
        // list/load errors.
      })
    return () => {
      cancelled = true
      mountedRef.current = false
    }
  }, [registryId])

  const save = useCallback(
    async (patch: DeclarationPatch) => {
      if (!info) return
      setSaving(true)
      // Optimistic: the control reflects the target state while the save runs
      // and snaps back on failure.
      setInfo({
        ...info,
        ...patch,
        clientCapabilities: withClientCapabilities(
          info.clientCapabilities,
          patch.clientCapabilities
        ),
      })
      try {
        // Only this declaration is patched — `acpPatchCustomAgent` re-reads the
        // rest, so this card cannot revert a skills change the card below it
        // made after this one mounted.
        await acpPatchCustomAgent(info.registryId, patch)
      } catch (err) {
        if (mountedRef.current) setInfo(info)
        toast.error(toErrorMessage(err))
      } finally {
        if (mountedRef.current) setSaving(false)
      }
    },
    [info]
  )

  return { info, saving, save }
}

interface CustomAgentDeclarationProps {
  registryId: string
}

export function CustomAgentMcpToggle({
  registryId,
}: CustomAgentDeclarationProps) {
  const t = useTranslations("AcpAgentSettings")
  const { info, saving, save } = useDeclarations(registryId)
  if (!info) return null
  return (
    <SettingRow
      title={t("customAgentMcpLabel")}
      description={t("customAgentMcpHint")}
      htmlFor={MCP_SWITCH_ID}
      control={
        <Switch
          id={MCP_SWITCH_ID}
          checked={info.supportsMcp}
          disabled={saving}
          onCheckedChange={(v) => void save({ supportsMcp: v })}
        />
      }
    />
  )
}

export function CustomAgentClientCapabilities({
  registryId,
}: CustomAgentDeclarationProps) {
  const t = useTranslations("AcpAgentSettings")
  const { info, saving, save } = useDeclarations(registryId)
  if (!info) return null
  return (
    <SettingGroup
      title={t("clientCapabilitiesTitle")}
      description={t("clientCapabilitiesHint")}
    >
      <SettingCard>
        <ClientCapabilityRows
          value={info.clientCapabilities}
          defaults={info.clientCapabilityDefaults}
          disabled={saving}
          onChange={(key, on) =>
            void save({ clientCapabilities: { [key]: on } })
          }
        />
      </SettingCard>
    </SettingGroup>
  )
}
