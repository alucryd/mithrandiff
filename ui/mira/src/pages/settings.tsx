import { Loader2 } from "lucide-react"
import { useEffect, useState } from "react"

import { ModelCombobox, type ModelOption } from "@/components/model-combobox"
import { ReviewSettings } from "@/components/review-settings"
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
import { useParams } from "react-router"

import { api } from "@/lib/api"
import type { IndexingTemperature } from "@/lib/api/settings"
import { useAuth } from "@/lib/auth-context"
import { useDocumentTitle } from "@/lib/hooks"

type Step = "security" | "critique" | "walkthrough"

// `initial` is what a step does if nobody sets it.
const STEPS: { step: Step; label: string; initial: string; help: string }[] = [
  {
    step: "security",
    label: "Security Thinking Mode",
    initial: "Same as reviews",
    help: "For the dedicated security pass.",
  },
  {
    step: "critique",
    label: "Self-check Thinking Mode",
    initial: "Off",
    help: "For the call that decides which findings to drop. Thinking can make it more accurate, but slower.",
  },
  {
    step: "walkthrough",
    label: "Walkthrough Thinking Mode",
    initial: "Same as reviews",
    help: "For the description of the PR and its merge confidence.",
  },
]

export function SettingsPage() {
  useDocumentTitle("Settings")
  const { user: currentUser } = useAuth()
  const { section = "models" } = useParams()

  // "" = inherit from deployment config; anything else is a model id.
  const [indexingModel, setIndexingModel] = useState("")
  const [reviewModel, setReviewModel] = useState("")
  const [securityModel, setSecurityModel] = useState("")
  const [configIndexingModel, setConfigIndexingModel] = useState("")
  const [configReviewModel, setConfigReviewModel] = useState("")
  const [configSecurityModel, setConfigSecurityModel] = useState("")
  const [backend, setBackend] = useState("")
  const [indexingOptions, setIndexingOptions] = useState<ModelOption[]>([])
  const [reviewOptions, setReviewOptions] = useState<ModelOption[]>([])
  const [securityOptions, setSecurityOptions] = useState<ModelOption[]>([])
  const [thinkingMode, setThinkingMode] = useState("off")
  // "" = the configuration, or else the step's own default.
  const [steps, setSteps] = useState({
    security: "",
    critique: "",
    walkthrough: "",
  })
  const [configSteps, setConfigSteps] = useState(steps)
  const [thinkingOptions, setThinkingOptions] = useState<ModelOption[]>([])
  const [apiStyle, setApiStyle] = useState("chat")
  const [apiStyleOptions, setApiStyleOptions] = useState<ModelOption[]>([])
  const [savingModels, setSavingModels] = useState(false)
  const [modelsLoaded, setModelsLoaded] = useState(false)
  const [modelsSaved, setModelsSaved] = useState(false)
  const [temperatureMode, setTemperatureMode] = useState("inherit")
  const [temperatureInput, setTemperatureInput] = useState("")
  const [configTemperature, setConfigTemperature] =
    useState<IndexingTemperature>(0)
  const [temperatureSource, setTemperatureSource] = useState("config")
  const [temperatureError, setTemperatureError] = useState("")
  const [modelsError, setModelsError] = useState("")

  useEffect(() => {
    if (!currentUser?.is_admin) return
    api
      .getModels()
      .then((m) => {
        setIndexingModel(m.indexing_source === "config" ? "" : m.indexing_model)
        setReviewModel(m.review_source === "config" ? "" : m.review_model)
        setSecurityModel(m.security_source === "config" ? "" : m.security_model)
        setConfigIndexingModel(m.config_indexing_model)
        setConfigReviewModel(m.config_review_model)
        setConfigSecurityModel(m.config_security_model)
        setBackend(m.backend)
        setIndexingOptions(m.indexing_options)
        setReviewOptions(m.review_options)
        setSecurityOptions(m.security_options)
        setThinkingMode(m.review_thinking_mode)
        setSteps({
          security: m.security_thinking_mode,
          critique: m.critique_thinking_mode,
          walkthrough: m.walkthrough_thinking_mode,
        })
        setConfigSteps({
          security: m.config_security_thinking_mode,
          critique: m.config_critique_thinking_mode,
          walkthrough: m.config_walkthrough_thinking_mode,
        })
        setThinkingOptions(m.thinking_options)
        setApiStyle(m.api_style ?? "chat")
        setApiStyleOptions(m.api_style_options ?? [])
        const temperature = m.indexing_temperature
        setConfigTemperature(m.config_indexing_temperature)
        setTemperatureSource(m.indexing_temperature_source)
        setTemperatureMode(
          m.indexing_temperature_source === "config"
            ? "inherit"
            : temperature === "omit"
              ? "omit"
              : "custom"
        )
        setTemperatureInput(
          typeof temperature === "number" ? String(temperature) : ""
        )
        setModelsError("")
        setModelsLoaded(true)
      })
      .catch(() => {
        setModelsLoaded(false)
        setModelsError(
          "Could not load model settings. Reload the page to retry."
        )
      })
  }, [currentUser])

  if (!currentUser?.is_admin) {
    return (
      <div className="p-6 text-sm text-muted-foreground">
        Admin access required.
      </div>
    )
  }

  const httpBackend =
    modelsLoaded && backend !== "bedrock" && backend !== "codex-cli"

  const saveModels = async () => {
    if (!modelsLoaded) return
    let temperature: IndexingTemperature | null = null
    setTemperatureError("")
    setModelsError("")
    if (httpBackend && temperatureMode === "custom") {
      const value = Number(temperatureInput)
      if (!temperatureInput.trim() || !Number.isFinite(value) || value < 0) {
        setTemperatureError("Enter a finite, nonnegative number.")
        return
      }
      temperature = value
    } else if (temperatureMode === "omit") {
      temperature = "omit"
    }
    setSavingModels(true)
    setModelsSaved(false)
    try {
      await api.saveModels(
        indexingModel,
        reviewModel,
        securityModel,
        thinkingMode,
        apiStyle,
        httpBackend ? temperature : undefined,
        steps
      )
      if (httpBackend) {
        setTemperatureSource(temperature === null ? "config" : "dashboard")
      }
      setModelsSaved(true)
      setTimeout(() => setModelsSaved(false), 2000)
    } catch (err) {
      setModelsError(err instanceof Error ? err.message : String(err))
    } finally {
      setSavingModels(false)
    }
  }

  return (
    <div className="space-y-6 p-6">
      <div>
        <h1 className="text-2xl font-semibold tracking-tight">Settings</h1>
        <p className="text-sm text-muted-foreground">
          Configure Mithrandiff models and behavior
        </p>
      </div>

      {section === "models" && (
        <Card>
          <CardHeader>
            <CardTitle>Models</CardTitle>
            <CardDescription>
              Choose models for indexing and PR reviews
              {backend &&
                ` — listed from ${
                  { openrouter: "OpenRouter", bedrock: "AWS Bedrock" }[
                    backend
                  ] ?? "your configured endpoint"
                }`}
            </CardDescription>
          </CardHeader>
          <CardContent className="space-y-4">
            <div className="space-y-2">
              <label className="text-sm font-medium">Indexing Model</label>
              <ModelCombobox
                value={indexingModel}
                onChange={setIndexingModel}
                options={indexingOptions}
                configModel={configIndexingModel}
              />
              <p className="text-xs text-muted-foreground">
                Used to summarize files when building the code index. A cheaper
                model is recommended since it runs over every file.
              </p>
            </div>
            {httpBackend ? (
              <div className="space-y-2">
                <label
                  className="text-sm font-medium"
                  htmlFor="indexing-temperature-mode"
                >
                  Indexing Temperature
                </label>
                <Select
                  value={temperatureMode}
                  onValueChange={(mode) => {
                    setTemperatureMode(mode)
                    setTemperatureError("")
                  }}
                >
                  <SelectTrigger id="indexing-temperature-mode">
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    <SelectItem value="inherit">
                      Inherit deployment config
                    </SelectItem>
                    <SelectItem value="omit">
                      Provider default (omit)
                    </SelectItem>
                    <SelectItem value="custom">Custom number</SelectItem>
                  </SelectContent>
                </Select>
                {temperatureMode === "custom" && (
                  <div className="space-y-1">
                    <label
                      htmlFor="indexing-temperature-value"
                      className="text-sm"
                    >
                      Custom indexing temperature
                    </label>
                    <Input
                      id="indexing-temperature-value"
                      type="number"
                      min="0"
                      step="any"
                      value={temperatureInput}
                      onChange={(e) => setTemperatureInput(e.target.value)}
                      aria-invalid={!!temperatureError}
                      aria-describedby="indexing-temperature-error"
                    />
                  </div>
                )}
                {temperatureError && (
                  <p
                    id="indexing-temperature-error"
                    role="alert"
                    className="text-xs text-destructive"
                  >
                    {temperatureError}
                  </p>
                )}
                <p className="text-xs text-muted-foreground">
                  Deployment config:{" "}
                  {configTemperature === "omit" ? "omit" : configTemperature}.{" "}
                  Saved source:{" "}
                  {temperatureSource === "config"
                    ? "deployment config"
                    : "dashboard"}
                  . Applies to code-index summaries only. Reasoning effort is
                  unchanged; existing reasoning policy may omit temperature.
                </p>
              </div>
            ) : modelsLoaded ? (
              <p className="text-xs text-muted-foreground">
                Indexing temperature is managed by this backend.
              </p>
            ) : null}
            <div className="space-y-2">
              <label className="text-sm font-medium">Review Model</label>
              <ModelCombobox
                value={reviewModel}
                onChange={setReviewModel}
                options={reviewOptions}
                configModel={configReviewModel}
              />
              <p className="text-xs text-muted-foreground">
                Used to analyze PRs and post review comments. A more powerful
                model gives better review quality.
              </p>
            </div>
            <div className="space-y-2">
              <label className="text-sm font-medium">Security Model</label>
              <ModelCombobox
                value={securityModel}
                onChange={setSecurityModel}
                options={securityOptions}
                configModel={configSecurityModel}
              />
              <p className="text-xs text-muted-foreground">
                Used for the dedicated security pass. Defaults to the review
                model — set a cheaper one only if you accept lower security
                recall.
              </p>
            </div>
            <div className="space-y-2">
              <label className="text-sm font-medium">
                Review Thinking Mode
              </label>
              <Select value={thinkingMode} onValueChange={setThinkingMode}>
                <SelectTrigger>
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  {thinkingOptions.map((opt) => (
                    <SelectItem key={opt.value} value={opt.value}>
                      {opt.label}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
              <p className="text-xs text-muted-foreground">
                Extended reasoning budget for reviews — improves depth on
                capable models at the cost of latency and tokens. Works on
                OpenRouter and Bedrock (Claude); on other endpoints it's skipped
                automatically when unsupported.
              </p>
            </div>
            {STEPS.map(({ step, label, initial, help }) => {
              const inherited = thinkingOptions.find(
                (opt) => opt.value === configSteps[step]
              )
              return (
                <div key={step} className="space-y-2">
                  <label
                    className="text-sm font-medium"
                    htmlFor={`${step}-thinking`}
                  >
                    {label}
                  </label>
                  <Select
                    value={steps[step] || "default"}
                    onValueChange={(mode) =>
                      setSteps((all) => ({
                        ...all,
                        [step]: mode === "default" ? "" : mode,
                      }))
                    }
                  >
                    <SelectTrigger id={`${step}-thinking`}>
                      <SelectValue />
                    </SelectTrigger>
                    <SelectContent>
                      <SelectItem value="default">
                        Default ({inherited?.label ?? initial})
                      </SelectItem>
                      {thinkingOptions.map((opt) => (
                        <SelectItem key={opt.value} value={opt.value}>
                          {opt.label}
                        </SelectItem>
                      ))}
                    </SelectContent>
                  </Select>
                  <p className="text-xs text-muted-foreground">{help}</p>
                </div>
              )
            })}
            {backend !== "bedrock" && (
              <div className="space-y-2">
                <label className="text-sm font-medium">API Protocol</label>
                <Select value={apiStyle} onValueChange={setApiStyle}>
                  <SelectTrigger>
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    {apiStyleOptions.map((opt) => (
                      <SelectItem key={opt.value} value={opt.value}>
                        {opt.label}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
                <p className="text-xs text-muted-foreground">
                  Protocol used to talk to this endpoint. Responses API requires
                  a server exposing /responses (OpenAI and compatible proxies);
                  Chat Completions works everywhere.
                </p>
              </div>
            )}
            {!modelsLoaded && !modelsError && (
              <p role="status" className="text-sm text-muted-foreground">
                Loading model settings…
              </p>
            )}
            {modelsError && (
              <p role="alert" className="text-sm text-destructive">
                {modelsError}
              </p>
            )}
            <div className="flex items-center gap-3">
              <Button
                size="sm"
                onClick={saveModels}
                disabled={savingModels || !modelsLoaded}
              >
                {savingModels && (
                  <Loader2 className="mr-2 h-3 w-3 animate-spin" />
                )}
                Save
              </Button>
              {modelsSaved && (
                <span className="text-xs text-muted-foreground">Saved</span>
              )}
            </div>
          </CardContent>
        </Card>
      )}

      {section === "review" && <ReviewSettings />}
    </div>
  )
}
