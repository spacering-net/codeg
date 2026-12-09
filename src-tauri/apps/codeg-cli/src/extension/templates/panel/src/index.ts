import { defineExtension } from "@spacering-net/codeg-extension"

export default defineExtension({
  activate(codeg) {
    // The panel's Refresh button sends the `refresh` request
    // (panels/main.json); what this returns is written to the panel's state
    // at `/message`.
    codeg.panels.handle("main", "refresh", () => {
      return `Hello from {{title}} at ${new Date().toLocaleTimeString()}`
    })
  },
})
