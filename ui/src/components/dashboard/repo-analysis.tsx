import { ExternalLink, Loader2 } from "lucide-react"
import { useEffect, useState } from "react"

import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { Checkbox } from "@/components/ui/checkbox"
import { ConfirmButton } from "@/components/ui/confirm-button"
import { Input } from "@/components/ui/input"
import { toast } from "@/components/ui/sonner"
import { api, type Analysis, type AnalysisEstimate, type AnalysisFinding } from "@/lib/api"

const REFRESH_MS = 4000
// The server opens no more at once.
const MOST = 50

const reason = (e: unknown) => (e instanceof Error ? e.message : String(e))

const STATUS: Record<Analysis["status"], string> = {
  running: "Running",
  completed: "Completed",
  failed: "Failed",
  cancelled: "Cancelled",
  interrupted: "Interrupted",
}

// Looks for problems in the existing code, and opens issues for those an admin picks.
export function RepoAnalysis({ owner, repo }: { owner: string; repo: string }) {
  const [last, setLast] = useState<Analysis | null>()
  const [error, setError] = useState("")
  // Changes to load it again.
  const [version, setVersion] = useState(0)

  useEffect(() => {
    let timer: ReturnType<typeof setTimeout>
    let closed = false
    const load = async () => {
      try {
        const found = await api.getAnalysis(owner, repo)
        if (closed) return
        setLast(found)
        setError("")
        if (found?.status === "running") timer = setTimeout(load, REFRESH_MS)
      } catch (e) {
        if (closed) return
        setError(reason(e))
        timer = setTimeout(load, REFRESH_MS)
      }
    }
    load()
    return () => {
      closed = true
      clearTimeout(timer)
    }
  }, [owner, repo, version])

  const reload = () => setVersion((n) => n + 1)
  if (last === undefined)
    return (
      <p className={`text-sm ${error ? "text-destructive" : "text-muted-foreground"}`}>
        {error || "Loading…"}
      </p>
    )
  return (
    <div className="space-y-6">
      {error && <p className="text-sm text-destructive">{error}</p>}
      {last?.status === "running" ? (
        <Progress owner={owner} repo={repo} last={last} />
      ) : (
        <StartForm owner={owner} repo={repo} onStarted={reload} />
      )}
      {last && last.status !== "running" && <Summary last={last} />}
      {last && (
        <Findings key={last.id} owner={owner} repo={repo} last={last} onOpened={reload} />
      )}
    </div>
  )
}

function StartForm({
  owner,
  repo,
  onStarted,
}: {
  owner: string
  repo: string
  onStarted: () => void
}) {
  const [folder, setFolder] = useState("")
  const [estimate, setEstimate] = useState<AnalysisEstimate | null>(null)
  const [busy, setBusy] = useState(false)

  const act = async (work: () => Promise<void>, title: string) => {
    setBusy(true)
    try {
      await work()
    } catch (e) {
      toast.error(title, { description: reason(e) })
    } finally {
      setBusy(false)
    }
  }
  const check = () =>
    act(
      async () => setEstimate(await api.estimateAnalysis(owner, repo, folder)),
      "Couldn't read the repository",
    )
  const start = () =>
    act(async () => {
      await api.startAnalysis(owner, repo, folder)
      onStarted()
    }, "Couldn't start the analysis")

  return (
    <form
      className="space-y-3"
      onSubmit={(e) => {
        e.preventDefault()
        check()
      }}
    >
      <label className="text-sm font-medium" htmlFor="analysis-folder">
        Folder (optional)
      </label>
      <div className="flex max-w-xl gap-2">
        <Input
          id="analysis-folder"
          value={folder}
          placeholder="Whole repository"
          onChange={(e) => {
            setFolder(e.target.value)
            setEstimate(null)
          }}
          disabled={busy}
        />
        <Button type="submit" variant="outline" disabled={busy}>
          {busy && <Loader2 className="mr-2 h-3 w-3 animate-spin" />}
          Check size
        </Button>
      </div>
      {estimate && (
        <div className="space-y-3">
          <p className="text-sm">
            {estimate.files.toLocaleString()} files, at least{" "}
            {estimate.tokens.toLocaleString()} tokens.
            {estimate.too_large > 0 &&
              ` ${estimate.too_large.toLocaleString()} files are too large and are left out.`}
          </p>
          <p className="text-xs text-muted-foreground">
            The model also reads other files to check what it finds, so expect more. Reviews
            go on meanwhile, but share the model with it.
          </p>
          <Button type="button" onClick={start} disabled={busy || !estimate.files}>
            Start analysis
          </Button>
        </div>
      )}
    </form>
  )
}

function Progress({ owner, repo, last }: { owner: string; repo: string; last: Analysis }) {
  const [stopping, setStopping] = useState(false)
  const cancel = async () => {
    setStopping(true)
    try {
      await api.cancelAnalysis(owner, repo)
    } catch (e) {
      setStopping(false)
      toast.error("Couldn't cancel the analysis", { description: reason(e) })
    }
  }
  return (
    <div className="flex items-center gap-3 text-sm" role="status">
      <Loader2 className="h-4 w-4 animate-spin" />
      {last.files
        ? `Analyzed ${last.done.toLocaleString()} of ${last.files.toLocaleString()} files`
        : "Waiting or reading the repository…"}
      <Button size="sm" variant="outline" onClick={cancel} disabled={stopping}>
        {stopping ? "Cancelling…" : "Cancel"}
      </Button>
    </div>
  )
}

function Summary({ last }: { last: Analysis }) {
  return (
    <div className="space-y-1 border-t pt-4 text-sm">
      <p>
        <span className="font-medium">Last analysis: {STATUS[last.status]}</span>
        {last.finished_at && `, ${new Date(last.finished_at).toLocaleString()}`}
      </p>
      <p className="text-muted-foreground">
        {last.folder || "Whole repository"}, {last.done.toLocaleString()} of{" "}
        {last.files.toLocaleString()} files, {last.tokens.toLocaleString()} tokens
        {last.sha && `, commit ${last.sha.slice(0, 7)}`}
      </p>
      {last.error && <p className="text-destructive">{last.error}</p>}
    </div>
  )
}

function Findings({
  owner,
  repo,
  last,
  onOpened,
}: {
  owner: string
  repo: string
  last: Analysis
  onOpened: () => void
}) {
  const [chosen, setChosen] = useState<number[]>([])
  if (!last.findings.length)
    return last.status === "completed" ? (
      <p className="text-sm text-muted-foreground">Nothing found.</p>
    ) : null

  const toggle = (number: number, on: boolean) =>
    setChosen((now) => (on ? [...now, number] : now.filter((n) => n !== number)))
  const open = async () => {
    try {
      const { opened, error } = await api.openIssues(owner, repo, last.id, chosen)
      if (opened) toast.success(`Opened ${opened} ${opened === 1 ? "issue" : "issues"}`)
      if (error) toast.error("Some issues were not opened", { description: error })
    } catch (e) {
      toast.error("Couldn't open the issues", { description: reason(e) })
    }
    setChosen([])
    onOpened()
  }

  return (
    <div className="space-y-3">
      <div className="flex flex-wrap items-center gap-3">
        <h3 className="text-sm font-medium">Findings ({last.findings.length})</h3>
        <ConfirmButton
          size="sm"
          disabled={!chosen.length || chosen.length > MOST}
          onConfirm={open}
          dialogTitle={`Open ${chosen.length} ${chosen.length === 1 ? "issue" : "issues"}?`}
          dialogDescription={`They are created in ${owner}/${repo}, and everyone who can read it sees them.`}
          confirmLabel="Open"
        >
          {chosen.length > MOST ? `Choose up to ${MOST}` : `Open issues (${chosen.length})`}
        </ConfirmButton>
      </div>
      <ul className="divide-y rounded-md border">
        {last.findings.map((finding) => (
          <Finding
            key={finding.number}
            finding={finding}
            checked={chosen.includes(finding.number)}
            onChange={(on) => toggle(finding.number, on)}
          />
        ))}
      </ul>
    </div>
  )
}

function Finding({
  finding,
  checked,
  onChange,
}: {
  finding: AnalysisFinding
  checked: boolean
  onChange: (on: boolean) => void
}) {
  return (
    <li className="flex gap-3 p-3">
      <Checkbox
        className="mt-1"
        aria-label={`Choose ${finding.title}`}
        checked={checked}
        onCheckedChange={(on) => onChange(on === true)}
        disabled={!!finding.issue || finding.blocked}
      />
      <div className="min-w-0 flex-1 space-y-1">
        <div className="flex flex-wrap items-center gap-2">
          <span className="text-sm font-medium">{finding.title}</span>
          <Badge variant={finding.severity === "blocker" ? "destructive" : "secondary"}>
            {finding.severity}
          </Badge>
          <Badge variant="outline">{finding.category}</Badge>
          {finding.issue.startsWith("http") && <IssueLink url={finding.issue} text="Opened" />}
          {finding.similar && <IssueLink url={finding.similar} text="Looks like" />}
        </div>
        <p className="truncate font-mono text-xs text-muted-foreground">
          {finding.path}:{finding.line}
        </p>
        <p className="whitespace-pre-wrap break-words text-sm">{finding.body}</p>
        {finding.blocked && !finding.issue && (
          <p className="text-xs text-muted-foreground">
            Stays here, as an issue in a public repository would reveal it before it is fixed.
          </p>
        )}
        {finding.issue === "opening" && (
          <p className="text-xs text-muted-foreground">
            GitHub did not confirm this issue. Check there whether it was opened.
          </p>
        )}
      </div>
    </li>
  )
}

function IssueLink({ url, text }: { url: string; text: string }) {
  return (
    <a
      href={url}
      target="_blank"
      rel="noreferrer"
      className="inline-flex items-center gap-1 text-xs underline"
    >
      {text} #{url.split("/").pop()}
      <ExternalLink className="h-3 w-3" />
    </a>
  )
}
