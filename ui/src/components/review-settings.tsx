import { Loader2 } from "lucide-react"
import { useEffect, useState } from "react"

import { Button } from "@/components/ui/button"
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/ui/card"
import { Input } from "@/components/ui/input"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import { Textarea } from "@/components/ui/textarea"
import { api } from "@/lib/api"
import type {
  ReviewSettings as Loaded,
  SettingSection,
  SettingValue,
} from "@/lib/api/settings"

type Field = {
  section: SettingSection
  key: string
  label: string
  help: string
  /** For text the server does not list the values of. */
  choices?: string[]
}

const filter = (key: string, label: string, help: string): Field => ({
  section: "filter",
  key,
  label,
  help,
})
const review = (key: string, label: string, help: string): Field => ({
  section: "review",
  key,
  label,
  help,
})

// The server knows the type and limits of each. compat/test_dashboard.py
// checks that none is missing.
const GROUPS: { title: string; fields: Field[] }[] = [
  {
    title: "When to review",
    fields: [
      review(
        "review_on_synchronize",
        "Review on every push",
        "Turn off to only review when a PR opens or someone asks for it."
      ),
      filter(
        "allowed_base_branches",
        "Destination branches",
        "One pattern per line, e.g. main or release/*. Only PRs into these get automatic reviews. Empty means every branch. A repository can replace this on its Review Policy tab."
      ),
      filter(
        "allowed_authors",
        "Only these authors",
        "One user name per line. Empty means everyone."
      ),
      filter(
        "blocked_authors",
        "Never these authors",
        "One user name per line, without [bot]. Wins over the list above."
      ),
    ],
  },
  {
    title: "Files",
    fields: [
      filter(
        "exclude_patterns",
        "Excluded files",
        "One pattern per line. This list replaces the configured one."
      ),
      filter(
        "exclude_deleted",
        "Ignore deleted files",
        "Leave files the PR deletes out of the review."
      ),
      filter(
        "max_files",
        "Max files",
        "Files beyond this are left out, which fails the check if there is a minimum merge confidence."
      ),
      review(
        "max_file_size",
        "Max diff size per file",
        "In characters. Files with a larger diff are left out."
      ),
      review(
        "max_diff_size",
        "Max diff size in total",
        "In characters. The least important files are left out until the rest fits."
      ),
    ],
  },
  {
    title: "Findings",
    fields: [
      filter(
        "confidence_threshold",
        "Minimum confidence",
        "Drop findings the model is less sure about, from 0 to 1. Lower keeps more."
      ),
      filter(
        "category_confidence_thresholds",
        "Minimum confidence by category",
        "One per line, e.g. security: 0.9. Only raises the minimum above."
      ),
      {
        ...filter(
          "min_severity",
          "Minimum severity",
          "Drop findings less severe than this."
        ),
        choices: ["nitpick", "suggestion", "warning", "blocker"],
      },
      filter(
        "max_comments",
        "Max comments per PR",
        "Warnings and blockers are always posted."
      ),
      review(
        "focus_only_on_problems",
        "Only report problems",
        "Ask the model to leave out remarks that are not about a problem."
      ),
      review(
        "self_critique",
        "Self-check",
        "Grade each finding in a second model call and drop unsupported ones."
      ),
      review(
        "ci_wait_minutes",
        "Minutes to wait for CI",
        "The self-check uses its results. Only waits if there are findings. 0 takes them as they are. At most 60."
      ),
      review(
        "show_unverified_findings",
        "Show unverified findings",
        "List findings in the walkthrough that the self-check could not confirm, or that are not on a changed line."
      ),
    ],
  },
  {
    title: "Context",
    fields: [
      review(
        "agentic_tools",
        "Let the model read the repository",
        "It can open files and search during the review. Better findings, but more requests."
      ),
      review(
        "agentic_max_hops",
        "Max steps",
        "How often it may ask for something before it has to submit."
      ),
      review(
        "second_look",
        "Second look",
        "Ask once more for problems the model noticed but held back. One more request for each part of the diff. Needs access to the repository."
      ),
      review(
        "context_lines",
        "Context lines",
        "Join changes that are at most this far apart."
      ),
      review(
        "code_context",
        "Use the code index",
        "Add what the index knows about the changed files."
      ),
      review(
        "context_token_budget",
        "Index budget",
        "How many tokens that may take."
      ),
    ],
  },
  {
    title: "Extra checks",
    fields: [
      review(
        "security_pass",
        "Security pass",
        "Read the diff once more, looking only for vulnerabilities."
      ),
      review(
        "security_agentic",
        "Let the security pass read the repository",
        "Needs the same setting for reviews."
      ),
      review(
        "quality_pass",
        "Quality pass",
        "Read the diff once more, looking only for code that is not needed or could be smaller. Posts up to three suggestions."
      ),
      review(
        "secrets_scan",
        "Look for credentials",
        "Find hardcoded keys and passwords in added lines, without a model."
      ),
      review(
        "osv_scan",
        "Look for vulnerable packages",
        "Look up packages the PR adds on OSV.dev."
      ),
      review(
        "dependency_overlap",
        "Look for duplicate dependencies",
        "Warn when an added package does what another one already does."
      ),
    ],
  },
  {
    title: "On the pull request",
    fields: [
      review(
        "min_merge_confidence",
        "Minimum merge confidence",
        "Fail the commit check below this score, or if files were left out. From 1 to 5, or 0 to never fail. Needs the walkthrough."
      ),
      review(
        "walkthrough",
        "Walkthrough",
        "Post a comment that describes the PR, with the merge confidence."
      ),
      review(
        "walkthrough_sequence_diagram",
        "Diagram",
        "Add a diagram of the changed files to it."
      ),
      review(
        "blast_radius",
        "Dependent repositories",
        "List the repositories that use the changed code in it."
      ),
      review(
        "include_summary",
        "Review summary",
        "Start each review with a summary of its findings."
      ),
      review(
        "pr_summary",
        "Release notes in the description",
        "Append them to the author's text, or replace it."
      ),
      review(
        "auto_resolve_conversations",
        "Resolve fixed threads",
        "Resolve Mithrandiff's own threads once the model confirms the fix."
      ),
      review(
        "custom_instructions",
        "Custom instructions",
        "Added to every prompt for text that people read, e.g. to set the language or tone."
      ),
    ],
  },
  {
    title: "Load",
    fields: [
      review(
        "model_slots",
        "Requests at once",
        "How many your model server handles. As many reviews run at once and share them evenly, also with indexing. Others wait. 0 uses separate limits for reviews and for each review instead."
      ),
      review(
        "max_concurrent_reviews",
        "Reviews at once",
        "Over all repositories. Others wait in order. 0 means no limit."
      ),
      review(
        "max_concurrent_chunks",
        "Requests at once per review",
        "Raise it if your model server can handle more."
      ),
    ],
  },
]

// "Requests at once" replaces these. They only show if somebody set them here
// before, and they still apply.
const REPLACED = ["max_concurrent_reviews", "max_concurrent_chunks"]

const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b)

/** A list or map as lines, anything else as it is. */
function toText(value: SettingValue | undefined) {
  if (Array.isArray(value)) return value.join("\n")
  if (value && typeof value === "object")
    return Object.entries(value)
      .map(([name, item]) => `${name}: ${item}`)
      .join("\n")
  return value === undefined || value === null ? "" : String(value)
}

/** Undefined goes back to the configuration. The server checks the rest. */
function fromText(type: string, text: string): SettingValue | undefined {
  const lines = text
    .split("\n")
    .map((line) => line.trim())
    .filter(Boolean)
  if (type === "array") return lines
  if (type === "object")
    return Object.fromEntries(
      lines.map((line) => {
        const [name, ...rest] = line.split(":")
        const item = rest.join(":").trim()
        return [name.trim(), item && !isNaN(Number(item)) ? Number(item) : item]
      })
    )
  if (!text.trim()) return undefined
  return type === "string" ? text : Number(text)
}

export function ReviewSettings() {
  const [loaded, setLoaded] = useState<Loaded | null>(null)
  const [overrides, setOverrides] = useState<Loaded["overrides"]>({})
  // What is being typed, so that half a number is not changed under the cursor.
  const [drafts, setDrafts] = useState<Record<string, string>>({})
  // By field, e.g. "filter.max_comments". "" holds what concerns no field.
  const [errors, setErrors] = useState<Record<string, string>>({})
  const [saving, setSaving] = useState(false)
  const [saved, setSaved] = useState(false)

  useEffect(() => {
    api
      .getGlobalSettings()
      .then((found) => {
        setLoaded(found)
        setOverrides(found.overrides)
      })
      .catch(() =>
        setErrors({ "": "Could not load the settings. Reload to try again." })
      )
  }, [])

  const change = (
    all: Loaded["overrides"],
    { section, key }: Field,
    value: SettingValue | undefined
  ) => {
    const values = { ...all[section] }
    if (value === undefined || same(value, loaded?.configured[section]?.[key]))
      delete values[key]
    else values[key] = value
    return { ...all, [section]: values }
  }
  const set = (field: Field, value: SettingValue | undefined) =>
    setOverrides((all) => change(all, field, value))

  const save = async () => {
    setSaving(true)
    setSaved(false)
    setErrors({})
    // The arrows of a number field change it without focus in Firefox, so there
    // may have been no blur.
    let all = overrides
    for (const field of GROUPS.flatMap(({ fields }) => fields)) {
      const { section, key } = field
      const draft = drafts[`${section}.${key}`]
      const type = loaded?.limits[section]?.fields[key]?.type
      if (draft !== undefined && type)
        all = change(all, field, fromText(type, draft))
    }
    setOverrides(all)
    setDrafts({})
    try {
      await api.saveGlobalSettings(all)
      setSaved(true)
      setTimeout(() => setSaved(false), 2000)
    } catch (err) {
      const raw = err instanceof Error ? err.message : String(err)
      let field = ""
      let message = raw
      try {
        // "API error 400: {"detail":{"field":…,"message":…}}"
        const { detail } = JSON.parse(raw.replace(/^API error \d+: /, ""))
        field = detail.field ?? ""
        message = detail.message ?? String(detail)
      } catch {
        // Not from the server's checks.
      }
      setErrors({ [field]: message })
    } finally {
      setSaving(false)
    }
  }

  const slots =
    overrides.review?.model_slots ?? loaded?.configured.review?.model_slots
  const hidden = ({ section, key }: Field) =>
    REPLACED.includes(key) &&
    (!!slots || overrides[section]?.[key] === undefined)
  const row = (field: Field) => {
    const { section, key, label, help } = field
    const limits = loaded?.limits[section]?.fields[key]
    if (!limits || hidden(field)) return null
    const id = `${section}.${key}`
    const override = overrides[section]?.[key]
    const value = override ?? loaded?.configured[section]?.[key]
    // An error can be about one line, as in "filter.blocked_authors.1".
    const failed = Object.keys(errors).find(
      (name) => name === id || name.startsWith(`${id}.`)
    )
    const part = failed?.slice(id.length + 1)
    const error = failed && `${label}${part && ` (${part})`} ${errors[failed]}`
    const choices = limits.enum ?? field.choices
    const shared = {
      id,
      "aria-invalid": !!error,
      "aria-describedby": `${id}-help`,
    }
    const typed = {
      ...shared,
      value: drafts[id] ?? toText(value),
      onChange: (e: { target: { value: string } }) =>
        setDrafts((all) => ({ ...all, [id]: e.target.value })),
      onBlur: () => {
        if (drafts[id] === undefined) return
        set(field, fromText(limits.type, drafts[id]))
        setDrafts((all) => {
          const rest = { ...all }
          delete rest[id]
          return rest
        })
      },
    }
    const checkbox = limits.type === "boolean"
    return (
      <div key={id} className="space-y-1">
        <div className="flex min-h-6 items-center gap-2">
          {checkbox && (
            <input
              {...shared}
              type="checkbox"
              checked={value === true}
              onChange={(e) => set(field, e.target.checked)}
              className="size-4 rounded border-input accent-primary"
            />
          )}
          <label className="text-sm font-medium" htmlFor={id}>
            {label}
          </label>
          {override !== undefined && (
            <Button
              size="sm"
              variant="ghost"
              className="h-6 px-2 text-xs text-primary"
              aria-label={`Reset ${label}`}
              title={`Changed here. The configuration has: ${toText(loaded?.configured[section]?.[key]) || "nothing"}`}
              onClick={() => set(field, undefined)}
            >
              Changed · Reset
            </Button>
          )}
        </div>
        {choices ? (
          <Select
            value={toText(value)}
            onValueChange={(chosen) => set(field, chosen)}
          >
            <SelectTrigger {...shared}>
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {choices.map((choice) => (
                <SelectItem key={choice} value={choice}>
                  {choice}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        ) : checkbox ? null : ["integer", "number"].includes(limits.type) ? (
          <Input
            {...typed}
            type="number"
            className="max-w-48"
            step={limits.type === "integer" ? 1 : 0.05}
            min={limits.minimum ?? 0}
            max={limits.maximum}
          />
        ) : (
          <Textarea
            {...typed}
            rows={4}
            maxLength={limits.maxLength}
            className={`max-h-80 min-h-20 resize-y overflow-y-auto ${limits.type === "string" ? "" : "font-mono text-sm"}`}
          />
        )}
        <p
          id={`${id}-help`}
          className={`text-xs ${error ? "text-destructive" : "text-muted-foreground"} ${checkbox ? "pl-6" : ""}`}
        >
          {error || help}
        </p>
      </div>
    )
  }

  // What no visible field explains.
  const other = Object.entries(errors).filter(
    ([name]) =>
      !GROUPS.some(({ fields }) =>
        fields.some(
          (field) =>
            !hidden(field) &&
            (name === `${field.section}.${field.key}` ||
              name.startsWith(`${field.section}.${field.key}.`))
        )
      )
  )

  return (
    <Card>
      <CardHeader>
        <CardTitle>Review behaviour</CardTitle>
        <CardDescription>
          Changes replace the values in the server&apos;s configuration file for
          every repository, from the next review on. No restart needed.
        </CardDescription>
      </CardHeader>
      <CardContent className="space-y-8">
        {loaded &&
          GROUPS.map(({ title, fields }) => (
            <section key={title} className="space-y-4">
              <h3 className="text-sm font-semibold">{title}</h3>
              {fields.map(row)}
            </section>
          ))}
        {other.map(([name, message]) => (
          <p
            key={name}
            role="alert"
            className="text-xs break-words text-destructive"
          >
            {name} {message}
          </p>
        ))}
        <div className="flex items-center gap-3">
          <Button size="sm" onClick={save} disabled={saving || !loaded}>
            {saving && <Loader2 className="mr-2 h-3 w-3 animate-spin" />}
            Save
          </Button>
          {saved && (
            <span role="status" className="text-xs text-muted-foreground">
              Saved
            </span>
          )}
        </div>
      </CardContent>
    </Card>
  )
}
