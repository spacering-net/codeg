import { describe, it } from "vitest"

// Skeleton (F0): every case below is a behavior the owning stream must
// verify. Implement each as it("…", …) under the same name.

describe("extension settings form", () => {
  it.todo(
    "renders string, number, integer, boolean and enum fields from the schema"
  )
  it.todo("renders a multiline string as a text area")
  it.todo("checks min and max before saving")
  it.todo("shows a secret field only as set or not set")
  it.todo("sets and clears a secret with extensions_settings_set_secret")
  it.todo("saves the non-secret values with the target it read")
  it.todo("rereads when the save is refused because the settings changed")
  it.todo("restores the schema defaults without touching secrets")
  it.todo("shows the issues of settings that need repair and still saves")
  it.todo("shows field titles and descriptions in the current language")
})
