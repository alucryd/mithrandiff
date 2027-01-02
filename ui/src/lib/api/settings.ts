import { fetchJson, putJson } from "./http"

export type IndexingTemperature = number | "omit"

export type SettingSection = "filter" | "review"
export type SettingValue =
  number | boolean | string | string[] | Record<string, number | string>
type Values = Partial<
  Record<SettingSection, Record<string, SettingValue | undefined>>
>

export type SettingLimits = {
  type: string
  minimum?: number
  maximum?: number
  maxLength?: number
  enum?: string[]
}

export type ReviewSettings = {
  /** What was changed in the dashboard. */
  overrides: Values
  /** What applies without those changes. */
  configured: Values
  limits: Record<SettingSection, { fields: Record<string, SettingLimits> }>
}

export type CostEstimate = {
  estimated_usd: number
  input_tokens: number
  output_tokens: number
  model: string
  file_count: number
}

// Model selection, cost estimate, and admin review-config overrides.
export const settingsApi = {
  getModels: () =>
    fetchJson<{
      indexing_model: string
      indexing_temperature: IndexingTemperature
      indexing_temperature_source: "dashboard" | "config"
      config_indexing_temperature: IndexingTemperature
      review_model: string
      security_model: string
      backend: string
      indexing_source: "dashboard" | "config"
      review_source: "dashboard" | "config"
      security_source: "dashboard" | "config"
      config_indexing_model: string
      config_review_model: string
      config_security_model: string
      indexing_options: {
        value: string
        label: string
        recommended?: boolean
      }[]
      review_options: { value: string; label: string; recommended?: boolean }[]
      security_options: {
        value: string
        label: string
        recommended?: boolean
      }[]
      review_thinking_mode: string
      indexing_thinking_mode: string
      security_thinking_mode: string
      critique_thinking_mode: string
      walkthrough_thinking_mode: string
      config_indexing_thinking_mode: string
      config_security_thinking_mode: string
      config_critique_thinking_mode: string
      config_walkthrough_thinking_mode: string
      thinking_options: {
        value: string
        label: string
        recommended?: boolean
      }[]
    }>("/api/settings/models"),

  saveModels: (
    indexing_model: string,
    review_model: string,
    security_model: string,
    review_thinking_mode: string = "off",
    indexing_temperature?: IndexingTemperature | null,
    steps?: {
      indexing: string
      security: string
      critique: string
      walkthrough: string
    }
  ) =>
    putJson<{ ok: boolean }>("/api/settings/models", {
      indexing_model,
      review_model,
      security_model,
      review_thinking_mode,
      // The only one the server uses.
      api_style: "chat",
      indexing_thinking_mode: steps?.indexing,
      security_thinking_mode: steps?.security,
      critique_thinking_mode: steps?.critique,
      walkthrough_thinking_mode: steps?.walkthrough,
      indexing_temperature,
    }),

  getCostEstimate: () =>
    fetchJson<CostEstimate>("/api/indexing/estimate"),

  getGlobalSettings: () => fetchJson<ReviewSettings>("/api/admin/settings"),

  saveGlobalSettings: (overrides: Values) =>
    putJson<{ ok: boolean }>("/api/admin/settings", { overrides }),
}
