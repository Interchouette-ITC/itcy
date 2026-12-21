// Copyright (c) 2026 Interchouette-ITC
// SPDX-License-Identifier: BUSL-1.1

import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { execFile } from "node:child_process";
import { mkdtemp, rm } from "node:fs/promises";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { promisify } from "node:util";
import test from "node:test";
import { clickHomeTab, collectOnce, collectPulse } from "./twitter-pulse-ui.mjs";

test("digest searches still run when home collection fails", async () => {
  const rust = { lane: "twitter", detail: "Rust async library", query: "rust async" };
  const warnings = [];
  let searched;
  const hits = await collectPulse("digest", ["rust async"],
    async () => { throw new Error("Following tab not found"); },
    async (queries) => { searched = queries; return [rust]; },
    (warning) => warnings.push(warning));
  assert.deepEqual(searched, ["rust async"]);
  assert.deepEqual(hits, [rust]);
  assert.match(warnings[0], /Following tab not found/);
});

test("digest retains home results and rejects total collection failure", async () => {
  const home = { lane: "for_you", detail: "Developer news" };
  assert.deepEqual(await collectPulse("digest", [], async () => [home], async () => [], () => {}), [home]);
  await assert.rejects(
    collectPulse("digest", [], async () => [], async () => [], () => {}),
    /no readable posts/,
  );
});

test("digest pulse extracts real text from legacy and redesigned posts", {
  skip: !process.env.PLAYWRIGHT_REQUIRE_FROM &&
    "Set PLAYWRIGHT_REQUIRE_FROM to run offline browser fixtures",
}, async () => {
  const { chromium } = createRequire(process.env.PLAYWRIGHT_REQUIRE_FROM)("playwright");
  const browser = await chromium.launch({
    headless: true,
    executablePath: process.env.ITCY_BROWSER_EXECUTABLE || undefined,
  });
  try {
    const page = await browser.newPage();
    await page.route("**/*", (route) => route.abort());
    await page.setContent(`
      <article>
        <a href="/alice">Alice</a>
        <div dir="auto" lang="en">A Rust async library<br>with <a href="https://t.co/123" title="https://example.com/rust">a guide</a>.</div>
        <article><a href="/bob/status/2">quote</a><div dir="auto" lang="en">Quoted text</div></article>
        <a href="/alice/status/1/history">edited</a><a href="/alice/status/1/analytics">views</a>
      </article>
      <article data-testid="tweet">
        <div data-testid="User-Name">Carol<br>@carol</div>
        <div data-testid="tweetText"><div>Rust tooling</div><div>for developers</div></div>
        <a href="/carol/status/3">timestamp</a>
      </article>
      <article><a href="/dave/status/4">timestamp</a></article>
    `);
    const result = await collectOnce(page, "twitter", "#rustlang", 10);
    assert.equal(result.missingText, 1);
    assert.deepEqual(result.hits.map((hit) => [hit.url, hit.detail]), [
      ["https://x.com/alice/status/1", "A Rust async library\nwith https://example.com/rust."],
      ["https://x.com/bob/status/2", "Quoted text"],
      ["https://x.com/carol/status/3", "Rust tooling\nfor developers"],
    ]);
    assert.equal(result.hits[0].title, "Alice @alice · A Rust async library\nwith https://example.com/rust.");
    assert.equal(result.hits[0].lane, "twitter");
    assert.equal(result.hits[0].query, "#rustlang");
    assert.equal((await collectOnce(page, "following", "", 1)).hits.length, 1);
    await page.setContent(`
      <button role="tab" data-pinned-timeline="following" aria-selected="true" aria-label="Following Recent">Following</button>
      <article>
        <div dir="auto" lang="en">Rust tooling for developers</div>
        <div class="embedded-tweet">
          <a href="/quoted/status/999">quote overlay</a>
          <article><a href="/quoted/status/999">quote</a></article>
        </div>
        <a href="/alice/status/5">timestamp</a>
      </article>
    `);
    const tab = await clickHomeTab(page, /^(Following|Abonnements)$/i, "following");
    assert.equal(await tab.getAttribute("aria-selected"), "true");
    assert.equal((await collectOnce(page, "following", "", 10)).hits[0].url, "https://x.com/alice/status/5");
    await page.setContent('<button role="tab" aria-selected="true">Following</button>');
    assert.equal(await (await clickHomeTab(page, /^Following$/i, "following")).innerText(), "Following");
  } finally {
    await browser.close();
  }
});

test("full collector flushes large JSON and runs every digest query beyond twenty", {
  skip: !process.env.PLAYWRIGHT_REQUIRE_FROM &&
    "Set PLAYWRIGHT_REQUIRE_FROM to run offline browser fixtures",
}, async () => {
  const { chromium } = createRequire(process.env.PLAYWRIGHT_REQUIRE_FROM)("playwright");
  const server = createServer();
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const port = server.address().port;
  await new Promise((resolve) => server.close(resolve));
  const profile = await mkdtemp(join(tmpdir(), "itcy-pulse-test-"));
  const longText = "Long-form research with code and examples. ".repeat(100) + "\u{1f980} END";
  const expectedBodies = new Map();
  const queries = ["rust broken", ...Array.from({ length: 20 }, (_, i) => `rust good ${i}`)];
  let context;
  try {
    context = await chromium.launchPersistentContext(profile, {
      headless: true,
      executablePath: process.env.ITCY_BROWSER_EXECUTABLE || undefined,
      args: [`--remote-debugging-port=${port}`],
    });
    await context.route("**/*", async (route) => {
      const url = new URL(route.request().url());
      if (url.pathname === "/home") {
        const articles = Array.from({ length: 20 }, (_, i) => {
          const text = `Developer news number ${i} ${longText}`;
          expectedBodies.set(`https://x.com/home${i}/status/${100 + i}`, text);
          return `<article><div dir="auto" lang="en">${text}</div><a href="/home${i}/status/${100 + i}">timestamp</a></article>`;
        }).join("");
        await route.fulfill({ contentType: "text/html; charset=utf-8", body:
          `<button role="tab" data-pinned-timeline="for-you" aria-selected="true">For you</button>${articles}` });
      } else if (url.pathname === "/search" && url.searchParams.get("q").startsWith("rust good")) {
        const query = Number(url.searchParams.get("q").split(" ")[2]);
        const articles = Array.from({ length: 20 }, (_, i) => {
          const id = 200 + query * 20 + i;
          const text = `Rust async library query ${query} number ${i} ${longText}`;
          expectedBodies.set(`https://x.com/rust${i}/status/${id}`, text);
          return `<article><div dir="auto" lang="en">${text}</div><a href="/rust${i}/status/${id}">timestamp</a></article>`;
        }).join("");
        await route.fulfill({ contentType: "text/html; charset=utf-8", body: articles });
      } else {
        await route.abort();
      }
    });
    const { stdout, stderr } = await promisify(execFile)(process.execPath,
      ["scripts/fetch-twitter-pulse.mjs", "digest", ...queries], {
        env: { ...process.env, ITCY_TWITTER_CDP_URL: `http://127.0.0.1:${port}` },
        timeout: 120000,
        maxBuffer: 8 * 1024 * 1024,
      });
    const hits = JSON.parse(stdout);
    assert.ok(Buffer.byteLength(stdout) > 256 * 1024, `Only ${Buffer.byteLength(stdout)} output bytes`);
    assert.equal(hits.filter((hit) => hit.lane === "for_you").length, 20);
    assert.equal(hits.filter((hit) => hit.lane === "twitter").length, 400, stderr);
    assert.equal(new Set(hits.filter((hit) => hit.lane === "twitter").map((hit) => hit.query)).size, 20);
    assert.match(stderr, /following collection failed/);
    assert.match(stderr, /search rust broken failed/);
    assert.ok(hits.every((hit) => hit.detail !== hit.url));
    for (const hit of hits) {
      assert.equal(hit.detail, expectedBodies.get(hit.url));
    }
  } finally {
    if (context) await context.close();
    await rm(profile, { recursive: true, force: true });
  }
});
