import { Avatar } from "@/components/ui/avatar"

// Sky, distant ridge, mountain, foreground and sky emblem.
const palettes = [
  ["#f8deb0", "#ce965c", "#705240", "#352e29", "#b7641e"],
  ["#bee1ef", "#759cba", "#37597a", "#172f49", "#b7641e"],
  ["#263954", "#788fb2", "#485e85", "#14253b", "#ffcf74"],
  ["#d9e7ad", "#91ae65", "#486638", "#203e30", "#b7641e"],
  ["#12483e", "#579886", "#286e60", "#092f2b", "#ffcf74"],
  ["#fac29d", "#d58260", "#994e3a", "#482d30", "#fff9e7"],
  ["#554869", "#a48db3", "#77648f", "#322b49", "#ffcf74"],
  ["#ace1d7", "#5aab98", "#206459", "#10382f", "#b7641e"],
]

const emblems = [
  <circle cx="26" cy="11" r="5" />,
  <path d="M27 5a6 6 0 1 0 5 9 7 7 0 0 1-5-9" />,
  <path d="M26 4l4 7-4 6-4-6z" />,
  <path d="M26 4q1 6 7 7-6 1-7 7-1-6-7-7 6-1 7-7" />,
]

export function UserAvatar({
  seed,
  className,
}: {
  seed: string
  className?: string
}) {
  // FNV-1a over the username. Separate bits vary the scene within each palette.
  let hash = 2166136261
  for (const char of seed) {
    hash = Math.imul(hash ^ char.codePointAt(0)!, 16777619) >>> 0
  }

  const [sky, ridge, mountain, foreground, accent] =
    palettes[(hash >>> 24) % palettes.length]
  const mirrored = hash & 0x100
  const emblem = emblems[(hash >>> 9) % emblems.length]
  const peak = 7 + ((hash >>> 12) & 7)
  const pass = 18 + ((hash >>> 16) & 7)

  return (
    <Avatar className={className}>
      <svg
        role="img"
        aria-label={seed}
        viewBox="0 0 40 40"
        className="size-full rounded-full"
      >
        <rect width="40" height="40" fill={sky} />
        <g transform={mirrored ? "translate(40 0) scale(-1 1)" : undefined}>
          <g fill={accent}>{emblem}</g>
          <path fill={ridge} d={`M8 40 30 ${pass} 46 35V40Z`} />
          <g transform={`translate(13 ${peak})`}>
            <path fill={mountain} d="M-20 32 0 0 24 32Z" />
            <path fill="#fff9e7" d="M-7 11 0 0 9 12 2 8 0 11-2 7Z" />
          </g>
          <path fill={foreground} d="M0 33Q13 35 26 29T42 26V40H0Z" />
        </g>
      </svg>
    </Avatar>
  )
}
