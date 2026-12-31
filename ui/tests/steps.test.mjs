import assert from "node:assert/strict"
import test from "node:test"

import { duration, reviewEnded, stepName, workState } from "../src/lib/steps.ts"

const step = (name, more = {}) => ({
  name, part: 1, parts: 1, active: false, requests: 0, tokens: 0, files_read: 0, ...more,
})
const work = (steps, more = {}) => ({ steps, duration_ms: 361_000, done: 0, total: 0, ...more })

test("describes running work in one line", () => {
  const steps = [
    step("reading"),
    step("review", { part: 1, parts: 2, active: true, requests: 14, tokens: 1200, files_read: 9, searches: 1, empty: 2, cached_tokens: 900, thinking_tokens: 100, second_look_found: 3, second_look_kept: 1 }),
    step("self_critique", { part: 1, parts: 3, active: true }),
    step("self_critique", { part: 2, parts: 3, active: true, requests: 1 }),
  ]
  assert.equal(
    workState(work(steps)),
    `Reviewing + Self-check · 15 requests, ${(1200).toLocaleString()} tokens (900 cached, 100 thinking), 9 files read, 1 search, 2 found nothing, second look found 3, 1 kept · 6 min 1 s`,
  )
  assert.equal(stepName(steps[2]), "Self-check, part 1 of 3")
  const index = work([step("index", { active: true })], { done: 12, total: 40 })
  assert.equal(workState(index), "Indexing, 12 of 40 files · 6 min 1 s")
  assert.equal(duration(59_400), "59 s")
  assert.equal(duration(3_720_000), "1 h 2 min")
})

test("notices that a review ended", () => {
  const work = (id, kind = "review") => ({ id, kind, owner: "demo", repo: "repo", pr_number: 1 })
  assert.equal(reviewEnded([], [work(1)]), false)
  assert.equal(reviewEnded([work(1)], [work(1), work(2)]), false)
  // The next review of the same pull request already runs.
  assert.equal(reviewEnded([work(1)], [work(2)]), true)
  assert.equal(reviewEnded([work(1, "answer")], []), false)
})
