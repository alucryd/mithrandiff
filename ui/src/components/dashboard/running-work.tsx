import { useEffect, useState } from "react"

import { Card } from "@/components/ui/card"
import { api, type WorkModel } from "@/lib/api"
import { reviewEnded, workState } from "@/lib/steps"

const REFRESH_MS = 3000

/** Reviews, index runs and answers that are waiting or running. `onReviewEnd` must be stable. */
export function RunningWork({ onReviewEnd }: { onReviewEnd: () => void }) {
  const [works, setWorks] = useState<WorkModel[] | null>(null)
  const [error, setError] = useState(false)

  useEffect(() => {
    let timer: ReturnType<typeof setTimeout>
    let closed = false
    let before: WorkModel[] = []
    let missed = false
    const load = async () => {
      // A tab in the background asks again once somebody looks at it.
      if (document.hidden) {
        missed = true
      } else {
        try {
          const running = await api.listRunning()
          if (!closed) {
            setWorks(running)
            setError(false)
            // A review can start and end while nobody looks.
            if (missed || reviewEnded(before, running)) onReviewEnd()
            before = running
            missed = false
          }
        } catch {
          // After a restart, the IDs start again.
          missed = true
          if (!closed) setError(true)
        }
      }
      if (!closed) timer = setTimeout(load, REFRESH_MS)
    }
    load()
    return () => {
      closed = true
      clearTimeout(timer)
    }
  }, [onReviewEnd])

  return (
    <Card className="shrink-0 gap-2 px-6 py-3" role="region" aria-label="In progress">
      <h2 className="text-xs font-medium uppercase text-muted-foreground">In progress</h2>
      {error ? (
        <p className="text-sm text-destructive">Couldn't load what is running.</p>
      ) : !works?.length ? (
        <p className="text-sm text-muted-foreground">{works ? "Nothing right now." : "Loading…"}</p>
      ) : (
        <ul className="themed-scrollbar max-h-32 space-y-1.5 overflow-y-auto text-sm">
          {works.map((work) => {
            const running = work.steps.some((step) => step.active && step.name !== "waiting")
            return (
              <li key={work.id} className="flex min-w-0 items-center gap-2">
                <span
                  aria-hidden
                  className={`h-2 w-2 shrink-0 rounded-full ${running ? "animate-pulse bg-green-500" : "bg-muted-foreground"}`}
                />
                <span className="min-w-0 truncate" title={work.pr_title ?? undefined}>
                  <span className="font-medium">
                    {work.owner}/{work.repo}
                    {work.pr_number != null && ` #${work.pr_number}`}
                  </span>
                  {work.pr_title && ` ${work.pr_title}`}
                </span>
                <span className="ml-auto shrink-0 text-xs tabular-nums text-muted-foreground">
                  {workState(work)}
                </span>
              </li>
            )
          })}
        </ul>
      )}
    </Card>
  )
}
