// Shared fetch helpers for the API client. Domain modules under `lib/api/`
// import these; `lib/api.ts` composes the modules into the single `api` object.

// Empty default → same-origin requests (production single-container).
// In dev, set VITE_API_URL=http://localhost:8100 in ui/.env.local.
export const API_BASE = import.meta.env.VITE_API_URL || ""

/** What the server says went wrong. Accounts use `error`, the rest `detail`. */
export function parseDetail(e: unknown): string {
  const raw = e instanceof Error ? e.message : String(e)
  try {
    const parsed = JSON.parse(raw.replace(/^API error \d+: /, ""))
    const detail = parsed?.error || parsed?.detail
    if (detail) return typeof detail === "string" ? detail : JSON.stringify(detail)
  } catch {
    /* ignore */
  }
  return raw
}

async function request(method: string, path: string, body?: unknown) {
  const res = await fetch(`${API_BASE}${path}`, {
    method,
    credentials: "include",
    ...(body !== undefined && {
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
    }),
  })
  if (!res.ok) {
    // The session ended.
    if (res.status === 401) window.location.href = "/login"
    throw new Error(`API error ${res.status}: ${await res.text()}`)
  }
  return res
}

const json =
  (method: string) =>
  async <T>(path: string, body?: unknown): Promise<T> =>
    (await request(method, path, body)).json()

export const fetchJson = <T>(path: string) => json("GET")<T>(path)
export const postJson = json("POST")
export const putJson = json("PUT")
export const patchJson = json("PATCH")

export async function deleteJson(path: string): Promise<void> {
  await request("DELETE", path)
}
