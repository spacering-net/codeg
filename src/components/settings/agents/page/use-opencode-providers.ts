"use client"

import { useCallback, useEffect, useMemo, useState } from "react"

import { opencodeListIntegrations, opencodeProviderCatalog } from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import { parseJsoncObject } from "@/lib/jsonc-edit"
import {
  buildConnectedModelOptions,
  buildConnectedProviders,
  type OpenCodeConnectedProvider,
  type OpenCodeModelOptionGroup,
} from "@/lib/opencode-connect"
import type { OpenCodeCatalogProvider, OpenCodeIntegration } from "@/lib/types"

import { useAgentPage } from "./use-agents"

export interface OpenCodeProviders {
  /** OpenCode is there to be asked: it keeps the credentials itself. */
  installed: boolean
  catalog: OpenCodeCatalogProvider[]
  catalogLoading: boolean
  /** The catalog was read, or could not be. */
  catalogReady: boolean
  integrations: OpenCodeIntegration[]
  integrationsLoading: boolean
  integrationsError: string | null
  /** Takes the integrations a change of credentials left. */
  setIntegrations: (integrations: OpenCodeIntegration[]) => void
  connected: OpenCodeConnectedProvider[]
  models: OpenCodeModelOptionGroup[]
  /** Reads both again, the catalog from its source; answers how many
   *  providers it has. */
  reload: () => Promise<number>
}

/** The providers OpenCode knows, and how each is connected. */
export function useOpenCodeProviders(configText: string): OpenCodeProviders {
  const { agent } = useAgentPage()
  const installed = Boolean(agent.installed_version)

  const [catalog, setCatalog] = useState<OpenCodeCatalogProvider[]>([])
  const [catalogLoading, setCatalogLoading] = useState(true)
  const [catalogReady, setCatalogReady] = useState(false)
  useEffect(() => {
    let gone = false
    opencodeProviderCatalog()
      .then((list) => {
        if (!gone) setCatalog(list)
      })
      .catch((err) => {
        // Without it only the providers of the user's own are left to add.
        console.error("[Settings] opencode catalog load failed:", err)
      })
      .finally(() => {
        if (gone) return
        setCatalogLoading(false)
        setCatalogReady(true)
      })
    return () => {
      gone = true
    }
  }, [])

  const [integrations, setIntegrations] = useState<OpenCodeIntegration[]>([])
  const [integrationsLoading, setIntegrationsLoading] = useState(installed)
  const [integrationsError, setIntegrationsError] = useState<string | null>(
    null
  )
  const readIntegrations = useCallback(async () => {
    try {
      setIntegrations(await opencodeListIntegrations())
      setIntegrationsError(null)
    } catch (err) {
      console.error("[Settings] opencode integrations load failed:", err)
      setIntegrationsError(toErrorMessage(err))
    }
    setIntegrationsLoading(false)
  }, [])
  useEffect(() => {
    if (!installed) return
    // eslint-disable-next-line react-hooks/set-state-in-effect -- its state is set when it answers
    void readIntegrations()
  }, [installed, readIntegrations])

  const connected = useMemo(
    () =>
      buildConnectedProviders({
        config: parseJsoncObject(configText).value ?? {},
        integrations,
        catalog,
      }),
    [catalog, configText, integrations]
  )
  const models = useMemo(
    () => buildConnectedModelOptions({ connected, catalog }),
    [catalog, connected]
  )

  return {
    installed,
    catalog,
    catalogLoading,
    catalogReady,
    integrations,
    integrationsLoading,
    integrationsError,
    setIntegrations: (next) => {
      setIntegrations(next)
      setIntegrationsError(null)
    },
    connected,
    models,
    reload: async () => {
      setCatalogLoading(true)
      if (installed) {
        setIntegrationsLoading(true)
        void readIntegrations()
      }
      try {
        const list = await opencodeProviderCatalog(true)
        setCatalog(list)
        return list.length
      } finally {
        setCatalogLoading(false)
      }
    },
  }
}
