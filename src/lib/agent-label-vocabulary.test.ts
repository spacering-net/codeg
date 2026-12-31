import { readFileSync } from "node:fs"
import { resolve } from "node:path"

import { createTranslator, type Locale } from "next-intl"
import { describe, expect, it } from "vitest"

import ar from "@/i18n/messages/ar.json"
import de from "@/i18n/messages/de.json"
import en from "@/i18n/messages/en.json"
import es from "@/i18n/messages/es.json"
import fr from "@/i18n/messages/fr.json"
import ja from "@/i18n/messages/ja.json"
import ko from "@/i18n/messages/ko.json"
import pt from "@/i18n/messages/pt.json"
import ru from "@/i18n/messages/ru.json"
import zhCN from "@/i18n/messages/zh-CN.json"
import zhTW from "@/i18n/messages/zh-TW.json"
import type { ApprovalOption } from "@/lib/agent-contract"
import {
  localizeConfigOptionLabel,
  localizeConfigOptions,
  localizeConfigValueLabel,
  localizeModeLabel,
  localizePermissionOptions,
  localizePermissionTitle,
  localizeSessionModes,
  type AgentVocabularyTranslator,
} from "@/lib/agent-label-vocabulary"
import { approvalView, vocabularyOptions } from "@/lib/permission-request"
import type {
  AgentType,
  PermissionOptionInfo,
  SessionConfigOptionInfo,
  SessionModeInfo,
} from "@/lib/types"

// The real production translator against the real catalogue: a key that is not
// in `en.json` fails here rather than silently rendering its own name.
const t = createTranslator({
  locale: "en",
  messages: en,
  namespace: "AgentVocabulary",
}) as AgentVocabularyTranslator

/** The modes `deepseek-acp` advertises, in its own (Simplified Chinese) words. */
function deepseekModes(): SessionModeInfo[] {
  return [
    {
      id: "default",
      name: "常规",
      description: "直接读写文件、执行命令完成任务",
    },
    { id: "plan", name: "计划", description: "先调研再给出完整方案" },
  ]
}

function selectOption(
  id: string,
  name: string,
  values: Array<[string, string]>,
  currentValue: string
): SessionConfigOptionInfo {
  return {
    id,
    name,
    description: null,
    category: null,
    kind: {
      type: "select",
      current_value: currentValue,
      options: values.map(([value, valueName]) => ({
        value,
        name: valueName,
        description: null,
      })),
      groups: [],
    },
  }
}

describe("session modes", () => {
  it("translates the ids DeepSeek advertises", () => {
    const [normal, plan] = localizeSessionModes("deepseek", deepseekModes(), t)
    expect(normal.name).toBe("Normal")
    expect(normal.description).toBe(
      "Reads and edits files and runs commands directly to get the job done"
    )
    expect(plan.name).toBe("Plan")
  })

  it("passes an unknown mode id through verbatim", () => {
    const modes: SessionModeInfo[] = [
      { id: "turbo", name: "涡轮", description: "上游明天加的" },
    ]
    expect(localizeSessionModes("deepseek", modes, t)).toBe(modes)
  })

  it("leaves other agents alone, by reference", () => {
    const modes = deepseekModes()
    expect(localizeSessionModes("codex", modes, t)).toBe(modes)
    expect(localizeSessionModes(null, modes, t)).toBe(modes)
  })

  it("resolves a lone mode id, falling back when unknown", () => {
    expect(localizeModeLabel("deepseek", "plan", "计划", t)).toBe("Plan")
    expect(localizeModeLabel("deepseek", "turbo", "涡轮", t)).toBe("涡轮")
    expect(localizeModeLabel("codex", "plan", "Plan mode", t)).toBe("Plan mode")
  })
})

describe("config options", () => {
  it("translates the option label and its values", () => {
    const [sandbox] = localizeConfigOptions(
      "deepseek",
      [
        selectOption(
          "sandbox",
          "文件权限",
          [
            ["read-only", "只读"],
            ["workspace-write", "可写工作区"],
            ["danger-full-access", "完全访问"],
          ],
          "workspace-write"
        ),
      ],
      t
    )
    expect(sandbox.name).toBe("File access")
    expect(sandbox.kind.type).toBe("select")
    if (sandbox.kind.type !== "select") throw new Error("unreachable")
    expect(sandbox.kind.options.map((o) => o.name)).toEqual([
      "Read-only",
      "Workspace write",
      "Full access (no sandbox)",
    ])
    // The value ids — what selection actually runs on — are untouched.
    expect(sandbox.kind.options.map((o) => o.value)).toEqual([
      "read-only",
      "workspace-write",
      "danger-full-access",
    ])
    expect(sandbox.kind.current_value).toBe("workspace-write")
  })

  it("replaces the agent's description, including any platform note, with one that keeps the caveat", () => {
    const withWindowsNote = selectOption(
      "sandbox",
      "文件权限",
      [["workspace-write", "可写工作区"]],
      "workspace-write"
    )
    if (withWindowsNote.kind.type !== "select") throw new Error("unreachable")
    withWindowsNote.kind.options[0].description =
      "写入意在限制于会话工作区。Windows 上是部分强制"
    const [localized] = localizeConfigOptions("deepseek", [withWindowsNote], t)
    if (localized.kind.type !== "select") throw new Error("unreachable")
    expect(localized.kind.options[0].description).toContain(
      "Enforcement can be partial on some platforms"
    )
  })

  it("translates the model option's LABEL but never the user's model catalogue", () => {
    const [model] = localizeConfigOptions(
      "deepseek",
      [
        selectOption(
          "model",
          "模型",
          [["deepseek-flash", "深度求索 Flash"]],
          "deepseek-flash"
        ),
      ],
      t
    )
    expect(model.name).toBe("Model")
    if (model.kind.type !== "select") throw new Error("unreachable")
    expect(model.kind.options[0].name).toBe("深度求索 Flash")
  })

  it("translates values inside groups too", () => {
    const grouped = selectOption("reasoning", "推理档位", [], "high")
    if (grouped.kind.type !== "select") throw new Error("unreachable")
    grouped.kind.groups = [
      {
        group: "g",
        name: "Group",
        options: [{ value: "high", name: "高", description: null }],
      },
    ]
    const [localized] = localizeConfigOptions("deepseek", [grouped], t)
    if (localized.kind.type !== "select") throw new Error("unreachable")
    expect(localized.kind.groups[0].options[0].name).toBe("High")
  })

  it("passes unknown options and unknown values through verbatim", () => {
    const options = [
      selectOption("telemetry", "遥测", [["on", "开"]], "on"),
      selectOption(
        "reasoning",
        "推理档位",
        [["ludicrous", "荒谬"]],
        "ludicrous"
      ),
    ]
    const localized = localizeConfigOptions("deepseek", options, t)
    expect(localized[0]).toBe(options[0])
    if (localized[1].kind.type !== "select") throw new Error("unreachable")
    expect(localized[1].kind.options[0].name).toBe("荒谬")
  })

  it("leaves a boolean option's shape intact", () => {
    const toggle: SessionConfigOptionInfo = {
      id: "sandbox",
      name: "文件权限",
      description: null,
      category: null,
      kind: { type: "boolean", current_value: true },
    }
    const [localized] = localizeConfigOptions("deepseek", [toggle], t)
    expect(localized.name).toBe("File access")
    expect(localized.kind).toEqual({ type: "boolean", current_value: true })
  })

  it("leaves other agents alone, by reference", () => {
    const options = [
      selectOption("sandbox", "文件权限", [["read-only", "只读"]], "read-only"),
    ]
    expect(localizeConfigOptions("codex", options, t)).toBe(options)
  })

  it("resolves lone option and value ids, falling back when unknown", () => {
    expect(
      localizeConfigOptionLabel("deepseek", "sandbox", "文件权限", t)
    ).toBe("File access")
    expect(localizeConfigOptionLabel("deepseek", "telemetry", "遥测", t)).toBe(
      "遥测"
    )
    expect(
      localizeConfigValueLabel("deepseek", "reasoning", "high", "高", t)
    ).toBe("High")
    // A value id is only ever read under its OWN option, so ids that collide
    // across options cannot cross over.
    expect(localizeConfigValueLabel("deepseek", "model", "high", "高", t)).toBe(
      "高"
    )
    expect(
      localizeConfigValueLabel("deepseek", "reasoning", null, "继承", t)
    ).toBe("继承")
    expect(
      localizeConfigValueLabel("codex", "sandbox", "read-only", "只读", t)
    ).toBe("只读")
  })
})

describe("permission options", () => {
  const options = (): PermissionOptionInfo[] => [
    { option_id: "allow-once", name: "允许本次", kind: "allow_once" },
    { option_id: "reject-once", name: "拒绝", kind: "reject_once" },
  ]

  it("translates the approval buttons", () => {
    expect(
      localizePermissionOptions("deepseek", options(), t).map((o) => o.name)
    ).toEqual(["Allow once", "Reject"])
  })

  it("keeps the option ids the response is sent with", () => {
    expect(
      localizePermissionOptions("deepseek", options(), t).map(
        (o) => o.option_id
      )
    ).toEqual(["allow-once", "reject-once"])
  })

  it("refuses to relabel when the ACP kind disagrees with the id", () => {
    const swapped: PermissionOptionInfo[] = [
      { option_id: "reject-once", name: "居然是放行", kind: "allow_once" },
    ]
    expect(localizePermissionOptions("deepseek", swapped, t)).toBe(swapped)
  })

  it("leaves an agent without a table alone, by reference", () => {
    const own = options()
    expect(localizePermissionOptions("gemini", own, t)).toBe(own)
    expect(localizePermissionOptions(null, own, t)).toBe(own)
  })

  it("leaves an id its agent's table lacks alone, by reference", () => {
    const own = options()
    expect(localizePermissionOptions("claude_code", own, t)).toBe(own)
    const odd: PermissionOptionInfo[] = [
      { option_id: "toString", name: "Odd", kind: "allow_once" },
      { option_id: "accept", name: "No intent", kind: "" },
    ]
    expect(localizePermissionOptions("codex", odd, t)).toBe(odd)
  })
})

/**
 * Every option and every fixed title the drivers can give an approval. The
 * drivers' own tests hold what they send against the same file.
 */
const DRIVER_APPROVALS = Object.entries(
  JSON.parse(
    readFileSync(
      resolve(
        process.cwd(),
        "src-tauri/crates/codeg-protocol/tests/fixtures/approval-options.json"
      ),
      "utf8"
    )
  )
) as Array<[AgentType, { options: ApprovalOption[]; titles?: string[] }]>

/** The label of one option, as a card shows it. */
function optionLabel(
  agentType: AgentType,
  option: ApprovalOption,
  translate: AgentVocabularyTranslator
): string {
  const view = approvalView({
    request_id: "req-1",
    response_route: "live",
    type: "approval",
    subject: "tool",
    title: "",
    options: [option],
  })
  const [localized] = localizePermissionOptions(
    agentType,
    vocabularyOptions(view.options),
    translate
  )
  return localized.name
}

/** Each language, with how what allows and what rejects begin in it. */
const LANGUAGES: Array<
  [
    locale: Locale,
    messages: Pick<typeof en, "AgentVocabulary">,
    allow: RegExp,
    reject: RegExp,
  ]
> = [
  ["en", en, /^Yes/, /^No/],
  ["zh-CN", zhCN, /^(允许|是)/, /^(不|否)/],
  ["zh-TW", zhTW, /^(允許|是)/, /^(不|否)/],
  ["ja", ja, /^はい/, /^いいえ/],
  ["ko", ko, /^예/, /^아니요/],
  ["es", es, /^Sí/, /^No/],
  ["de", de, /^Ja/, /^Nein/],
  ["fr", fr, /^Oui/, /^Non/],
  ["pt", pt, /^Sim/, /^Não/],
  ["ru", ru, /^Да/, /^Нет/],
  ["ar", ar, /^نعم/, /^لا/],
]

describe("the approvals Codeg's drivers word", () => {
  it("knows every option and every fixed title", () => {
    const key: AgentVocabularyTranslator = (name) => name
    expect(DRIVER_APPROVALS.map(([agentType]) => agentType)).toEqual([
      "codex",
      "claude_code",
      "pi",
      "zcode",
    ])
    for (const [agentType, { options, titles = [] }] of DRIVER_APPROVALS) {
      for (const option of options) {
        const label = optionLabel(agentType, option, key)
        expect(label, option.option_id).toMatch(/^approval[A-Z]/)
      }
      for (const title of titles) {
        const said = localizePermissionTitle(agentType, title, key)
        expect(said, title).toMatch(/^approvalTitle/)
      }
    }
  })

  it.each(LANGUAGES)(
    "says in %s what each one does",
    (locale, messages, allow, reject) => {
      const translate = createTranslator({
        locale,
        messages,
        namespace: "AgentVocabulary",
      }) as AgentVocabularyTranslator
      for (const [agentType, { options, titles = [] }] of DRIVER_APPROVALS) {
        for (const option of options) {
          const label = optionLabel(agentType, option, translate)
          expect(label, option.option_id).toMatch(
            option.intent?.action === "reject" ? reject : allow
          )
          if (option.subject) expect(label).toContain(option.subject)
        }
        for (const title of titles) {
          const said = localizePermissionTitle(agentType, title, translate)
          // A text that isn't there comes back as its own key.
          expect(said).not.toContain("approvalTitle")
        }
      }
    }
  )

  it("never says the opposite of what an option does", () => {
    for (const [agentType, { options }] of DRIVER_APPROVALS) {
      for (const option of options) {
        if (!option.intent) throw new Error("unreachable")
        const allows = option.intent.action !== "allow"
        const label = optionLabel(
          agentType,
          {
            ...option,
            label: "own words",
            intent: { ...option.intent, action: allows ? "allow" : "reject" },
          },
          t
        )
        expect(label, option.option_id).toMatch(
          allows ? /^(own words$|Yes)/ : /^(own words$|No)/
        )
      }
    }
  })
})

describe("an option that names a value", () => {
  const amendment = (subject?: string): ApprovalOption => ({
    option_id: "acceptWithExecpolicyAmendment:0",
    label: "Yes, and don't ask again for commands that start with `git`",
    intent: { action: "allow", scope: "always" },
    ...(subject === undefined ? {} : { subject }),
  })

  it.each([
    ["a long one", `cargo ${"x".repeat(500)}`],
    ["one written right to left", "echo مرحبا"],
    ["one with line breaks", "python - <<EOF\nprint(1)\nEOF"],
    ["one that looks like a message", "echo '{subject}' <b># {0}</b>"],
  ])("shows %s as it came, apart from the words around it", (_name, value) => {
    expect(optionLabel("codex", amendment(value), t)).toBe(
      `Yes, and don't ask again for commands that start with “\u2066${value}\u2069”`
    )
  })

  it("writes out what would turn its characters round or end its isolate", () => {
    const value = "rm \u202etxt.exe\u202c \u2069\u200f"
    expect(optionLabel("codex", amendment(value), t)).toBe(
      "Yes, and don't ask again for commands that start with " +
        "“\u2066rm \\u202etxt.exe\\u202c \\u2069\\u200f\u2069”"
    )
  })

  it("keeps the agent's own words when the value isn't there", () => {
    for (const option of [amendment(), amendment("  ")]) {
      expect(optionLabel("codex", option, t)).toBe(option.label)
    }
  })
})

describe("permission titles", () => {
  it("leaves one that names something, and another agent's, as they came", () => {
    for (const title of [
      "Allow network access to example.com?",
      "Run command: ls",
      "constructor",
      "",
    ]) {
      expect(localizePermissionTitle("codex", title, t)).toBe(title)
    }
    const key: AgentVocabularyTranslator = (name) => name
    expect(localizePermissionTitle("claude_code", "Run command", key)).toBe(
      "Run command"
    )
    expect(localizePermissionTitle(null, "Run command", key)).toBe(
      "Run command"
    )
  })
})
