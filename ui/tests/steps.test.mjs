import assert from "node:assert/strict"
import test from "node:test"

import { duration, reviewEnded, workState } from "../src/lib/steps.ts"

const step = (name, more = {}) => ({
  name, part: 1, parts: 1, active: false, requests: 0, tokens: 0, files_read: 0, ...more,
})
const work = (steps, more = {}) => ({ steps, duration_ms: 361_000, done: 0, total: 0, ...more })

test("describes running work in one line", () => {
  const steps = [
    step("reading"),
    step("review", { part: 1, parts: 2, active: true, requests: 14, tokens: 1200, files_read: 9 }),
    step("security", { active: true, requests: 1 }),
  ]
  assert.equal(
    workState(work(steps)),
    `Reviewing, part 1 of 2 + Security pass · 15 requests, ${(1200).toLocaleString()} tokens, 9 files read · 6 min 1 s`,
  )
  const index = work([step("index", { active: true })], { done: 12, total: 40 })
  assert.equal(workState(index), "Indexing, 12 of 40 files · 6 min 1 s")
  assert.equal(duration(59_400), "59 s")
  assert.equal(duration(3_720_000), "1 h 2 min")
})

test("notices that a review ended", () => {
  const review = (pr_number, duration_ms, kind = "review") =>
    ({ kind, owner: "demo", repo: "repo", pr_number, duration_ms })
  assert.equal(reviewEnded([], [review(1, 0)]), false)
  assert.equal(reviewEnded([review(1, 5000)], [review(1, 8000), review(2, 0)]), false)
  assert.equal(reviewEnded([review(1, 5000), review(2, 0)], [review(2, 3000)]), true)
  // The next review of the same pull request already runs.
  assert.equal(reviewEnded([review(1, 5000)], [review(1, 1000)]), true)
  assert.equal(reviewEnded([review(1, 5000, "answer")], []), false)
})
