import { render, screen, waitFor, within } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("@/lib/transport", async () =>
  (await import("@/lib/extensions/mock-transport")).mockTransportModule()
)

import fragment from "@/i18n/extensions/U4.json"
import {
  appCommandError,
  createMockTransport,
  type MockTransport,
} from "@/lib/extensions/mock-transport"
import type { SettingsSchema, SettingsView } from "@/lib/extensions/types.gen"

import { ExtensionSettingsForm } from "./index"

const m = fragment.en

/** Fragment text with its `{placeholders}` filled in. */
function fill(text: string, values: Record<string, string>): string {
  return text.replace(/\{(\w+)\}/g, (whole, name: string) =>
    name in values ? values[name] : whole
  )
}

const SCHEMA: SettingsSchema = {
  version: 1,
  fields: [
    {
      key: "site",
      type: "string",
      title: { en: "Site", "zh-CN": "站点" },
      description: { en: "Where the board lives", "zh-CN": "看板所在的地址" },
      placeholder: { en: "https://example.com" },
      required: true,
    },
    {
      key: "limit",
      type: "integer",
      title: { en: "Limit" },
      min: 1,
      max: 60,
      default: 2,
    },
    { key: "ratio", type: "number", title: { en: "Ratio" } },
    { key: "notify", type: "boolean", title: { en: "Notify" }, default: true },
    {
      key: "mode",
      type: "string",
      title: { en: "Mode", "zh-CN": "模式" },
      enum: ["deny", "ask"],
      enumTitles: [
        { en: "Deny", "zh-CN": "拒绝" },
        { en: "Ask me", "zh-CN": "问我" },
      ],
      default: "deny",
    },
    {
      key: "jobs",
      type: "string",
      title: { en: "Jobs" },
      multiline: true,
    },
    {
      key: "token",
      type: "string",
      title: { en: "Token", "zh-CN": "令牌" },
      secret: true,
      required: true,
    },
  ],
}

function settingsView(overrides: Partial<SettingsView> = {}): SettingsView {
  return {
    instance: "acme.board",
    target: { kind: "installed", record: 3 },
    schema: SCHEMA,
    values: { site: "https://ci.acme.dev" },
    setSecretKeys: [],
    issues: [],
    ...overrides,
  }
}

let backend: MockTransport

beforeEach(() => {
  backend = createMockTransport({ mode: "web" })
})

function renderForm(
  options: {
    locale?: "en" | "zh-CN"
    onSaved?: (view: SettingsView) => void
    onCancel?: () => void
    emptyText?: string
  } = {}
) {
  const locale = options.locale ?? "en"
  const onSaved = options.onSaved ?? vi.fn()
  const view = render(
    <NextIntlClientProvider
      locale={locale}
      messages={{ extensions: { U4: fragment[locale] } } as never}
      onError={() => {}}
    >
      <ExtensionSettingsForm
        instance="acme.board"
        onSaved={onSaved}
        onCancel={options.onCancel}
        emptyText={options.emptyText}
      />
    </NextIntlClientProvider>
  )
  return { onSaved, ...view }
}

async function saveButton() {
  return screen.findByRole("button", { name: m.actions.save })
}

describe("extension settings form", () => {
  it("renders string, number, integer, boolean and enum fields from the schema", async () => {
    backend.answer("extensions_settings_get", settingsView())
    renderForm()

    const site = await screen.findByRole("textbox", { name: /^Site/ })
    expect(site).toHaveValue("https://ci.acme.dev")
    expect(site).toHaveAttribute("placeholder", "https://example.com")
    // Not stored: the declared default is shown.
    expect(screen.getByRole("textbox", { name: /^Limit/ })).toHaveValue("2")
    expect(screen.getByRole("textbox", { name: /^Ratio/ })).toHaveValue("")
    expect(screen.getByRole("switch", { name: /^Notify/ })).toBeChecked()
    expect(screen.getByRole("combobox", { name: /^Mode/ })).toHaveTextContent(
      "Deny"
    )
    expect(
      screen.getByText(fill(m.range.between, { min: "1", max: "60" }))
    ).toBeInTheDocument()
    expect(backend.lastCall("extensions_settings_get")?.args).toEqual({
      instance: "acme.board",
    })
  })

  it("ends in Cancel and Save when there is something to set", async () => {
    backend.answer("extensions_settings_get", settingsView())
    renderForm({ onCancel: vi.fn() })

    expect(await saveButton()).toBeInTheDocument()
    expect(
      screen.getByRole("button", { name: m.actions.cancel })
    ).toBeInTheDocument()
    expect(screen.queryByRole("button", { name: m.actions.close })).toBeNull()
  })

  it("offers only Close when there is nothing to set", async () => {
    backend.answer(
      "extensions_settings_get",
      settingsView({ schema: { version: 1, fields: [] }, values: {} })
    )
    const onCancel = vi.fn()
    const first = renderForm({ onCancel })

    expect(await screen.findByText(m.noSettings)).toBeInTheDocument()
    expect(screen.getAllByRole("button")).toHaveLength(1)
    const user = userEvent.setup()
    await user.click(screen.getByRole("button", { name: m.actions.close }))
    expect(onCancel).toHaveBeenCalled()
    first.unmount()

    // Without a way to leave, no row at all; a caller may say it its way.
    renderForm({ emptyText: "Nothing else to set." })
    expect(await screen.findByText("Nothing else to set.")).toBeInTheDocument()
    expect(screen.queryAllByRole("button")).toHaveLength(0)
  })

  it("renders a multiline string as a text area", async () => {
    backend.answer(
      "extensions_settings_get",
      settingsView({
        values: { site: "x", jobs: "acme-web/main\nacme-web/release" },
      })
    )
    renderForm()

    const jobs = await screen.findByRole("textbox", { name: /^Jobs/ })
    expect(jobs.tagName).toBe("TEXTAREA")
    expect(jobs).toHaveValue("acme-web/main\nacme-web/release")
    expect(screen.getByRole("textbox", { name: /^Site/ }).tagName).toBe("INPUT")
  })

  it("checks min and max before saving", async () => {
    backend.answer("extensions_settings_get", settingsView())
    backend.answer("extensions_settings_save", settingsView())
    renderForm()
    const user = userEvent.setup()

    const limit = await screen.findByRole("textbox", { name: /^Limit/ })
    await user.clear(limit)
    await user.type(limit, "0")
    await user.click(await saveButton())
    expect(
      screen.getByText(fill(m.problem.belowMin, { min: "1" }))
    ).toBeInTheDocument()
    expect(backend.callsTo("extensions_settings_save")).toHaveLength(0)

    await user.clear(limit)
    await user.type(limit, "61")
    await user.click(await saveButton())
    expect(
      screen.getByText(fill(m.problem.aboveMax, { max: "60" }))
    ).toBeInTheDocument()

    await user.clear(limit)
    await user.type(limit, "2.5")
    await user.click(await saveButton())
    expect(screen.getByText(m.problem.notAnInteger)).toBeInTheDocument()

    const ratio = screen.getByRole("textbox", { name: /^Ratio/ })
    await user.type(ratio, "abc")
    await user.click(await saveButton())
    expect(screen.getByText(m.problem.notANumber)).toBeInTheDocument()
    expect(backend.callsTo("extensions_settings_save")).toHaveLength(0)

    await user.clear(limit)
    await user.type(limit, "60")
    await user.clear(ratio)
    await user.type(ratio, "0.5")
    await user.click(await saveButton())
    await waitFor(() =>
      expect(backend.callsTo("extensions_settings_save")).toHaveLength(1)
    )
    expect(backend.lastCall("extensions_settings_save")?.args.values).toEqual({
      site: "https://ci.acme.dev",
      limit: 60,
      ratio: 0.5,
    })
  })

  it("shows a secret field only as set or not set", async () => {
    backend.answer(
      "extensions_settings_get",
      settingsView({ setSecretKeys: ["token"] })
    )
    const first = renderForm()

    expect(await screen.findByText(m.secret.set)).toBeInTheDocument()
    expect(screen.queryByText(m.secret.notSet)).not.toBeInTheDocument()
    // No control shows or edits the value in the form itself.
    expect(
      screen.queryByRole("textbox", { name: /^Token/ })
    ).not.toBeInTheDocument()
    expect(document.querySelector('input[type="password"]')).toBeNull()
    expect(
      screen.getByRole("button", {
        name: fill(m.secret.clearLabel, { title: "Token" }),
      })
    ).toBeInTheDocument()
    first.unmount()

    backend.answer("extensions_settings_get", settingsView())
    renderForm()
    expect(await screen.findByText(m.secret.notSet)).toBeInTheDocument()
    expect(
      screen.queryByRole("button", {
        name: fill(m.secret.clearLabel, { title: "Token" }),
      })
    ).not.toBeInTheDocument()
  })

  it("sets and clears a secret with extensions_settings_set_secret", async () => {
    backend.answer("extensions_settings_get", settingsView())
    backend.answerOnce(
      "extensions_settings_set_secret",
      settingsView({ setSecretKeys: ["token"] })
    )
    backend.answerOnce("extensions_settings_set_secret", settingsView())
    const { onSaved } = renderForm()
    const user = userEvent.setup()

    await user.click(
      await screen.findByRole("button", {
        name: fill(m.secret.setLabel, { title: "Token" }),
      })
    )
    const dialog = await screen.findByRole("dialog")
    await user.type(
      within(dialog).getByLabelText(m.secret.inputLabel),
      "s3cr3t"
    )
    await user.click(
      within(dialog).getByRole("button", { name: m.secret.confirm })
    )

    await waitFor(() =>
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument()
    )
    expect(backend.lastCall("extensions_settings_set_secret")?.args).toEqual({
      instance: "acme.board",
      target: { kind: "installed", record: 3 },
      key: "token",
      value: "s3cr3t",
    })
    expect(await screen.findByText(m.secret.set)).toBeInTheDocument()
    expect(document.body.innerHTML).not.toContain("s3cr3t")
    expect(onSaved).toHaveBeenCalledTimes(1)

    await user.click(
      screen.getByRole("button", {
        name: fill(m.secret.clearLabel, { title: "Token" }),
      })
    )
    await waitFor(() =>
      expect(backend.callsTo("extensions_settings_set_secret")).toHaveLength(2)
    )
    expect(backend.lastCall("extensions_settings_set_secret")?.args).toEqual({
      instance: "acme.board",
      target: { kind: "installed", record: 3 },
      key: "token",
      value: null,
    })
    expect(await screen.findByText(m.secret.notSet)).toBeInTheDocument()
    expect(backend.callsTo("extensions_settings_save")).toHaveLength(0)
  })

  it("drops the typed secret when the secret dialog closes", async () => {
    backend.answer("extensions_settings_get", settingsView())
    renderForm()
    const user = userEvent.setup()
    const setButton = await screen.findByRole("button", {
      name: fill(m.secret.setLabel, { title: "Token" }),
    })

    await user.click(setButton)
    let dialog = await screen.findByRole("dialog")
    await user.type(
      within(dialog).getByLabelText(m.secret.inputLabel),
      "s3cr3t"
    )
    await user.click(
      within(dialog).getByRole("button", { name: m.secret.cancel })
    )
    await waitFor(() =>
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument()
    )
    expect(document.body.innerHTML).not.toContain("s3cr3t")

    // Opened again: the input starts empty, nothing was kept.
    await user.click(setButton)
    dialog = await screen.findByRole("dialog")
    expect(within(dialog).getByLabelText(m.secret.inputLabel)).toHaveValue("")
    expect(backend.callsTo("extensions_settings_set_secret")).toHaveLength(0)
  })

  it("saves the non-secret values with the target it read", async () => {
    const saved = settingsView({
      target: { kind: "installed", record: 8 },
      values: { site: "https://new.acme.dev", jobs: "", notify: false },
    })
    backend.answer(
      "extensions_settings_get",
      settingsView({
        target: { kind: "installed", record: 7 },
        // A stored empty string stays stored (absent would mean "default").
        values: { site: "https://ci.acme.dev", jobs: "" },
        setSecretKeys: ["token"],
      })
    )
    backend.answer("extensions_settings_save", saved)
    const { onSaved } = renderForm()
    const user = userEvent.setup()

    const site = await screen.findByRole("textbox", { name: /^Site/ })
    await user.clear(site)
    await user.type(site, "https://new.acme.dev")
    await user.click(screen.getByRole("switch", { name: /^Notify/ }))
    await user.click(await saveButton())

    await waitFor(() => expect(onSaved).toHaveBeenCalledWith(saved))
    expect(backend.lastCall("extensions_settings_save")?.args).toEqual({
      instance: "acme.board",
      target: { kind: "installed", record: 7 },
      // Untouched fields stay out (their defaults keep applying); the secret
      // never travels with the values.
      values: { site: "https://new.acme.dev", jobs: "", notify: false },
    })
    expect(backend.callsTo("extensions_settings_set_secret")).toHaveLength(0)
    // The form now shows what the save returned.
    expect(screen.getByRole("textbox", { name: /^Jobs/ })).toHaveValue("")
    expect(screen.getByRole("switch", { name: /^Notify/ })).not.toBeChecked()
  })

  it("rereads when the save is refused because the settings changed", async () => {
    backend.answerOnce("extensions_settings_get", settingsView())
    backend.answer(
      "extensions_settings_get",
      settingsView({
        target: { kind: "installed", record: 4 },
        values: { site: "https://other.acme.dev" },
      })
    )
    backend.failOnce(
      "extensions_settings_save",
      appCommandError(
        "already_exists",
        "the settings changed since they were read",
        { code: -32003, message: "the settings changed since they were read" }
      )
    )
    const { onSaved } = renderForm()
    const user = userEvent.setup()

    const site = await screen.findByRole("textbox", { name: /^Site/ })
    await user.clear(site)
    await user.type(site, "https://mine.acme.dev")
    await user.click(await saveButton())

    expect(await screen.findByText(m.changed)).toBeInTheDocument()
    expect(screen.getByRole("textbox", { name: /^Site/ })).toHaveValue(
      "https://other.acme.dev"
    )
    expect(backend.callsTo("extensions_settings_get")).toHaveLength(2)
    expect(onSaved).not.toHaveBeenCalled()

    // The next save goes against the generation just read.
    backend.answer("extensions_settings_save", settingsView())
    await user.click(await saveButton())
    await waitFor(() =>
      expect(backend.callsTo("extensions_settings_save")).toHaveLength(2)
    )
    expect(backend.lastCall("extensions_settings_save")?.args.target).toEqual({
      kind: "installed",
      record: 4,
    })
  })

  it("restores the schema defaults without touching secrets", async () => {
    const restored = settingsView({
      target: { kind: "installed", record: 4 },
      values: {},
      setSecretKeys: ["token"],
      // `site` is required and has no default.
      issues: [{ key: "site", problem: { kind: "required" } }],
    })
    backend.answer(
      "extensions_settings_get",
      settingsView({
        values: { site: "x", limit: 30, notify: false },
        setSecretKeys: ["token"],
      })
    )
    backend.answer("extensions_settings_reset", restored)
    const { onSaved } = renderForm()
    const user = userEvent.setup()

    expect(await screen.findByRole("textbox", { name: /^Limit/ })).toHaveValue(
      "30"
    )
    await user.click(screen.getByRole("button", { name: m.actions.reset }))

    await waitFor(() => expect(onSaved).toHaveBeenCalledWith(restored))
    expect(backend.lastCall("extensions_settings_reset")?.args).toEqual({
      instance: "acme.board",
      target: { kind: "installed", record: 3 },
    })
    expect(backend.callsTo("extensions_settings_set_secret")).toHaveLength(0)
    expect(screen.getByRole("textbox", { name: /^Limit/ })).toHaveValue("2")
    expect(screen.getByRole("switch", { name: /^Notify/ })).toBeChecked()
    expect(screen.getByText(m.secret.set)).toBeInTheDocument()
  })

  it("shows the issues of settings that need repair and still saves", async () => {
    backend.answer(
      "extensions_settings_get",
      settingsView({
        values: { site: "x", limit: 99, mode: "nope", old: 1 },
        issues: [
          { key: "limit", problem: { kind: "aboveMax", max: 60 } },
          { key: "mode", problem: { kind: "notAllowed" } },
          { key: "token", problem: { kind: "secretRequired" } },
          { key: "old", problem: { kind: "unknownKey" } },
        ],
      })
    )
    // Still needs the secret, which a values save cannot set.
    const repaired = settingsView({
      target: { kind: "installed", record: 4 },
      values: { site: "x", limit: 5 },
      issues: [{ key: "token", problem: { kind: "secretRequired" } }],
    })
    backend.answer("extensions_settings_save", repaired)
    const { onSaved } = renderForm()
    const user = userEvent.setup()

    expect(await screen.findByText(m.repair.title)).toBeInTheDocument()
    expect(
      screen.getByText(fill(m.problem.aboveMax, { max: "60" }))
    ).toBeInTheDocument()
    expect(screen.getByText(m.problem.notAllowed)).toBeInTheDocument()
    expect(screen.getByText(m.problem.secretRequired)).toBeInTheDocument()
    // A key the schema no longer has is listed at the top.
    expect(
      screen.getByText(
        fill(m.issueAt, { key: "old", message: m.problem.unknownKey })
      )
    ).toBeInTheDocument()

    const limit = screen.getByRole("textbox", { name: /^Limit/ })
    await user.clear(limit)
    await user.type(limit, "5")
    const save = await saveButton()
    expect(save).toBeEnabled()
    await user.click(save)

    await waitFor(() => expect(onSaved).toHaveBeenCalledWith(repaired))
    // The unknown key and the value outside the enum are dropped.
    expect(backend.lastCall("extensions_settings_save")?.args.values).toEqual({
      site: "x",
      limit: 5,
    })
    await waitFor(() =>
      expect(
        screen.queryByText(fill(m.problem.aboveMax, { max: "60" }))
      ).not.toBeInTheDocument()
    )
    expect(screen.queryByText(m.problem.notAllowed)).not.toBeInTheDocument()
    expect(screen.getByText(m.repair.title)).toBeInTheDocument()
  })

  it("drops a field's stored issue once it is edited and says when the save went through", async () => {
    backend.answer(
      "extensions_settings_get",
      settingsView({
        values: { site: "x", limit: 99 },
        issues: [
          { key: "limit", problem: { kind: "aboveMax", max: 60 } },
          { key: "token", problem: { kind: "secretRequired" } },
        ],
      })
    )
    backend.answer(
      "extensions_settings_save",
      settingsView({
        target: { kind: "installed", record: 4 },
        values: { site: "x", limit: 5 },
        issues: [{ key: "token", problem: { kind: "secretRequired" } }],
      })
    )
    renderForm()
    const user = userEvent.setup()
    const aboveMax = fill(m.problem.aboveMax, { max: "60" })

    expect(await screen.findByText(aboveMax)).toBeInTheDocument()
    const limit = screen.getByRole("textbox", { name: /^Limit/ })
    await user.clear(limit)
    await user.type(limit, "5")
    // Edited: the stored value's issue is gone before any save; the other
    // field's stays.
    expect(screen.queryByText(aboveMax)).not.toBeInTheDocument()
    expect(screen.getByText(m.problem.secretRequired)).toBeInTheDocument()
    expect(screen.queryByText(m.saved)).not.toBeInTheDocument()

    await user.click(await saveButton())
    expect(await screen.findByText(m.saved)).toHaveAttribute("role", "status")

    // The next edit takes it away again.
    await user.type(limit, "0")
    expect(screen.queryByText(m.saved)).not.toBeInTheDocument()
  })

  it("shows field titles and descriptions in the current language", async () => {
    backend.answer("extensions_settings_get", settingsView())
    renderForm({ locale: "zh-CN" })
    const zh = fragment["zh-CN"]

    expect(
      await screen.findByRole("textbox", { name: /^站点/ })
    ).toBeInTheDocument()
    expect(screen.getByText("看板所在的地址")).toBeInTheDocument()
    expect(screen.getByRole("combobox", { name: /^模式/ })).toHaveTextContent(
      "拒绝"
    )
    expect(screen.getByText("令牌")).toBeInTheDocument()
    // No zh-CN entry: falls back to en.
    expect(screen.getByRole("textbox", { name: /^Limit/ })).toBeInTheDocument()
    expect(
      screen.getByRole("button", { name: zh.actions.save })
    ).toBeInTheDocument()
    expect(screen.getByText(zh.secret.notSet)).toBeInTheDocument()
  })
})
