import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import type {
  AccountMode,
  BlockReason,
  InstanceSummary,
  ReadinessFix,
  ReadinessSnapshot,
} from "@/lib/agent-contract"
import {
  createAgentInstance,
  deleteAgentInstance,
  getAgentAccountModes,
  getAgentInstanceEnv,
  getAutoSwitchOnLimit,
  listAgentInstances,
  repairAgentInstanceSharing,
  setAgentBackupOrder,
  setAutoSwitchOnLimit,
  updateAgentInstance,
} from "@/lib/api/agent-instances"
import {
  listAgentReadiness,
  refreshAgentReadiness,
  subscribeAgentReadiness,
} from "@/lib/api/agent-readiness"

import {
  AccountRow,
  AgentAccountsLayoutProvider,
  AgentAccountsSection,
  type AgentAccountsParts,
  type AgentAccountsSectionProps,
} from "."

vi.mock("@/lib/api/agent-instances", () => ({
  listAgentInstances: vi.fn(),
  createAgentInstance: vi.fn(),
  updateAgentInstance: vi.fn(),
  setAgentBackupOrder: vi.fn(),
  deleteAgentInstance: vi.fn(),
  getAgentAccountModes: vi.fn(),
  getAgentInstanceEnv: vi.fn(),
  getAutoSwitchOnLimit: vi.fn(),
  setAutoSwitchOnLimit: vi.fn(),
  repairAgentInstanceSharing: vi.fn(),
}))

vi.mock("@/lib/api/agent-readiness", () => ({
  listAgentReadiness: vi.fn(),
  refreshAgentReadiness: vi.fn(),
  applyReadinessFix: vi.fn(),
  subscribeAgentReadiness: vi.fn(),
}))

interface SignInStubProps {
  instance: string
  open: boolean
  onOpenChange: (open: boolean) => void
}

// The sign-in dialog is C2's and tested there; what matters here is which
// account it opens for.
vi.mock("@/components/agents/sign-in", () => ({
  AgentSignInDialog: ({ instance, open, onOpenChange }: SignInStubProps) => {
    if (!open) return null
    return (
      <div data-testid="sign-in" data-instance={instance}>
        <button type="button" onClick={() => onOpenChange(false)}>
          close sign-in
        </button>
      </div>
    )
  },
}))

vi.mock("sonner", () => ({
  toast: { success: vi.fn(), error: vi.fn() },
}))

// jsdom does no layout, so motion never sees a dragged row pass another;
// these stand-ins render the rows and hand the test the callbacks a drag
// fires.
const drag = vi.hoisted(() => ({
  reorder: null as ((next: string[]) => void) | null,
  drop: null as (() => void) | null,
}))
vi.mock("motion/react", () => {
  const MOTION_ONLY = new Set([
    "as",
    "axis",
    "values",
    "onReorder",
    "value",
    "drag",
    "dragListener",
    "dragControls",
    "dragMomentum",
    "layout",
    "onDragStart",
    "onDragEnd",
  ])
  const domProps = (props: Record<string, unknown>) =>
    Object.fromEntries(
      Object.entries(props).filter(([key]) => !MOTION_ONLY.has(key))
    )
  return {
    Reorder: {
      Group: (props: Record<string, unknown> & { children?: ReactNode }) => {
        drag.reorder = props.onReorder as (next: string[]) => void
        return <ol {...domProps(props)}>{props.children}</ol>
      },
      Item: (props: Record<string, unknown> & { children?: ReactNode }) => {
        drag.drop = props.onDragEnd as () => void
        return <li {...domProps(props)}>{props.children}</li>
      },
    },
    useDragControls: () => ({ start: () => {} }),
  }
})

function account(
  id: string,
  extra: Partial<InstanceSummary> = {}
): InstanceSummary {
  return { id, name: id, enabled: true, use_as_backup: true, ...extra }
}

function ready(
  id: string,
  extra: Partial<ReadinessSnapshot> = {}
): ReadinessSnapshot {
  return {
    instance: id,
    launch: { type: "ready" },
    auth: "signed_in",
    install: { type: "idle" },
    ...extra,
  }
}

function blockedOn(
  id: string,
  reason: BlockReason,
  fix: ReadinessFix,
  extra: Partial<ReadinessSnapshot> = {}
): ReadinessSnapshot {
  return ready(id, { launch: { type: "blocked", reason }, fix, ...extra })
}

/** A promise the test settles by hand, to answer out of order. */
function deferred<T>() {
  let settle: (value: T) => void = () => {}
  const promise = new Promise<T>((resolve) => {
    settle = resolve
  })
  return { promise, settle }
}

const WORK = account("codex@work", {
  name: "Work",
  color: "#cf222e",
  account_mode: "share_history",
})
const HOME = account("codex@home", {
  name: "Home",
  account_mode: "separate_folder",
})
const GATEWAY = account("codex@gateway", {
  name: "Gateway",
  account_mode: "preset",
  use_as_backup: false,
})
const OLD = account("codex@old", {
  name: "Old",
  account_mode: "separate_folder",
  enabled: false,
  use_as_backup: false,
  removed_at: "2026-12-01T00:00:00Z",
})

let pushReadiness: ((snapshot: ReadinessSnapshot) => void) | null = null

function setUp({
  instances = [WORK, account("codex"), OLD, HOME, GATEWAY],
  modes = ["separate_folder", "share_history"] as AccountMode[],
  readiness = [] as ReadinessSnapshot[],
} = {}) {
  vi.mocked(listAgentInstances).mockResolvedValue([
    account("claude_code"),
    ...instances,
  ])
  vi.mocked(getAgentAccountModes).mockResolvedValue(modes)
  vi.mocked(listAgentReadiness).mockResolvedValue(readiness)
}

function renderSection(props: Partial<AgentAccountsSectionProps> = {}) {
  const ui = (next: Partial<AgentAccountsSectionProps>) => (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <AgentAccountsSection kind="codex" {...next} />
    </NextIntlClientProvider>
  )
  const view = render(ui(props))
  return {
    rerender: (next: Partial<AgentAccountsSectionProps>) =>
      view.rerender(ui(next)),
  }
}

async function rows() {
  const list = await screen.findByRole("list", { name: "Accounts" })
  return within(list)
    .getAllByRole("listitem")
    .map((row) => row.getAttribute("data-instance"))
}

/** An account's row in the list, its details too when they're open. */
async function rowOf(id: string) {
  const list = await screen.findByRole("list", { name: "Accounts" })
  const row = within(list)
    .getAllByRole("listitem")
    .find((item) => item.getAttribute("data-instance") === id)
  if (!row) throw new Error(`no row for ${id}`)
  return within(row)
}

/** Opens an account's details on the desktop: its row's toggle, whose
 *  name starts with the account's. */
async function openAccount(name: string) {
  const toggle = new RegExp(`^${name}`)
  fireEvent.click(await screen.findByRole("button", { name: toggle }))
}

const ALL_CALLS = [
  createAgentInstance,
  updateAgentInstance,
  setAgentBackupOrder,
  deleteAgentInstance,
  setAutoSwitchOnLimit,
  repairAgentInstanceSharing,
  refreshAgentReadiness,
]

beforeEach(() => {
  vi.clearAllMocks()
  pushReadiness = null
  drag.reorder = null
  drag.drop = null
  setUp()
  vi.mocked(getAutoSwitchOnLimit).mockResolvedValue(false)
  vi.mocked(getAgentInstanceEnv).mockResolvedValue({})
  vi.mocked(refreshAgentReadiness).mockResolvedValue([])
  vi.mocked(subscribeAgentReadiness).mockImplementation((cb) => {
    pushReadiness = cb
    return () => {}
  })
})

describe("AgentAccountsSection", () => {
  it("lists the default account first, then the added ones, without deleted ones", async () => {
    renderSection()
    expect(await rows()).toEqual([
      "codex",
      "codex@work",
      "codex@home",
      "codex@gateway",
    ])
    const list = screen.getByRole("list", { name: "Accounts" })
    const first = within(within(list).getAllByRole("listitem")[0])
    expect(first.getByText("Codex")).toBeInTheDocument()
    expect(first.getByText("Default")).toBeInTheDocument()
    expect(screen.queryByText("Old")).toBeNull()
  })

  it("shows each account's readiness, never an unknown sign-in as signed out", async () => {
    setUp({
      readiness: [
        // Blocked on a sign-in Codeg can't see: still unknown, not out.
        blockedOn("codex", "needs_sign_in", "sign_in", { auth: "unknown" }),
        blockedOn("codex@work", "needs_sign_in", "sign_in", {
          auth: "signed_out",
        }),
        ready("codex@home"),
      ],
    })
    renderSection()
    const unknown = await screen.findByText("Sign-in status unknown")
    expect(unknown).toBeInTheDocument()
    expect(screen.getByText("Not signed in")).toBeInTheDocument()
    expect(screen.getByText("Signed in")).toBeInTheDocument()

    // A pushed snapshot replaces what the row says.
    await waitFor(() => expect(pushReadiness).not.toBeNull())
    act(() => pushReadiness?.(ready("codex@work")))
    expect(screen.queryByText("Not signed in")).toBeNull()
    expect(screen.getAllByText("Signed in")).toHaveLength(2)
  })

  it("signs an account in from its row and re-checks it afterwards", async () => {
    setUp({
      readiness: [
        ready("codex@work", {
          launch: { type: "blocked", reason: "needs_sign_in" },
          auth: "signed_out",
          fix: "sign_in",
        }),
      ],
    })
    renderSection()
    fireEvent.click(await screen.findByRole("button", { name: "Sign in" }))
    const dialog = screen.getByTestId("sign-in")
    expect(dialog).toHaveAttribute("data-instance", "codex@work")

    const close = within(dialog).getByRole("button", { name: "close sign-in" })
    fireEvent.click(close)
    expect(screen.queryByTestId("sign-in")).toBeNull()
    expect(refreshAgentReadiness).toHaveBeenCalledWith("codex@work")
  })

  it("never lets an older re-check overwrite a newer push", async () => {
    const out = blockedOn("codex@work", "needs_sign_in", "sign_in", {
      auth: "signed_out",
    })
    setUp({ readiness: [out] })
    const recheck = deferred<ReadinessSnapshot[]>()
    vi.mocked(refreshAgentReadiness).mockReturnValue(recheck.promise)
    renderSection()
    fireEvent.click(await screen.findByRole("button", { name: "Sign in" }))
    fireEvent.click(screen.getByRole("button", { name: "close sign-in" }))
    expect(refreshAgentReadiness).toHaveBeenCalledWith("codex@work")

    // The push comes first; the re-check, asked before it, answers after.
    act(() => pushReadiness?.(ready("codex@work")))
    expect(screen.getByText("Signed in")).toBeInTheDocument()
    await act(async () => recheck.settle([out]))
    expect(screen.getByText("Signed in")).toBeInTheDocument()
    expect(screen.queryByText("Not signed in")).toBeNull()
  })

  it("offers sign-in and repair only where the account's mode has them", async () => {
    setUp({
      readiness: [
        blockedOn("codex@gateway", "needs_sign_in", "sign_in"),
        blockedOn("codex@home", "broken", "repair_shared_folder"),
        blockedOn("codex@work", "broken", "repair_shared_folder"),
      ],
    })
    renderSection({ selectedInstance: "codex@gateway" })
    const work = await rowOf("codex@work")
    expect(
      await work.findByRole("button", { name: "Repair shared folder" })
    ).toBeInTheDocument()

    // A preset signs in through the account it's a preset of: no sign-in
    // on its row or in its details, though its readiness asks for one.
    const gateway = await rowOf("codex@gateway")
    expect(gateway.getByText(/Not signed in/)).toBeInTheDocument()
    expect(gateway.getByLabelText("Name")).toHaveValue("Gateway")
    expect(gateway.queryByRole("button", { name: /^Sign in/ })).toBeNull()

    // A folder of its own has nothing shared to repair.
    const home = await rowOf("codex@home")
    expect(home.getByText(/Can't start/)).toBeInTheDocument()
    expect(
      home.queryByRole("button", { name: "Repair shared folder" })
    ).toBeNull()
  })

  describe("adding an account", () => {
    async function openAdd() {
      const add = await screen.findByRole("button", { name: "Add account" })
      await waitFor(() => expect(add).toBeEnabled())
      fireEvent.click(add)
      return screen.findByRole("dialog")
    }

    it("offers the ways getAgentAccountModes returns, sharing first", async () => {
      renderSection()
      const dialog = await openAdd()
      expect(getAgentAccountModes).toHaveBeenCalledWith("codex")
      const ways = within(dialog).getByRole("radiogroup", {
        name: "Sign-in and history",
      })
      const radios = within(ways).getAllByRole("radio")
      expect(radios).toHaveLength(2)
      expect(radios[0]).toHaveAccessibleName(/^Separate folder/)
      expect(radios[1]).toHaveAccessibleName(/^Shares history/)
      expect(radios[1]).toBeChecked()
      expect(
        within(dialog).getByRole("button", { name: "Save and sign in" })
      ).toBeInTheDocument()
    })

    it("offers only a preset when that is all the kind has, with nothing to sign in", async () => {
      setUp({ modes: ["preset"] })
      renderSection()
      const dialog = await openAdd()
      const ways = within(dialog).getByRole("radiogroup", {
        name: "Sign-in and history",
      })
      const radios = within(ways).getAllByRole("radio")
      expect(radios).toHaveLength(1)
      expect(radios[0]).toHaveAccessibleName(/Preset/)
      expect(
        within(dialog).getByRole("button", { name: "Save" })
      ).toBeInTheDocument()
      expect(within(dialog).queryByLabelText("Folder (optional)")).toBeNull()
    })

    it("can't add when the kind offers no way to", async () => {
      setUp({ modes: [] })
      renderSection()
      await rows()
      await waitFor(() => expect(getAgentAccountModes).toHaveBeenCalled())
      const add = screen.getByRole("button", { name: "Add account" })
      expect(add).toBeDisabled()
    })

    it("validates the name, the id and the variables", async () => {
      renderSection()
      const dialog = await openAdd()
      const save = within(dialog).getByRole("button", {
        name: "Save and sign in",
      })
      expect(save).toBeDisabled()

      // The id follows the name; "work" is taken.
      fireEvent.change(within(dialog).getByLabelText("Name"), {
        target: { value: "Work" },
      })
      const slug = within(dialog).getByLabelText("ID")
      expect(slug).toHaveValue("work")
      const taken = /This ID is already used/
      expect(within(dialog).getByText(taken)).toBeInTheDocument()
      expect(save).toBeDisabled()

      // A deleted account's id stays taken.
      fireEvent.change(slug, { target: { value: "old" } })
      expect(within(dialog).getByText(taken)).toBeInTheDocument()

      fireEvent.change(slug, { target: { value: "Work 2" } })
      const invalid = /Use only lowercase letters/
      expect(within(dialog).getByText(invalid)).toBeInTheDocument()
      expect(save).toBeDisabled()

      fireEvent.change(slug, { target: { value: "work-2" } })
      expect(save).toBeEnabled()

      const env = within(dialog).getByLabelText("Environment variables")
      fireEvent.change(env, { target: { value: "A=1\nnope" } })
      const badLine = within(dialog).getByText(/aren't KEY=VALUE: 2/)
      expect(badLine).toBeInTheDocument()
      expect(save).toBeDisabled()

      fireEvent.change(env, { target: { value: "A=1" } })
      expect(save).toBeEnabled()
    })

    it("adds a sharing account, then signs it in", async () => {
      const created = account("codex@work-2", {
        name: "Work 2",
        account_mode: "share_history",
      })
      vi.mocked(createAgentInstance).mockResolvedValue(created)
      renderSection()
      const dialog = await openAdd()
      fireEvent.change(within(dialog).getByLabelText("Name"), {
        target: { value: "Work 2" },
      })
      const env = within(dialog).getByLabelText("Environment variables")
      fireEvent.change(env, {
        target: { value: "OPENAI_BASE_URL=https://gw" },
      })
      fireEvent.click(
        within(dialog).getByRole("button", { name: "Save and sign in" })
      )

      await waitFor(() =>
        expect(createAgentInstance).toHaveBeenCalledWith({
          kind: "codex",
          slug: "work-2",
          name: "Work 2",
          // The first colour no other account has.
          color: "#bc4c00",
          accountMode: "share_history",
          shareWith: "codex",
          env: { OPENAI_BASE_URL: "https://gw" },
        })
      )
      const signIn = await screen.findByTestId("sign-in")
      expect(signIn).toHaveAttribute("data-instance", "codex@work-2")
      expect(await rows()).toContain("codex@work-2")
    })

    it("sends a separate folder as typed", async () => {
      vi.mocked(createAgentInstance).mockResolvedValue(
        account("codex@lab", { name: "Lab", account_mode: "separate_folder" })
      )
      renderSection()
      const dialog = await openAdd()
      const ways = within(dialog).getByRole("radiogroup", {
        name: "Sign-in and history",
      })
      fireEvent.click(within(ways).getByRole("radio", { name: /^Separate/ }))
      fireEvent.change(within(dialog).getByLabelText("Name"), {
        target: { value: "Lab" },
      })
      fireEvent.change(within(dialog).getByLabelText("Folder (optional)"), {
        target: { value: "~/codex lab" },
      })
      fireEvent.click(
        within(dialog).getByRole("button", { name: "Save and sign in" })
      )
      await waitFor(() => expect(createAgentInstance).toHaveBeenCalled())
      const [input] = vi.mocked(createAgentInstance).mock.calls[0]
      // Not expanded or resolved: the backend reads it.
      expect(input).toMatchObject({
        slug: "lab",
        accountMode: "separate_folder",
        homeDir: "~/codex lab",
      })
      expect(input).not.toHaveProperty("shareWith")
    })

    it("keeps the dialog open with the reason when adding fails", async () => {
      vi.mocked(createAgentInstance).mockRejectedValue(
        new Error("the home directory must be an absolute path: ~/x")
      )
      renderSection()
      const dialog = await openAdd()
      fireEvent.change(within(dialog).getByLabelText("Name"), {
        target: { value: "Lab" },
      })
      fireEvent.click(
        within(dialog).getByRole("button", { name: "Save and sign in" })
      )
      expect(
        await within(dialog).findByText(/must be an absolute path/)
      ).toBeVisible()
      expect(screen.getByRole("dialog")).toBeInTheDocument()
      expect(screen.queryByTestId("sign-in")).toBeNull()
    })
  })

  describe("editing an account", () => {
    it("saves a name or colour with updateAgentInstance alone", async () => {
      vi.mocked(updateAgentInstance)
        .mockResolvedValueOnce({ ...WORK, name: "Work 2" })
        .mockResolvedValueOnce({ ...WORK, name: "Work 2", color: "#0969da" })
      renderSection()
      await openAccount("Work")
      fireEvent.change(screen.getByLabelText("Name"), {
        target: { value: "  Work 2 " },
      })
      fireEvent.click(screen.getByRole("button", { name: "Save" }))
      await waitFor(() =>
        expect(updateAgentInstance).toHaveBeenCalledWith("codex@work", {
          name: "Work 2",
        })
      )

      fireEvent.click(screen.getByRole("radio", { name: "#0969da" }))
      fireEvent.click(screen.getByRole("button", { name: "Save" }))
      await waitFor(() =>
        expect(updateAgentInstance).toHaveBeenLastCalledWith("codex@work", {
          color: "#0969da",
        })
      )
      // Nothing restarts or re-checks for a name or colour.
      for (const call of ALL_CALLS) {
        if (call !== updateAgentInstance) expect(call).not.toHaveBeenCalled()
      }
    })

    it("flips Use as backup and On with updateAgentInstance", async () => {
      vi.mocked(updateAgentInstance).mockResolvedValue({
        ...WORK,
        use_as_backup: false,
      })
      renderSection()
      await openAccount("Work")
      const backup = screen.getByRole("switch", { name: "Use as backup" })
      expect(backup).toBeChecked()
      fireEvent.click(backup)
      await waitFor(() =>
        expect(updateAgentInstance).toHaveBeenCalledWith("codex@work", {
          useAsBackup: false,
        })
      )
      await waitFor(() => expect(backup).not.toBeChecked())

      fireEvent.click(screen.getByRole("switch", { name: "On" }))
      await waitFor(() =>
        expect(updateAgentInstance).toHaveBeenLastCalledWith("codex@work", {
          enabled: false,
        })
      )
    })

    it("reads the variables before they can be edited, then saves them", async () => {
      const saved = deferred<Record<string, string>>()
      vi.mocked(getAgentInstanceEnv).mockReturnValue(saved.promise)
      vi.mocked(updateAgentInstance).mockResolvedValue(WORK)
      renderSection()
      await openAccount("Work")
      expect(getAgentInstanceEnv).toHaveBeenCalledWith("codex@work")
      const env = screen.getByLabelText("Environment variables")
      const save = screen.getByRole("button", { name: "Save variables" })
      // Shut until read: saving replaces them all.
      expect(env).toBeDisabled()
      expect(save).toBeDisabled()

      await act(async () => saved.settle({ A: "1" }))
      expect(env).toHaveValue("A=1")
      expect(save).toBeDisabled()
      fireEvent.change(env, { target: { value: "A=1\nB=2" } })
      fireEvent.click(save)
      await waitFor(() =>
        expect(updateAgentInstance).toHaveBeenCalledWith("codex@work", {
          env: { A: "1", B: "2" },
        })
      )
    })

    it("keeps the variables shut when they can't be read", async () => {
      vi.mocked(getAgentInstanceEnv).mockRejectedValue(
        new Error("no such account")
      )
      renderSection()
      await openAccount("Work")
      expect(await screen.findByText(/no such account/)).toBeVisible()
      expect(screen.getByLabelText("Environment variables")).toBeDisabled()
    })

    it("lets the default account only be a backup or not", async () => {
      renderSection()
      await openAccount("Codex")
      expect(
        screen.getByRole("switch", { name: "Use as backup" })
      ).toBeInTheDocument()
      expect(screen.queryByLabelText("Name")).toBeNull()
      expect(screen.queryByRole("switch", { name: "On" })).toBeNull()
      expect(screen.queryByLabelText("Environment variables")).toBeNull()
      const del = screen.queryByRole("button", { name: "Delete account" })
      expect(del).toBeNull()
    })
  })

  describe("deleting an account", () => {
    it("asks first and says what stays", async () => {
      vi.mocked(deleteAgentInstance).mockResolvedValue(undefined)
      renderSection()
      await openAccount("Work")
      fireEvent.click(screen.getByRole("button", { name: "Delete account" }))
      const confirm = await screen.findByRole("alertdialog")
      expect(within(confirm).getByText("Delete Work?")).toBeInTheDocument()
      expect(
        within(confirm).getByText(/move to the default account/)
      ).toBeInTheDocument()
      expect(
        within(confirm).getByText(
          /A folder you chose yourself is left as it is/
        )
      ).toBeInTheDocument()
      expect(deleteAgentInstance).not.toHaveBeenCalled()

      fireEvent.click(within(confirm).getByRole("button", { name: "Delete" }))
      await waitFor(() =>
        expect(deleteAgentInstance).toHaveBeenCalledWith("codex@work")
      )
      await waitFor(() => expect(screen.queryByText("Work")).toBeNull())
    })

    it("shows a refusal in the confirmation", async () => {
      vi.mocked(deleteAgentInstance).mockRejectedValue(
        new Error("Delete or move the accounts sharing it first")
      )
      renderSection()
      await openAccount("Home")
      fireEvent.click(screen.getByRole("button", { name: "Delete account" }))
      const confirm = await screen.findByRole("alertdialog")
      fireEvent.click(within(confirm).getByRole("button", { name: "Delete" }))
      expect(
        await within(confirm).findByText(/accounts sharing it first/)
      ).toBeVisible()
      expect(screen.getByRole("alertdialog")).toBeInTheDocument()
    })
  })

  it("offers Repair shared folder only for accounts that share history", async () => {
    vi.mocked(repairAgentInstanceSharing).mockResolvedValue(undefined)
    const { rerender } = renderSection({ selectedInstance: "codex@home" })
    expect(await screen.findByLabelText("Name")).toHaveValue("Home")
    expect(
      screen.queryByRole("button", { name: "Repair shared folder" })
    ).toBeNull()

    rerender({ selectedInstance: "codex@gateway" })
    expect(screen.getByLabelText("Name")).toHaveValue("Gateway")
    expect(
      screen.queryByRole("button", { name: "Repair shared folder" })
    ).toBeNull()

    rerender({ selectedInstance: "codex@work" })
    expect(screen.getByLabelText("Name")).toHaveValue("Work")
    const repair = screen.getByRole("button", { name: "Repair shared folder" })
    fireEvent.click(repair)
    await waitFor(() =>
      expect(repairAgentInstanceSharing).toHaveBeenCalledWith("codex@work")
    )
    await waitFor(() =>
      expect(refreshAgentReadiness).toHaveBeenCalledWith("codex@work")
    )
  })

  describe("usage limits", () => {
    it("switches accounts automatically only once turned on, for every agent", async () => {
      vi.mocked(setAutoSwitchOnLimit).mockResolvedValue(undefined)
      renderSection()
      const toggle = await screen.findByRole("switch", {
        name: "Switch accounts automatically on usage limits",
      })
      await waitFor(() => expect(toggle).toBeEnabled())
      expect(toggle).not.toBeChecked()
      fireEvent.click(toggle)
      expect(setAutoSwitchOnLimit).toHaveBeenCalledWith(true)
      expect(toggle).toBeChecked()
    })

    it("puts the switch back when saving it fails", async () => {
      vi.mocked(setAutoSwitchOnLimit).mockRejectedValue(new Error("db"))
      renderSection()
      const toggle = await screen.findByRole("switch", {
        name: "Switch accounts automatically on usage limits",
      })
      await waitFor(() => expect(toggle).toBeEnabled())
      fireEvent.click(toggle)
      await waitFor(() => expect(toggle).not.toBeChecked())
    })

    it("orders the backups by dragging and saves the whole order", async () => {
      vi.mocked(setAgentBackupOrder).mockResolvedValue(undefined)
      renderSection()
      const order = await screen.findByRole("list", { name: "Backup order" })
      const placed = within(order)
        .getAllByRole("listitem")
        .map((row) => row.getAttribute("data-instance"))
      // The preset isn't a backup, so it isn't in the order.
      expect(placed).toEqual(["codex@work", "codex", "codex@home"])

      act(() => drag.reorder?.(["codex@home", "codex@work", "codex"]))
      act(() => drag.drop?.())
      await waitFor(() =>
        expect(setAgentBackupOrder).toHaveBeenCalledWith("codex", [
          "codex@home",
          "codex@work",
          "codex",
          "codex@gateway",
        ])
      )
    })
  })
})

describe("AgentAccountsSection on the phone", () => {
  it("renders under MobileUiProvider", async () => {
    render(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <MobileUiProvider>
          <AgentAccountsSection kind="codex" />
        </MobileUiProvider>
      </NextIntlClientProvider>
    )
    expect(await rows()).toHaveLength(4)
    expect(screen.getByRole("button", { name: "Add account" })).toBeVisible()
    expect(
      screen.getByRole("switch", {
        name: "Switch accounts automatically on usage limits",
      })
    ).toBeInTheDocument()
  })

  it("opens an account as a level of its own through the provider's layout", async () => {
    const onSelectInstance = vi.fn()
    // A stand-in for the phone's layout: the list, or one account's details.
    const phoneLayout = (parts: AgentAccountsParts) =>
      parts.selected ? (
        <section aria-label="account">{parts.detail}</section>
      ) : (
        <nav aria-label="accounts">
          {parts.accounts.map((item) => (
            <AccountRow
              key={item.id}
              item={item}
              parts={parts}
              onOpen={() => parts.select(item.id)}
            />
          ))}
        </nav>
      )
    const ui = (selectedInstance: string | null) => (
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <MobileUiProvider>
          <AgentAccountsLayoutProvider
            value={{
              selectedInstance,
              onSelectInstance,
              renderLayout: phoneLayout,
            }}
          >
            <AgentAccountsSection kind="codex" />
          </AgentAccountsLayoutProvider>
        </MobileUiProvider>
      </NextIntlClientProvider>
    )
    const view = render(ui(null))
    const list = await screen.findByRole("navigation", { name: "accounts" })
    fireEvent.click(await within(list).findByRole("button", { name: /^Work/ }))
    expect(onSelectInstance).toHaveBeenCalledWith("codex@work")
    // The owner keeps the selection: nothing opens until it says so.
    expect(screen.queryByRole("region", { name: "account" })).toBeNull()

    view.rerender(ui("codex@work"))
    const detail = screen.getByRole("region", { name: "account" })
    expect(within(detail).getByLabelText("Name")).toHaveValue("Work")
    expect(listAgentInstances).toHaveBeenCalledTimes(1)
  })
})
