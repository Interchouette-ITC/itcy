// Copyright (c) 2026 Interchouette-ITC
// SPDX-License-Identifier: BUSL-1.1

import { strict as assert } from "node:assert";
import { test } from "node:test";
import { digestSearchLimit } from "./twitter-digest-search.mjs";

test("digest collects more from Rust searches without changing ordinary searches", () => {
  assert.equal(digestSearchLimit("digest", "#rustlang -RustGame -RustClips"), 10);
  assert.equal(digestSearchLimit("digest", "ratatui"), 10);
  assert.equal(digestSearchLimit("digest", "casper network -RustGame"), 3);
  assert.equal(digestSearchLimit("search", "rust async"), 3);
});
