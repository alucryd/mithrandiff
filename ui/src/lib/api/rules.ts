import { deleteJson, fetchJson, patchJson, postJson, putJson } from "./http"
import type { RuleModel } from "./types"

// Without an owner and a repo, a rule applies to all repositories.
export type RuleBody = Pick<RuleModel, "owner" | "repo" | "title" | "content"> & {
  technologies: string[]
}

export const rulesApi = {
  listRules: (state: RuleModel["state"] | "" = "") =>
    fetchJson<RuleModel[]>(`/api/rules?state=${state}`),

  createRule: (body: RuleBody) => postJson<RuleModel>("/api/rules", body),

  updateRule: (id: number, body: RuleBody) =>
    putJson<RuleModel>(`/api/rules/${id}`, body),

  setRuleState: (id: number, state: "active" | "off") =>
    patchJson<RuleModel>(`/api/rules/${id}`, { state }),

  deleteRule: (id: number) => deleteJson(`/api/rules/${id}`),
}
