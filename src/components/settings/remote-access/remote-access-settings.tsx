"use client"

// Settings → Remote access: using this computer's Codeg from a phone or
// another computer. A status card, then the connection methods — SpaceRing's
// hosted relay, self-hosted relays and direct access, each on its own switch
// and usable together — then the devices that can reach it, and resetting
// this computer's identity.
//
// Where the page is shown:
// - the desktop app's own windows: everything, editable;
// - a browser on direct access (codeg-server): the same page, with direct
//   access shown as the thing carrying it (nothing to switch);
// - the app inside a relay's Shell: read-only, "manage it on the computer" —
//   every call that manages remote access is refused through a relay;
// - anywhere else (a remote workspace window): the same note, as the remote
//   access shown would not be this computer's.

import { useEffect, useState, useSyncExternalStore } from "react"
import { Laptop, Plus } from "lucide-react"
import { useTranslations } from "next-intl"

import { ConnectDeviceDialog } from "@/components/remote-access/connect-device-dialog"
import { useChooseSrnRegionRequests } from "@/components/remote-access/helpers"
import { Button } from "@/components/ui/button"
import { ScrollArea } from "@/components/ui/scroll-area"
import {
  Tooltip,
  TooltipContent,
  TooltipProvider,
  TooltipTrigger,
} from "@/components/ui/tooltip"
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
import { DirectAccessRow, useDirectToggle } from "./direct-access-card"
import { StatusCard } from "./overview-card"
import { ConfirmDialog, Section } from "./parts"
import {
  AddOwnRelayRow,
  IdentitySection,
  OwnRelayRow,
  SrnRelayRow,
} from "./relay-access-card"
import { onlineRelayLinks, ownLinksOf, srnLinkOf } from "./relay-text"
import { measureRegionsQuietly, SrnRegionDialog } from "./srn-region"
import { useDirectAccess, type DirectAccessMode } from "./use-direct-access"
import { useSrnSwitch } from "./use-srn-switch"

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

function ManageOnComputer({ mode }: { mode: "embedded" | "elsewhere" }) {
  const t = useTranslations("RemoteAccessSettings")
  return (
    <section
      role="note"
      className="grid min-h-16 grid-cols-[2.25rem_minmax(0,1fr)] items-center gap-x-3 rounded-xl border bg-card px-4 py-3"
    >
      <span className="grid size-9 place-items-center rounded-[10px] bg-muted text-muted-foreground">
        <Laptop className="size-[18px]" aria-hidden="true" />
      </span>
      <div className="min-w-0">
        <h2 className="text-[13px] leading-5 font-medium">
          {t("manageOnComputer.title")}
        </h2>
        <p className="mt-px text-xs leading-[18px] text-muted-foreground">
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
  const directToggle = useDirectToggle(direct)
  const { status: relayStatus, refresh: refreshRelay } = useRelayStatus()
  const srn = useSrnSwitch(relayStatus, refreshRelay)
  // "Turn on with SpaceRing" in the status bar, with no region chosen yet,
  // comes here for the region (the dialog turns SpaceRing on).
  const { setChoosingRegion } = srn
  useChooseSrnRegionRequests(() => setChoosingRegion(true))
  const { devices, refresh: refreshDevices } = useRelayDevices()
  const directClients = useDirectAccessClients()
  const { devices: directDevices, refresh: refreshDirectDevices } =
    useDirectDevices()
  const [connectOpen, setConnectOpen] = useState(false)
  const [rotateOpen, setRotateOpen] = useState(false)
  const [srnOpen, setSrnOpen] = useState(false)
  const [addingRelay, setAddingRelay] = useState(false)

  const served = mode === "served"
  // Served, the page itself came in through direct access: it is on even
  // when its status could not be read.
  const directOn = served || Boolean(direct.status)
  const relayOnline = onlineRelayLinks(relayStatus).length > 0
  const own = ownLinksOf(relayStatus)
  const maxOwn = relayStatus?.maxOwnRelays ?? 5
  const srnOn = srnLinkOf(relayStatus)?.enabled ?? false
  const anyOn = directOn || srnOn || own.some((link) => link.enabled)

  // With SpaceRing on, the region picker's latencies are measured as the
  // page opens, in the background, so they are there when it is opened.
  useEffect(() => {
    if (srnOn) void measureRegionsQuietly()
  }, [srnOn])
  const devicesInUse =
    (relayStatus?.onlineDevices ?? 0) + (directOn ? (directClients ?? 0) : 0)
  const devicesAdded = (devices?.length ?? 0) + (directDevices?.length ?? 0)
  // Nothing is said until both halves are known: the card would otherwise
  // flash "not turned on" while they load.
  const known =
    relayStatus !== undefined && (served || direct.status !== undefined)

  // Running, the service restarts on the new token and the old one stops
  // working at once: ask first. Stopped, nobody is on it yet.
  const requestRotateToken = () => {
    if (direct.status) setRotateOpen(true)
    else void direct.regenerateToken()
  }

  const addRelayButton = (
    <Button
      size="sm"
      variant="outline"
      disabled={!relayStatus || own.length >= maxOwn || addingRelay}
      onClick={() => setAddingRelay(true)}
    >
      <Plus className="size-3.5" aria-hidden="true" />
      {t("methods.addOwn")}
    </Button>
  )

  return (
    <>
      {known ? (
        <StatusCard
          directOn={directOn}
          relayStatus={relayStatus}
          devicesInUse={devicesInUse}
          devicesAdded={devicesAdded}
          srn={srn}
          onAdd={() => setConnectOpen(true)}
          onUseDirect={() => directToggle.toggle(true)}
          onChooseRegion={() => setSrnOpen(true)}
        />
      ) : null}

      <Section
        title={t("methods.title")}
        description={t("methods.description")}
        aside={
          <TooltipProvider>
            <Tooltip>
              <TooltipTrigger asChild>
                {/* A disabled button takes no pointer events: the span
                    keeps the tooltip saying why. */}
                <span className="shrink-0">{addRelayButton}</span>
              </TooltipTrigger>
              <TooltipContent>
                {t("methods.addOwnHint", { count: own.length, max: maxOwn })}
              </TooltipContent>
            </Tooltip>
          </TooltipProvider>
        }
      >
        <SrnRelayRow
          status={relayStatus}
          refresh={refreshRelay}
          srn={srn}
          open={srnOpen}
          onOpenChange={setSrnOpen}
        />
        {own.map((link) => (
          <OwnRelayRow key={link.id} link={link} refresh={refreshRelay} />
        ))}
        <DirectAccessRow
          direct={direct}
          onToggle={directToggle.toggle}
          onRequestRotateToken={requestRotateToken}
        />
        {addingRelay ? (
          <AddOwnRelayRow
            max={maxOwn}
            onDone={() => setAddingRelay(false)}
            refresh={refreshRelay}
          />
        ) : null}
      </Section>

      <DevicesSection
        relayStatus={relayStatus}
        devices={devices}
        refreshDevices={refreshDevices}
        directDevices={directDevices}
        refreshDirectDevices={refreshDirectDevices}
        served={served}
        canAdd={anyOn}
        onAdd={() => setConnectOpen(true)}
      />

      {relayStatus?.hostId ? <IdentitySection refresh={refreshRelay} /> : null}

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
      {directToggle.dialog}
      {srn.tokenDialog}
      {srn.choosingRegion && relayStatus ? (
        <SrnRegionDialog
          status={relayStatus}
          onOpenChange={srn.setChoosingRegion}
          onDone={() => void refreshRelay()}
        />
      ) : null}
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
      <div className="flex w-full flex-col gap-4 p-3 md:p-4">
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
