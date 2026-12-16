"use client"

// Who can reach this computer: the devices paired by QR code, and the
// browsers that got in through direct access (each with its own device
// token since its first sign-in). Both are listed one by one and can be
// removed; devices unused for 90 days (of this computer being on) go on
// their own.

import { useState } from "react"
import {
  Laptop,
  Pencil,
  RadioTower,
  Smartphone,
  Wifi,
  type LucideIcon,
} from "lucide-react"
import { useLocale, useTranslations } from "next-intl"
import { toast } from "sonner"

import { Button } from "@/components/ui/button"
import {
  removeAllDirectDevices,
  removeDirectDevice,
  removeRelayDevice,
  renameRelayDevice,
} from "@/lib/remote-access/api"
import type {
  DirectDevice,
  RelayDevice,
  RelayStatus,
} from "@/lib/remote-access/types"
import { formatTimeAgo } from "@/lib/relative-time"
import { deviceRegistrationRefusedFull } from "@/lib/transport/web-auth"
import { useNow } from "@/lib/usage-limits/use-now"

import {
  ConfirmDialog,
  RenameDialog,
  StatePill,
  StatusDot,
  useLooseT,
} from "./parts"
import {
  deviceKind,
  deviceQuotaNote,
  relayCommandErrorMessage,
  relayDisplayName,
} from "./relay-text"

function GroupTitle({
  icon: Icon,
  action,
  children,
}: {
  icon: LucideIcon
  action?: React.ReactNode
  children: React.ReactNode
}) {
  return (
    <div className="flex items-center justify-between gap-3 px-4 pt-3 pb-1">
      <div className="flex items-center gap-1.5 text-xs font-medium text-muted-foreground">
        <Icon className="size-3.5" aria-hidden="true" />
        {children}
      </div>
      {action}
    </div>
  )
}

/** A device's round icon with its online dot. */
function DeviceIcon({
  userAgent,
  online,
}: {
  userAgent: string
  online: boolean
}) {
  const Icon = deviceKind(userAgent) === "phone" ? Smartphone : Laptop
  return (
    <span className="relative flex size-8 shrink-0 items-center justify-center rounded-lg border bg-muted/40 text-muted-foreground">
      <Icon className="size-4" aria-hidden="true" />
      <StatusDot
        tone={online ? "ok" : "off"}
        className="absolute -right-0.5 -bottom-0.5 ring-2 ring-card"
      />
    </span>
  )
}

function formatDate(at: number, locale: string): string {
  return new Date(at).toLocaleDateString(locale, {
    year: "numeric",
    month: "short",
    day: "numeric",
  })
}

function DeviceRow({
  device,
  status,
  now,
  onChanged,
}: {
  device: RelayDevice
  status: RelayStatus | null | undefined
  now: number
  onChanged: () => void
}) {
  const t = useTranslations("RemoteAccessSettings.devices.paired")
  const td = useTranslations("RemoteAccessSettings.dialogs")
  const lt = useLooseT()
  const locale = useLocale()
  const [renaming, setRenaming] = useState(false)
  const [removing, setRemoving] = useState(false)
  const [busy, setBusy] = useState(false)

  // Online: the relay of the live connection; offline: the one it last came
  // in through (gone when that relay was removed since).
  const viaId = device.online ? device.viaRelayId : device.lastRelayId
  const via = viaId
    ? status?.links.find((link) => link.id === viaId)
    : undefined
  const note = deviceQuotaNote(device, status, lt)

  let seen: string
  if (device.online) {
    seen = via
      ? t("onlineVia", { relay: relayDisplayName(via, lt) })
      : t("online")
  } else if (device.lastSeenAt !== null) {
    const time = formatTimeAgo(device.lastSeenAt, now, locale)
    seen = via
      ? t("lastSeenVia", { time, relay: relayDisplayName(via, lt) })
      : t("lastSeen", { time })
  } else {
    seen = t("neverSeen")
  }
  const paired = t("pairedAt", { date: formatDate(device.pairedAt, locale) })

  const rename = async (name: string) => {
    try {
      await renameRelayDevice(device.id, name)
      onChanged()
      return true
    } catch (e) {
      toast.error(relayCommandErrorMessage(e, lt))
      return false
    }
  }

  const remove = async () => {
    setBusy(true)
    try {
      await removeRelayDevice(device.id)
    } catch (e) {
      toast.error(relayCommandErrorMessage(e, lt))
    } finally {
      setBusy(false)
      onChanged()
    }
  }

  return (
    <div className="flex items-center gap-3 px-4 py-2.5">
      <DeviceIcon userAgent={device.userAgent} online={device.online} />
      <div className="min-w-0 flex-1">
        <div className="flex flex-wrap items-center gap-2 text-sm font-medium">
          <span className="truncate">{device.name}</span>
          {device.push ? (
            <StatePill tone="muted">{t("pushBadge")}</StatePill>
          ) : null}
          {note ? (
            <span className="rounded-full bg-amber-500/10 px-2 py-0.5 text-2xs font-medium text-amber-700 dark:text-amber-400">
              {note}
            </span>
          ) : null}
        </div>
        <div className="truncate text-xs text-muted-foreground">
          {seen} · {paired}
        </div>
      </div>
      <Button
        size="icon-sm"
        variant="ghost"
        aria-label={t("rename")}
        title={t("rename")}
        disabled={busy}
        onClick={() => setRenaming(true)}
      >
        <Pencil className="size-3.5" />
      </Button>
      <Button
        size="sm"
        variant="ghost"
        className="text-destructive hover:text-destructive"
        disabled={busy}
        onClick={() => setRemoving(true)}
      >
        {t("remove")}
      </Button>
      {renaming ? (
        <RenameDialog
          title={td("rename.deviceTitle")}
          initialName={device.name}
          onOpenChange={setRenaming}
          onSave={rename}
        />
      ) : null}
      <ConfirmDialog
        open={removing}
        onOpenChange={setRemoving}
        title={td("removeDevice.title", { name: device.name })}
        description={td("removeDevice.description")}
        confirmLabel={td("removeDevice.confirm")}
        onConfirm={() => void remove()}
      />
    </div>
  )
}

function DirectDeviceRow({
  device,
  now,
  onRemoved,
}: {
  device: DirectDevice
  now: number
  onRemoved: (self: boolean) => void
}) {
  const t = useTranslations("RemoteAccessSettings.devices.direct")
  const td = useTranslations("RemoteAccessSettings.dialogs")
  const lt = useLooseT()
  const locale = useLocale()
  const [removing, setRemoving] = useState(false)
  const [busy, setBusy] = useState(false)

  let seen: string
  if (device.online) {
    seen = t("online")
  } else if (device.lastSeenAt !== null) {
    seen = t("lastUsed", {
      time: formatTimeAgo(device.lastSeenAt, now, locale),
    })
  } else {
    seen = t("neverUsed")
  }
  const added = t("addedAt", { date: formatDate(device.createdAt, locale) })

  const remove = async () => {
    setBusy(true)
    try {
      await removeDirectDevice(device.id)
      onRemoved(device.current)
    } catch (e) {
      toast.error(relayCommandErrorMessage(e, lt))
    } finally {
      setBusy(false)
    }
  }

  return (
    <div className="flex items-center gap-3 px-4 py-2.5">
      <DeviceIcon userAgent={device.userAgent} online={device.online} />
      <div className="min-w-0 flex-1">
        <div className="flex flex-wrap items-center gap-2 text-sm font-medium">
          <span className="truncate">{device.name}</span>
          {device.current ? (
            <StatePill tone="muted">{t("current")}</StatePill>
          ) : null}
        </div>
        <div className="truncate text-xs text-muted-foreground">
          {seen} · {added}
        </div>
      </div>
      <Button
        size="sm"
        variant="ghost"
        className="text-destructive hover:text-destructive"
        disabled={busy}
        onClick={() => setRemoving(true)}
      >
        {t("remove")}
      </Button>
      <ConfirmDialog
        open={removing}
        onOpenChange={setRemoving}
        title={td("removeDirectDevice.title", { name: device.name })}
        description={td("removeDirectDevice.description")}
        confirmLabel={td("removeDirectDevice.confirm")}
        onConfirm={() => void remove()}
      />
    </div>
  )
}

/** The server's limit on direct-access devices (`DIRECT_DEVICES_MAX`). */
const DIRECT_DEVICES_MAX = 64

function DirectDevicesGroup({
  devices,
  refresh,
  served,
}: {
  /** `undefined` while loading; `null` when they could not be read. */
  devices: DirectDevice[] | null | undefined
  refresh: () => Promise<void>
  served: boolean
}) {
  const t = useTranslations("RemoteAccessSettings.devices.direct")
  const td = useTranslations("RemoteAccessSettings.dialogs")
  const lt = useLooseT()
  const now = useNow(60_000)
  const [confirmAll, setConfirmAll] = useState(false)
  const [busy, setBusy] = useState(false)
  /** This browser removed itself: its device token is gone. */
  const [selfRemoved, setSelfRemoved] = useState(false)

  const onRemoved = (self: boolean) => {
    if (self) setSelfRemoved(true)
    void refresh()
  }

  const removeAll = async () => {
    setBusy(true)
    try {
      const result = await removeAllDirectDevices()
      onRemoved(result.removedSelf)
    } catch (e) {
      toast.error(relayCommandErrorMessage(e, lt))
    } finally {
      setBusy(false)
    }
  }

  // This browser was turned away when it signed in: it says why. Otherwise a
  // full list warns that the next browser will be.
  const refusedHere = served && deviceRegistrationRefusedFull()
  const full = (devices?.length ?? 0) >= DIRECT_DEVICES_MAX
  let limitNote: string | null = null
  if (refusedHere) {
    // Once some were removed, a reload is all it takes.
    limitNote =
      devices && !full
        ? t("refusedRoomNow")
        : t("refusedFull", { max: DIRECT_DEVICES_MAX })
  } else if (full) {
    limitNote = t("full", { max: DIRECT_DEVICES_MAX })
  }

  let body: React.ReactNode
  if (devices === null) {
    body = (
      <p className="px-4 py-3 text-xs text-muted-foreground">
        {t("unavailable")}
      </p>
    )
  } else if (devices && devices.length > 0) {
    body = (
      <div className="divide-y">
        {devices.map((device) => (
          <DirectDeviceRow
            key={device.id}
            device={device}
            now={now}
            onRemoved={onRemoved}
          />
        ))}
      </div>
    )
  } else {
    body = (
      <p className="px-4 py-3 text-xs text-muted-foreground">{t("empty")}</p>
    )
  }

  return (
    <div className="mt-1 border-t">
      <GroupTitle
        icon={Wifi}
        action={
          <Button
            size="xs"
            variant="ghost"
            className="text-destructive hover:text-destructive"
            disabled={busy || !devices || devices.length === 0}
            onClick={() => setConfirmAll(true)}
          >
            {t("removeAll")}
          </Button>
        }
      >
        {t("title")}
      </GroupTitle>
      {selfRemoved ? (
        <p
          role="alert"
          className="mx-4 my-1 rounded-md bg-amber-500/10 px-3 py-2 text-xs leading-5 text-amber-700 dark:text-amber-400"
        >
          {t("selfRemoved")}
        </p>
      ) : null}
      {limitNote && !selfRemoved ? (
        <p
          role="alert"
          className="mx-4 my-1 rounded-md bg-amber-500/10 px-3 py-2 text-xs leading-5 text-amber-700 dark:text-amber-400"
        >
          {limitNote}
        </p>
      ) : null}
      {body}
      <p className="px-4 pb-2 text-xs leading-5 text-muted-foreground">
        {served ? t("tokenExplainServed") : t("tokenExplain")}
      </p>
      <ConfirmDialog
        open={confirmAll}
        onOpenChange={setConfirmAll}
        title={td("removeAllDirect.title")}
        description={td("removeAllDirect.description")}
        confirmLabel={td("removeAllDirect.confirm")}
        onConfirm={() => void removeAll()}
      />
    </div>
  )
}

export function DevicesSection({
  relayStatus,
  devices,
  refreshDevices,
  directOn,
  directDevices,
  refreshDirectDevices,
  served,
}: {
  relayStatus: RelayStatus | null | undefined
  devices: RelayDevice[] | undefined
  refreshDevices: () => Promise<void>
  directOn: boolean
  directDevices: DirectDevice[] | null | undefined
  refreshDirectDevices: () => Promise<void>
  /** The page came in through direct access: the token is not this page's
   *  to replace. */
  served: boolean
}) {
  const t = useTranslations("RemoteAccessSettings.devices")
  const now = useNow(60_000)
  const relayOn = relayStatus?.enabled ?? false
  // Devices added while direct access was on stay listed while it is off,
  // so they can still be removed.
  const showDirect = directOn || (directDevices?.length ?? 0) > 0

  return (
    <section className="overflow-hidden rounded-xl border bg-card pb-1">
      <GroupTitle icon={RadioTower}>{t("paired.title")}</GroupTitle>
      {devices && devices.length > 0 ? (
        <div className="divide-y">
          {devices.map((device) => (
            <DeviceRow
              key={device.id}
              device={device}
              status={relayStatus}
              now={now}
              onChanged={() => void refreshDevices()}
            />
          ))}
        </div>
      ) : (
        <p className="px-4 py-3 text-xs text-muted-foreground">
          {relayOn ? t("paired.emptyOn") : t("paired.emptyOff")}
        </p>
      )}

      {showDirect ? (
        <DirectDevicesGroup
          devices={directDevices}
          refresh={refreshDirectDevices}
          served={served}
        />
      ) : null}

      <p className="mx-4 mt-1 border-t pt-2 pb-2 text-xs leading-5 text-muted-foreground">
        {t("autoRemove")}
      </p>
    </section>
  )
}
