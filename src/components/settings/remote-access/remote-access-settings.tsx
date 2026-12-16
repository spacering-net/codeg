"use client"

// Settings → Remote access: using this computer's Codeg from a phone or
// another computer. Two methods, each on its own switch and usable together —
// direct access (the former "Web service") and relay access — then the
// devices that can reach it.
//
// Where the page is shown:
// - the desktop app's own windows: everything, editable;
// - a browser on direct access (codeg-server): the same page, with direct
//   access shown as the thing carrying it (nothing to switch);
// - the app inside a relay's Shell: read-only, "manage it on the computer" —
//   every call that manages remote access is refused through a relay;
// - anywhere else (a remote workspace window): the same note, as the remote
//   access shown would not be this computer's.

import { useState, useSyncExternalStore } from "react"
import { Laptop } from "lucide-react"
import { useTranslations } from "next-intl"

import { ConnectDeviceDialog } from "@/components/remote-access/connect-device-dialog"
import { ScrollArea } from "@/components/ui/scroll-area"
import { isRelayEmbedded } from "@/lib/relay/embedded"
import {
  hasRemoteAccessUi,
  useDirectAccessClients,
  useDirectDevices,
  useRelayDevices,
  useRelayStatus,
} from "@/lib/remote-access/use-remote-access"
import { isDesktop } from "@/lib/transport"

import { DevicesSection } from "./devices-section"
import { DirectAccessCard, preferredDirectAddress } from "./direct-access-card"
import { OverviewCard } from "./overview-card"
import { ConfirmDialog } from "./parts"
import { RelayAccessCard } from "./relay-access-card"
import { onlineRelayLinks } from "./relay-text"
import { useDirectAccess, type DirectAccessMode } from "./use-direct-access"

export type RemoteAccessPageMode = DirectAccessMode | "embedded" | "elsewhere"

export function detectRemoteAccessPageMode(): RemoteAccessPageMode {
  if (isRelayEmbedded()) return "embedded"
  if (!hasRemoteAccessUi()) return "elsewhere"
  return isDesktop() ? "desktop" : "served"
}

const subscribeNothing = () => () => {}
/** Before hydration (the static export's prerender) nothing is known. */
const unknownMode = () => null

function PageHeader() {
  const t = useTranslations("RemoteAccessSettings")
  return (
    <section className="space-y-1">
      <h1 className="text-sm font-semibold">{t("title")}</h1>
      <p className="text-xs text-muted-foreground">{t("description")}</p>
    </section>
  )
}

function SectionHeading({
  title,
  hint,
}: {
  title: React.ReactNode
  hint?: React.ReactNode
}) {
  return (
    <div className="flex flex-wrap items-baseline justify-between gap-x-3 gap-y-1">
      <h2 className="text-sm font-semibold">{title}</h2>
      {hint ? (
        <span className="text-xs text-muted-foreground">{hint}</span>
      ) : null}
    </div>
  )
}

function ManageOnComputer({ mode }: { mode: "embedded" | "elsewhere" }) {
  const t = useTranslations("RemoteAccessSettings")
  return (
    <section
      role="note"
      className="flex items-start gap-3 rounded-xl border bg-card p-4"
    >
      <span className="flex size-9 shrink-0 items-center justify-center rounded-lg bg-muted text-muted-foreground">
        <Laptop className="size-4" aria-hidden="true" />
      </span>
      <div className="min-w-0 space-y-1">
        <h2 className="text-sm font-semibold">{t("manageOnComputer.title")}</h2>
        <p className="text-xs leading-5 text-muted-foreground">
          {mode === "embedded"
            ? t("manageOnComputer.embedded")
            : t("manageOnComputer.elsewhere")}
        </p>
      </div>
    </section>
  )
}

function RemoteAccessContent({ mode }: { mode: DirectAccessMode }) {
  const t = useTranslations("RemoteAccessSettings")
  const direct = useDirectAccess(mode)
  const { status: relayStatus, refresh: refreshRelay } = useRelayStatus()
  const { devices, refresh: refreshDevices } = useRelayDevices()
  const directClients = useDirectAccessClients()
  const { devices: directDevices, refresh: refreshDirectDevices } =
    useDirectDevices()
  const [connectOpen, setConnectOpen] = useState(false)
  const [rotateOpen, setRotateOpen] = useState(false)

  const served = mode === "served"
  // Served, the page itself came in through direct access: it is on even
  // when its status could not be read.
  const directOn = served || Boolean(direct.status)
  const directPortBusy =
    !served && !direct.status && direct.portProbe?.state === "occupied"
  const directAddress = preferredDirectAddress(direct.status?.addresses ?? [])
  const relayOnline = onlineRelayLinks(relayStatus).length > 0

  // Running, the service restarts on the new token and the old one stops
  // working at once: ask first. Stopped, nobody is on it yet.
  const requestRotateToken = () => {
    if (direct.status) setRotateOpen(true)
    else void direct.regenerateToken()
  }

  return (
    <>
      <OverviewCard
        directOn={directOn}
        directPortBusy={directPortBusy}
        directAddress={directAddress}
        relayStatus={relayStatus}
        directClients={directClients}
        onConnect={() => setConnectOpen(true)}
      />

      <div className="space-y-3">
        <SectionHeading
          title={t("methods.title")}
          hint={served ? t("methods.servedHint") : null}
        />
        <DirectAccessCard
          direct={direct}
          onRequestRotateToken={requestRotateToken}
        />
        <RelayAccessCard status={relayStatus} refresh={refreshRelay} />
      </div>

      <div className="space-y-3">
        <SectionHeading title={t("devices.title")} hint={t("devices.hint")} />
        <DevicesSection
          relayStatus={relayStatus}
          devices={devices}
          refreshDevices={refreshDevices}
          directOn={directOn}
          directDevices={directDevices}
          refreshDirectDevices={refreshDirectDevices}
          served={served}
        />
      </div>

      <ConnectDeviceDialog
        open={connectOpen}
        onOpenChange={setConnectOpen}
        defaultTab={relayOnline ? "relay" : "direct"}
      />
      <ConfirmDialog
        open={rotateOpen}
        onOpenChange={setRotateOpen}
        title={t("dialogs.rotateToken.title")}
        description={t("dialogs.rotateToken.body")}
        confirmLabel={t("dialogs.rotateToken.confirm")}
        onConfirm={() => void direct.regenerateToken()}
      />
    </>
  )
}

export function RemoteAccessSettings() {
  const mode = useSyncExternalStore<RemoteAccessPageMode | null>(
    subscribeNothing,
    detectRemoteAccessPageMode,
    unknownMode
  )

  return (
    <ScrollArea className="h-full">
      <div className="w-full space-y-4 p-3 md:p-4">
        <PageHeader />
        {mode === "embedded" || mode === "elsewhere" ? (
          <ManageOnComputer mode={mode} />
        ) : mode ? (
          <RemoteAccessContent mode={mode} />
        ) : null}
      </div>
    </ScrollArea>
  )
}
