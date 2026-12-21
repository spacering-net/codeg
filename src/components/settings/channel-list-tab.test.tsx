import { render, screen, waitFor } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import type { ReactNode } from "react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("@/lib/api", async (importOriginal) => ({
  ...(await importOriginal<Record<string, unknown>>()),
  listChatChannels: vi.fn(),
  getChatChannelStatus: vi.fn(),
  connectChatChannel: vi.fn(),
  disconnectChatChannel: vi.fn(),
  testChatChannel: vi.fn(),
  updateChatChannel: vi.fn(),
  deleteChatChannel: vi.fn(),
}))

vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<Record<string, unknown>>()),
  subscribe: vi.fn(() => Promise.resolve(() => {})),
}))

vi.mock("sonner", () => ({
  toast: { success: vi.fn(), error: vi.fn(), info: vi.fn() },
}))

import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import enMessages from "@/i18n/messages/en.json"
import {
  getChatChannelStatus,
  listChatChannels,
  testChatChannel,
} from "@/lib/api"
import type { ChatChannelInfo } from "@/lib/types"

import { ChannelListTab } from "./channel-list-tab"
import { ChatChannelSettings } from "./chat-channel-settings"

const OPS: ChatChannelInfo = {
  id: 1,
  name: "Ops",
  channel_type: "weixin",
  enabled: true,
  config_json: "{}",
  event_filter_json: null,
  daily_report_enabled: false,
  daily_report_time: null,
  created_at: "",
  updated_at: "",
}

function renderWith(node: ReactNode, mobile: boolean) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      {mobile ? <MobileUiProvider>{node}</MobileUiProvider> : node}
    </NextIntlClientProvider>
  )
}

beforeEach(() => {
  vi.clearAllMocks()
  vi.mocked(listChatChannels).mockResolvedValue([OPS])
  vi.mocked(getChatChannelStatus).mockResolvedValue([])
  vi.mocked(testChatChannel).mockResolvedValue(undefined)
})

describe("ChannelListTab", () => {
  it("keeps the desktop's row of action buttons", async () => {
    renderWith(<ChannelListTab />, false)
    expect(await screen.findByText("Ops")).toBeInTheDocument()
    expect(screen.getByRole("switch", { name: "Ops" })).toBeChecked()
    for (const title of ["Connect", "Test Connection", "Edit Channel"]) {
      expect(screen.getByTitle(title)).toBeInTheDocument()
    }
    expect(
      screen.queryByRole("button", { name: "More actions for Ops" })
    ).toBeNull()
  })

  it("puts a row's actions behind ⋯ in the phone UI", async () => {
    renderWith(<ChannelListTab />, true)
    expect(await screen.findByText("Ops")).toBeInTheDocument()
    // The switch stays in the row; the buttons do not.
    expect(screen.getByRole("switch", { name: "Ops" })).toBeInTheDocument()
    expect(screen.queryByTitle("Test Connection")).toBeNull()
    // The weixin warning is spelled out where there is no hover for it.
    expect(
      screen.getByText(enMessages.ChatChannelSettings.weixinReconnectNotice, {
        selector: "p",
      })
    ).toBeInTheDocument()

    await userEvent.click(
      screen.getByRole("button", { name: "More actions for Ops" })
    )
    expect(
      screen.getAllByRole("menuitem").map((item) => item.textContent)
    ).toEqual(["Connect", "Test Connection", "Edit Channel", "Delete"])

    await userEvent.click(
      screen.getByRole("menuitem", { name: "Test Connection" })
    )
    await waitFor(() => expect(testChatChannel).toHaveBeenCalledWith(1))
  })
})

describe("ChatChannelSettings", () => {
  it("renders in the phone UI with its four tabs", async () => {
    renderWith(<ChatChannelSettings />, true)
    expect(
      screen.getByRole("heading", { name: "Chat Channels" })
    ).toBeInTheDocument()
    expect(screen.getAllByRole("tab").map((tab) => tab.textContent)).toEqual([
      "Channels",
      "Commands",
      "Events",
      "Other",
    ])
    expect(await screen.findByText("Ops")).toBeInTheDocument()
  })
})
