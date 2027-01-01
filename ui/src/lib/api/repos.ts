import { deleteJson, fetchJson, postJson, putJson } from "./http"
import type {
  Analysis,
  AnalysisEstimate,
  BaseBranchPolicy,
  DependencyGraph,
  ExternalRefModel,
  FileModel,
  PackageModel,
  RepoDetail,
  RepoListItem,
  RepoScope,
  ReviewEventModel,
} from "./types"

// Repositories: detail, files, dependencies, indexing, reviews, and the
// per-repo review-context entries.
export const reposApi = {
  listRepos: () => fetchJson<RepoListItem[]>("/api/repos"),

  getRepo: (owner: string, repo: string) =>
    fetchJson<RepoDetail>(`/api/repos/${owner}/${repo}`),

  getFiles: (owner: string, repo: string) =>
    fetchJson<FileModel[]>(`/api/repos/${owner}/${repo}/files`),

  getDependencies: (owner: string, repo: string) =>
    fetchJson<DependencyGraph>(`/api/repos/${owner}/${repo}/dependencies`),

  getExternalRefs: (owner: string, repo: string) =>
    fetchJson<ExternalRefModel[]>(`/api/repos/${owner}/${repo}/external-refs`),

  getPackages: (owner: string, repo: string) =>
    fetchJson<PackageModel[]>(`/api/repos/${owner}/${repo}/packages`),

  getBlastRadius: (owner: string, repo: string, paths?: string[]) =>
    fetchJson<{
      internal: {
        path: string
        summary: string
        affected_symbols: string[]
        depth: number
      }[]
      cross_repo: {
        repo: string
        files: {
          path: string
          kind: string
          target: string
          description: string
        }[]
        edge_kind: string
      }[]
    }>(
      `/api/repos/${owner}/${repo}/blast-radius${paths && paths.length ? `?changed_paths=${encodeURIComponent(paths.join(","))}` : ""}`
    ),

  // Indexing
  triggerIndex: (owner: string, repo: string, full = false) =>
    postJson<{ status: string }>(
      `/api/repos/${owner}/${repo}/index?full=${full}`,
      {}
    ),

  cancelIndex: (owner: string, repo: string) =>
    deleteJson(`/api/repos/${owner}/${repo}/index`),

  getIndexingStatus: () =>
    fetchJson<
      {
        repo: string
        status: string
        files_total: number
        files_done: number
        started_at: number
        finished_at: number
        error: string
      }[]
    >("/api/indexing/status"),

  // Review events
  listReviews: (owner: string, repo: string, limit = 50) =>
    fetchJson<ReviewEventModel[]>(
      `/api/repos/${owner}/${repo}/reviews?limit=${limit}`
    ),

  // Per-repo auto-review destination-branch policy
  getBranchPolicy: (owner: string, repo: string) =>
    fetchJson<BaseBranchPolicy>(
      `/api/repos/${owner}/${repo}/branch-policy`
    ),

  saveBranchPolicy: (
    owner: string,
    repo: string,
    mode: BaseBranchPolicy["mode"],
    branches: string[]
  ) =>
    putJson<BaseBranchPolicy>(
      `/api/repos/${owner}/${repo}/branch-policy`,
      { mode, branches }
    ),

  // Per-repo excluded files and technologies
  getRepoScope: (owner: string, repo: string) =>
    fetchJson<RepoScope>(`/api/repos/${owner}/${repo}/scope`),

  saveRepoScope: (
    owner: string,
    repo: string,
    scope: Omit<RepoScope, "detected">
  ) =>
    putJson<Omit<RepoScope, "detected">>(
      `/api/repos/${owner}/${repo}/scope`,
      scope
    ),

  // Analysis of the existing code. The last one, or null.
  getAnalysis: (owner: string, repo: string) =>
    fetchJson<Analysis | null>(`/api/repos/${owner}/${repo}/analysis`),

  estimateAnalysis: (owner: string, repo: string, folder: string) =>
    fetchJson<AnalysisEstimate>(
      `/api/repos/${owner}/${repo}/analysis-estimate?folder=${encodeURIComponent(folder)}`
    ),

  startAnalysis: (owner: string, repo: string, folder: string) =>
    postJson(`/api/repos/${owner}/${repo}/analysis`, { folder }),

  cancelAnalysis: (owner: string, repo: string) =>
    deleteJson(`/api/repos/${owner}/${repo}/analysis`),

  openIssues: (
    owner: string,
    repo: string,
    analysis: number,
    findings: number[]
  ) =>
    postJson<{ opened: number; error: string | null }>(
      `/api/repos/${owner}/${repo}/analysis/issues`,
      { analysis, findings }
    ),

  closeFindings: (
    owner: string,
    repo: string,
    analysis: number,
    findings: number[],
    state: "fixed" | "dismissed" | "open"
  ) =>
    postJson<{ changed: number; error: string | null }>(
      `/api/repos/${owner}/${repo}/analysis/close`,
      { analysis, findings, state }
    ),
}
