/** Seconds as "<1m", "5m", "1h 30m" or "3d 5h". */
export function fmtDuration(secs: number | null): string {
  if (secs == null) return "—"
  if (secs < 60) return "<1m"
  const mins = Math.floor(secs / 60)
  if (mins < 60) return `${mins}m`
  const hours = Math.floor(mins / 60)
  if (hours < 24) {
    const m = mins % 60
    return m ? `${hours}h ${m}m` : `${hours}h`
  }
  const days = Math.floor(hours / 24)
  const h = hours % 24
  return h ? `${days}d ${h}h` : `${days}d`
}

/** Epoch seconds as date and time. */
export function dateTime(epochSeconds: number): string {
  return epochSeconds ? new Date(epochSeconds * 1000).toLocaleString() : "—"
}

/** Epoch seconds as "just now", "5m ago", "2d ago" or a date. 0 is `never`. */
export function relativeTime(epochSeconds: number, never = "—"): string {
  if (!epochSeconds) return never
  const seconds = Math.floor(Date.now() / 1000 - epochSeconds)
  if (seconds < 60) return "just now"
  const minutes = Math.floor(seconds / 60)
  if (minutes < 60) return `${minutes}m ago`
  const hours = Math.floor(minutes / 60)
  if (hours < 24) return `${hours}h ago`
  const days = Math.floor(hours / 24)
  if (days < 30) return `${days}d ago`
  return new Date(epochSeconds * 1000).toLocaleDateString()
}
