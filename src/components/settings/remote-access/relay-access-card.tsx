"use client"

// "Relay access": this computer dials out to one or more relays, and devices
// paired by QR code reach it through them, end-to-end encrypted. A master
// switch, SpaceRing's hosted relay (sign in, then a switch), up to a few
// self-hosted relays added from the link they print, and — tucked away —
// resetting this computer's relay identity.

import { useState } from "react"
import {
  ChevronDown,
  Info,
  Loader2,
  Pencil,
  Plus,
  RadioTower,
  Server,
  Trash2,
} from "lucide-react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { SettingsError } from "@/components/shared/settings-section"
import { SrnRingIcon } from "@/components/srn-ring-icon"
import { Button } from "@/components/ui/button"
import {
  Collapsible,
  CollapsibleContent,
  CollapsibleTrigger,
} from "@/components/ui/collapsible"
import { Input } from "@/components/ui/input"
import { Switch } from "@/components/ui/switch"
import { openUrl } from "@/lib/platform"
import {
  addOwnRelay,
  removeOwnRelay,
  resetRelayIdentity,
  setRelayEnabled,
  setRelaySrnEnabled,
  updateOwnRelay,
} from "@/lib/remote-access/api"
import type { RelayLinkStatus, RelayStatus } from "@/lib/remote-access/types"

import {
  ConfirmDialog,
  MethodCard,
  RenameDialog,
  StatePill,
  StatusDot,
  useLooseT,
} from "./parts"
import { isRegionUnsetError } from "./region-text"
import {
  linkStateText,
  linkTone,
  onlineRelayLinks,
  ownLinksOf,
  ownRelayProblemOf,
  relayCommandErrorMessage,
  srnLinkOf,
  tierText,
} from "./relay-text"
import {
  SRN_ACCOUNT_SETTINGS_HREF,
  useSettingsNavigate,
} from "./settings-navigation"
import { SrnRegionDialog, SrnRegionPicker } from "./srn-region"

/** How to run a relay of one's own. */
export const RELAY_HOSTING_DOCS_URL =
  "https://github.com/spacering-net/codeg/blob/main/docs/relay-hosting.md"

function RelayRow({
  logo,
  name,
  meta,
  children,
}: {
  logo: React.ReactNode
  name: React.ReactNode
  meta: React.ReactNode
  children?: React.ReactNode
}) {
  return (
    <div className="flex items-center gap-3 py-2.5">
      <span className="flex size-8 shrink-0 items-center justify-center rounded-lg border bg-muted/40 text-muted-foreground">
        {logo}
      </span>
      <div className="min-w-0 flex-1">
        <div className="flex flex-wrap items-center gap-2 text-sm font-medium">
          {name}
        </div>
        <div className="flex min-w-0 flex-wrap items-center gap-1.5 text-xs text-muted-foreground">
          {meta}
        </div>
      </div>
      {children ? (
        <div className="flex shrink-0 items-center gap-1">{children}</div>
      ) : null}
    </div>
  )
}

function SubSection({
  title,
  hint,
  action,
  children,
}: {
  title: React.ReactNode
  hint?: React.ReactNode
  action?: React.ReactNode
  children: React.ReactNode
}) {
  return (
    <div className="space-y-1">
      <div className="flex items-center justify-between gap-3">
        <div className="flex min-w-0 flex-wrap items-baseline gap-2">
          <h4 className="text-xs font-semibold">{title}</h4>
          {hint ? (
            <span className="text-xs text-muted-foreground">{hint}</span>
          ) : null}
        </div>
        {action}
      </div>
      <div className="divide-y">{children}</div>
    </div>
  )
}

function SrnRelayRow({
  status,
  refresh,
}: {
  status: RelayStatus
  refresh: () => Promise<void>
}) {
  const t = useTranslations("RemoteAccessSettings.relay.hosted")
  const lt = useLooseT()
  const navigate = useSettingsNavigate()
  const [busy, setBusy] = useState(false)
  const link = srnLinkOf(status)
  const { srn } = status

  const [choosingRegion, setChoosingRegion] = useState(false)

  const toggle = async (enabled: boolean) => {
    // The first time on, a region is chosen first; the dialog turns it on.
    if (enabled && status.srnRegion.selectedState === "unset") {
      setChoosingRegion(true)
      return
    }
    setBusy(true)
    try {
      await setRelaySrnEnabled(enabled)
    } catch (e) {
      // The status read here may predate the region being forgotten.
      if (enabled && isRegionUnsetError(e)) setChoosingRegion(true)
      else toast.error(relayCommandErrorMessage(e, lt))
    } finally {
      setBusy(false)
      void refresh()
    }
  }

  let meta: React.ReactNode
  let action: React.ReactNode
  let picker: React.ReactNode = null
  if (!srn.signedIn) {
    meta = (
      <>
        <StatusDot tone="warn" />
        {t("signedOut")}
      </>
    )
    action = (
      <Button
        size="sm"
        variant="outline"
        onClick={() => navigate(SRN_ACCOUNT_SETTINGS_HREF)}
      >
        {t("signIn")}
      </Button>
    )
  } else if (srn.needsScope) {
    meta = (
      <>
        <StatusDot tone="warn" />
        {srn.displayName
          ? t("needsScope", { name: srn.displayName })
          : t("needsScopeAnonymous")}
      </>
    )
    action = (
      <Button
        size="sm"
        variant="outline"
        onClick={() => navigate(SRN_ACCOUNT_SETTINGS_HREF)}
      >
        {t("reauthorize")}
      </Button>
    )
  } else {
    const enabled = link?.enabled ?? false
    if (!link || !enabled) {
      meta = (
        <>
          <StatusDot tone="off" />
          {t("off")}
        </>
      )
    } else if (link.state === "online") {
      // The region is in the picker below; the node is never shown.
      const parts = [lt("relay.linkState.online")]
      const tier = tierText(link, lt)
      if (tier) parts.push(tier)
      meta = (
        <>
          <StatusDot tone="ok" />
          {parts.join(" · ")}
        </>
      )
    } else {
      meta = (
        <>
          <StatusDot tone={linkTone(link)} />
          <span title={link.error?.message || undefined}>
            {linkStateText(link, lt)}
          </span>
        </>
      )
    }
    action = (
      <Switch
        checked={enabled}
        disabled={busy}
        onCheckedChange={(next) => void toggle(next)}
        aria-label={t("switchLabel")}
      />
    )
    // Off with a region chosen, too: turning on may have failed in that
    // region, and the switch alone would only try it again.
    if (enabled || status.srnRegion.selectedState !== "unset") {
      picker = <SrnRegionPicker status={status} refresh={refresh} />
    }
  }

  return (
    <div>
      <RelayRow
        logo={<SrnRingIcon className="size-4" />}
        name={
          <>
            {t("name")}
            <StatePill tone="muted">{t("recommended")}</StatePill>
          </>
        }
        meta={meta}
      >
        {action}
      </RelayRow>
      {picker}
      {choosingRegion ? (
        <SrnRegionDialog
          status={status}
          onOpenChange={setChoosingRegion}
          onDone={() => void refresh()}
        />
      ) : null}
    </div>
  )
}

function OwnRelayRow({
  link,
  refresh,
}: {
  link: RelayLinkStatus
  refresh: () => Promise<void>
}) {
  const t = useTranslations("RemoteAccessSettings.relay.own")
  const td = useTranslations("RemoteAccessSettings.dialogs")
  const lt = useLooseT()
  const [busy, setBusy] = useState(false)
  const [renaming, setRenaming] = useState(false)
  const [removing, setRemoving] = useState(false)

  const run = async (call: () => Promise<unknown>) => {
    setBusy(true)
    try {
      await call()
      return true
    } catch (e) {
      toast.error(relayCommandErrorMessage(e, lt))
      return false
    } finally {
      setBusy(false)
      void refresh()
    }
  }

  return (
    <>
      <RelayRow
        logo={<Server className="size-4" />}
        name={<span className="truncate">{link.name}</span>}
        meta={
          <>
            <StatusDot tone={linkTone(link)} />
            <span title={link.error?.message || undefined}>
              {linkStateText(link, lt)}
            </span>
            {link.url ? <code className="truncate">· {link.url}</code> : null}
          </>
        }
      >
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
          size="icon-sm"
          variant="ghost"
          aria-label={t("remove")}
          title={t("remove")}
          disabled={busy}
          onClick={() => setRemoving(true)}
        >
          <Trash2 className="size-3.5" />
        </Button>
        <Switch
          checked={link.enabled}
          disabled={busy}
          onCheckedChange={(enabled) =>
            void run(() => updateOwnRelay({ id: link.id, enabled }))
          }
          aria-label={t("switchLabel", { name: link.name })}
        />
      </RelayRow>
      {renaming ? (
        <RenameDialog
          title={td("rename.relayTitle")}
          initialName={link.name}
          onOpenChange={setRenaming}
          onSave={(name) => run(() => updateOwnRelay({ id: link.id, name }))}
        />
      ) : null}
      <ConfirmDialog
        open={removing}
        onOpenChange={setRemoving}
        title={td("removeRelay.title", { name: link.name })}
        description={td("removeRelay.description")}
        confirmLabel={td("removeRelay.confirm")}
        onConfirm={() => void run(() => removeOwnRelay(link.id))}
      />
    </>
  )
}

function AddOwnRelayForm({
  max,
  onDone,
  refresh,
}: {
  max: number
  onDone: () => void
  refresh: () => Promise<void>
}) {
  const t = useTranslations("RemoteAccessSettings.relay.own")
  const lt = useLooseT()
  const [link, setLink] = useState("")
  const [checking, setChecking] = useState(false)
  const [problem, setProblem] = useState<string | null>(null)

  const submit = async () => {
    const trimmed = link.trim()
    if (!trimmed || checking) return
    setChecking(true)
    setProblem(null)
    try {
      const added = await addOwnRelay({ link: trimmed })
      toast.success(t("added", { name: added.name }))
      void refresh()
      onDone()
    } catch (e) {
      const code = ownRelayProblemOf(e)
      setProblem(
        code
          ? lt(`relay.own.problems.${code}`, { max })
          : relayCommandErrorMessage(e, lt)
      )
    } finally {
      setChecking(false)
    }
  }

  return (
    <form
      className="mt-2 space-y-2 rounded-lg border bg-muted/30 p-3"
      onSubmit={(e) => {
        e.preventDefault()
        void submit()
      }}
    >
      <label
        htmlFor="own-relay-link"
        className="block text-xs font-medium text-foreground"
      >
        {t("pasteLabel")}
      </label>
      <div className="flex items-center gap-2">
        <Input
          id="own-relay-link"
          value={link}
          onChange={(e) => {
            setLink(e.target.value)
            setProblem(null)
          }}
          placeholder={t("placeholder")}
          spellCheck={false}
          autoComplete="off"
          className="min-w-0 flex-1 font-mono"
        />
        <Button type="submit" size="sm" disabled={!link.trim() || checking}>
          {checking ? (
            <Loader2 className="size-3.5 animate-spin" aria-hidden="true" />
          ) : null}
          {t("check")}
        </Button>
      </div>
      <p className="text-xs leading-5 text-muted-foreground">
        {t("linkHint")}{" "}
        <button
          type="button"
          className="underline underline-offset-2 hover:text-foreground"
          onClick={() => void openUrl(RELAY_HOSTING_DOCS_URL)}
        >
          {t("deployLink")}
        </button>
      </p>
      {checking ? (
        <p className="flex items-center gap-1.5 text-xs text-muted-foreground">
          <StatusDot tone="busy" />
          {t("checking")}
        </p>
      ) : null}
      {problem ? <SettingsError>{problem}</SettingsError> : null}
      <div className="flex justify-end">
        <Button type="button" size="sm" variant="ghost" onClick={onDone}>
          {t("cancel")}
        </Button>
      </div>
    </form>
  )
}

function AdvancedIdentity({
  status,
  refresh,
}: {
  status: RelayStatus
  refresh: () => Promise<void>
}) {
  const t = useTranslations("RemoteAccessSettings.relay.advanced")
  const lt = useLooseT()
  const [open, setOpen] = useState(false)
  const [confirming, setConfirming] = useState(false)
  const [busy, setBusy] = useState(false)

  const reset = async () => {
    setBusy(true)
    try {
      await resetRelayIdentity()
      toast.success(t("resetDone"))
    } catch (e) {
      toast.error(relayCommandErrorMessage(e, lt))
    } finally {
      setBusy(false)
      void refresh()
    }
  }

  return (
    <Collapsible open={open} onOpenChange={setOpen}>
      <CollapsibleTrigger asChild>
        <button
          type="button"
          className="group/advanced flex items-center gap-1 text-xs font-medium text-muted-foreground hover:text-foreground"
        >
          {t("title")}
          <ChevronDown className="size-3.5 transition-transform group-data-[state=open]/advanced:rotate-180" />
        </button>
      </CollapsibleTrigger>
      <CollapsibleContent>
        <div className="mt-2 flex items-start justify-between gap-3 rounded-lg border bg-muted/30 p-3">
          <div className="min-w-0 space-y-1">
            <div className="text-sm font-medium">{t("identity")}</div>
            {status.hostId ? (
              <code className="block truncate text-xs text-muted-foreground">
                {status.hostId}
              </code>
            ) : null}
            <p className="text-xs leading-5 text-muted-foreground">
              {t("identityHint")}
            </p>
          </div>
          <Button
            size="sm"
            variant="destructive"
            disabled={busy || !status.hostId}
            onClick={() => setConfirming(true)}
          >
            {t("reset")}
          </Button>
        </div>
      </CollapsibleContent>
      <ConfirmDialog
        open={confirming}
        onOpenChange={setConfirming}
        title={t("resetTitle")}
        description={t("resetDescription")}
        confirmLabel={t("resetConfirm")}
        onConfirm={() => void reset()}
      />
    </Collapsible>
  )
}

export function RelayAccessCard({
  status,
  refresh,
}: {
  /** `undefined` while loading; `null` when it could not be read. */
  status: RelayStatus | null | undefined
  refresh: () => Promise<void>
}) {
  const t = useTranslations("RemoteAccessSettings.relay")
  const lt = useLooseT()
  const [busy, setBusy] = useState(false)
  const [adding, setAdding] = useState(false)

  const enabled = status?.enabled ?? false
  const online = onlineRelayLinks(status)
  const own = ownLinksOf(status)
  const maxOwn = status?.maxOwnRelays ?? 5

  const toggle = async (next: boolean) => {
    setBusy(true)
    try {
      await setRelayEnabled(next)
    } catch (e) {
      toast.error(relayCommandErrorMessage(e, lt))
    } finally {
      setBusy(false)
      void refresh()
    }
  }

  let state: React.ReactNode = null
  if (enabled) {
    state =
      online.length > 0 ? (
        <StatePill tone="ok">{t("online")}</StatePill>
      ) : (
        <StatePill tone="warn">{t("notConnected")}</StatePill>
      )
  }

  let body: React.ReactNode = null
  if (status === null) {
    body = <SettingsError>{t("unavailable")}</SettingsError>
  } else if (status && enabled) {
    body = (
      <>
        <SubSection title={t("hosted.title")} hint={t("hosted.hint")}>
          <SrnRelayRow status={status} refresh={refresh} />
        </SubSection>
        <SubSection
          title={t("own.title")}
          hint={t("own.count", { count: own.length, max: maxOwn })}
          action={
            adding ? null : (
              <Button
                size="sm"
                variant="outline"
                disabled={own.length >= maxOwn}
                onClick={() => setAdding(true)}
              >
                <Plus className="size-3.5" />
                {t("own.add")}
              </Button>
            )
          }
        >
          {own.map((link) => (
            <OwnRelayRow key={link.id} link={link} refresh={refresh} />
          ))}
          {own.length === 0 && !adding ? (
            <p className="py-2 text-xs text-muted-foreground">
              {t("own.empty")}
            </p>
          ) : null}
        </SubSection>
        {adding ? (
          <AddOwnRelayForm
            max={maxOwn}
            onDone={() => setAdding(false)}
            refresh={refresh}
          />
        ) : null}
        {online.length > 1 ? (
          <p className="flex items-start gap-1.5 text-xs leading-5 text-muted-foreground">
            <Info className="mt-0.5 size-3.5 shrink-0" aria-hidden="true" />
            {t("multiHint")}
          </p>
        ) : null}
        <AdvancedIdentity status={status} refresh={refresh} />
      </>
    )
  }

  return (
    <MethodCard
      icon={RadioTower}
      title={t("title")}
      state={state}
      description={t("description")}
      tags={[t("tagAnyNetwork"), t("tagE2ee"), t("tagPerDevice")]}
      control={
        <Switch
          checked={enabled}
          disabled={busy || !status}
          onCheckedChange={(next) => void toggle(next)}
          aria-label={t("switchLabel")}
        />
      }
    >
      {body}
    </MethodCard>
  )
}
