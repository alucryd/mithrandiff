import assert from "node:assert/strict"
import test from "node:test"

import { compareVersions } from "../src/lib/versions.ts"

test("sorts versions with pre-releases before their release", () => {
  const sorted = ["", "1.1.9", "1.2.0-alpha", "1.2.0-rc.1", "1.2.0-rc.10", "1.2.0", "1.2.0.1", "1.2.0.post1", "1.10.0rc1", "1.10.0rc2", "1.10.0", "v2.0.0"]
  for (let i = 1; i < sorted.length; i++) {
    assert.ok(compareVersions(sorted[i - 1], sorted[i]) < 0, `${sorted[i - 1]} < ${sorted[i]}`)
    assert.ok(compareVersions(sorted[i], sorted[i - 1]) > 0, `${sorted[i]} > ${sorted[i - 1]}`)
  }
  assert.equal(compareVersions("1.2", "1.2.0"), 0)
})
