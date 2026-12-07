import { describe, it } from "vitest"

// Skeleton (F0): every case below is a behavior the owning stream must
// verify. Implement each as it("…", …) under the same name.

describe("json-render panel", () => {
  it.todo("renders the panel spec with its state")
  it.todo("sends a panel action as panelRequest with the window context")
  it.todo("applies the state the extension pushes")
  it.todo("refuses a state patch that reaches into __proto__")
  it.todo("refuses a $bindState write to a forbidden path")
  it.todo("stops rendering a spec that exceeds the work budget")
  it.todo("rejects a spec with an element cycle")
  it.todo("contains a rendering error in the panel")
  it.todo("runs the openConversation, openFolder and openTask host actions")
  it.todo("fills the composer with draftMessage without sending")
  it.todo("opens openUrl in the system browser")
  it.todo("copies text with the copy host action")
})
