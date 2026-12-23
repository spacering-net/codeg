import { describe, expect, it } from "vitest"

import {
  clampView,
  doubleTapScale,
  maxScale,
  zoomView,
  type PictureGeometry,
} from "./use-picture-zoom"

const photo: PictureGeometry = {
  picture: { width: 300, height: 600 },
  naturalWidth: 600,
  frame: { width: 400, height: 700 },
}
const whole = { scale: 1, x: 0, y: 0, eased: false }

describe("picture zoom", () => {
  it("lets a long screenshot be read: zoomed to the width, and past it", () => {
    const long: PictureGeometry = {
      picture: { width: 40, height: 700 },
      naturalWidth: 1170,
      frame: { width: 400, height: 700 },
    }
    expect(doubleTapScale(long)).toBe(10)
    expect(maxScale(long)).toBe(58.5)
    expect(doubleTapScale(photo)).toBe(2.5)
    expect(maxScale(photo)).toBe(5)
  })

  it("keeps what is under the point there", () => {
    const next = zoomView(whole, 2, { x: 50, y: -100 }, photo)
    expect(next).toMatchObject({ scale: 2, x: -50, y: 100 })
  })

  it("holds the scale in range, and is centred again when whole", () => {
    expect(zoomView(whole, 100, { x: 0, y: 0 }, photo).scale).toBe(5)
    const near = { scale: 2, x: -100, y: 200, eased: false }
    expect(zoomView(near, 0.1, { x: 80, y: 80 }, photo)).toMatchObject({
      scale: 1,
      x: 0,
      y: 0,
    })
  })

  it("stops a drag at the picture's edges", () => {
    const far = { scale: 2, x: 999, y: -999, eased: false }
    expect(clampView(far, photo)).toMatchObject({ x: 100, y: -250 })
    // Narrower than the frame at this scale: centred across.
    expect(clampView({ ...far, scale: 1.2 }, photo)).toMatchObject({
      x: 0,
      y: -10,
    })
  })
})
