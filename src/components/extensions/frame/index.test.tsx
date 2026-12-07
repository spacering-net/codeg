import { describe, it } from "vitest"

// Skeleton (F0): every case below is a behavior the owning stream must
// verify. Implement each as it("…", …) under the same name.

describe("iframe panel", () => {
  it.todo(
    "loads the panel document with srcdoc in a sandbox without same-origin"
  )
  it.todo("accepts the port only with the bootstrap credential, once")
  it.todo("ignores a hello from another window")
  it.todo("sends frame/ready with the methods and the context")
  it.todo("forwards a frame request as extensions_frame_call")
  it.todo("pushes theme and locale changes over the port without rebuilding")
  it.todo("clamps the requested height")
  it.todo("revokes the port when the activation changes")
  it.todo("drops a call answer that arrives after the port was revoked")
  it.todo("closes the frame registration on unmount")
  it.todo(
    "shows open-in-browser instead on a Windows desktop window of a remote workspace"
  )
  it.todo(
    "loads the same way over a web bearer transport and a remote desktop transport"
  )
})
