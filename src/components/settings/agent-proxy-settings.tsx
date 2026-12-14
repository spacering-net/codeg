"use client"

import { useEffect, useId, useState } from "react"
import { Eye, EyeOff } from "lucide-react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"
import {
  AgentPanelCard,
  AgentPanelGroup,
} from "@/components/settings/agent-panel-layout"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import { Label } from "@/components/ui/label"
import { Switch } from "@/components/ui/switch"
import { acpGetAgentProxy, acpUpdateAgentProxy } from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import type { AgentProxySettings, AgentType } from "@/lib/types"

export function AgentProxySettingsPanel({
  agentType,
}: {
  agentType: AgentType
}) {
  const t = useTranslations("AcpAgentSettings.agentProxy")
  const system = useTranslations("SystemSettings")
  const toastText = useTranslations("AcpAgentSettings.toasts")
  const id = useId()
  const [saved, setSaved] = useState<AgentProxySettings | null>(null)
  const [draft, setDraft] = useState<AgentProxySettings | null>(null)
  const [loadError, setLoadError] = useState(false)
  const [attempt, setAttempt] = useState(0)
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [visible, setVisible] = useState(false)

  useEffect(() => {
    let active = true
    void acpGetAgentProxy(agentType).then(
      (settings) => {
        if (!active) return
        if (settings) {
          setSaved(settings)
          setDraft(settings)
        } else {
          setLoadError(true)
        }
      },
      () => {
        if (active) setLoadError(true)
      }
    )
    return () => {
      active = false
    }
  }, [agentType, attempt])

  const dirty =
    draft?.enabled !== saved?.enabled || draft?.proxy_url !== saved?.proxy_url

  async function save() {
    if (!draft || !dirty || saving) return
    if (draft.enabled && !draft.proxy_url?.trim()) {
      setError(system("proxyRequired"))
      return
    }
    setError(null)
    setSaving(true)
    try {
      const settings = await acpUpdateAgentProxy(agentType, draft)
      setSaved(settings)
      setDraft(settings)
      toast.success(toastText("configSaved"), {
        description: toastText("configSavedHint"),
      })
    } catch (cause) {
      setError(system("saveFailed", { message: toErrorMessage(cause) }))
    } finally {
      setSaving(false)
    }
  }

  return (
    <AgentPanelGroup title={system("proxyTitle")}>
      {draft ? (
        <AgentPanelCard
          title={t("enable")}
          description={t("description")}
          htmlFor={`${id}-enabled`}
          control={
            <Switch
              id={`${id}-enabled`}
              checked={draft.enabled}
              disabled={saving}
              onCheckedChange={(enabled) => {
                setDraft({ ...draft, enabled })
                setError(null)
              }}
            />
          }
        >
          <form
            className="space-y-2"
            onSubmit={(event) => {
              event.preventDefault()
              void save()
            }}
          >
            <Label htmlFor={`${id}-url`}>{system("proxyAddress")}</Label>
            <div className="flex gap-2">
              <Input
                id={`${id}-url`}
                dir="ltr"
                type={visible ? "text" : "password"}
                autoComplete="off"
                spellCheck={false}
                value={draft.proxy_url ?? ""}
                onChange={(event) => {
                  setDraft({ ...draft, proxy_url: event.target.value })
                  setError(null)
                }}
                placeholder="socks5://proxy.example.com:1080"
                disabled={saving}
                aria-invalid={!!error}
                aria-describedby={error ? `${id}-error` : undefined}
              />
              <Button
                type="button"
                size="icon"
                variant="outline"
                aria-label={visible ? t("hideAddress") : t("showAddress")}
                onClick={() => setVisible(!visible)}
              >
                {visible ? <EyeOff /> : <Eye />}
              </Button>
            </div>
            {error && (
              <p
                id={`${id}-error`}
                role="alert"
                className="text-2xs text-destructive"
              >
                {error}
              </p>
            )}
            <div className="flex justify-end">
              <Button type="submit" size="sm" disabled={!dirty || saving}>
                {saving ? system("saving") : system("save")}
              </Button>
            </div>
          </form>
        </AgentPanelCard>
      ) : loadError ? (
        <AgentPanelCard
          description={t("loadError")}
          control={
            <Button
              variant="outline"
              size="sm"
              onClick={() => {
                setLoadError(false)
                setAttempt(attempt + 1)
              }}
            >
              {t("retry")}
            </Button>
          }
        />
      ) : (
        <p role="status" className="text-2xs text-muted-foreground">
          {system("loading")}
        </p>
      )}
    </AgentPanelGroup>
  )
}
