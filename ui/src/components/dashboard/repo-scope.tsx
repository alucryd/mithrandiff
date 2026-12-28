import { Loader2 } from "lucide-react"
import { useState } from "react"

import { Button } from "@/components/ui/button"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import { toast } from "@/components/ui/sonner"
import { Textarea } from "@/components/ui/textarea"
import { api, TECHNOLOGIES, type RepoScope } from "@/lib/api"
import { useAuth } from "@/lib/auth-context"
import { useAsync } from "@/lib/hooks"

// Which files count, and which technologies decide the rules, for one repository.
export function RepoScopeForm({ owner, repo }: { owner: string; repo: string }) {
  const { data, error } = useAsync(
    () => api.getRepoScope(owner, repo),
    [owner, repo],
  )
  if (error) return <p className="text-sm text-destructive">{error}</p>
  if (!data) return <p className="text-sm text-muted-foreground">Loading…</p>
  return <Form key={`${owner}/${repo}`} owner={owner} repo={repo} scope={data} />
}

function Form({
  owner,
  repo,
  scope,
}: {
  owner: string
  repo: string
  scope: RepoScope
}) {
  const isAdmin = !!useAuth().user?.is_admin
  const [patterns, setPatterns] = useState(scope.exclude_patterns.join("\n"))
  const [technologies, setTechnologies] = useState(scope.technologies)
  const [saving, setSaving] = useState(false)

  const choose = (name: string, choice: string) => {
    const next = { ...technologies }
    if (choice === "auto") delete next[name]
    else next[name] = choice === "on"
    setTechnologies(next)
  }

  const save = async () => {
    setSaving(true)
    try {
      const saved = await api.saveRepoScope(owner, repo, {
        exclude_patterns: patterns.split("\n"),
        technologies,
      })
      setPatterns(saved.exclude_patterns.join("\n"))
      setTechnologies(saved.technologies)
      toast.success("Scope saved")
    } catch (e) {
      toast.error("Couldn't save the scope", {
        description: e instanceof Error ? e.message : String(e),
      })
    } finally {
      setSaving(false)
    }
  }

  const automatic = (name: string) => {
    if (!isAdmin) return "Automatic"
    if (!scope.detected) return "Automatic (could not check)"
    return scope.detected.includes(name)
      ? "Automatic (detected)"
      : "Automatic (not detected)"
  }

  return (
    <div className="space-y-6">
      <div className="space-y-2">
        <label className="text-sm font-medium" htmlFor="exclude-patterns">
          Excluded files
        </label>
        <Textarea
          id="exclude-patterns"
          rows={8}
          className="max-w-xl font-mono text-sm"
          placeholder={"tests/*.xml\n.sqlx/*"}
          value={patterns}
          onChange={(e) => setPatterns(e.target.value)}
          disabled={!isAdmin}
        />
        <p className="text-xs text-muted-foreground">
          One pattern per line. Reviews and the index leave these out, on top of the
          patterns for all repositories. Use Update Index to remove files that are
          already indexed.
        </p>
      </div>

      <div className="space-y-3">
        <div>
          <h3 className="text-sm font-medium">Technologies</h3>
          <p className="text-xs text-muted-foreground">
            Rules for a technology reach a review that changes its files. On sends them to
            every review here, and the reviewer decides which files they fit. Off sends
            them to none.
          </p>
        </div>
        {TECHNOLOGIES.map(({ name, label }) => (
          <div key={name} className="flex items-center gap-4">
            <span className="w-28 text-sm">{label}</span>
            <Select
              value={name in technologies ? (technologies[name] ? "on" : "off") : "auto"}
              onValueChange={(choice) => choose(name, choice)}
              disabled={!isAdmin}
            >
              <SelectTrigger aria-label={label} className="w-64">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="auto">{automatic(name)}</SelectItem>
                <SelectItem value="on">On</SelectItem>
                <SelectItem value="off">Off</SelectItem>
              </SelectContent>
            </Select>
          </div>
        ))}
      </div>

      {isAdmin && (
        <Button size="sm" onClick={save} disabled={saving}>
          {saving && <Loader2 className="mr-2 h-3 w-3 animate-spin" />}
          Save scope
        </Button>
      )}
    </div>
  )
}
