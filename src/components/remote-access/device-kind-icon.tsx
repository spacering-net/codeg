// The icon of a device in the device lists, from what its user agent says
// it is (`deviceKind`): the Codeg app on an iPhone or iPad, the Codeg app on
// Android, another phone's browser, or a computer.

import { Laptop, Smartphone } from "lucide-react"

import { deviceKind } from "@/components/settings/remote-access/relay-text"

interface MarkProps {
  className?: string
}

/** Apple's mark, filled like a glyph of the surrounding text. */
export function AppleMark(props: MarkProps) {
  return (
    <svg
      xmlns="http://www.w3.org/2000/svg"
      viewBox="0 0 24 24"
      fill="currentColor"
      aria-hidden="true"
      data-device-kind="ios"
      {...props}
    >
      <path d="M12.152 6.896c-.948 0-2.415-1.078-3.96-1.04-2.04.027-3.91 1.183-4.961 3.014-2.117 3.675-.546 9.103 1.519 12.09 1.013 1.454 2.208 3.09 3.792 3.039 1.52-.065 2.09-.987 3.935-.987 1.831 0 2.35.987 3.96.948 1.637-.026 2.676-1.48 3.676-2.948 1.156-1.688 1.636-3.325 1.662-3.415-.039-.013-3.182-1.221-3.22-4.857-.026-3.04 2.48-4.494 2.597-4.559-1.429-2.09-3.623-2.324-4.39-2.376-2-.156-3.675 1.09-4.61 1.09zM15.53 3.83c.843-1.012 1.4-2.427 1.245-3.83-1.207.052-2.662.805-3.532 1.818-.78.896-1.454 2.338-1.273 3.714 1.338.104 2.715-.688 3.559-1.701" />
    </svg>
  )
}

/** Android's robot head, drawn in the stroke style of the other icons. */
export function AndroidMark(props: MarkProps) {
  return (
    <svg
      xmlns="http://www.w3.org/2000/svg"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth={2}
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      data-device-kind="android"
      {...props}
    >
      <path d="M4 18a8 8 0 0 1 16 0Z" />
      <path d="m7.5 10.5-2-3.5" />
      <path d="m16.5 10.5 2-3.5" />
      <circle cx="9" cy="14.5" r="0.5" fill="currentColor" />
      <circle cx="15" cy="14.5" r="0.5" fill="currentColor" />
    </svg>
  )
}

export function DeviceKindIcon({
  userAgent,
  className,
}: {
  userAgent: string
  className?: string
}) {
  switch (deviceKind(userAgent)) {
    case "ios":
      return <AppleMark className={className} />
    case "android":
      return <AndroidMark className={className} />
    case "phone":
      return (
        <Smartphone
          className={className}
          aria-hidden="true"
          data-device-kind="phone"
        />
      )
    case "computer":
      return (
        <Laptop
          className={className}
          aria-hidden="true"
          data-device-kind="computer"
        />
      )
  }
}
