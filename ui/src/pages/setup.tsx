import { Loader2 } from "lucide-react"
import { useEffect, useState } from "react"
import { useNavigate } from "react-router"

import { ModelCombobox, type ModelOption } from "@/components/model-combobox"
import { Button } from "@/components/ui/button"
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/ui/card"
import { api } from "@/lib/api"
import { parseDetail } from "@/lib/api/http"
import { useDocumentTitle } from "@/lib/hooks"

export function SetupPage() {
  useDocumentTitle("Setup")
  const navigate = useNavigate()
  const [loading, setLoading] = useState(true)
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState<string | null>(null)
  // "" = inherit from deployment config — an untouched save must not
  // convert mithrandiff.yaml-sourced models into dashboard overrides.
  const [indexingModel, setIndexingModel] = useState("")
  const [reviewModel, setReviewModel] = useState("")
  const [configIndexingModel, setConfigIndexingModel] = useState("")
  const [configReviewModel, setConfigReviewModel] = useState("")
  const [indexingOptions, setIndexingOptions] = useState<ModelOption[]>([])
  const [reviewOptions, setReviewOptions] = useState<ModelOption[]>([])

  useEffect(() => {
    api
      .getModels()
      .then((data) => {
        setIndexingModel(data.indexing_source === "config" ? "" : data.indexing_model)
        setReviewModel(data.review_source === "config" ? "" : data.review_model)
        setConfigIndexingModel(data.config_indexing_model)
        setConfigReviewModel(data.config_review_model)
        setIndexingOptions(data.indexing_options)
        setReviewOptions(data.review_options)
        setLoading(false)
      })
      .catch((e) => setError(parseDetail(e)))
  }, [])

  const handleSave = async () => {
    setSaving(true)
    setError(null)
    try {
      await api.saveModels(indexingModel, reviewModel, "")
      navigate("/")
    } catch (e) {
      setError(parseDetail(e))
      setSaving(false)
    }
  }

  if (loading) {
    return (
      <div className="flex min-h-screen items-center justify-center">
        {error ? (
          // Saving without the current models could replace them.
          <div className="space-y-3 p-4 text-center">
            <p role="alert" className="text-sm break-words text-destructive">
              Could not load the models: {error}
            </p>
            <Button onClick={() => window.location.reload()}>Try again</Button>
          </div>
        ) : (
          <Loader2 className="h-5 w-5 animate-spin text-muted-foreground" />
        )}
      </div>
    )
  }

  return (
    <div className="valley min-h-svh space-y-6 px-4 py-12 *:mx-auto *:max-w-[30rem]">
      <div className="text-center">
        <img src="/mithrandiff.svg" alt="" className="brand-mark mx-auto mb-4 w-16" />
        <h1 className="text-3xl font-bold text-primary">
          Welcome to Mithrandiff
        </h1>
        <p className="mt-1 text-sm text-muted-foreground">
          Choose which models to use for indexing and reviews
        </p>
      </div>

      <Card>
        <CardHeader className="pb-3">
          <CardTitle className="text-base">Indexing Model</CardTitle>
          <CardDescription>
            Used to summarize files when building the code index. We recommend
            a cheaper model here since it runs over every file.
          </CardDescription>
        </CardHeader>
        <CardContent>
          <ModelCombobox
            value={indexingModel}
            onChange={setIndexingModel}
            options={indexingOptions}
            configModel={configIndexingModel}
          />
        </CardContent>
      </Card>

      <Card>
        <CardHeader className="pb-3">
          <CardTitle className="text-base">Review Model</CardTitle>
          <CardDescription>
            Used to analyze PRs and post comments. A more powerful model here
            gives better review quality.
          </CardDescription>
        </CardHeader>
        <CardContent>
          <ModelCombobox
            value={reviewModel}
            onChange={setReviewModel}
            options={reviewOptions}
            configModel={configReviewModel}
          />
        </CardContent>
      </Card>

      <p className="w-fit rounded-md bg-card/95 px-3 py-1 text-center text-xs text-muted-foreground">
        You can change these later in Settings
      </p>

      {error && (
        <p role="alert" className="rounded-md bg-card/95 px-3 py-1 text-sm break-words text-destructive">
          {error}
        </p>
      )}

      <Button className="flex w-full" size="lg" onClick={handleSave} disabled={saving}>
        {saving && <Loader2 className="mr-2 h-4 w-4 animate-spin" />}
        Save and Continue
      </Button>
    </div>
  )
}
