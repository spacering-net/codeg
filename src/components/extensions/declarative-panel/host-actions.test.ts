import { describe, expect, it } from "vitest"

import {
  HOST_ACTION,
  LAUNCH_PANEL_UNPRESSED,
  withHostItemValues,
} from "@/components/extensions/declarative-panel/host-actions"

const launch = { action: HOST_ACTION.launchPanel, params: { panel: "board" } }

describe("codeg.launchPanel outside a press", () => {
  it("keeps it on an element's press", () => {
    const elements = { open: { type: "Button", on: { press: launch } } }
    expect(withHostItemValues(elements)).toBe(elements)
  })

  it("refuses it in a watch, in another event, and in follow-ups", () => {
    const elements = {
      watched: { type: "Text", watch: { "/issue": launch } },
      changed: { type: "Select", on: { change: [launch] } },
      followed: {
        type: "Button",
        on: {
          press: {
            action: HOST_ACTION.copy,
            params: { text: "x" },
            onSuccess: launch,
            onError: { ...launch, onSuccess: launch },
          },
        },
      },
    }
    const unpressed = { ...launch, action: LAUNCH_PANEL_UNPRESSED }

    expect(withHostItemValues(elements)).toEqual({
      watched: { type: "Text", watch: { "/issue": unpressed } },
      changed: { type: "Select", on: { change: [unpressed] } },
      followed: {
        type: "Button",
        on: {
          press: {
            action: HOST_ACTION.copy,
            params: { text: "x" },
            onSuccess: unpressed,
            onError: { ...unpressed, onSuccess: unpressed },
          },
        },
      },
    })
    // The spec it was given is not written to.
    expect(elements.watched.watch["/issue"].action).toBe(
      HOST_ACTION.launchPanel
    )
  })
})
