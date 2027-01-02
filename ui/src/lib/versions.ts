const isPreRelease = (part: string) =>
  /^(a|b|c|rc|alpha|beta|dev|pre|preview|canary|next)\d*$/i.test(part)

// Compare two version strings numerically when each segment parses as an int,
// falling back to text for non-numeric segments (e.g. `4.12.18-rc.1`, `1.2rc1`),
// where a pre-release comes before its release.
// Returns >0 if a > b, <0 if a < b, 0 if equal. Empty strings sort lowest.
export function compareVersions(a: string, b: string): number {
  if (!a && !b) return 0
  if (!a) return -1
  if (!b) return 1
  const split = (version: string) => version.split(/[.\-+]|(?<=\d)(?=[a-z])/i)
  const partsA = split(a)
  const partsB = split(b)
  const len = Math.max(partsA.length, partsB.length)
  for (let i = 0; i < len; i++) {
    const pa = partsA[i] ?? ""
    const pb = partsB[i] ?? ""
    const na = Number(pa)
    const nb = Number(pb)
    if (!Number.isNaN(na) && !Number.isNaN(nb)) {
      if (na !== nb) return na - nb
    } else if (isPreRelease(pa) !== isPreRelease(pb)) {
      return isPreRelease(pa) ? -1 : 1
    } else if (pa !== pb) {
      return pa.localeCompare(pb, undefined, { numeric: true })
    }
  }
  return 0
}
