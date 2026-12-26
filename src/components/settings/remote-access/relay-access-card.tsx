"use client"

// The relay rows of "Connection methods": SpaceRing's hosted relay (sign in
// right here, then a switch; expanded, its region, its account and whether
// the account's devices need confirming), each
// self-hosted relay on a row of its own, and the row that adds one from the
// link it prints — plus the "Advanced" section: whether relays are reached
// through the network proxy, and resetting this computer's remote access
// identity. Relay access as a whole is on while any of these
// relays is switched on; there is no switch of its own.

import { useState } from "react"
import {
  ChevronRight,
  KeyRound,
  Loader2,
  Network,
  Pencil,
  Plus,
  Server,
  Trash2,
} from "lucide-react"
import { useLocale, useTranslations } from "next-intl"
import { toast } from "sonner"

import {
  isSharedTokenCancel,
  useSharedTokenConfirm,
  type SharedTokenCall,
} from "@/components/remote-access/shared-token-confirm"
import { SrnRingIcon } from "@/components/srn-ring-icon"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import { Switch } from "@/components/ui/switch"
import { openUrl } from "@/lib/platform"
import {
  addOwnRelay,
  removeOwnRelay,
  resetRelayIdentity,
  setRelayUseProxy,
  updateOwnRelay,
} from "@/lib/remote-access/api"
import type { RelayLinkStatus, RelayStatus } from "@/lib/remote-access/types"
import { cn } from "@/lib/utils"

import {
  ConfirmDialog,
  ExpandButton,
  IconBox,
  ItemRow,
  Pill,
  RenameDialog,
  RowMenu,
  Section,
  Slot,
  StatusDot,
  SubRow,
  SubRows,
  useLooseT,
  WARN_TEXT,
} from "./parts"
import {
  regionLatencyText,
  regionStatusLine,
  selectedRegionName,
} from "./region-text"
import {
  hostOf,
  linkStateText,
  linkTone,
  ownRelayProblemOf,
  relayCommandErrorMessage,
  srnAccountText,
  srnIssueOf,
  srnLinkOf,
} from "./relay-text"
import {
  SRN_ACCOUNT_SETTINGS_HREF,
  useSettingsNavigate,
} from "./settings-navigation"
import { SrnAccountApprovalSubRow } from "./srn-account-approval"
import { SrnRegionSubRow } from "./srn-region"
import type { SrnSwitchController } from "./use-srn-switch"

/** How to run a relay of one's own. */
export const RELAY_HOSTING_DOCS_URL =
  "https://github.com/spacering-net/codeg/blob/main/docs/relay-hosting.md"

/** A warning said in a row's line: the dot and the words in amber. */
function WarnLine({ text, title }: { text: string; title?: string }) {
  return (
    <>
      <StatusDot tone="warn" />
      <span className={WARN_TEXT} title={title || undefined}>
        {text}
      </span>
    </>
  )
}

/** "Online · Japan · 82 ms": the selected region and its latency, the
 *  parts known. */
function useSrnOnlineText(status: RelayStatus): string {
  const lt = useLooseT()
  const locale = useLocale()
  const region = status.srnRegion
  const parts = [lt("relay.linkState.online")]
  const name = selectedRegionName(region, locale)
  if (name) parts.push(name)
  const selected = region.regions.find((r) => r.id === region.selected)
  const latency =
    selected?.rttMs != null ? regionLatencyText(selected, lt) : null
  if (latency) parts.push(latency)
  return parts.join(" · ")
}

export function SrnRelayRow({
  status,
  refresh,
  srn,
  open,
  onOpenChange,
}: {
  /** `undefined` while loading; `null` when it could not be read. */
  status: RelayStatus | null | undefined
  refresh: () => Promise<void>
  srn: SrnSwitchController
  open: boolean
  onOpenChange: (open: boolean) => void
}) {
  const t = useTranslations("RemoteAccessSettings.relay.hosted")
  const icon = (
    <IconBox>
      <SrnRingIcon className="size-5" />
    </IconBox>
  )
  const title = (
    <>
      {t("name")}
      <Pill>{t("recommended")}</Pill>
    </>
  )

  if (!status) {
    return (
      <ItemRow
        icon={icon}
        title={title}
        line={
          status === null ? <WarnLine text={t("unavailable")} /> : undefined
        }
        controls={
          <>
            <Slot />
            <Switch checked={false} disabled aria-label={t("switchLabel")} />
          </>
        }
      />
    )
  }
  return (
    <SrnRelayRowBody
      status={status}
      refresh={refresh}
      srn={srn}
      open={open}
      onOpenChange={onOpenChange}
      icon={icon}
      title={title}
    />
  )
}

function SrnRelayRowBody({
  status,
  refresh,
  srn,
  open,
  onOpenChange,
  icon,
  title,
}: {
  status: RelayStatus
  refresh: () => Promise<void>
  srn: SrnSwitchController
  open: boolean
  onOpenChange: (open: boolean) => void
  icon: React.ReactNode
  title: React.ReactNode
}) {
  const t = useTranslations("RemoteAccessSettings.relay.hosted")
  const lt = useLooseT()
  const locale = useLocale()
  const navigate = useSettingsNavigate()
  const onlineText = useSrnOnlineText(status)
  const link = srnLinkOf(status)
  const enabled = link?.enabled ?? false
  const account = status.srn
  const issue = srnIssueOf(status)

  const signInButton = (label: string, variant: "default" | "outline") => (
    <Button
      size="sm"
      variant={variant}
      onClick={() => srn.signIn(true)}
      title={srn.signingIn ? t("signingIn") : undefined}
    >
      {srn.signingIn ? (
        <Loader2 className="size-3.5 animate-spin" aria-hidden="true" />
      ) : null}
      {label}
    </Button>
  )

  let line: React.ReactNode
  let action: React.ReactNode
  let expandable = false
  if (!account.signedIn && !enabled) {
    line = srn.signingIn ? (
      <>
        <StatusDot tone="busy" />
        <span>{t("signingIn")}</span>
      </>
    ) : (
      t("signInToUse")
    )
    action = signInButton(t("signInAndTurnOn"), "outline")
  } else if (issue?.kind === "signIn") {
    line = srn.signingIn ? (
      <>
        <StatusDot tone="busy" />
        <span>{t("signingIn")}</span>
      </>
    ) : (
      <WarnLine text={t("signInExpired")} />
    )
    action = signInButton(t("signInAgain"), "default")
  } else if (account.needsScope) {
    line = srn.signingIn ? (
      <>
        <StatusDot tone="busy" />
        <span>{t("signingIn")}</span>
      </>
    ) : (
      <WarnLine
        text={
          account.displayName
            ? t("needsScope", { name: account.displayName })
            : t("needsScopeAnonymous")
        }
      />
    )
    action = signInButton(t("reauthorize"), "default")
  } else {
    if (!link || !enabled) {
      line = (
        <>
          <StatusDot tone="off" />
          <span>{t("off")}</span>
        </>
      )
    } else if (issue?.kind === "region") {
      line = <WarnLine text={lt("relay.region.status.missing")} />
    } else if (link.state === "online") {
      line = (
        <>
          <StatusDot tone="ok" />
          <span>{onlineText}</span>
        </>
      )
    } else {
      const tone = linkTone(link)
      line =
        tone === "warn" || tone === "error" ? (
          <WarnLine
            text={linkStateText(link, lt)}
            title={link.error?.message}
          />
        ) : (
          <>
            <StatusDot tone={tone} />
            <span title={link.error?.message || undefined}>
              {linkStateText(link, lt)}
            </span>
          </>
        )
    }
    action = (
      <Switch
        checked={enabled}
        disabled={srn.busy}
        onCheckedChange={(next) => void srn.setEnabled(next)}
        aria-label={t("switchLabel")}
      />
    )
    // Off, the region can still be changed when it is what kept SpaceRing
    // from coming on: the switch alone would only try the same one again.
    expandable =
      enabled ||
      (status.srnRegion.selectedState !== "unset" &&
        regionStatusLine(status.srnRegion, locale, lt) !== null)
  }

  const accountText = srnAccountText(status, link, lt)
  const detail =
    expandable && open ? (
      <SubRows>
        <SrnRegionSubRow status={status} refresh={refresh} />
        <SubRow label={t("account")} hint={accountText} inline>
          <Button
            size="sm"
            variant="outline"
            onClick={() => navigate(SRN_ACCOUNT_SETTINGS_HREF)}
          >
            {t("manageAccount")}
            <ChevronRight className="size-3.5" aria-hidden="true" />
          </Button>
        </SubRow>
        <SrnAccountApprovalSubRow />
      </SubRows>
    ) : null

  return (
    <ItemRow
      icon={icon}
      title={title}
      line={line}
      controls={
        <>
          <Slot>
            {expandable ? (
              <ExpandButton
                open={open}
                onOpenChange={onOpenChange}
                label={t("details")}
              />
            ) : null}
          </Slot>
          {action}
        </>
      }
      detail={detail}
      onToggle={expandable ? () => onOpenChange(!open) : undefined}
    />
  )
}

export function OwnRelayRow({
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
  const tokenConfirm = useSharedTokenConfirm()

  const run = async (call: SharedTokenCall<unknown>) => {
    setBusy(true)
    try {
      await tokenConfirm.run(call)
      return true
    } catch (e) {
      if (!isSharedTokenCancel(e)) {
        toast.error(relayCommandErrorMessage(e, lt))
      }
      return false
    } finally {
      setBusy(false)
      void refresh()
    }
  }

  const tone = linkTone(link)
  const stateText = linkStateText(link, lt)
  const warn = tone === "warn" || tone === "error"

  return (
    <>
      <ItemRow
        icon={
          <IconBox>
            <Server className="size-[18px]" aria-hidden="true" />
          </IconBox>
        }
        title={
          <>
            <span className="truncate">{link.name}</span>
            <Pill variant="outline">{t("badge")}</Pill>
          </>
        }
        line={
          <>
            <StatusDot tone={warn ? "warn" : tone} />
            <span
              className={cn(warn && WARN_TEXT)}
              title={link.error?.message || undefined}
            >
              {stateText}
            </span>
            {link.url ? (
              <>
                <span aria-hidden="true">·</span>
                <code className="truncate">{hostOf(link.url)}</code>
              </>
            ) : null}
          </>
        }
        controls={
          <>
            <Slot>
              <RowMenu
                label={t("menu", { name: link.name })}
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
            <Switch
              checked={link.enabled}
              disabled={busy}
              onCheckedChange={(enabled) =>
                void run((...o) =>
                  updateOwnRelay({ id: link.id, enabled }, ...o)
                )
              }
              aria-label={t("switchLabel", { name: link.name })}
            />
          </>
        }
      />
      {renaming ? (
        <RenameDialog
          title={td("rename.relayTitle")}
          initialName={link.name}
          onOpenChange={setRenaming}
          onSave={(name) =>
            run((...o) => updateOwnRelay({ id: link.id, name }, ...o))
          }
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
      {tokenConfirm.dialog}
    </>
  )
}

/** The last row of the list: "Add self-hosted relay" with an Add button,
 *  which opens it in place to paste the link the relay printed; the link is
 *  checked before it is saved. */
export function AddOwnRelayRow({
  count,
  max,
  disabled,
  refresh,
}: {
  /** Self-hosted relays added so far. */
  count: number
  max: number
  disabled: boolean
  refresh: () => Promise<void>
}) {
  const [open, setOpen] = useState(false)
  if (open && !disabled) {
    return (
      <AddOwnRelayForm
        max={max}
        onDone={() => setOpen(false)}
        refresh={refresh}
      />
    )
  }
  return (
    <AddOwnRelayIdle
      count={count}
      max={max}
      disabled={disabled}
      onOpen={() => setOpen(true)}
    />
  )
}

const ADD_ROW_ICON = (
  <IconBox className="border border-dashed border-muted-foreground/50 bg-transparent">
    <Plus className="size-[18px]" aria-hidden="true" />
  </IconBox>
)

function AddOwnRelayIdle({
  count,
  max,
  disabled,
  onOpen,
}: {
  count: number
  max: number
  disabled: boolean
  onOpen: () => void
}) {
  const t = useTranslations("RemoteAccessSettings")
  return (
    <ItemRow
      icon={ADD_ROW_ICON}
      title={t("relay.own.addTitle")}
      line={<span>{t("methods.addOwnHint", { count, max })}</span>}
      controls={
        <>
          <Slot />
          <Button
            size="sm"
            variant="outline"
            disabled={disabled}
            aria-label={t("relay.own.addTitle")}
            onClick={onOpen}
          >
            {t("relay.own.add")}
          </Button>
        </>
      }
    />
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
  const tokenConfirm = useSharedTokenConfirm()

  const submit = async () => {
    const trimmed = link.trim()
    if (!trimmed || checking) return
    setChecking(true)
    setProblem(null)
    try {
      const added = await tokenConfirm.run((...o) =>
        addOwnRelay({ link: trimmed }, ...o)
      )
      toast.success(t("added", { name: added.name }))
      void refresh()
      onDone()
    } catch (e) {
      if (isSharedTokenCancel(e)) return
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
    <>
      <ItemRow
        icon={ADD_ROW_ICON}
        title={t("addTitle")}
        line={
          <span>
            {t("linkHint")}{" "}
            <button
              type="button"
              className="underline underline-offset-2 hover:text-foreground"
              onClick={() => void openUrl(RELAY_HOSTING_DOCS_URL)}
            >
              {t("deployLink")}
            </button>
          </span>
        }
        controls={<Slot />}
        detail={
          <form
            className="mt-2.5 flex flex-col gap-2"
            onSubmit={(e) => {
              e.preventDefault()
              void submit()
            }}
          >
            <div className="flex items-center gap-2">
              <Input
                aria-label={t("pasteLabel")}
                value={link}
                onChange={(e) => {
                  setLink(e.target.value)
                  setProblem(null)
                }}
                placeholder={t("placeholder")}
                spellCheck={false}
                autoComplete="off"
                autoFocus
                className="h-[30px] min-w-0 flex-1 font-mono text-xs"
              />
              <Button
                type="submit"
                size="sm"
                disabled={!link.trim() || checking}
              >
                {checking ? (
                  <Loader2
                    className="size-3.5 animate-spin"
                    aria-hidden="true"
                  />
                ) : null}
                {t("check")}
              </Button>
              <Button type="button" size="sm" variant="ghost" onClick={onDone}>
                {t("cancel")}
              </Button>
            </div>
            {checking ? (
              <p className="flex items-center gap-1.5 text-xs text-muted-foreground">
                <StatusDot tone="busy" />
                {t("checking")}
              </p>
            ) : null}
            {problem ? (
              <p role="alert" className="text-xs leading-5 text-destructive">
                {problem}
              </p>
            ) : null}
          </form>
        }
      />
      {tokenConfirm.dialog}
    </>
  )
}

/** "Advanced": how relays are reached, and — once this computer has one —
 *  its remote access identity. */
export function AdvancedSection({
  status,
  refresh,
}: {
  status: RelayStatus
  refresh: () => Promise<void>
}) {
  const t = useTranslations("RemoteAccessSettings.advanced")
  return (
    <Section title={t("title")}>
      <RelayProxyRow useProxy={status.useProxy} refresh={refresh} />
      {status.hostId ? <IdentityRow refresh={refresh} /> : null}
    </Section>
  )
}

/** Whether every relay is reached through the network proxy of the System
 *  settings, or directly. */
function RelayProxyRow({
  useProxy,
  refresh,
}: {
  useProxy: boolean
  refresh: () => Promise<void>
}) {
  const t = useTranslations("RemoteAccessSettings.advanced")
  const lt = useLooseT()
  const [busy, setBusy] = useState(false)
  const tokenConfirm = useSharedTokenConfirm()

  const change = async (next: boolean) => {
    setBusy(true)
    try {
      await tokenConfirm.run((...o) => setRelayUseProxy(next, ...o))
    } catch (e) {
      if (!isSharedTokenCancel(e)) {
        toast.error(relayCommandErrorMessage(e, lt))
      }
    } finally {
      await refresh()
      setBusy(false)
    }
  }

  return (
    <>
      <ItemRow
        icon={
          <IconBox>
            <Network className="size-[18px]" aria-hidden="true" />
          </IconBox>
        }
        title={t("useProxy")}
        line={t("useProxyHint")}
        controls={
          <>
            <Slot />
            <Switch
              checked={useProxy}
              disabled={busy}
              onCheckedChange={(next) => void change(next)}
              aria-label={t("useProxy")}
            />
          </>
        }
      />
      {tokenConfirm.dialog}
    </>
  )
}

/** This computer's remote access identity, and resetting it. */
function IdentityRow({ refresh }: { refresh: () => Promise<void> }) {
  const t = useTranslations("RemoteAccessSettings.advanced")
  const lt = useLooseT()
  const [confirming, setConfirming] = useState(false)
  const [busy, setBusy] = useState(false)
  const tokenConfirm = useSharedTokenConfirm()

  const reset = async () => {
    setBusy(true)
    try {
      await tokenConfirm.run((...o) => resetRelayIdentity(...o))
      toast.success(t("resetDone"))
    } catch (e) {
      if (!isSharedTokenCancel(e)) {
        toast.error(relayCommandErrorMessage(e, lt))
      }
    } finally {
      setBusy(false)
      void refresh()
    }
  }

  return (
    <>
      <ItemRow
        icon={
          <IconBox>
            <KeyRound className="size-[18px]" aria-hidden="true" />
          </IconBox>
        }
        title={t("identity")}
        line={t("identityHint")}
        controls={
          <>
            <Slot />
            <Button
              size="sm"
              variant="outline"
              className="text-destructive hover:text-destructive"
              disabled={busy}
              onClick={() => setConfirming(true)}
            >
              {t("reset")}
            </Button>
          </>
        }
      />
      <ConfirmDialog
        open={confirming}
        onOpenChange={setConfirming}
        title={t("resetTitle")}
        description={t("resetDescription")}
        confirmLabel={t("resetConfirm")}
        onConfirm={() => void reset()}
      />
      {tokenConfirm.dialog}
    </>
  )
}
