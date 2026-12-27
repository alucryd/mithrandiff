import type { StepModel } from "@/lib/api"
import { duration, effortCounts, stepName } from "@/lib/steps"

/** What a review spent its time on. Shows nothing without steps. */
export function ReviewSteps({ steps }: { steps: StepModel[] }) {
  if (steps.length === 0) return null
  const failed = steps.filter((step) => step.failed).length
  return (
    <details className="mt-2">
      <summary className="cursor-pointer text-xs text-muted-foreground">
        {steps.length} {steps.length === 1 ? "step" : "steps"}
        {failed > 0 && <span className="text-destructive"> · {failed} failed</span>}
      </summary>
      <ol className="mt-2 space-y-2 text-xs">
        {steps.map((step, i) => (
          <li key={i}>
            <div className="flex justify-between gap-2">
              <span className={step.failed ? "text-destructive" : "font-medium"}>
                {stepName(step)}
                {step.failed && " (failed)"}
              </span>
              <span className="shrink-0 tabular-nums text-muted-foreground">
                {duration(step.duration_ms)}
              </span>
            </div>
            {step.requests > 0 && (
              <div className="text-muted-foreground">
                {step.model}
                {step.effort && ` (${step.effort})`} · {effortCounts([step])}
              </div>
            )}
            {step.error && <div className="text-destructive">{step.error}</div>}
            {step.notes?.map((note, j) => (
              <div key={j} className="text-amber-700 dark:text-amber-400">
                {note}
              </div>
            ))}
          </li>
        ))}
      </ol>
    </details>
  )
}
