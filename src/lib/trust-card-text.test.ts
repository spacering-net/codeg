import { readFileSync } from "node:fs"
import { join } from "node:path"
import { createTranslator } from "next-intl"
import { describe, expect, it } from "vitest"

import en from "@/i18n/messages/en.json"
import zhCN from "@/i18n/messages/zh-CN.json"

import {
  TRUST_TEXTS,
  TRUST_VALUE_TEXTS,
  trustText,
  type TrustTextKey,
} from "./trust-card-text"

const ACP = "src-tauri/crates/codeg-acp/src"

/** The backend's cards, a string continued on the next line joined up. */
const source = [
  "trust/claude.rs",
  "drivers/codex/trust.rs",
  "drivers/pi/trust.rs",
]
  .map((file) => readFileSync(join(process.cwd(), ACP, file), "utf8"))
  .join("\n")
  .replace(/\\\n\s*/g, "")

const zh = (text: string) => {
  const t = createTranslator({
    locale: "zh-CN",
    messages: zhCN,
    namespace: "WorkspaceTrust.card",
  })
  return trustText(text, (key: TrustTextKey, values) =>
    t(`text.${key}`, values)
  )
}

describe("trust card texts", () => {
  it.each(Object.entries({ ...TRUST_TEXTS, ...TRUST_VALUE_TEXTS }))(
    "%s is what the backend writes, and the English message",
    (key, text) => {
      expect(en.WorkspaceTrust.card.text).toHaveProperty(key, text)
      for (const part of text.split(/\{\w+\}/)) {
        expect(source).toContain(part)
      }
    }
  )

  it("are said in the user's language, with what they name", () => {
    expect(zh("Trust this folder?")).toBe("信任此文件夹？")
    expect(zh("Trust parent folder (/work (old))")).toBe(
      "信任上级文件夹（/work (old)）"
    )
    expect(
      zh(
        "Hooks that run commands, declared in .claude/settings.local.json (legacy copy): a, b and 3 more"
      )
    ).toBe(
      "会运行命令的钩子，声明于 .claude/settings.local.json（旧版副本）：a, b 等，另有 3 项"
    )
  })

  it("are found in each paragraph, and left alone where they are another's", () => {
    expect(
      zh("Security guide: https://example.com/a\n\nSomething new\n\nNo, exit")
    ).toBe("安全指南：https://example.com/a\n\nSomething new\n\n否，退出")
  })
})
