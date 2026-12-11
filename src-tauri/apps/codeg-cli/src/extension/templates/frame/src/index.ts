import { defineExtension } from "@spacering-net/codeg-extension"

export default defineExtension({
  activate(codeg) {
    // The panel's page asks with codeg.request("greet", { name })
    // (src/ui/main.tsx); what this returns is its answer.
    codeg.panels.handle("main", "greet", (input) => {
      const { name } = (input ?? {}) as { name?: string }
      return `Hello, ${name?.trim() || "there"}, from {{title}}`
    })
  },
})
