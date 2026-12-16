"use client"

// Direct access (the former "Web service"): its live status and, on the
// desktop, the form that configures it.
//
// Desktop: the service has three writers — this page, the status-bar toggle
// and auto-start at launch — and each start/stop is announced on
// `web-service://status-changed`, so this follows them. The form (port, bind
// host, token, auto-start) is saved as it is edited: typing shortly after it
// stops (and at the latest when the page goes), a new token or the auto-start
// switch at once.
//
// Served (a browser talking to codeg-server, or to a desktop's direct access):
// the service is the one carrying this page. Its values are read once and only
// shown; how it listens was decided when it was started.

import { useCallback, useEffect, useRef, useState } from "react"
import { useTranslations } from "next-intl"

import {
  DEFAULT_WEB_SERVICE_HOST,
  getWebServerStatus,
  getWebServiceConfig,
  probeWebServicePort,
  startWebServer,
  stopWebServer,
  updateWebServiceConfig,
  WEB_SERVICE_STATUS_CHANGED_EVENT,
  type WebServerInfo,
  type WebServiceHost,
  type WebServicePortProbe,
} from "@/lib/api"
import { subscribe } from "@/lib/platform"
import { sharedTokenOf } from "@/lib/remote-access/direct-token"
import { ensureDeviceToken } from "@/lib/transport/web-auth"
import { asWebServiceHost } from "@/lib/web-service/hosts"
import {
  useWebServerStartErrorMessage,
  webServerErrorCode,
} from "@/lib/web-service/start-error"

export const DEFAULT_DIRECT_ACCESS_PORT = 3080

export type DirectAccessMode = "desktop" | "served"

/** A new random access token (hex, 32 characters). */
export function generateAccessToken(): string {
  if (typeof crypto !== "undefined" && "randomUUID" in crypto) {
    return crypto.randomUUID().replace(/-/g, "")
  }
  return Array.from({ length: 32 }, () =>
    Math.floor(Math.random() * 16).toString(16)
  ).join("")
}

export function parsePort(value: string): number | null {
  const n = parseInt(value, 10)
  return Number.isFinite(n) && n >= 1 && n <= 65535 ? n : null
}

interface DirectAccessForm {
  port: string
  host: WebServiceHost
  token: string
  autoStart: boolean
}

export interface DirectAccessController {
  mode: DirectAccessMode
  /** `undefined` until the first answer; `null` while stopped. */
  status: WebServerInfo | null | undefined
  port: string
  setPort: (value: string) => void
  host: WebServiceHost
  setHost: (value: WebServiceHost) => void
  token: string
  setToken: (value: string) => void
  autoStart: boolean
  setAutoStart: (value: boolean) => void
  /** A listener found on the configured port while stopped. */
  portProbe: WebServicePortProbe | null
  /** Served to a browser signed in with its own device token: the backend
   *  leaves the shared access token out, so it is only to be seen on the
   *  computer. */
  tokenHidden: boolean
  busy: boolean
  error: string
  clearError: () => void
  /** Starts with the form's values. Ask first when it binds every
   *  interface (the caller's confirmation). */
  start: () => Promise<void>
  stop: () => Promise<void>
  /** A new token. Running, the service restarts with it, which drops every
   *  browser on the old one; stopped, the form just takes it. */
  regenerateToken: () => Promise<void>
}

export function useDirectAccess(
  mode: DirectAccessMode
): DirectAccessController {
  const t = useTranslations("RemoteAccessSettings")
  const startErrorMessage = useWebServerStartErrorMessage()
  const [status, setStatus] = useState<WebServerInfo | null | undefined>(
    undefined
  )
  const [port, setPortState] = useState(String(DEFAULT_DIRECT_ACCESS_PORT))
  const [host, setHostState] = useState<WebServiceHost>(
    DEFAULT_WEB_SERVICE_HOST
  )
  const [token, setTokenState] = useState("")
  const [autoStart, setAutoStartState] = useState(false)
  const [configLoaded, setConfigLoaded] = useState(false)
  const [portProbe, setPortProbe] = useState<WebServicePortProbe | null>(null)
  const [tokenHidden, setTokenHidden] = useState(false)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState("")
  /** Bumped by every status read issued: only the newest read lands. Reads
   *  overlap — mount, broadcasts from other windows, our own start/stop's
   *  echo — and an older "running" must not overwrite a newer "stopped". */
  const fetchSeqRef = useRef(0)
  /** Bumped by every edit of the form: a read asked before the person
   *  changed something must not put the saved values back over it (the
   *  debounced save would then persist the old ones). */
  const editSeqRef = useRef(0)
  const aliveRef = useRef(true)
  /** The configuration as last read or saved: the port a change saved at
   *  once (a new token, the auto-start switch) keeps while the port being
   *  typed is not valid. */
  const savedRef = useRef<DirectAccessForm | null>(null)
  /** Bumped by every save, so a read begun before it cannot put the old
   *  configuration back into `savedRef`. */
  const saveSeqRef = useRef(0)

  const probePort = useCallback(async (portNum: number) => {
    try {
      const result = await probeWebServicePort(portNum)
      if (aliveRef.current) setPortProbe(result)
    } catch {
      if (aliveRef.current) setPortProbe(null)
    }
  }, [])

  const fetchStatus = useCallback(async () => {
    const seq = ++fetchSeqRef.current
    const editsAtStart = editSeqRef.current
    const savesAtStart = saveSeqRef.current
    if (mode === "served") {
      try {
        // Asked with the shared token while it is being exchanged, the
        // answer would carry it, and it would stay on screen after the
        // exchange.
        await ensureDeviceToken()
        const info = await getWebServerStatus()
        if (!aliveRef.current || seq !== fetchSeqRef.current) return
        setStatus(info)
        if (info) {
          setPortState(String(info.port))
          setHostState(asWebServiceHost(info.bindHost))
          const shown = sharedTokenOf(info)
          setTokenState(shown ?? "")
          setTokenHidden(shown === null)
        }
      } catch {
        if (aliveRef.current && seq === fetchSeqRef.current) setStatus(null)
      }
      return
    }
    try {
      const fallbackConfig = {
        token: null,
        port: null,
        autoStart: false,
        host: null,
      }
      const [info, configResult] = await Promise.all([
        getWebServerStatus(),
        getWebServiceConfig()
          .then((config) => ({ ok: true as const, config }))
          .catch(() => ({ ok: false as const, config: fallbackConfig })),
      ])
      if (!aliveRef.current || seq !== fetchSeqRef.current) return
      const savedConfig = configResult.config
      if (configResult.ok && saveSeqRef.current === savesAtStart) {
        savedRef.current = {
          port: String(savedConfig.port ?? DEFAULT_DIRECT_ACCESS_PORT),
          host: asWebServiceHost(savedConfig.host),
          token: savedConfig.token ?? "",
          autoStart: savedConfig.autoStart ?? false,
        }
      }
      const edited = editSeqRef.current !== editsAtStart
      setStatus(info)
      if (!edited) setAutoStartState(savedConfig.autoStart ?? false)
      if (info) {
        setPortState(String(info.port))
        setHostState(asWebServiceHost(info.bindHost))
        setTokenState(info.token)
        setPortProbe(null)
      } else if (!edited) {
        const resolvedPort = savedConfig.port ?? DEFAULT_DIRECT_ACCESS_PORT
        setPortState(String(resolvedPort))
        setHostState(asWebServiceHost(savedConfig.host))
        if (savedConfig.token) setTokenState(savedConfig.token)
        // A leftover or foreign listener on the configured port explains
        // why a start may fail with "port in use".
        void probePort(resolvedPort)
      }
      setConfigLoaded(configResult.ok)
    } catch {
      // Status unavailable: keep what is shown; the next broadcast re-reads.
    }
  }, [mode, probePort])

  useEffect(() => {
    aliveRef.current = true
    let disposed = false
    let unsubscribe: (() => void) | undefined
    if (mode === "desktop") {
      // Follow starts and stops made elsewhere (the status bar, auto-start)
      // so this page never shows a stale running/stopped.
      subscribe<{ running: boolean }>(WEB_SERVICE_STATUS_CHANGED_EVENT, () => {
        void fetchStatus()
      })
        .then((fn) => {
          if (disposed) fn()
          else unsubscribe = fn
        })
        .catch(() => {})
    }
    // eslint-disable-next-line react-hooks/set-state-in-effect -- initial status read
    void fetchStatus()
    return () => {
      disposed = true
      aliveRef.current = false
      unsubscribe?.()
    }
  }, [mode, fetchStatus])

  const persist = useCallback(
    async (next: DirectAccessForm) => {
      const portNum = parsePort(next.port)
      if (portNum === null) return
      saveSeqRef.current += 1
      savedRef.current = next
      try {
        await updateWebServiceConfig({
          port: portNum,
          token: next.token.trim() || null,
          autoStart: next.autoStart,
          host: next.host,
        })
      } catch {
        if (aliveRef.current) setError(t("direct.saveConfigFailed"))
      }
    },
    [t]
  )

  /** The form as last edited, while its debounced save is still due. */
  const unsavedRef = useRef<DirectAccessForm | null>(null)

  // Save edits of the form shortly after they stop (typing a port fires a
  // change per key).
  useEffect(() => {
    if (mode !== "desktop" || !configLoaded || parsePort(port) === null) {
      unsavedRef.current = null
      return
    }
    const values = { port, host, token, autoStart }
    unsavedRef.current = values
    const timeout = window.setTimeout(() => {
      unsavedRef.current = null
      void persist(values)
    }, 500)
    return () => window.clearTimeout(timeout)
  }, [mode, configLoaded, persist, port, host, token, autoStart])

  // Leaving the page before the save was due: save now.
  useEffect(
    () => () => {
      const values = unsavedRef.current
      unsavedRef.current = null
      if (values) void persist(values)
    },
    [persist]
  )

  /** Saves the form with `changes` right away (a deliberate choice, not
   *  typing). A port still being typed that is not valid yet keeps the saved
   *  one; it follows with its debounced save once valid. */
  const saveNow = (changes: Partial<DirectAccessForm>) => {
    const saved = savedRef.current
    if (mode !== "desktop" || !configLoaded || !saved) return
    const next = { port, host, token, autoStart, ...changes }
    if (parsePort(next.port) === null) next.port = saved.port
    void persist(next)
  }

  const markEdited = () => {
    editSeqRef.current += 1
  }

  const setPort = useCallback((value: string) => {
    editSeqRef.current += 1
    setPortState(value)
    setPortProbe(null)
  }, [])
  const setHost = useCallback((value: WebServiceHost) => {
    editSeqRef.current += 1
    setHostState(value)
  }, [])
  const setToken = useCallback((value: string) => {
    editSeqRef.current += 1
    setTokenState(value)
  }, [])
  const setAutoStart = (value: boolean) => {
    markEdited()
    setAutoStartState(value)
    saveNow({ autoStart: value })
  }

  const start = async () => {
    if (mode !== "desktop") return
    setError("")
    setBusy(true)
    const portNum = parsePort(port) ?? DEFAULT_DIRECT_ACCESS_PORT
    try {
      const info = await startWebServer({
        port: portNum,
        host,
        token: token.trim() || null,
      })
      if (!aliveRef.current) return
      setStatus(info)
      setTokenState(info.token)
      setPortState(String(info.port))
      setHostState(asWebServiceHost(info.bindHost))
      setPortProbe(null)
      // Supersede any read asked before the start (it would say stopped).
      void fetchStatus()
    } catch (e: unknown) {
      if (!aliveRef.current) return
      setError(startErrorMessage(e, portNum))
      // Confirm the port really is held by another process, not a stale flag.
      if (webServerErrorCode(e) === "web_server.port_in_use") {
        void probePort(portNum)
      }
    } finally {
      if (aliveRef.current) setBusy(false)
    }
  }

  const stop = async () => {
    if (mode !== "desktop") return
    setError("")
    setBusy(true)
    try {
      await stopWebServer()
      if (!aliveRef.current) return
      setStatus(null)
      // Supersede any read asked before the stop (it would say running).
      void fetchStatus()
      // Whether the port was released cleanly or is held by an orphan.
      void probePort(parsePort(port) ?? DEFAULT_DIRECT_ACCESS_PORT)
    } catch {
      if (aliveRef.current) setError(t("direct.stopFailed"))
    } finally {
      if (aliveRef.current) setBusy(false)
    }
  }

  const regenerateToken = async () => {
    if (mode !== "desktop") return
    const next = generateAccessToken()
    markEdited()
    if (!status) {
      setTokenState(next)
      // The next start uses the saved token: save the new one at once.
      saveNow({ token: next })
      return
    }
    // The token is fixed while the service listens: restart it on the same
    // address with the new one. Every browser on the old token is dropped.
    setError("")
    setBusy(true)
    const target = {
      port: status.port,
      host: asWebServiceHost(status.bindHost),
    }
    try {
      await stopWebServer()
      const info = await startWebServer({ ...target, token: next })
      if (!aliveRef.current) return
      setStatus(info)
      setTokenState(info.token)
      void persist({
        port: String(info.port),
        host: target.host,
        token: info.token,
        autoStart,
      })
      void fetchStatus()
    } catch (e: unknown) {
      if (!aliveRef.current) return
      setError(startErrorMessage(e, target.port))
      void fetchStatus()
    } finally {
      if (aliveRef.current) setBusy(false)
    }
  }

  return {
    mode,
    status,
    port,
    setPort,
    host,
    setHost,
    token,
    setToken,
    autoStart,
    setAutoStart,
    portProbe,
    tokenHidden,
    busy,
    error,
    clearError: () => setError(""),
    start,
    stop,
    regenerateToken,
  }
}
