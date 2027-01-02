import { Loader2, X } from "lucide-react"
import { useState } from "react"

import { AddTechnology } from "@/components/dashboard/add-technology"
import { Badge } from "@/components/ui/badge"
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
import { api, technologyLabel, type RepoScope } from "@/lib/api"
import { parseDetail } from "@/lib/api/http"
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

  const choose = (name: string, choice: string) =>
    setTechnologies({ ...technologies, [name]: choice === "on" })
  const reset = (name: string) => {
    const next = { ...technologies }
    delete next[name]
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
        description: parseDetail(e),
      })
    } finally {
      setSaving(false)
    }
  }

  const chosen = Object.keys(technologies).sort((a, b) =>
    technologyLabel(a).localeCompare(technologyLabel(b)),
  )
  const detected = scope.detected?.filter((name) => !(name in technologies))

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
            Rules for a technology reach a review that changes its files. This is
            automatic, unless you add it here. On sends its rules to every review, and the
            reviewer decides which files they fit. Off sends them to none.
          </p>
        </div>
        {!isAdmin && (
          <p className="text-sm">
            {chosen.length ? "All are automatic, except:" : "All are automatic."}
          </p>
        )}
        {isAdmin && (
          <div className="flex max-w-xl flex-wrap items-center gap-2 text-sm">
            <span>Automatic:</span>
            {detected?.map((name) => (
              <Badge key={name} variant="secondary">
                {technologyLabel(name)}
              </Badge>
            ))}
            {!detected?.length && (
              <span className="text-muted-foreground">
                {!detected
                  ? "could not read the repository"
                  : scope.detected?.length
                    ? "no others"
                    : "none found"}
              </span>
            )}
          </div>
        )}
        {chosen.map((name) => (
          <div key={name} className="flex items-center gap-2">
            <span className="w-36 text-sm">{technologyLabel(name)}</span>
            <Select
              value={technologies[name] ? "on" : "off"}
              onValueChange={(choice) => choose(name, choice)}
              disabled={!isAdmin}
            >
              <SelectTrigger aria-label={technologyLabel(name)} className="w-20">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="on">On</SelectItem>
                <SelectItem value="off">Off</SelectItem>
              </SelectContent>
            </Select>
            {isAdmin && (
              <Button
                size="icon-sm"
                variant="ghost"
                aria-label={`Make ${technologyLabel(name)} automatic`}
                title="Back to automatic"
                onClick={() => reset(name)}
              >
                <X className="h-3.5 w-3.5" />
              </Button>
            )}
          </div>
        ))}
        {isAdmin && (
          // Most who add one that was found want to turn it off.
          <AddTechnology
            taken={chosen}
            onAdd={(name) => choose(name, detected?.includes(name) ? "off" : "on")}
          />
        )}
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
