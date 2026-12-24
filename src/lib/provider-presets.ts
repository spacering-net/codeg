/**
 * Well-known model vendors, so adding one only takes its key.
 *
 * Each preset lists the base URL of every wire format the vendor serves, in
 * the shape `ProviderEndpoint.baseUrl` takes (Anthropic: the root that
 * `/v1/messages` is joined to; OpenAI: up to and including the version; Gemini:
 * the host). A vendor with separate China and global platforms has a preset
 * for each.
 *
 * The URLs were checked against the vendors' own docs and magpie's preset
 * table (yetone/magpie `internal/provider/presets.go`) on 2026-11-30; recheck
 * them before a release that changes this list.
 */

import type { ProviderEndpoint } from "@/lib/types"

export type ProviderPresetRegion = "cn" | "global"

export interface ProviderPreset {
  id: string
  /** The vendor's own name; not translated. */
  name: string
  region?: ProviderPresetRegion
  endpoints: ProviderEndpoint[]
  /** Where the vendor hands out API keys. */
  keysUrl: string
}

export const PROVIDER_PRESETS: readonly ProviderPreset[] = [
  {
    id: "anthropic",
    name: "Anthropic",
    endpoints: [
      { protocol: "anthropic_messages", baseUrl: "https://api.anthropic.com" },
    ],
    keysUrl: "https://console.anthropic.com/settings/keys",
  },
  {
    id: "openai",
    name: "OpenAI",
    endpoints: [
      { protocol: "openai_responses", baseUrl: "https://api.openai.com/v1" },
      { protocol: "openai_chat", baseUrl: "https://api.openai.com/v1" },
    ],
    keysUrl: "https://platform.openai.com/api-keys",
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
  },
  {
    id: "deepseek",
    name: "DeepSeek",
    endpoints: [
      {
        protocol: "anthropic_messages",
        baseUrl: "https://api.deepseek.com/anthropic",
      },
      { protocol: "openai_chat", baseUrl: "https://api.deepseek.com/v1" },
    ],
    keysUrl: "https://platform.deepseek.com/api_keys",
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
      { protocol: "openai_chat", baseUrl: "https://api.moonshot.cn/v1" },
    ],
    keysUrl: "https://platform.moonshot.cn/console/api-keys",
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
      { protocol: "openai_chat", baseUrl: "https://api.moonshot.ai/v1" },
    ],
    keysUrl: "https://platform.moonshot.ai/console/api-keys",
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
        protocol: "openai_chat",
        baseUrl: "https://open.bigmodel.cn/api/paas/v4",
      },
    ],
    keysUrl: "https://open.bigmodel.cn/usercenter/proj-mgmt/apikeys",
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
      { protocol: "openai_chat", baseUrl: "https://api.z.ai/api/paas/v4" },
    ],
    keysUrl: "https://z.ai/manage-apikey/apikey-list",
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
        protocol: "openai_chat",
        baseUrl: "https://dashscope.aliyuncs.com/compatible-mode/v1",
      },
    ],
    keysUrl: "https://bailian.console.aliyun.com/?tab=model#/api-key",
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
        protocol: "openai_chat",
        baseUrl: "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
      },
    ],
    keysUrl:
      "https://modelstudio.console.alibabacloud.com/?tab=playground#/api-key",
  },
  {
    id: "minimax-cn",
    name: "MiniMax",
    region: "cn",
    endpoints: [
      {
        protocol: "anthropic_messages",
        baseUrl: "https://api.minimaxi.com/anthropic",
      },
      { protocol: "openai_chat", baseUrl: "https://api.minimaxi.com/v1" },
    ],
    keysUrl:
      "https://platform.minimaxi.com/user-center/basic-information/interface-key",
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
      { protocol: "openai_chat", baseUrl: "https://api.minimax.io/v1" },
    ],
    keysUrl:
      "https://platform.minimax.io/user-center/basic-information/interface-key",
  },
  {
    id: "openrouter",
    name: "OpenRouter",
    endpoints: [
      { protocol: "anthropic_messages", baseUrl: "https://openrouter.ai/api" },
      { protocol: "openai_chat", baseUrl: "https://openrouter.ai/api/v1" },
    ],
    keysUrl: "https://openrouter.ai/keys",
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
      { protocol: "openai_chat", baseUrl: "https://api.siliconflow.cn/v1" },
    ],
    keysUrl: "https://cloud.siliconflow.cn/account/ak",
  },
  {
    id: "siliconflow",
    name: "SiliconFlow",
    region: "global",
    endpoints: [
      { protocol: "openai_chat", baseUrl: "https://api.siliconflow.com/v1" },
    ],
    keysUrl: "https://cloud.siliconflow.com/account/ak",
  },
]

export function findPreset(
  id: string | null | undefined
): ProviderPreset | null {
  if (!id) return null
  return PROVIDER_PRESETS.find((p) => p.id === id) ?? null
}
