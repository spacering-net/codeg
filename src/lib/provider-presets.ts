/**
 * Well-known model vendors, so adding one only takes its key.
 *
 * Each preset lists the base URL of every wire format the vendor serves, in
 * the shape `ProviderEndpoint.baseUrl` takes (Anthropic: the root that
 * `/v1/messages` is joined to; OpenAI: up to and including the version, where
 * there is one; Gemini: the host). A vendor with separate China and global
 * platforms has a preset for each. So has a plan with an address of its own:
 * at the metered one its key is refused, or the request costs extra.
 *
 * Every address and format is in the vendor's own documentation, last checked
 * on 2026-12-28; recheck them before a release that changes this list. A
 * format is left out where that documentation doesn't have it, or limits it
 * so far that agents would fail with it.
 */

import type { Billing } from "@/lib/agent-contract"
import type { ProviderEndpoint } from "@/lib/types"

/** Which of a vendor's platforms it is; `local`: the computer Codeg runs on. */
export type ProviderPresetRegion =
  | "cn"
  | "global"
  | "singapore"
  | "europe"
  | "local"

export interface ProviderPreset {
  id: string
  /** The vendor's own name; not translated. */
  name: string
  region?: ProviderPresetRegion
  endpoints: ProviderEndpoint[]
  /** Where the vendor hands out API keys. Absent: it takes none. */
  keysUrl?: string
  /** How it charges. Absent: it doesn't, or its address takes a plan's key as
   *  well as one that is paid by use, so only the user knows. */
  billing?: Billing
}

export const PROVIDER_PRESETS: readonly ProviderPreset[] = [
  {
    id: "anthropic",
    name: "Anthropic",
    endpoints: [
      { protocol: "anthropic_messages", baseUrl: "https://api.anthropic.com" },
    ],
    keysUrl: "https://console.anthropic.com/settings/keys",
    billing: "metered",
  },
  {
    id: "openai",
    name: "OpenAI",
    endpoints: [
      { protocol: "openai_responses", baseUrl: "https://api.openai.com/v1" },
      { protocol: "openai_chat", baseUrl: "https://api.openai.com/v1" },
    ],
    keysUrl: "https://platform.openai.com/api-keys",
    billing: "metered",
  },
  {
    id: "gemini",
    name: "Google Gemini",
    endpoints: [
      {
        protocol: "gemini",
        baseUrl: "https://generativelanguage.googleapis.com",
      },
      {
        protocol: "openai_chat",
        baseUrl: "https://generativelanguage.googleapis.com/v1beta/openai",
      },
    ],
    keysUrl: "https://aistudio.google.com/apikey",
    billing: "metered",
  },
  // Its Messages API is deprecated.
  {
    id: "xai",
    name: "xAI (Grok)",
    endpoints: [
      { protocol: "openai_responses", baseUrl: "https://api.grok.com/v1" },
      { protocol: "openai_chat", baseUrl: "https://api.grok.com/v1" },
    ],
    keysUrl: "https://console.x.ai/team/default/api-keys",
    billing: "metered",
  },
  {
    id: "mistral",
    name: "Mistral AI",
    endpoints: [
      { protocol: "openai_responses", baseUrl: "https://api.mistral.ai/v1" },
      { protocol: "openai_chat", baseUrl: "https://api.mistral.ai/v1" },
    ],
    keysUrl: "https://console.mistral.ai/home?profile_dialog=api-keys",
    billing: "metered",
  },
  {
    id: "deepseek",
    name: "DeepSeek",
    endpoints: [
      {
        protocol: "anthropic_messages",
        baseUrl: "https://api.deepseek.com/anthropic",
      },
      { protocol: "openai_responses", baseUrl: "https://api.deepseek.com" },
      { protocol: "openai_chat", baseUrl: "https://api.deepseek.com/v1" },
    ],
    keysUrl: "https://platform.deepseek.com/api_keys",
    billing: "metered",
  },
  {
    id: "moonshot-cn",
    name: "Kimi",
    region: "cn",
    endpoints: [
      {
        protocol: "anthropic_messages",
        baseUrl: "https://api.moonshot.cn/anthropic",
      },
      { protocol: "openai_responses", baseUrl: "https://api.moonshot.cn/v1" },
      { protocol: "openai_chat", baseUrl: "https://api.moonshot.cn/v1" },
    ],
    keysUrl: "https://platform.kimi.com/console/api-keys",
    billing: "metered",
  },
  {
    id: "moonshot",
    name: "Kimi",
    region: "global",
    endpoints: [
      {
        protocol: "anthropic_messages",
        baseUrl: "https://api.moonshot.ai/anthropic",
      },
      { protocol: "openai_responses", baseUrl: "https://api.moonshot.ai/v1" },
      { protocol: "openai_chat", baseUrl: "https://api.moonshot.ai/v1" },
    ],
    keysUrl: "https://platform.kimi.ai/console/api-keys",
    billing: "metered",
  },
  // What comes with a Kimi membership.
  {
    id: "kimi-code-cn",
    name: "Kimi Code",
    region: "cn",
    endpoints: [
      {
        protocol: "anthropic_messages",
        baseUrl: "https://api.kimi.com/coding",
      },
      {
        protocol: "openai_responses",
        baseUrl: "https://api.kimi.com/coding/v1",
      },
      { protocol: "openai_chat", baseUrl: "https://api.kimi.com/coding/v1" },
    ],
    keysUrl: "https://www.kimi.com/code/console",
    billing: "plan",
  },
  {
    id: "kimi-code",
    name: "Kimi Code",
    region: "global",
    endpoints: [
      { protocol: "anthropic_messages", baseUrl: "https://api.kimi.ai/coding" },
      {
        protocol: "openai_responses",
        baseUrl: "https://api.kimi.ai/coding/v1",
      },
      { protocol: "openai_chat", baseUrl: "https://api.kimi.ai/coding/v1" },
    ],
    keysUrl: "https://www.kimi.ai/code/console",
    billing: "plan",
  },
  {
    id: "zhipu",
    name: "Zhipu GLM",
    region: "cn",
    endpoints: [
      {
        protocol: "anthropic_messages",
        baseUrl: "https://open.bigmodel.cn/api/anthropic",
      },
      {
        protocol: "openai_responses",
        baseUrl: "https://open.bigmodel.cn/api/v1",
      },
      {
        protocol: "openai_chat",
        baseUrl: "https://open.bigmodel.cn/api/paas/v4",
      },
    ],
    keysUrl: "https://bigmodel.cn/usercenter/proj-mgmt/apikeys",
  },
  // Only Chat Completions has an address of the plan's own; at the others the
  // key tells. The same goes for Z.ai.
  {
    id: "zhipu-coding-plan",
    name: "Zhipu GLM Coding Plan",
    region: "cn",
    endpoints: [
      {
        protocol: "anthropic_messages",
        baseUrl: "https://open.bigmodel.cn/api/anthropic",
      },
      {
        protocol: "openai_responses",
        baseUrl: "https://open.bigmodel.cn/api/v1",
      },
      {
        protocol: "openai_chat",
        baseUrl: "https://open.bigmodel.cn/api/coding/paas/v4",
      },
    ],
    keysUrl: "https://bigmodel.cn/apikey/coding-plan-per",
    billing: "plan",
  },
  {
    id: "zai",
    name: "Z.ai",
    region: "global",
    endpoints: [
      {
        protocol: "anthropic_messages",
        baseUrl: "https://api.z.ai/api/anthropic",
      },
      { protocol: "openai_responses", baseUrl: "https://api.z.ai/api/v1" },
      { protocol: "openai_chat", baseUrl: "https://api.z.ai/api/paas/v4" },
    ],
    keysUrl: "https://z.ai/manage-apikey/apikey-list",
  },
  {
    id: "zai-coding-plan",
    name: "Z.ai GLM Coding Plan",
    region: "global",
    endpoints: [
      {
        protocol: "anthropic_messages",
        baseUrl: "https://api.z.ai/api/anthropic",
      },
      { protocol: "openai_responses", baseUrl: "https://api.z.ai/api/v1" },
      {
        protocol: "openai_chat",
        baseUrl: "https://api.z.ai/api/coding/paas/v4",
      },
    ],
    keysUrl: "https://z.ai/manage-apikey/apikey-list",
    billing: "plan",
  },
  {
    id: "bailian",
    name: "Alibaba Bailian (Qwen)",
    region: "cn",
    endpoints: [
      {
        protocol: "anthropic_messages",
        baseUrl: "https://dashscope.aliyuncs.com/apps/anthropic",
      },
      {
        protocol: "openai_responses",
        baseUrl: "https://dashscope.aliyuncs.com/compatible-mode/v1",
      },
      {
        protocol: "openai_chat",
        baseUrl: "https://dashscope.aliyuncs.com/compatible-mode/v1",
      },
    ],
    keysUrl:
      "https://bailian.console.aliyun.com/cn-beijing/model/settings/api-key",
    billing: "metered",
  },
  {
    id: "bailian-coding-plan",
    name: "Alibaba Bailian Coding Plan",
    region: "cn",
    endpoints: [
      {
        protocol: "anthropic_messages",
        baseUrl: "https://coding.dashscope.aliyuncs.com/apps/anthropic",
      },
      {
        protocol: "openai_chat",
        baseUrl: "https://coding.dashscope.aliyuncs.com/v1",
      },
    ],
    keysUrl:
      "https://bailian.console.aliyun.com/cn-beijing/subscription/coding-plan",
    billing: "plan",
  },
  {
    id: "qwen",
    name: "Alibaba Model Studio (Qwen)",
    region: "global",
    endpoints: [
      {
        protocol: "anthropic_messages",
        baseUrl: "https://dashscope-intl.aliyuncs.com/apps/anthropic",
      },
      {
        protocol: "openai_responses",
        baseUrl: "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
      },
      {
        protocol: "openai_chat",
        baseUrl: "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
      },
    ],
    keysUrl:
      "https://modelstudio.console.alibabacloud.com/ap-southeast-1/settings/api-key",
    billing: "metered",
  },
  {
    id: "qwen-coding-plan",
    name: "Alibaba Model Studio Coding Plan",
    region: "global",
    endpoints: [
      {
        protocol: "anthropic_messages",
        baseUrl: "https://coding-intl.dashscope.aliyuncs.com/apps/anthropic",
      },
      {
        protocol: "openai_chat",
        baseUrl: "https://coding-intl.dashscope.aliyuncs.com/v1",
      },
    ],
    keysUrl:
      "https://modelstudio.console.alibabacloud.com/ap-southeast-1/subscription/coding-plan",
    billing: "plan",
  },
  {
    id: "minimax-cn",
    name: "MiniMax",
    region: "cn",
    endpoints: [
      {
        protocol: "anthropic_messages",
        baseUrl: "https://api.minimax.cn/anthropic",
      },
      { protocol: "openai_responses", baseUrl: "https://api.minimax.cn/v1" },
      { protocol: "openai_chat", baseUrl: "https://api.minimax.cn/v1" },
    ],
    keysUrl:
      "https://platform.minimax.cn/user-center/basic-information/interface-key",
  },
  {
    id: "minimax",
    name: "MiniMax",
    region: "global",
    endpoints: [
      {
        protocol: "anthropic_messages",
        baseUrl: "https://api.minimax.io/anthropic",
      },
      { protocol: "openai_responses", baseUrl: "https://api.minimax.io/v1" },
      { protocol: "openai_chat", baseUrl: "https://api.minimax.io/v1" },
    ],
    keysUrl:
      "https://platform.minimax.io/user-center/basic-information/interface-key",
  },
  {
    id: "volcengine-ark",
    name: "Volcengine Ark (Doubao)",
    endpoints: [
      {
        protocol: "anthropic_messages",
        baseUrl: "https://ark.cn-beijing.volces.com/api/compatible",
      },
      {
        protocol: "openai_responses",
        baseUrl: "https://ark.cn-beijing.volces.com/api/v3",
      },
      {
        protocol: "openai_chat",
        baseUrl: "https://ark.cn-beijing.volces.com/api/v3",
      },
    ],
    keysUrl: "https://ark.volcengine.com/region:cn-beijing/apikey",
    billing: "metered",
  },
  {
    id: "volcengine-ark-coding-plan",
    name: "Volcengine Ark Coding Plan",
    endpoints: [
      {
        protocol: "anthropic_messages",
        baseUrl: "https://ark.cn-beijing.volces.com/api/coding",
      },
      {
        protocol: "openai_responses",
        baseUrl: "https://ark.cn-beijing.volces.com/api/coding/v3",
      },
      {
        protocol: "openai_chat",
        baseUrl: "https://ark.cn-beijing.volces.com/api/coding/v3",
      },
    ],
    keysUrl: "https://ark.volcengine.com/region:cn-beijing/apikey",
    billing: "plan",
  },
  {
    id: "xiaomi-mimo",
    name: "Xiaomi MiMo",
    endpoints: [
      {
        protocol: "anthropic_messages",
        baseUrl: "https://api.xiaomimimo.com/anthropic",
      },
      {
        protocol: "openai_responses",
        baseUrl: "https://api.xiaomimimo.com/v1",
      },
      { protocol: "openai_chat", baseUrl: "https://api.xiaomimimo.com/v1" },
    ],
    keysUrl: "https://mimo.mi.com/platform/console/api-keys",
    billing: "metered",
  },
  // A plan belongs to one of three clusters, which its page names.
  {
    id: "xiaomi-mimo-token-plan-cn",
    name: "Xiaomi MiMo Token Plan",
    region: "cn",
    endpoints: [
      {
        protocol: "anthropic_messages",
        baseUrl: "https://token-plan-cn.xiaomimimo.com/anthropic",
      },
      {
        protocol: "openai_responses",
        baseUrl: "https://token-plan-cn.xiaomimimo.com/v1",
      },
      {
        protocol: "openai_chat",
        baseUrl: "https://token-plan-cn.xiaomimimo.com/v1",
      },
    ],
    keysUrl: "https://mimo.mi.com/platform/console/plan-manage",
    billing: "plan",
  },
  {
    id: "xiaomi-mimo-token-plan-sgp",
    name: "Xiaomi MiMo Token Plan",
    region: "singapore",
    endpoints: [
      {
        protocol: "anthropic_messages",
        baseUrl: "https://token-plan-sgp.xiaomimimo.com/anthropic",
      },
      {
        protocol: "openai_responses",
        baseUrl: "https://token-plan-sgp.xiaomimimo.com/v1",
      },
      {
        protocol: "openai_chat",
        baseUrl: "https://token-plan-sgp.xiaomimimo.com/v1",
      },
    ],
    keysUrl: "https://mimo.mi.com/platform/console/plan-manage",
    billing: "plan",
  },
  {
    id: "xiaomi-mimo-token-plan-ams",
    name: "Xiaomi MiMo Token Plan",
    region: "europe",
    endpoints: [
      {
        protocol: "anthropic_messages",
        baseUrl: "https://token-plan-ams.xiaomimimo.com/anthropic",
      },
      {
        protocol: "openai_responses",
        baseUrl: "https://token-plan-ams.xiaomimimo.com/v1",
      },
      {
        protocol: "openai_chat",
        baseUrl: "https://token-plan-ams.xiaomimimo.com/v1",
      },
    ],
    keysUrl: "https://mimo.mi.com/platform/console/plan-manage",
    billing: "plan",
  },
  {
    id: "openrouter",
    name: "OpenRouter",
    endpoints: [
      { protocol: "anthropic_messages", baseUrl: "https://openrouter.ai/api" },
      { protocol: "openai_responses", baseUrl: "https://openrouter.ai/api/v1" },
      { protocol: "openai_chat", baseUrl: "https://openrouter.ai/api/v1" },
    ],
    keysUrl: "https://openrouter.ai/keys",
    billing: "metered",
  },
  {
    id: "atlascloud",
    name: "Atlas Cloud",
    endpoints: [
      { protocol: "openai_chat", baseUrl: "https://api.atlascloud.ai/v1" },
    ],
    keysUrl:
      "https://console.atlascloud.ai/api-keys?utm_source=github&utm_medium=link&utm_campaign=codeg",
  },
  {
    id: "siliconflow-cn",
    name: "SiliconFlow",
    region: "cn",
    endpoints: [
      { protocol: "anthropic_messages", baseUrl: "https://api.siliconflow.cn" },
      { protocol: "openai_chat", baseUrl: "https://api.siliconflow.cn/v1" },
    ],
    keysUrl: "https://cloud.siliconflow.cn/account/ak",
    billing: "metered",
  },
  {
    id: "siliconflow",
    name: "SiliconFlow",
    region: "global",
    endpoints: [
      {
        protocol: "anthropic_messages",
        baseUrl: "https://api.siliconflow.com",
      },
      { protocol: "openai_chat", baseUrl: "https://api.siliconflow.com/v1" },
    ],
    keysUrl: "https://cloud.siliconflow.com/account/ak",
    billing: "metered",
  },
  // It has Responses for one family of its models only, and an agent that
  // talks several formats would take that for all of them.
  {
    id: "modelscope",
    name: "ModelScope",
    endpoints: [
      {
        protocol: "anthropic_messages",
        baseUrl: "https://api-inference.modelscope.cn",
      },
      {
        protocol: "openai_chat",
        baseUrl: "https://api-inference.modelscope.cn/v1",
      },
    ],
    keysUrl: "https://modelscope.cn/my/myaccesstoken",
  },
  // Its Responses API takes neither `store` nor `include` nor
  // `prompt_cache_key`, which Codex always sends.
  {
    id: "groq",
    name: "Groq",
    endpoints: [
      { protocol: "openai_chat", baseUrl: "https://api.groq.com/openai/v1" },
    ],
    keysUrl: "https://console.groq.com/keys",
    billing: "metered",
  },
  // It supports Responses for five of its models only, and an agent that talks
  // several formats would take that for all of them.
  {
    id: "together",
    name: "Together AI",
    endpoints: [
      { protocol: "anthropic_messages", baseUrl: "https://api.together.ai" },
      { protocol: "openai_chat", baseUrl: "https://api.together.ai/v1" },
    ],
    keysUrl: "https://api.together.ai/settings/projects/~current/api-keys",
    billing: "metered",
  },
  {
    id: "fireworks",
    name: "Fireworks AI",
    endpoints: [
      {
        protocol: "anthropic_messages",
        baseUrl: "https://api.fireworks.ai/inference",
      },
      {
        protocol: "openai_responses",
        baseUrl: "https://api.fireworks.ai/inference/v1",
      },
      {
        protocol: "openai_chat",
        baseUrl: "https://api.fireworks.ai/inference/v1",
      },
    ],
    keysUrl: "https://app.fireworks.ai/settings/users/api-keys",
    billing: "metered",
  },
  {
    id: "ollama",
    name: "Ollama",
    region: "local",
    endpoints: [
      { protocol: "anthropic_messages", baseUrl: "http://127.0.0.1:11434" },
      { protocol: "openai_responses", baseUrl: "http://127.0.0.1:11434/v1" },
      { protocol: "openai_chat", baseUrl: "http://127.0.0.1:11434/v1" },
    ],
  },
  {
    id: "lmstudio",
    name: "LM Studio",
    region: "local",
    endpoints: [
      { protocol: "anthropic_messages", baseUrl: "http://127.0.0.1:1234" },
      { protocol: "openai_responses", baseUrl: "http://127.0.0.1:1234/v1" },
      { protocol: "openai_chat", baseUrl: "http://127.0.0.1:1234/v1" },
    ],
  },
]

export function findPreset(
  id: string | null | undefined
): ProviderPreset | null {
  if (!id) return null
  return PROVIDER_PRESETS.find((p) => p.id === id) ?? null
}
