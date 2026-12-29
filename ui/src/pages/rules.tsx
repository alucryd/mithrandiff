import {
  BookOpen,
  Check,
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  ChevronsUpDown,
  ChevronUp,
  Clock,
  Lock,
  Pencil,
  Plus,
  Power,
  RefreshCw,
  Search,
  Trash2,
  X,
} from "lucide-react"
import { useEffect, useMemo, useState } from "react"
import { useNavigate, useSearchParams } from "react-router"

import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { Card, CardContent } from "@/components/ui/card"
import { ConfirmButton } from "@/components/ui/confirm-button"
import { GitHubIcon } from "@/components/ui/github-icon"
import { Input } from "@/components/ui/input"
import { UserAvatar } from "@/components/ui/user-avatar"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table"
import {
  Tabs,
  TabsContent,
  TabsList,
  TabsTrigger,
} from "@/components/ui/tabs"
import { toast } from "@/components/ui/sonner"
import { api, TECHNOLOGIES, type RuleModel } from "@/lib/api"
import { useAuth } from "@/lib/auth-context"
import { useAsync, useDocumentTitle } from "@/lib/hooks"
import { cn } from "@/lib/utils"

const ALL_REPOS = "__all__"
const PAGE_SIZE_OPTIONS = [10, 20, 50, 100]
// Blue highlight on a filter control when it's narrowing results (matches Activity).
const ACTIVE_FILTER = "border-blue-500 ring-1 ring-blue-500/30"

const SIGNAL_LABEL: Record<string, string> = {
  reject_pattern: "Rejected pattern",
  accept_pattern: "Accepted pattern",
  human_pattern: "Human reviewer style",
  manual: "Written by a person",
}

type SortKey = "repo" | "rule" | "status" | "updated"
type SortDir = "asc" | "desc"

function scope(r: RuleModel) {
  return r.repo ? `${r.owner}/${r.repo}` : "All repositories"
}

function technologies(r: RuleModel) {
  return TECHNOLOGIES.filter(({ name }) => r.technologies.split(",").includes(name))
    .map(({ label }) => label)
    .join(", ")
}

// Who added a rule: the author's avatar for written rules, a Mithrandiff mark for
// auto-synthesized ones (no single human author).
function AddedBy({
  rule,
  withName = false,
}: {
  rule: RuleModel
  withName?: boolean
}) {
  if (rule.created_by) {
    return (
      <span className="flex items-center gap-1.5" title={`Added by ${rule.created_by}`}>
        <UserAvatar seed={rule.created_by} className="h-5 w-5" />
        {withName && <span className="truncate text-xs">{rule.created_by}</span>}
      </span>
    )
  }
  // Rules from before the lists were merged have no author.
  if (rule.source === "manual") {
    return <span className="text-xs text-muted-foreground">—</span>
  }
  return (
    <span className="flex items-center gap-1.5" title="Synthesized by Mithrandiff">
      <span className="flex h-5 w-5 shrink-0 items-center justify-center overflow-hidden rounded-full bg-primary/10 ring-1 ring-primary/20">
        <img src="/mithrandiff.svg" alt="Mithrandiff" className="brand-mark size-3.5" />
      </span>
      {withName && <span className="truncate text-xs text-muted-foreground">Mithrandiff</span>}
    </span>
  )
}

function formatDate(epochSeconds: number) {
  if (!epochSeconds) return "—"
  return new Date(epochSeconds * 1000).toLocaleString()
}

function relativeTime(epochSeconds: number) {
  if (!epochSeconds) return "—"
  const s = Math.floor(Date.now() / 1000 - epochSeconds)
  if (s < 60) return "just now"
  const m = Math.floor(s / 60)
  if (m < 60) return `${m}m ago`
  const h = Math.floor(m / 60)
  if (h < 24) return `${h}h ago`
  const d = Math.floor(h / 24)
  if (d < 30) return `${d}d ago`
  return new Date(epochSeconds * 1000).toLocaleDateString()
}

export function RulesPage() {
  useDocumentTitle("Rules")
  const { user } = useAuth()
  const isAdmin = !!user?.is_admin
  const username = user?.username ?? ""
  // Admins can edit any rule; a creator can edit their own while it's suggested.
  const canEdit = (r: RuleModel) =>
    isAdmin || (!!username && r.created_by === username && r.state === "suggested")
  const navigate = useNavigate()
  const [params, setParams] = useSearchParams()

  const [refreshKey, setRefreshKey] = useState(0)
  const refresh = () => setRefreshKey((k) => k + 1)
  // Tab lives in the URL (?tab=) so the browser back button moves between tabs.
  const tab: "rules" | "suggested" =
    params.get("tab") === "suggested" ? "suggested" : "rules"
  const setTab = (t: "rules" | "suggested") => {
    setPanelOpen(false) // switching tabs closes any open detail panel
    const next = new URLSearchParams(params)
    next.set("tab", t)
    setParams(next)
  }
  const [query, setQuery] = useState("")
  const [repoFilter, setRepoFilter] = useState(params.get("repo") ?? ALL_REPOS)
  const [enabledFilter, setEnabledFilter] = useState<"all" | "active" | "off">("all")
  const [selected, setSelected] = useState<RuleModel | null>(null)

  const [panelOpen, setPanelOpen] = useState(false)

  const openDetail = (r: RuleModel) => {
    setSelected(r)
    setPanelOpen(true)
  }
  const closeDetail = () => setPanelOpen(false)

  useEffect(() => {
    if (!panelOpen) return
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && closeDetail()
    window.addEventListener("keydown", onKey)
    return () => window.removeEventListener("keydown", onKey)
  }, [panelOpen])

  const { data: rules, loading, error } = useAsync(
    () => api.listRules(),
    [refreshKey],
  )

  const decided = useMemo(
    () => (rules ?? []).filter((r) => r.state !== "suggested"),
    [rules],
  )
  const suggested = useMemo(
    () => (rules ?? []).filter((r) => r.state === "suggested"),
    [rules],
  )

  const repoOptions = useMemo(() => {
    const set = new Set<string>()
    if (repoFilter !== ALL_REPOS) set.add(repoFilter)
    for (const r of rules ?? []) if (r.repo) set.add(scope(r))
    return [...set].sort()
  }, [rules, repoFilter])

  const applyFilter = (list: RuleModel[]) => {
    const q = query.trim().toLowerCase()
    return list.filter((r) => {
      const slug = scope(r)
      // Rules for all repositories apply to the chosen one too.
      if (repoFilter !== ALL_REPOS && r.repo && slug !== repoFilter) return false
      if (enabledFilter !== "all" && r.state !== "suggested") {
        if (r.state !== enabledFilter) return false
      }
      if (!q) return true
      return `${r.text} ${technologies(r)} ${r.category} ${r.path_pattern} ${slug}`
        .toLowerCase()
        .includes(q)
    })
  }

  const act = (fn: () => Promise<unknown>, successMsg?: string) =>
    fn()
      .then(() => {
        refresh()
        if (successMsg) toast.success(successMsg)
      })
      .catch((e) =>
        toast.error("Action failed", {
          description: e instanceof Error ? e.message : String(e),
        }),
      )

  // After approving, rejecting or deleting, advance to the next rule of the list
  // so the admin can clear it without reopening the panel — close only
  // when none are left. The next rule is computed before the API call (the
  // list is refreshed by then) and applied once the action resolves.
  const computeNext = () => {
    if (!selected) return () => {}
    const list = applyFilter(selected.state === "suggested" ? suggested : decided)
    const idx = list.findIndex((r) => r.id === selected.id)
    const remaining = list.filter((r) => r.id !== selected.id)
    const next = remaining.length ? remaining[Math.min(idx, remaining.length - 1)] : null
    return () => {
      if (next) setSelected(next)
      else closeDetail()
    }
  }

  // Panel actions operate on the selected rule.
  const setState = (state: "active" | "off") => {
    if (!selected) return
    const suggested = selected.state === "suggested"
    const done = suggested
      ? state === "active"
        ? "Approved"
        : "Rejected"
      : state === "active"
        ? "Turned on"
        : "Turned off"
    const next = suggested
      ? computeNext()
      : () => setSelected({ ...selected, state })
    act(() => api.setRuleState(selected.id, state).then(next), done)
  }
  const remove = async () => {
    if (!selected) return
    const next = computeNext()
    await act(() => api.deleteRule(selected.id).then(next), "Deleted")
  }
  // Only what the filters leave, so that the admin sees what goes.
  const off = isAdmin && enabledFilter === "off" ? applyFilter(decided) : []
  const removeOff = async () => {
    closeDetail()
    let count = 0
    try {
      for (const rule of off) {
        await api.deleteRule(rule.id)
        count += 1
      }
      toast.success(`Deleted ${count}`)
    } catch (e) {
      toast.error(`Deleted ${count} of ${off.length}`, {
        description: e instanceof Error ? e.message : String(e),
      })
    }
    refresh()
  }
  // Suggested rules are neither active nor off, so only offer it there.
  const showEnabledFilter = !isAdmin || tab === "rules"

  const filters = (
    <div className="flex flex-col gap-2 sm:flex-row sm:items-center">
      <div className="relative flex-1">
        <Search className="pointer-events-none absolute left-2.5 top-1/2 h-4 w-4 -translate-y-1/2 text-muted-foreground" />
        <Input
          aria-label="Filter rules"
          placeholder="Filter rules…"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          className={cn("pl-8", query && ACTIVE_FILTER)}
        />
      </div>
      {showEnabledFilter && (
        <Select
          value={enabledFilter}
          onValueChange={(v) => setEnabledFilter(v as "all" | "active" | "off")}
        >
          <SelectTrigger className={cn("sm:w-40", enabledFilter !== "all" && ACTIVE_FILTER)}>
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            <SelectItem value="all">All statuses</SelectItem>
            <SelectItem value="active">Active</SelectItem>
            <SelectItem value="off">Off</SelectItem>
          </SelectContent>
        </Select>
      )}
      <Select value={repoFilter} onValueChange={setRepoFilter}>
        <SelectTrigger className={cn("sm:w-64", repoFilter !== ALL_REPOS && ACTIVE_FILTER)}>
          <SelectValue placeholder="All repos" />
        </SelectTrigger>
        <SelectContent>
          <SelectItem value={ALL_REPOS}>All repos</SelectItem>
          {repoOptions.map((r) => (
            <SelectItem key={r} value={r}>
              <span className="flex items-center gap-1.5">
                <GitHubIcon className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
                {r}
              </span>
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
      <Button
        variant="outline"
        size="sm"
        onClick={refresh}
        disabled={loading}
        title="Refresh"
        aria-label="Refresh rules"
      >
        <RefreshCw className={cn("h-4 w-4", loading && "animate-spin")} />
        Refresh
      </Button>
    </div>
  )

  const firstLoad = loading && !rules
  const selectedKey = selected ? selected.id : null

  return (
    // Full-height: only the table body scrolls, not the whole page.
    <div className="flex h-[calc(100svh-3rem)] flex-col gap-4 overflow-hidden p-6">
      <div className="flex shrink-0 items-start justify-between gap-4">
        <div>
          <h1 className="text-2xl font-semibold tracking-tight">Rules</h1>
          <p className="text-sm text-muted-foreground">
            What reviews follow, for all repositories or for one. Mithrandiff suggests
            more from your team's feedback, and an admin decides which apply.
          </p>
        </div>
        <Button size="sm" onClick={() => 
            navigate(
              repoFilter === ALL_REPOS
                ? "/rules/new"
                : `/rules/new?repo=${encodeURIComponent(repoFilter)}`,
            )
}>
          <Plus className="mr-1 h-4 w-4" /> Add rule
        </Button>
      </div>

      {firstLoad ? (
        <div className="text-sm text-muted-foreground">Loading…</div>
      ) : error ? (
        <div className="text-sm text-destructive">
          Couldn't load rules: {error}
        </div>
      ) : (
        <Tabs
          value={tab}
          onValueChange={(v) => setTab(v as "rules" | "suggested")}
          className="flex min-h-0 flex-1 flex-col"
        >
          <TabsList className="shrink-0">
            <TabsTrigger value="rules">
              Rules
              <Badge variant="secondary" className="ml-2 tabular-nums">
                {decided.length}
              </Badge>
            </TabsTrigger>
            <TabsTrigger value="suggested">
              Suggested
              <Badge
                variant={suggested.length ? "default" : "secondary"}
                className="ml-2 tabular-nums"
              >
                {suggested.length}
              </Badge>
            </TabsTrigger>
          </TabsList>

          <div className="mt-4 shrink-0">{filters}</div>

          <TabsContent
            value="rules"
            className="mt-3 flex min-h-0 flex-1 flex-col gap-2"
          >
            {isAdmin && suggested.length > 0 && (
              <button
                onClick={() => setTab("suggested")}
                className="inline-flex items-center gap-1.5 rounded-md border border-amber-500/40 bg-amber-500/10 px-2.5 py-1 text-xs text-amber-700 transition-colors hover:bg-amber-500/15 dark:text-amber-400"
              >
                <Clock className="h-3 w-3 shrink-0" />
                <span>
                  <span className="font-medium">{suggested.length}</span> awaiting
                  approval
                </span>
                <ChevronRight className="h-3.5 w-3.5 shrink-0" />
              </button>
            )}
            {off.length > 0 && (
              <ConfirmButton
                variant="outline"
                size="sm"
                className="self-start text-destructive"
                destructive
                dialogTitle={off.length === 1 ? "Delete this rule?" : `Delete these ${off.length} rules?`}
                dialogDescription="Every rule listed here, on all pages of the table. This cannot be undone."
                confirmLabel="Delete"
                onConfirm={removeOff}
              >
                <Trash2 className="mr-1 h-4 w-4" /> Delete all {off.length} listed
              </ConfirmButton>
            )}
            <RulesTable
              rows={applyFilter(decided)}
              onSelect={openDetail}
              selectedKey={panelOpen ? selectedKey : null}
              resetKey={`rules|${query}|${repoFilter}|${enabledFilter}`}
            />
          </TabsContent>

          <TabsContent
            value="suggested"
            className="mt-3 flex min-h-0 flex-1 flex-col gap-2"
          >
            {!isAdmin && (
              <div className="flex items-center gap-1.5 rounded-md border bg-muted/40 px-2.5 py-1.5 text-xs text-muted-foreground">
                <Lock className="h-3 w-3 shrink-0" />
                Only admins can approve rules.
              </div>
            )}
            <RulesTable
              rows={applyFilter(suggested)}
              onSelect={openDetail}
              selectedKey={panelOpen ? selectedKey : null}
              resetKey={`suggested|${query}|${repoFilter}|${enabledFilter}`}
            />
          </TabsContent>
        </Tabs>
      )}

      {/* Detail side panel */}
      <div
        aria-hidden={!panelOpen}
        className={cn(
          "fixed right-0 top-12 bottom-0 z-30 flex w-full max-w-[560px] flex-col border-l bg-background shadow-2xl transition-transform duration-300 ease-in-out",
          panelOpen ? "translate-x-0" : "pointer-events-none translate-x-full",
        )}
      >
        {selected && (
          <>
            <div className="flex items-center justify-between gap-3 border-b p-6">
              <div className="flex min-w-0 items-center gap-1.5 font-mono text-xs text-muted-foreground">
                <GitHubIcon className="h-3.5 w-3.5 shrink-0" />
                <span className="truncate">
                  {scope(selected)}
                </span>
              </div>
              <div className="flex shrink-0 items-center gap-2">
                <StatusBadge rule={selected} />
                <Button variant="ghost" size="icon-sm" onClick={closeDetail} aria-label="Close">
                  <X />
                </Button>
              </div>
            </div>

            {(isAdmin || canEdit(selected)) && (
              <div className="flex flex-wrap gap-2 border-b bg-muted/30 p-4">
                {isAdmin && selected.state === "suggested" ? (
                  <>
                    <Button onClick={() => setState("active")}>
                      <Check className="mr-1 h-4 w-4" /> Approve
                    </Button>
                    <Button variant="outline" onClick={() => setState("off")}>
                      <X className="mr-1 h-4 w-4" /> Reject
                    </Button>
                  </>
                ) : isAdmin ? (
                  <Button
                    variant={selected.state === "active" ? "outline" : "default"}
                    onClick={() =>
                      setState(selected.state === "active" ? "off" : "active")
                    }
                  >
                    <Power className="mr-1 h-4 w-4" />
                    {selected.state === "active" ? "Turn off" : "Turn on"}
                  </Button>
                ) : null}
                {canEdit(selected) && (
                  <Button variant="outline" onClick={() => navigate(`/rules/edit?id=${selected.id}`)}>
                    <Pencil className="mr-1 h-4 w-4" /> Edit
                  </Button>
                )}
                {isAdmin && (
                  <ConfirmButton
                    variant="ghost"
                    className="text-destructive"
                    destructive
                    dialogTitle="Delete rule?"
                    dialogDescription="This permanently removes the rule. This cannot be undone."
                    confirmLabel="Delete"
                    onConfirm={remove}
                  >
                    <Trash2 className="mr-1 h-4 w-4" /> Delete
                  </ConfirmButton>
                )}
              </div>
            )}

            <div className="flex-1 space-y-6 overflow-y-auto p-6">
              <div>
                <h3 className="mb-2 text-xs font-medium uppercase text-muted-foreground">
                  {selected.title || "Rule"}
                </h3>
                <p className="whitespace-pre-wrap text-sm">{selected.content}</p>
              </div>
              <dl className="grid grid-cols-2 gap-x-4 gap-y-3">
                <Meta label="Applies to" value={scope(selected)} />
                <Meta label="Only for" value={technologies(selected) || "Any file"} />
                <Meta label="Category" value={selected.category || "—"} />
                <Meta label="Path pattern" value={selected.path_pattern || "Any"} />
                <Meta
                  label="Source"
                  value={SIGNAL_LABEL[selected.source] ?? selected.source}
                />
                <Meta label="Samples" value={String(selected.sample_count)} />
                <Meta label="Updated" value={formatDate(selected.updated_at)} />
                <div>
                  <dt className="text-xs text-muted-foreground">Added by</dt>
                  <dd className="mt-1">
                    <AddedBy rule={selected} withName />
                  </dd>
                </div>
              </dl>
            </div>

          </>
        )}
      </div>
    </div>
  )
}

function Meta({ label, value }: { label: string; value: string }) {
  return (
    <div>
      <dt className="text-xs text-muted-foreground">{label}</dt>
      <dd className="text-sm font-medium">{value}</dd>
    </div>
  )
}

function sortValue(r: RuleModel, key: SortKey): string | number {
  switch (key) {
    case "repo":
      return scope(r).toLowerCase()
    case "rule":
      return r.text.toLowerCase()
    case "status":
      return r.state
    case "updated":
      return r.updated_at
  }
}

function RulesTable({
  rows,
  onSelect,
  selectedKey,
  resetKey,
}: {
  rows: RuleModel[]
  onSelect: (r: RuleModel) => void
  selectedKey: number | null
  resetKey: string
}) {
  const [sort, setSort] = useState<{ key: SortKey; dir: SortDir }>({
    key: "updated",
    dir: "desc",
  })
  const [page, setPage] = useState(0)
  const [pageSize, setPageSize] = useState(20)

  const pageKey = JSON.stringify([resetKey, sort.key, sort.dir, pageSize])
  const [prevPageKey, setPrevPageKey] = useState(pageKey)
  if (prevPageKey !== pageKey) {
    setPrevPageKey(pageKey)
    setPage(0)
  }

  const toggleSort = (key: SortKey) =>
    setSort((s) =>
      s.key === key
        ? { key, dir: s.dir === "asc" ? "desc" : "asc" }
        : { key, dir: "asc" },
    )

  const sorted = useMemo(() => {
    const dir = sort.dir === "asc" ? 1 : -1
    return [...rows].sort((a, b) => {
      const av = sortValue(a, sort.key)
      const bv = sortValue(b, sort.key)
      if (av < bv) return -1 * dir
      if (av > bv) return 1 * dir
      return a.id - b.id // stable tiebreaker
    })
  }, [rows, sort])

  const totalPages = Math.max(1, Math.ceil(sorted.length / pageSize))
  const safePage = Math.min(page, totalPages - 1)
  const paged = sorted.slice(safePage * pageSize, safePage * pageSize + pageSize)
  const rangeStart = sorted.length === 0 ? 0 : safePage * pageSize + 1
  const rangeEnd = Math.min(sorted.length, safePage * pageSize + pageSize)

  if (rows.length === 0) {
    return (
      <Card className="flex min-h-0 flex-1 flex-col">
        <CardContent className="flex flex-1 flex-col items-center justify-center gap-2 py-12 text-center">
          <BookOpen className="h-8 w-8 text-muted-foreground" />
          <p className="text-sm text-muted-foreground">No rules here.</p>
        </CardContent>
      </Card>
    )
  }

  return (
    <Card className="flex min-h-0 flex-1 flex-col overflow-hidden py-0">
      <div className="themed-scrollbar min-h-0 flex-1 overflow-auto">
        <Table
          className="table-fixed"
          containerClassName="overflow-x-visible overflow-y-visible"
        >
          <TableHeader className="sticky top-0 z-10 bg-background shadow-[0_1px_0_0_var(--border)]">
            <TableRow>
            <SortHead label="Applies to" sortKey="repo" sort={sort} onSort={toggleSort} className="w-56" />
            <SortHead label="Rule" sortKey="rule" sort={sort} onSort={toggleSort} />
            <SortHead label="Status" sortKey="status" sort={sort} onSort={toggleSort} className="w-28" />
            <TableHead className="w-40">Created by</TableHead>
            <SortHead label="Updated" sortKey="updated" sort={sort} onSort={toggleSort} className="w-28" />
          </TableRow>
        </TableHeader>
        <TableBody>
          {paged.map((r) => {
            const disabled = r.state === "off"
            return (
              <TableRow
                key={r.id}
                data-active={selectedKey === r.id}
                className="cursor-pointer data-[active=true]:bg-muted/60"
                onClick={() => onSelect(r)}
              >
                <TableCell className="whitespace-nowrap align-top font-mono text-xs text-muted-foreground">
                  <span className="flex items-center gap-1.5">
                    <GitHubIcon className="h-3.5 w-3.5 shrink-0" />
                    {scope(r)}
                  </span>
                </TableCell>
                <TableCell className="align-top">
                  {/* table-fixed gives this column the leftover width; the text
                      truncates to it (with an ellipsis) and adapts on resize. */}
                  <div
                    className={cn(
                      "line-clamp-2 break-words text-sm",
                      disabled && "opacity-50",
                    )}
                  >
                    {r.text}
                  </div>
                  {(r.technologies || r.category || r.path_pattern) && (
                    <div className="mt-0.5 truncate text-xs text-muted-foreground">
                      {[technologies(r), r.category, r.path_pattern]
                        .filter(Boolean)
                        .join(" · ")}
                    </div>
                  )}
                </TableCell>
                <TableCell className="align-top">
                  <StatusBadge rule={r} />
                </TableCell>
                <TableCell className="align-top">
                  <AddedBy rule={r} withName />
                </TableCell>
                <TableCell
                  className="align-top whitespace-nowrap text-xs text-muted-foreground"
                  title={formatDate(r.updated_at)}
                >
                  {relativeTime(r.updated_at)}
                </TableCell>
              </TableRow>
            )
          })}
          </TableBody>
        </Table>
      </div>

      <div className="flex shrink-0 items-center justify-between gap-2 border-t px-4 py-2 text-xs text-muted-foreground">
        <div className="flex items-center gap-3">
          <span>
            {rangeStart}–{rangeEnd} of {sorted.length}
          </span>
          <div className="flex items-center gap-1.5">
            <span>Rows:</span>
            <Select value={String(pageSize)} onValueChange={(v) => setPageSize(Number(v))}>
              <SelectTrigger className="h-7 w-[4.25rem] text-xs">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {PAGE_SIZE_OPTIONS.map((n) => (
                  <SelectItem key={n} value={String(n)}>
                    {n}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </div>
        </div>
        <div className="flex items-center gap-2">
          <span className="tabular-nums">
            Page {safePage + 1} / {totalPages}
          </span>
          <Button
            variant="outline"
            size="icon-sm"
            onClick={() => setPage((p) => Math.max(0, p - 1))}
            disabled={safePage === 0}
            aria-label="Previous page"
          >
            <ChevronLeft />
          </Button>
          <Button
            variant="outline"
            size="icon-sm"
            onClick={() => setPage((p) => Math.min(totalPages - 1, p + 1))}
            disabled={safePage >= totalPages - 1}
            aria-label="Next page"
          >
            <ChevronRight />
          </Button>
        </div>
      </div>
    </Card>
  )
}

function StatusBadge({ rule }: { rule: RuleModel }) {
  const [label, style] = {
    suggested: [
      "Suggested",
      "border-amber-500/40 bg-amber-500/10 text-amber-700 dark:text-amber-400",
    ],
    active: [
      "Active",
      "border-emerald-500/40 bg-emerald-500/10 text-emerald-700 dark:text-emerald-400",
    ],
    off: ["Off", "text-muted-foreground"],
  }[rule.state]
  return (
    <Badge variant="outline" className={style}>
      {label}
    </Badge>
  )
}

function SortHead({
  label,
  sortKey,
  sort,
  onSort,
  className,
}: {
  label: string
  sortKey: SortKey
  sort: { key: SortKey; dir: SortDir }
  onSort: (key: SortKey) => void
  className?: string
}) {
  const active = sort.key === sortKey
  const Icon = active ? (sort.dir === "asc" ? ChevronUp : ChevronDown) : ChevronsUpDown
  return (
    <TableHead className={className}>
      <button
        type="button"
        onClick={() => onSort(sortKey)}
        aria-label={`Sort by ${label}`}
        className={cn(
          "inline-flex items-center gap-1 transition-colors hover:text-foreground",
          active ? "text-foreground" : "text-muted-foreground",
        )}
      >
        {label}
        <Icon
          className={cn(
            "h-3.5 w-3.5",
            active ? "text-foreground" : "text-muted-foreground/50",
          )}
        />
      </button>
    </TableHead>
  )
}
