"use client"

import { useState } from "react"
import { useTranslations } from "next-intl"

import {
  CLINE_BYO_PROVIDERS,
  CLINE_SIGNIN_PROVIDERS,
  clineAuthCommand,
  clineConfigOf,
  clineConfigText,
  isClineSignInProvider,
} from "../cline"
import { useAgentPage } from "../use-agents"
import {
  CommandLine,
  WayDialog,
  WaySecret,
  WaySelect,
  WayText,
  type WayProps,
} from "./way-dialog"

export function ClineWay({ onClose }: WayProps) {
  const t = useTranslations("AcpAgentSettings")
  const { agent, writeConfig } = useAgentPage()
  const stored = clineConfigOf(agent.config_json)
  const [form, setForm] = useState(stored)
  const signIn = isClineSignInProvider(form.provider)
  // The stored key belongs to the provider it was stored for.
  const storedKey = form.provider === stored.provider ? stored.apiKey : ""
  const known =
    signIn || CLINE_BYO_PROVIDERS.some(({ value }) => value === form.provider)

  return (
    <WayDialog
      title={t("ways.ownProviders", { name: agent.name })}
      description={t("cline.configDescription")}
      form={form}
      onSave={() =>
        writeConfig(
          agent.agent_type,
          (now) => ({
            params: {
              config_json: clineConfigText({
                ...clineConfigOf(now.config_json),
                provider: form.provider,
                // Of a sign-in, Cline keeps the credential and the address
                // itself.
                apiKey: signIn ? "" : form.apiKey,
                baseUrl: signIn ? "" : form.baseUrl,
              }),
            },
          }),
          false
        )
      }
      onClose={onClose}
    >
      <WaySelect
        label={t("ways.provider")}
        value={form.provider}
        groups={[
          { label: t("cline.signInGroup"), options: CLINE_SIGNIN_PROVIDERS },
          { label: t("cline.byoGroup"), options: CLINE_BYO_PROVIDERS },
          // Set up with `cline auth bedrock` or the like: it keeps its row, so
          // that opening this can't point Cline elsewhere.
          {
            label: t("cline.externalGroup"),
            options: known
              ? []
              : [{ value: form.provider, label: form.provider }],
          },
        ]}
        onChange={(provider) =>
          setForm({
            ...form,
            provider,
            apiKey: provider === stored.provider ? stored.apiKey : "",
          })
        }
      />
      {signIn ? (
        <CommandLine
          command={clineAuthCommand(form.provider)}
          hint={t("cline.signInHint")}
        />
      ) : (
        <>
          <WaySecret
            label={t("ways.key")}
            value={form.apiKey}
            stored={storedKey}
            onChange={(apiKey) => setForm({ ...form, apiKey })}
            placeholder="sk-..."
          />
          <WayText
            label={t("ways.address")}
            value={form.baseUrl}
            onChange={(baseUrl) => setForm({ ...form, baseUrl })}
            placeholder="https://api.openai.com/v1"
          />
        </>
      )}
    </WayDialog>
  )
}
