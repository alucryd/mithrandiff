import type { StepModel, WorkModel } from "./api/types"

const NAMES: Record<string, string> = {
  waiting: "Waiting for a free slot",
  reading: "Reading the pull request",
  earlier: "Checking earlier findings",
  replies: "Reading replies to findings",
  review: "Reviewing",
  security: "Security pass",
  quality: "Quality pass",
  dependency: "Dependency pass",
  ci: "Waiting for CI",
  self_critique: "Self-check",
  walkthrough: "Writing the walkthrough",
  summary: "Writing the summary",
  pr_summary: "Writing the release notes",
  posting: "Posting",
  index: "Indexing",
  analysis: "Analyzing the code",
  answer: "Answering a comment",
  learning: "Learning from the merged pull request",
}

export const stepName = (step: StepModel) =>
  (NAMES[step.name] ?? step.name) + (step.parts > 1 ? `, part ${step.part} of ${step.parts}` : "")

export function duration(ms: number): string {
  const seconds = Math.round(ms / 1000)
  if (seconds < 60) return `${seconds} s`
  const minutes = Math.floor(seconds / 60)
  if (minutes < 60) return `${minutes} min ${seconds % 60} s`
  return `${Math.floor(minutes / 60)} h ${minutes % 60} min`
}

const count = (n: number, unit: string) => `${n.toLocaleString()} ${unit}${n === 1 ? "" : "s"}`

export function effortCounts(steps: StepModel[]): string {
  const sum = (key: "requests" | "tokens" | "files_read") =>
    steps.reduce((total, step) => total + step[key], 0)
  return [
    sum("requests") && count(sum("requests"), "request"),
    sum("tokens") && count(sum("tokens"), "token"),
    sum("files_read") && `${count(sum("files_read"), "file")} read`,
  ]
    .filter(Boolean)
    .join(", ")
}

/** Whether a review ended between two looks at what is running. */
export function reviewEnded(before: WorkModel[], now: WorkModel[]): boolean {
  const same = (a: WorkModel, b: WorkModel) =>
    a.kind === b.kind && a.owner === b.owner && a.repo === b.repo && a.pr_number === b.pr_number
  // One that ran for less time than before is a new review of the same pull request.
  return before.some(
    (old) =>
      old.kind === "review" &&
      !now.some((work) => same(work, old) && work.duration_ms >= old.duration_ms),
  )
}

/** What this is doing right now, in one line. */
export function workState(work: WorkModel): string {
  const active = work.steps.filter((step) => step.active)
  const doing = active.map(stepName).join(" + ") || "Between two steps"
  const files = work.total > 0 && active.length ? `, ${work.done} of ${count(work.total, "file")}` : ""
  return [doing + files, effortCounts(work.steps), duration(work.duration_ms)]
    .filter(Boolean)
    .join(" · ")
}
