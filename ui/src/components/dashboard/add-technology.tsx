import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import { TECHNOLOGIES } from "@/lib/api"

// Picks one more technology. Typing jumps to a name in the list.
export function AddTechnology({
  taken,
  onAdd,
}: {
  taken: string[]
  onAdd: (name: string) => void
}) {
  return (
    <Select value="" onValueChange={onAdd}>
      <SelectTrigger aria-label="Add a technology" className="w-56">
        <SelectValue placeholder="Add a technology…" />
      </SelectTrigger>
      <SelectContent className="max-h-80">
        {TECHNOLOGIES.filter(({ name }) => !taken.includes(name)).map(({ name, label }) => (
          <SelectItem key={name} value={name}>
            {label}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  )
}
