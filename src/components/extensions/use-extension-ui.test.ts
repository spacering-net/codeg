import { describe, expect, it } from "vitest"

import { nameHint } from "./use-extension-ui"

describe("nameHint", () => {
  it("names the extension unless the title already says it", () => {
    expect(nameHint("Linear", "Board")).toBe("Linear")
    expect(nameHint("Jira", "Jira")).toBeNull()
    expect(nameHint("Jira", "Jira Workbench")).toBeNull()
    expect(nameHint("Jira", "Jira 工作台")).toBeNull()
    expect(nameHint("jira", "My JIRA board")).toBeNull()
    // A development link's name keeps its mark.
    expect(nameHint("Jira (dev)", "Jira Workbench")).toBe("Jira (dev)")
    expect(nameHint("  ", "Board")).toBeNull()
    // Inside another word it is not the name.
    expect(nameHint("Git", "Digital Archive")).toBe("Git")
    expect(nameHint("Jira", "Jira工作台")).toBeNull()
  })
})
