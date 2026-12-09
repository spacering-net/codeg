import { defineExtension } from "@spacering-net/codeg-extension"

export default defineExtension({
  activate(codeg) {
    // Runs before each prompt is sent; returning nothing changes nothing.
    // Hidden text (`visible: false`) reaches the agent as extension context
    // and is not shown in the conversation.
    codeg.hooks.on("prompt.before", (input) => {
      if (input.kind !== "prompt") return
      return {
        append: [
          {
            text: `The user sent this prompt at ${new Date().toISOString()}.`,
            visible: false,
          },
        ],
      }
    })

    // Delivered after every turn of every conversation.
    codeg.events.on("turn.completed", (event) => {
      codeg.log.info(`${event.agent} finished a turn (${event.stopReason})`)
    })
  },
})
