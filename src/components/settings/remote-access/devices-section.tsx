"use client"

// "Devices": every phone and browser that can reach this computer, in one
// list — the ones paired by QR code (through a relay) and the browsers that
// got in through direct access (each with its own device token since its
// first sign-in). A Codeg app that has both (one device group) is one row
// with both badges, and removing it takes both. Each can be removed, a
// paired one renamed; devices unused for 90 days (of this computer being
// on) go on their own.

import { useState } from "react"
import { Loader2, Pencil, Plus, Smartphone, Trash2 } from "lucide-react"
import { useLocale, useTranslations } from "next-intl"
import { toast } from "sonner"

import { DeviceKindIcon } from "@/components/remote-access/device-kind-icon"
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
import { cn } from "@/lib/utils"

import {
  ConfirmDialog,
  IconBox,
  ItemRow,
  Pill,
  RenameDialog,
  RowMenu,
  Section,
  Slot,
  StatusDot,
  useLooseT,
  WARN_TEXT,
} from "./parts"
import {
  deviceQuotaNote,
  pairDeviceGroups,
  relayCommandErrorMessage,
  relayDisplayName,
} from "./relay-text"

/** A device's icon with its online dot at the corner. */
function DeviceIcon({
  userAgent,
  online,
}: {
  userAgent: string
  online: boolean
}) {
  return (
    <IconBox>
      <DeviceKindIcon userAgent={userAgent} className="size-[18px]" />
      <StatusDot
        tone={online ? "ok" : "off"}
        className="absolute -right-0.5 -bottom-0.5 size-2 ring-2 ring-card"
      />
    </IconBox>
  )
}

/** "Dec 14", with the year when it is not this one. */
function formatDate(at: number, now: number, locale: string): string {
  const date = new Date(at)
  const thisYear = date.getFullYear() === new Date(now).getFullYear()
  return date.toLocaleDateString(locale, {
    year: thisYear ? undefined : "numeric",
    month: "short",
    day: "numeric",
  })
}

function RelayDeviceRow({
  device,
  direct,
  status,
  now,
  onChanged,
  onRemoved,
}: {
  device: RelayDevice
  /** The phone's direct-access device (same device group), if it has one:
   *  the row is the phone's, and removing it removes both. */
  direct: DirectDevice | null
  status: RelayStatus | null | undefined
  now: number
  onChanged: () => void
  onRemoved: () => void
}) {
  const t = useTranslations("RemoteAccessSettings.devices")
  const td = useTranslations("RemoteAccessSettings.dialogs")
  const lt = useLooseT()
  const locale = useLocale()
  const [renaming, setRenaming] = useState(false)
  const [removing, setRemoving] = useState(false)
  const [busy, setBusy] = useState(false)

  const via = device.viaRelayId
    ? status?.links.find((link) => link.id === device.viaRelayId)
    : undefined
  const note = deviceQuotaNote(device, status, lt)

  const lastSeenAt = Math.max(device.lastSeenAt ?? -1, direct?.lastSeenAt ?? -1)
  let seen: React.ReactNode
  if (device.online) {
    // The icon's corner dot already says it is online.
    seen = (
      <span>
        {via
          ? t("onlineVia", { relay: relayDisplayName(via, lt) })
          : t("online")}
      </span>
    )
  } else if (direct?.online) {
    seen = <span>{t("onlineDirect")}</span>
  } else if (lastSeenAt >= 0) {
    seen = (
      <span>
        {t("lastOnline", {
          time: formatTimeAgo(lastSeenAt, now, locale),
        })}
      </span>
    )
  } else {
    seen = <span>{t("neverConnected")}</span>
  }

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
      // The computer removes the phone's other device with it.
      await removeRelayDevice(device.id)
    } catch (e) {
      toast.error(relayCommandErrorMessage(e, lt))
    } finally {
      setBusy(false)
      onChanged()
      if (direct) onRemoved()
    }
  }

  return (
    <>
      <ItemRow
        icon={
          <DeviceIcon
            userAgent={device.userAgent}
            online={device.online || Boolean(direct?.online)}
          />
        }
        title={
          <>
            <span className="truncate">{device.name}</span>
            <Pill variant="outline">{t("viaRelayBadge")}</Pill>
            {direct ? <Pill variant="outline">{t("directBadge")}</Pill> : null}
            {device.push ? <Pill>{t("pushBadge")}</Pill> : null}
            {direct?.current ? <Pill>{t("current")}</Pill> : null}
          </>
        }
        line={
          <>
            {seen}
            <span aria-hidden="true">·</span>
            <span>
              {t("addedAt", { date: formatDate(device.pairedAt, now, locale) })}
            </span>
            {note ? (
              <>
                <span aria-hidden="true">·</span>
                <span className={WARN_TEXT}>{note}</span>
              </>
            ) : null}
          </>
        }
        controls={
          <Slot>
            <RowMenu
              label={t("menu", { name: device.name })}
              disabled={busy}
              items={[
                {
                  key: "rename",
                  label: t("rename"),
                  icon: <Pencil />,
                  onSelect: () => setRenaming(true),
                },
                {
                  key: "remove",
                  label: t("remove"),
                  icon: <Trash2 />,
                  destructive: true,
                  onSelect: () => setRemoving(true),
                },
              ]}
            />
          </Slot>
        }
      />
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
        description={
          direct
            ? td("removeDevice.descriptionBoth")
            : td("removeDevice.description")
        }
        confirmLabel={td("removeDevice.confirm")}
        onConfirm={() => void remove()}
      />
    </>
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
  const t = useTranslations("RemoteAccessSettings.devices")
  const td = useTranslations("RemoteAccessSettings.dialogs")
  const lt = useLooseT()
  const locale = useLocale()
  const [removing, setRemoving] = useState(false)
  const [busy, setBusy] = useState(false)

  let seen: React.ReactNode
  if (device.online) {
    seen = <span>{t("onlineDirect")}</span>
  } else if (device.lastSeenAt !== null) {
    seen = (
      <span>
        {t("lastUsed", {
          time: formatTimeAgo(device.lastSeenAt, now, locale),
        })}
      </span>
    )
  } else {
    seen = <span>{t("neverUsed")}</span>
  }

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
    <>
      <ItemRow
        icon={
          <DeviceIcon userAgent={device.userAgent} online={device.online} />
        }
        title={
          <>
            <span className="truncate">{device.name}</span>
            <Pill variant="outline">{t("directBadge")}</Pill>
            {device.current ? <Pill>{t("current")}</Pill> : null}
          </>
        }
        line={
          <>
            {seen}
            <span aria-hidden="true">·</span>
            <span>
              {t("addedAt", {
                date: formatDate(device.createdAt, now, locale),
              })}
            </span>
          </>
        }
        controls={
          <Slot>
            <RowMenu
              label={t("menu", { name: device.name })}
              disabled={busy}
              items={[
                {
                  key: "remove",
                  label: t("remove"),
                  icon: <Trash2 />,
                  destructive: true,
                  onSelect: () => setRemoving(true),
                },
              ]}
            />
          </Slot>
        }
      />
      <ConfirmDialog
        open={removing}
        onOpenChange={setRemoving}
        title={td("removeDirectDevice.title", { name: device.name })}
        description={td("removeDirectDevice.description")}
        confirmLabel={td("removeDirectDevice.confirm")}
        onConfirm={() => void remove()}
      />
    </>
  )
}

/** The server's limit on direct-access devices (`DIRECT_DEVICES_MAX`). */
const DIRECT_DEVICES_MAX = 64

/** A short warning across the top of the list. */
function Notice({ children }: { children: React.ReactNode }) {
  return (
    <p role="alert" className={cn("px-4 py-2.5 text-xs leading-5", WARN_TEXT)}>
      {children}
    </p>
  )
}

export function DevicesSection({
  relayStatus,
  devices,
  refreshDevices,
  directDevices,
  refreshDirectDevices,
  served,
  canAdd,
  onAdd,
}: {
  relayStatus: RelayStatus | null | undefined
  /** `undefined` while loading; `null` when they could not be read. */
  devices: RelayDevice[] | null | undefined
  refreshDevices: () => Promise<void>
  /** `undefined` while loading; `null` when they could not be read. */
  directDevices: DirectDevice[] | null | undefined
  refreshDirectDevices: () => Promise<void>
  /** The page came in through direct access. */
  served: boolean
  /** Some connection method is on, so a device can be added. */
  canAdd: boolean
  onAdd: () => void
}) {
  const t = useTranslations("RemoteAccessSettings.devices")
  const td = useTranslations("RemoteAccessSettings.dialogs")
  const lt = useLooseT()
  const now = useNow(60_000)
  const [confirmAll, setConfirmAll] = useState(false)
  const [busy, setBusy] = useState(false)
  /** This browser removed itself: its device token is gone. */
  const [selfRemoved, setSelfRemoved] = useState(false)

  const relayList = devices ?? []
  const directList = directDevices ?? []
  // A phone reached both ways is one row.
  const rows = pairDeviceGroups(relayList, directList)
  const total = rows.relay.length + rows.direct.length
  // "No devices yet" only once both lists are known: not while one is
  // still being read, nor when one could not be read.
  const loading = devices === undefined || directDevices === undefined
  const unreadable = devices === null || directDevices === null
  const online =
    rows.relay.filter((row) => row.relay.online || row.direct?.online).length +
    rows.direct.filter((d) => d.online).length

  const onDirectRemoved = (self: boolean) => {
    if (self) setSelfRemoved(true)
    void refreshDirectDevices()
  }

  const removeAll = async () => {
    setBusy(true)
    try {
      const result = await removeAllDirectDevices()
      onDirectRemoved(result.removedSelf)
    } catch (e) {
      toast.error(relayCommandErrorMessage(e, lt))
    } finally {
      setBusy(false)
    }
  }

  // This browser was turned away when it signed in: it says why. Otherwise a
  // full list warns that the next browser will be.
  const refusedHere = served && deviceRegistrationRefusedFull()
  const full = directList.length >= DIRECT_DEVICES_MAX
  let limitNote: string | null = null
  if (refusedHere) {
    // Once some were removed, a reload is all it takes.
    limitNote =
      directDevices && !full
        ? t("refusedRoomNow")
        : t("refusedFull", { max: DIRECT_DEVICES_MAX })
  } else if (full) {
    limitNote = t("full", { max: DIRECT_DEVICES_MAX })
  }

  const notices = (
    <>
      {selfRemoved ? <Notice>{t("selfRemoved")}</Notice> : null}
      {limitNote && !selfRemoved ? <Notice>{limitNote}</Notice> : null}
      {devices === null ? (
        <p className="px-4 py-2.5 text-xs text-muted-foreground">
          {t("relayUnavailable")}
        </p>
      ) : null}
      {directDevices === null ? (
        <p className="px-4 py-2.5 text-xs text-muted-foreground">
          {t("directUnavailable")}
        </p>
      ) : null}
    </>
  )

  let body: React.ReactNode
  if (total === 0 && loading) {
    body = (
      <>
        {notices}
        <p
          role="status"
          className="flex items-center justify-center gap-1.5 px-4 py-7 text-xs text-muted-foreground"
        >
          <Loader2 className="size-3.5 animate-spin" aria-hidden="true" />
          {t("loading")}
        </p>
      </>
    )
  } else if (total === 0 && unreadable) {
    body = notices
  } else if (total === 0) {
    body = (
      <>
        {notices}
        <div className="grid justify-items-center gap-1 px-4 py-7 text-center">
          <IconBox className="mb-1">
            <Smartphone className="size-[18px]" aria-hidden="true" />
          </IconBox>
          <div className="text-[13px] font-semibold">{t("empty")}</div>
          <div className="text-xs text-muted-foreground">
            {canAdd ? t("emptyHint") : t("emptyOffHint")}
          </div>
          {canAdd ? (
            <Button
              size="sm"
              variant="outline"
              className="mt-1.5"
              onClick={onAdd}
            >
              <Plus className="size-3.5" aria-hidden="true" />
              {t("add")}
            </Button>
          ) : null}
        </div>
      </>
    )
  } else {
    body = (
      <>
        {notices}
        {rows.relay.map(({ relay, direct }) => (
          <RelayDeviceRow
            key={`relay-${relay.id}`}
            device={relay}
            direct={direct}
            status={relayStatus}
            now={now}
            onChanged={() => void refreshDevices()}
            onRemoved={() => onDirectRemoved(direct?.current ?? false)}
          />
        ))}
        {rows.direct.map((device) => (
          <DirectDeviceRow
            key={`direct-${device.id}`}
            device={device}
            now={now}
            onRemoved={onDirectRemoved}
          />
        ))}
        <div className="flex items-center justify-between gap-3 py-2 pr-2 pl-4 text-[11.5px] text-muted-foreground">
          <span>{t("autoRemove")}</span>
          {directList.length > 0 ? (
            <Button
              size="xs"
              variant="ghost"
              className="shrink-0 text-destructive hover:text-destructive"
              disabled={busy}
              onClick={() => setConfirmAll(true)}
            >
              {t("removeAllDirect")}
            </Button>
          ) : null}
        </div>
      </>
    )
  }

  return (
    <Section
      title={t("title")}
      description={t("description")}
      aside={
        total > 0 ? (
          <span className="shrink-0 text-xs text-muted-foreground">
            {t("count", { total, online })}
          </span>
        ) : null
      }
    >
      {body}
      <ConfirmDialog
        open={confirmAll}
        onOpenChange={setConfirmAll}
        title={td("removeAllDirect.title")}
        description={td("removeAllDirect.description")}
        confirmLabel={td("removeAllDirect.confirm")}
        onConfirm={() => void removeAll()}
      />
    </Section>
  )
}
