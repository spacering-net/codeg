"use client"

// Who can reach this computer: the devices paired by QR code (one by one,
// each removable), and the browsers on direct access (only counted — they
// share the access token, so the token is the only thing to revoke).

import { useState } from "react"
import {
  Globe,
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
import { removeRelayDevice, renameRelayDevice } from "@/lib/remote-access/api"
import type { RelayDevice, RelayStatus } from "@/lib/remote-access/types"
import { formatTimeAgo } from "@/lib/relative-time"
import { useNow } from "@/lib/usage-limits/use-now"

import { ConfirmDialog, RenameDialog, StatusDot, useLooseT } from "./parts"
import {
  deviceKind,
  deviceQuotaNote,
  relayCommandErrorMessage,
  relayDisplayName,
} from "./relay-text"

function GroupTitle({
  icon: Icon,
  children,
}: {
  icon: LucideIcon
  children: React.ReactNode
}) {
  return (
    <div className="flex items-center gap-1.5 px-4 pt-3 pb-1 text-xs font-medium text-muted-foreground">
      <Icon className="size-3.5" aria-hidden="true" />
      {children}
    </div>
  )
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
  const Icon = deviceKind(device.userAgent) === "phone" ? Smartphone : Laptop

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
  const paired = t("pairedAt", {
    date: new Date(device.pairedAt).toLocaleDateString(locale, {
      year: "numeric",
      month: "short",
      day: "numeric",
    }),
  })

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
      <span className="relative flex size-8 shrink-0 items-center justify-center rounded-lg border bg-muted/40 text-muted-foreground">
        <Icon className="size-4" aria-hidden="true" />
        <StatusDot
          tone={device.online ? "ok" : "off"}
          className="absolute -right-0.5 -bottom-0.5 ring-2 ring-card"
        />
      </span>
      <div className="min-w-0 flex-1">
        <div className="flex flex-wrap items-center gap-2 text-sm font-medium">
          <span className="truncate">{device.name}</span>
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

export function DevicesSection({
  relayStatus,
  devices,
  refreshDevices,
  directOn,
  directClients,
  canRotateToken,
  rotateDisabled,
  onRequestRotateToken,
}: {
  relayStatus: RelayStatus | null | undefined
  devices: RelayDevice[] | undefined
  refreshDevices: () => Promise<void>
  directOn: boolean
  directClients: number | undefined
  /** Off where the token is not this page's to replace (served). */
  canRotateToken: boolean
  rotateDisabled: boolean
  onRequestRotateToken: () => void
}) {
  const t = useTranslations("RemoteAccessSettings.devices")
  const now = useNow(60_000)
  const relayOn = relayStatus?.enabled ?? false
  const clients = directClients ?? 0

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

      {directOn ? (
        <div className="mt-1 border-t">
          <GroupTitle icon={Wifi}>{t("direct.title")}</GroupTitle>
          <div className="flex items-center gap-3 px-4 py-2.5">
            <span className="relative flex size-8 shrink-0 items-center justify-center rounded-lg border bg-muted/40 text-muted-foreground">
              <Globe className="size-4" aria-hidden="true" />
              <StatusDot
                tone={clients > 0 ? "ok" : "off"}
                className="absolute -right-0.5 -bottom-0.5 ring-2 ring-card"
              />
            </span>
            <div className="min-w-0 flex-1">
              <div className="text-sm font-medium">
                {directClients === undefined
                  ? t("direct.countUnknown")
                  : t("direct.count", { count: clients })}
              </div>
              <div className="text-xs leading-5 text-muted-foreground">
                {canRotateToken
                  ? t("direct.explain")
                  : t("direct.explainServed")}
              </div>
            </div>
            {canRotateToken ? (
              <Button
                size="sm"
                variant="outline"
                disabled={rotateDisabled}
                onClick={onRequestRotateToken}
              >
                {t("direct.regenerate")}
              </Button>
            ) : null}
          </div>
        </div>
      ) : null}
    </section>
  )
}
