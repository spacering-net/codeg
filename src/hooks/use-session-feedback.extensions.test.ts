import { describe, it } from "vitest"

// Skeleton (F0): every case below is a behavior the owning stream must
// verify. Implement each as it("…", …) under the same name.

describe("feedback handles", () => {
  it.todo("resends an unread note through exchange_session_feedback_handle")
  it.todo("resends the display text when the exchange answers no handle")
  it.todo("shows the reason of a denied note")
  it.todo("keeps every queued resend after the first is sent")
})
