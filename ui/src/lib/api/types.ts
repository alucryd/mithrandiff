import technologies from "../../../../mithrandiff-core/src/technologies.json"

// Shared API response/request types. Re-exported from `lib/api.ts`, so
// `import { RepoListItem } from "@/lib/api"` continues to work.

export interface RepoListItem {
  owner: string
  repo: string
  platform: string
  status: string
  index_mode: string
  file_count: number
  file_count_estimate: number
  installation_id: number
  error: string
  last_indexed: string | null
}

export interface SymbolModel {
  name: string
  kind: string
  signature: string
}

export interface FileModel {
  path: string
  language: string
  summary: string
  symbols: SymbolModel[]
  imports: string[]
  loc?: number
}

export interface BaseBranchPolicy {
  mode: "inherit" | "override" | "disable"
  branches: string[]
}

export interface RepoScope {
  // On top of the patterns for all repositories.
  exclude_patterns: string[]
  // What an admin turned on or off. The others are detected.
  technologies: Record<string, boolean>
  // Null if the repository could not be read.
  // Only for admins, and null if GitHub did not answer.
  detected?: string[] | null
}

export interface AnalysisEstimate {
  files: number
  too_large: number
  tokens: number
}

export interface AnalysisFinding {
  number: number
  path: string
  line: number
  severity: string
  category: string
  title: string
  body: string
  // Its address, "opening" if GitHub did not confirm it, or empty.
  issue: string
  // Empty while it is open.
  closed: "" | "fixed" | "dismissed"
  // Why it was closed, if somebody said.
  reason: string
  // An issue from an earlier analysis that seems to be the same.
  similar: string | null
  // A security finding of a repository that is not known to be private.
  blocked: boolean
}

export interface Analysis {
  id: number
  folder: string
  sha: string
  status: "running" | "completed" | "failed" | "cancelled" | "interrupted"
  error: string
  files: number
  done: number
  too_large: number
  tokens: number
  created_by: string
  finished_at: number | null
  findings: AnalysisFinding[]
}

// The server detects them with the same file.
export const TECHNOLOGIES = technologies
  .map(({ name, label }) => ({ name, label }))
  .sort((a, b) => a.label.localeCompare(b.label))

export function technologyLabel(name: string) {
  return TECHNOLOGIES.find((one) => one.name === name)?.label ?? name
}

export interface RepoDetail {
  owner: string
  repo: string
  file_count: number
  files: FileModel[]
  symbols_count: number
  imports_count: number
  external_refs_count: number
  lines_count: number
  last_indexed: string | null
  base_branch_policy?: BaseBranchPolicy | null
}

export interface ImportEdge {
  source: string
  target: string
}

export interface DependentEdge {
  path: string
  dependent_path: string
}

export interface DependencyGraph {
  imports: ImportEdge[]
  dependents: DependentEdge[]
}

export interface ExternalRefModel {
  file_path: string
  kind: string
  target: string
  description: string
}

export interface PackageVersionModel {
  version: string
  sources: { name: string; file_path: string; is_dev: boolean }[]
}

export interface PackageModel {
  name: string
  kind: string
  version: string
  file_path: string
  is_dev: boolean
  versions?: PackageVersionModel[]
}

export interface PackageSearchHit {
  owner: string
  repo: string
  name: string
  kind: string
  version: string
  file_path: string
  is_dev: boolean
}

export interface VulnerabilityModel {
  package_name: string
  ecosystem: string
  package_version: string
  cve_id: string
  summary: string
  severity: "critical" | "high" | "moderate" | "low" | "unknown"
  advisory_url: string
  fixed_in: string
  last_seen_at: number
}

export interface OrgVulnerabilityModel extends VulnerabilityModel {
  owner: string
  repo: string
}

export interface VulnerabilitySummary {
  total: number
  critical: number
  high: number
  moderate: number
  low: number
  unknown: number
}

export interface RepoEdgeModel {
  source_repo: string
  target_repo: string
  kind: string
  ref_count: number
}

export interface RepoGroupModel {
  name: string
  repos: string[]
  confidence: number
  evidence: string[]
}

export interface RelationshipsResponse {
  edges: RepoEdgeModel[]
  groups: RepoGroupModel[]
}

export interface RelatedRepoModel {
  repo: string
  relationship_type: string
  edge_count: number
}

export interface ReviewOutcome {
  drafted: number | null
  retained: number
  delivered: number
  failed: number
  unknown: number
  status: "complete" | "partial" | "failed" | "unknown" | "not_attempted"
  coverage: "complete" | "incomplete" | "failed" | "skipped"
  delivery_error: boolean
}

export interface ReviewEventModel {
  id: number
  pr_number: number
  pr_title: string
  pr_url: string
  // Legacy retained-finding count; use outcome for delivery confirmation.
  comments_posted: number
  outcome?: ReviewOutcome | null
  blockers: number
  warnings: number
  suggestions: number
  files_reviewed: number
  lines_changed: number
  tokens_used: number
  duration_ms: number
  categories: string
  created_at: number
}

export interface ActivityEventModel extends ReviewEventModel {
  owner: string
  repo: string
  author_username: string
  author_avatar_url: string
}

export interface WebhookSkip {
  created_at: number
  platform: string
  repository: string
  pr_number: number | null
  event: string
  filter_name: string
  reason: string
}

export interface ActivityResponse {
  events: ActivityEventModel[]
  repos: string[]
}

export interface ReviewCommentModel {
  id: number
  review_id: number
  path: string
  line: number
  severity: string
  category: string
  title: string
  body: string
  github_comment_id: number
  created_at: number
  /** Empty for reviews from before this was kept. */
  details: {
    confidence?: number
    found_by?: string
    second_look?: boolean
    self_check?: string
  }
}

/** One step of a review. Only admins get the error and the notes. */
export interface StepModel {
  name: string
  part: number
  parts: number
  active: boolean
  duration_ms: number
  model: string
  effort: string
  requests: number
  tokens: number
  // These four are missing in older reviews.
  /** Of the tokens, if the model server says so. */
  cached_tokens?: number
  thinking_tokens?: number
  /** Findings that the second look added, on the last part of the review. */
  second_look_found?: number
  second_look_kept?: number
  files_read: number
  // Missing in older reviews.
  searches?: number
  /** Reads and searches that brought nothing. The notes say which. */
  empty?: number
  failed: boolean
  error?: string | null
  notes?: string[]
}

/** A review, an index run or an answer that is waiting or running. */
export interface WorkModel {
  id: number
  kind: "review" | "index" | "answer" | "learning" | "analysis"
  owner: string
  repo: string
  pr_number: number | null
  pr_title: string | null
  duration_ms: number
  steps: StepModel[]
  done: number
  total: number
}

export interface PRReplyModel {
  id: number
  author: string
  author_avatar_url: string
  body: string
  comment_path: string
  comment_line: number
  in_reply_to_id: number
  created_at: number
}

export interface ActivityReviewModel extends ReviewEventModel {
  reviewed_paths: string[]
  comments: ReviewCommentModel[]
  /** Empty for reviews from before this was kept. */
  steps: StepModel[]
  dropped: DroppedFindingModel[]
}

/** A finding that was not posted, and why. */
export interface DroppedFindingModel {
  path: string
  line: number
  severity: string
  category: string
  title: string
  body: string
  confidence: number
  found_by?: string
  second_look?: boolean
  self_check?: string
  by: string
  reason: string
}

/** A review that ended without one in the list, as it stopped or failed. */
export interface ReviewRunModel {
  id: number
  status: string
  error?: string
  steps: StepModel[]
  duration_ms: number
  created_at: number
}

export interface ActivityDetailModel {
  owner: string
  repo: string
  pr_number: number
  pr_title: string
  pr_url: string
  author_username: string
  author_avatar_url: string
  reviews: ActivityReviewModel[]
  runs: ReviewRunModel[]
  replies: PRReplyModel[]
}

export interface ReviewStatsModel {
  total_reviews: number
  total_comments: number
  total_blockers: number
  total_warnings: number
  total_suggestions: number
  total_files_reviewed: number
  total_lines_changed: number
  total_tokens: number
  avg_duration_ms: number
  categories: Record<string, number>
  avg_comments_per_pr: number
}

export interface OrgStatsModel {
  total_repos: number
  total_files: number
  total_edges: number
  total_groups: number
  review_stats: ReviewStatsModel
}

export interface OverrideModel {
  source_repo: string
  target_repo: string
  status: string
  created_at: number
}

export interface CustomEdgeModel {
  id: number
  source_repo: string
  target_repo: string
  reason: string
  created_at: number
}

export interface RuleModel {
  id: number
  // Both are empty if the rule applies to all repositories.
  owner: string
  repo: string
  title: string
  content: string
  // The title and the content, as the model reads them.
  text: string
  state: "suggested" | "active" | "off"
  source: string
  category: string
  path_pattern: string
  // Comma-separated, or empty for any file.
  technologies: string
  sample_count: number
  created_by: string
  updated_at: number
}

// ── Contributors ──

export interface ContributorListItem {
  id: number
  provider: string
  login: string
  display_name: string
  avatar_url: string
  is_bot: boolean
  prs_opened: number
  prs_merged: number
  commits: number
  reviews: number
  additions: number
  deletions: number
  last_active: number | null
  repos_touched: number
}

export interface HeatmapDay {
  day: string
  total: number
  commits: number
  prs_opened: number
  prs_merged: number
  reviews: number
}

export interface ContributorRepoBreakdown {
  owner: string
  repo: string
  commits: number
  prs_opened: number
  prs_merged: number
  reviews: number
}

export interface ReviewQuality {
  reviews: number
  blockers: number
  warnings: number
  suggestions: number
  feedback_accepted: number
  feedback_rejected: number
  accept_rate: number
}

export interface ContributorDetail {
  contributor: ContributorListItem
  heatmap: HeatmapDay[]
  repos: ContributorRepoBreakdown[]
  quality: ReviewQuality
}

export interface ContributionWindow {
  commits: number
  prs_opened: number
  prs_merged: number
  reviews: number
  additions: number
  contributors: number
}

export interface ContributorSummary {
  days: number
  current: ContributionWindow
  previous: ContributionWindow
}

export type ContributorSort = "commits" | "prs" | "reviews" | "recent" | "additions"
export type StatsPeriod = "day" | "week" | "month"

// ── Review insights ──

export interface ThroughputWindow {
  time_to_first_review_secs: number | null
  time_to_first_review_count: number
  time_to_merge_secs: number | null
  time_to_merge_count: number
}

export interface HealthComponent {
  key: string
  label: string
  score: number // 0–1
  detail: string
}

export interface ReviewSummary {
  days: number
  open_prs: number
  stale_prs: number
  awaiting_review: number
  merged: number
  approved_merged: number
  approvals: number
  rubber_stamps: number
  health_score: number | null
  health: HealthComponent[]
  current: ThroughputWindow
  previous: ThroughputWindow
}

export interface ReviewerStat {
  reviewer: string
  avatar_url: string
  pending: number
  reviews: number
  median_response_secs: number | null
  approvals: number
  rubber_stamps: number
  rubber_stamp_rate: number
}

export interface OpenPrReviewer {
  reviewer: string
  state: string
  requested: boolean
  responded: boolean
}

export interface OpenPr {
  owner: string
  repo: string
  number: number
  author: string
  title: string
  url: string
  draft: boolean
  created_at: number
  updated_at: number
  age_secs: number
  idle_secs: number
  reviewed: boolean
  stale: boolean
  status: string
  waiting_on: string[]
  reviewers: OpenPrReviewer[]
}
