import { useState } from "react"
import { Navigate } from "react-router"

import { Button } from "@/components/ui/button"
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
} from "@/components/ui/card"
import { Input } from "@/components/ui/input"
import { useAuth } from "@/lib/auth-context"
import { useDocumentTitle } from "@/lib/hooks"

export function LoginPage() {
  useDocumentTitle("Sign in")
  const { user, loading, login } = useAuth()
  const [username, setUsername] = useState("")
  const [password, setPassword] = useState("")
  const [error, setError] = useState<string | null>(null)
  const [submitting, setSubmitting] = useState(false)

  if (loading) {
    return (
      <div className="flex min-h-screen items-center justify-center">
        <p className="text-sm text-muted-foreground">Loading...</p>
      </div>
    )
  }

  if (user) {
    return <Navigate to="/" replace />
  }

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault()
    setError(null)
    setSubmitting(true)
    const err = await login(username, password)
    if (err) setError(err)
    setSubmitting(false)
  }

  return (
    <div className="valley flex min-h-svh items-center justify-center p-4">
      <Card className="w-full max-w-sm gap-6 px-3 py-8 shadow-xl shadow-black/10 sm:px-5">
        <CardHeader className="text-center">
          <img src="/mithrandiff.svg" alt="" className="brand-mark mx-auto mb-2 w-16" />
          <h1 className="text-3xl font-bold text-primary">
            <span className="sr-only">Sign in to </span>Mithrandiff
          </h1>
          <CardDescription className="flex items-center justify-center gap-3 text-sm before:h-px before:w-8 before:bg-chart-2 after:h-px after:w-8 after:bg-chart-2">
            Bugs shall not pass.
          </CardDescription>
        </CardHeader>
        <CardContent>
          <form onSubmit={handleSubmit} className="space-y-4">
            <div className="space-y-2">
              <label htmlFor="username" className="block text-sm font-medium">Username</label>
              <Input
                id="username"
                type="text"
                autoComplete="username"
                className="h-10 px-3 text-base md:text-sm"
                value={username}
                onChange={(e) => setUsername(e.target.value)}
                autoFocus
              />
            </div>
            <div className="space-y-2">
              <label htmlFor="password" className="block text-sm font-medium">Password</label>
              <Input
                id="password"
                type="password"
                autoComplete="current-password"
                className="h-10 px-3 text-base md:text-sm"
                value={password}
                onChange={(e) => setPassword(e.target.value)}
              />
            </div>
            {error && (
              <p role="alert" className="text-sm text-destructive">{error}</p>
            )}
            <Button
              type="submit"
              className="mt-2 h-10 w-full text-sm"
              disabled={submitting || !username || !password}
            >
              {submitting ? "Signing in..." : "Sign in"}
            </Button>
          </form>
        </CardContent>
      </Card>
    </div>
  )
}
