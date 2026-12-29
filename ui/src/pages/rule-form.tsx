import { ChevronLeft, Loader2, Trash2, X } from "lucide-react"
import { useEffect, useState } from "react"
import { useNavigate, useSearchParams } from "react-router"

import { AddTechnology } from "@/components/dashboard/add-technology"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card"
import { ConfirmButton } from "@/components/ui/confirm-button"
import { Input } from "@/components/ui/input"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import { Textarea } from "@/components/ui/textarea"
import { toast } from "@/components/ui/sonner"
import { useDocumentTitle } from "@/lib/hooks"
import { api, technologyLabel } from "@/lib/api"
import { useAuth } from "@/lib/auth-context"
import { splitRepoKey } from "@/lib/repo-key"

function parseDetail(e: unknown): string {
  const raw = e instanceof Error ? e.message : String(e)
  try {
    const parsed = JSON.parse(raw.replace(/^API error \d+: /, ""))
    if (parsed?.detail)
      return typeof parsed.detail === "string"
        ? parsed.detail
        : JSON.stringify(parsed.detail)
  } catch {
    /* ignore */
  }
  return raw
}

const ALL_REPOS = "__all__"

export function RuleFormPage() {
  const { user } = useAuth()
  const isAdmin = !!user?.is_admin
  const username = user?.username ?? ""
  const navigate = useNavigate()
  const [params] = useSearchParams()

  const editId = params.get("id")
  const isEdit = Boolean(editId)
  useDocumentTitle(isEdit ? "Edit rule" : "Add rule")

  const [loading, setLoading] = useState(true)
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState<string | null>(null)
  // For edit: whether the current user may edit the loaded rule.
  const [canEdit, setCanEdit] = useState(true)

  const [repos, setRepos] = useState<string[]>([])
  const [repoKey, setRepoKey] = useState(params.get("repo") ?? ALL_REPOS)
  const [technologies, setTechnologies] = useState<string[]>([])
  const [title, setTitle] = useState("")
  const [content, setContent] = useState("")

  useEffect(() => {
    const reposP = api.listRepos().catch(() => [])
    const ruleP = editId ? api.listRules() : Promise.resolve([])
    Promise.all([reposP, ruleP])
      .then(([list, rules]) => {
        const slugs = list.map((r) => `${r.owner}/${r.repo}`)
        const rule = rules.find((r) => r.id === Number(editId))
        if (editId && !rule) throw new Error("This rule no longer exists.")
        if (rule) {
          const key = rule.repo ? `${rule.owner}/${rule.repo}` : ALL_REPOS
          // Its repository may have been removed since.
          if (rule.repo && !slugs.includes(key)) slugs.push(key)
          setRepoKey(key)
          setTechnologies(rule.technologies.split(",").filter(Boolean))
          setTitle(rule.title)
          setContent(rule.content)
          setCanEdit(
            isAdmin ||
              (rule.created_by === username && rule.state === "suggested"),
          )
        }
        setRepos(slugs)
        setLoading(false)
      })
      .catch((e) => {
        setError(parseDetail(e))
        setLoading(false)
      })
  }, [isAdmin, username, editId])

  if (isEdit && !loading && !canEdit) {
    return (
      <div className="p-6 text-sm text-muted-foreground">
        You can only edit your own rules while they're waiting for approval.
      </div>
    )
  }

  const save = async () => {
    const repoParts = repoKey === ALL_REPOS ? ["", ""] : splitRepoKey(repoKey)
    if (!repoParts) {
      setError("Invalid repository key.")
      return
    }
    const [owner, repo] = repoParts
    const body = {
      owner,
      repo,
      title: title.trim(),
      content: content.trim(),
      technologies,
    }
    setSaving(true)
    setError(null)
    try {
      if (isEdit && editId) {
        await api.updateRule(Number(editId), body)
      } else {
        await api.createRule(body)
      }
      toast.success(
        isEdit
          ? "Rule saved"
          : isAdmin
            ? "Rule added"
            : "Submitted for approval",
      )
      navigate(isEdit || isAdmin ? "/rules" : "/rules?tab=suggested")
    } catch (e) {
      setError(parseDetail(e))
      toast.error("Couldn't save rule", { description: parseDetail(e) })
    } finally {
      setSaving(false)
    }
  }

  const remove = async () => {
    if (!editId) return
    setError(null)
    try {
      await api.deleteRule(Number(editId))
      toast.success("Rule deleted")
      navigate("/rules")
    } catch (e) {
      setError(parseDetail(e))
      toast.error("Couldn't delete rule", { description: parseDetail(e) })
    }
  }

  return (
    <div className="mx-auto max-w-2xl space-y-6 p-6">
      <button
        onClick={() => navigate("/rules")}
        className="flex items-center gap-1 text-sm text-muted-foreground transition-colors hover:text-foreground"
      >
        <ChevronLeft className="h-4 w-4" /> Rules
      </button>

      <div>
        <h1 className="text-2xl font-semibold tracking-tight">
          {isEdit ? "Edit rule" : "Add rule"}
        </h1>
        <p className="text-sm text-muted-foreground">
          {isEdit
            ? "Reviews that start after you save follow the new text."
            : isAdmin
              ? "Author a rule directly — it's approved immediately and feeds future reviews."
              : "Suggest a rule — it'll be sent to the approval queue for an admin to review before it affects reviews."}
        </p>
      </div>

      {loading ? (
        <div className="flex items-center gap-2 text-sm text-muted-foreground">
          <Loader2 className="h-4 w-4 animate-spin" /> Loading…
        </div>
      ) : (
        <>
          <Card>
            <CardHeader>
              <CardTitle>Details</CardTitle>
            </CardHeader>
            <CardContent className="space-y-4">
              <div className="space-y-2">
                <label className="text-sm font-medium">Applies to</label>
                <Select value={repoKey} onValueChange={setRepoKey}>
                  <SelectTrigger aria-label="Applies to">
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    <SelectItem value={ALL_REPOS}>All repositories</SelectItem>
                    {repos.map((r) => (
                      <SelectItem key={r} value={r}>
                        {r}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
              </div>

              <div className="space-y-2">
                <p className="text-sm font-medium">Only for (optional)</p>
                <div className="flex flex-wrap items-center gap-2">
                  {technologies.map((name) => (
                    <Badge key={name} variant="secondary">
                      {technologyLabel(name)}
                      <button
                        type="button"
                        aria-label={`Remove ${technologyLabel(name)}`}
                        onClick={() =>
                          setTechnologies((all) => all.filter((one) => one !== name))
                        }
                      >
                        <X className="h-3 w-3" />
                      </button>
                    </Badge>
                  ))}
                  <AddTechnology
                    taken={technologies}
                    onAdd={(name) => setTechnologies((all) => [...all, name])}
                  />
                </div>
                <p className="text-xs text-muted-foreground">
                  Reviews that change none of these leave the rule out. Without a
                  choice, it applies to any file.
                </p>
              </div>

              <div className="space-y-2">
                <label className="text-sm font-medium" htmlFor="rule-title">
                  Title (optional)
                </label>
                <Input
                  id="rule-title"
                  placeholder="e.g. No raw SQL queries"
                  value={title}
                  onChange={(e) => setTitle(e.target.value)}
                />
              </div>

              <div className="space-y-2">
                <label className="text-sm font-medium" htmlFor="rule-content">
                  Rule
                </label>
                <Textarea
                  id="rule-content"
                  rows={6}
                  placeholder="e.g. Don't flag missing docstrings on internal helpers."
                  value={content}
                  onChange={(e) => setContent(e.target.value)}
                />
              </div>
            </CardContent>
          </Card>

          {error && <p className="text-sm break-words text-destructive">{error}</p>}

          <div className="flex items-center justify-between">
            <div className="flex gap-2">
              <Button onClick={save} disabled={saving || !(title.trim() || content.trim())}>
                {saving && <Loader2 className="mr-2 h-4 w-4 animate-spin" />}
                {isEdit ? "Save changes" : "Add rule"}
              </Button>
              <Button variant="ghost" onClick={() => navigate("/rules")}>
                Cancel
              </Button>
            </div>
            {isEdit && isAdmin && (
              <ConfirmButton
                variant="ghost"
                className="text-destructive"
                destructive
                dialogTitle="Delete rule?"
                dialogDescription="This permanently removes the rule. This cannot be undone."
                confirmLabel="Delete"
                onConfirm={remove}
              >
                <Trash2 className="mr-2 h-4 w-4" /> Delete
              </ConfirmButton>
            )}
          </div>
        </>
      )}
    </div>
  )
}
