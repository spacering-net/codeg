import {
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import type { CodexCatalogEndpoint } from "@/components/settings/codex-catalog-source"
import enMessages from "@/i18n/messages/en.json"
import type { CodexModelConfig, ModelProviderInfo } from "@/lib/types"

import { ModelTableDialog, type ModelTableProps } from "./model-table-dialog"

vi.mock("@/lib/api", async (orig) => ({
  ...(await orig<typeof import("@/lib/api")>()),
  listProviderModels: vi.fn(),
}))

const codex = vi.hoisted(() => ({
  endpoints: [] as unknown[],
}))
vi.mock("@/components/settings/codex-model-list-editor", () => ({
  CodexModelListEditor: ({
    value,
    onChange,
    endpoint,
  }: {
    value: CodexModelConfig
    onChange: (value: CodexModelConfig) => void
    endpoint: CodexCatalogEndpoint
  }) => {
    codex.endpoints.push(endpoint)
    return (
      <button
        type="button"
        onClick={() => onChange({ ...value, default: "gpt-5.5" })}
      >
        default: {value.default}
      </button>
    )
  },
}))

const PROVIDER: ModelProviderInfo = {
  id: 3,
  uid: "u3",
  name: "Relay",
  has_key: true,
  key_hint: "a1b2",
  no_key: false,
  endpoints: [
    { protocol: "anthropic_messages", baseUrl: "https://relay.example/claude" },
    { protocol: "openai_responses", baseUrl: "https://relay.example/v1" },
  ],
  models: [],
  preset_id: null,
  sources: [],
  created_at: "",
  updated_at: "",
}

const onSave = vi.fn()
const onOpenChange = vi.fn()

function show(props: Pick<ModelTableProps, "kind" | "protocol" | "value">) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <ModelTableDialog
        source={`${props.kind}@relay`}
        provider={PROVIDER}
        open
        onOpenChange={onOpenChange}
        onSave={onSave}
        {...props}
      />
    </NextIntlClientProvider>
  )
}

const save = () => screen.getByRole("button", { name: "Save" })

beforeEach(() => {
  vi.clearAllMocks()
  codex.endpoints.length = 0
  onSave.mockResolvedValue(true)
})

afterEach(cleanup)

describe("ModelTableDialog", () => {
  it("edits which model stands for each of Claude's, and saves them at once", async () => {
    show({
      kind: "claude_code",
      protocol: "anthropic_messages",
      value: JSON.stringify({ main: "glm-5" }),
    })
    expect(save()).toBeDisabled()
    expect(screen.getByLabelText("Main Model")).toHaveValue("glm-5")
    const name = screen.getByLabelText("Custom Model Name")
    // As typed, although what is stored is trimmed.
    fireEvent.change(name, { target: { value: "GLM " } })
    expect(name).toHaveValue("GLM ")
    fireEvent.change(screen.getByLabelText("Default Haiku Model"), {
      target: { value: "glm-5-air" },
    })
    fireEvent.click(save())
    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false))
    expect(JSON.parse(onSave.mock.calls[0][0])).toEqual({
      main: "glm-5",
      haiku: "glm-5-air",
      customOptionName: "GLM",
    })
  })

  it("stays open, with what was typed, when it couldn't be saved", async () => {
    onSave.mockResolvedValue(false)
    show({ kind: "gemini", protocol: "gemini", value: "a" })
    const model = screen.getByLabelText("Model")
    fireEvent.change(model, { target: { value: "" } })
    fireEvent.click(save())
    // Emptied: the agent decides again.
    expect(onSave).toHaveBeenCalledWith(null)
    await waitFor(() => expect(save()).toBeEnabled())
    expect(onOpenChange).not.toHaveBeenCalled()
    expect(model).toHaveValue("")
  })

  it("asks for Codex's list as the connection it is for", async () => {
    show({
      kind: "codex",
      protocol: "openai_responses",
      value: JSON.stringify({ customs: [{ slug: "a" }], default: "a" }),
    })
    const endpoint: CodexCatalogEndpoint = {
      baseUrl: "https://relay.example/v1",
      keySource: { kind: "provider", providerId: 3 },
      source: "codex@relay",
      showStatus: true,
    }
    fireEvent.click(screen.getByRole("button", { name: "default: a" }))
    expect(codex.endpoints).toContainEqual(endpoint)
    // The same one all along, or its list would be read again on each change.
    expect(new Set(codex.endpoints).size).toBe(1)
    fireEvent.click(save())
    await waitFor(() => expect(onSave).toHaveBeenCalledTimes(1))
    expect(JSON.parse(onSave.mock.calls[0][0]).default).toBe("gpt-5.5")
  })
})
