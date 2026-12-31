import type { StepModel, WorkModel } from "./api/types"

/** Short, as the line of running work can name several. */
const NAMES: Record<string, string> = {
  waiting: "Queue",
  reading: "Preparation",
  earlier: "Recheck",
  replies: "Replies",
  review: "Review",
  security: "Security",
  quality: "Quality",
  dependency: "Dependencies",
  ci: "CI",
  self_critique: "Self-check",
  walkthrough: "Walkthrough",
  summary: "Summary",
  pr_summary: "Release notes",
  posting: "Delivery",
  index: "Index",
  analysis: "Analysis",
  answer: "Answer",
  learning: "Learning",
}

const kind = (step: StepModel) => NAMES[step.name] ?? step.name

export const stepName = (step: StepModel) =>
  kind(step) + (step.parts > 1 ? `, part ${step.part} of ${step.parts}` : "")

export function duration(ms: number): string {
  const seconds = Math.round(ms / 1000)
  if (seconds < 60) return `${seconds} s`
  const minutes = Math.floor(seconds / 60)
  if (minutes < 60) return `${minutes} min ${seconds % 60} s`
  return `${Math.floor(minutes / 60)} h ${minutes % 60} min`
}

const count = (n: number, unit: string) => `${n.toLocaleString()} ${unit}${n === 1 ? "" : "s"}`

export function effortCounts(steps: StepModel[]): string {
  type Key =
    | "requests" | "tokens" | "cached_tokens" | "thinking_tokens" | "files_read" | "searches"
    | "empty" | "second_look_found" | "second_look_kept"
  const sum = (key: Key) => steps.reduce((total, step) => total + (step[key] ?? 0), 0)
  const parts = [
    sum("cached_tokens") && `${sum("cached_tokens").toLocaleString()} cached`,
    sum("thinking_tokens") && `${sum("thinking_tokens").toLocaleString()} thinking`,
  ].filter(Boolean)
  return [
    sum("requests") && count(sum("requests"), "request"),
    sum("tokens") && count(sum("tokens"), "token") + (parts.length ? ` (${parts.join(", ")})` : ""),
    sum("files_read") && `${count(sum("files_read"), "file")} read`,
    sum("searches") && `${sum("searches").toLocaleString()} ${sum("searches") === 1 ? "search" : "searches"}`,
    sum("empty") && `${sum("empty").toLocaleString()} found nothing`,
    sum("second_look_found") &&
      `second look found ${sum("second_look_found")}, ${sum("second_look_kept")} kept`,
  ]
    .filter(Boolean)
    .join(", ")
}

/** Whether a review ended between two looks at what is running. */
export function reviewEnded(before: WorkModel[], now: WorkModel[]): boolean {
  return before.some((old) => old.kind === "review" && !now.some((work) => work.id === old.id))
}

/** What this is doing right now, in one line. */
export function workState(work: WorkModel): string {
  const active = work.steps.filter((step) => step.active)
  // Without the parts, as the self-check has one for each finding.
  const doing = [...new Set(active.map(kind))].join(" + ") || "Next step"
  const files = work.total > 0 && active.length ? `, ${work.done} of ${count(work.total, "file")}` : ""
  return [doing + files, effortCounts(work.steps), duration(work.duration_ms)]
    .filter(Boolean)
    .join(" · ")
}
