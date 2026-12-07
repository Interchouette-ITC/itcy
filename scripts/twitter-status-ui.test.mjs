// Copyright (c) 2026 Interchouette-ITC
// SPDX-License-Identifier: BUSL-1.1

import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import { extractStatus } from "./twitter-status-ui.mjs";

test("status extraction selects the exact post on legacy and redesigned X", {
  skip: !process.env.PLAYWRIGHT_REQUIRE_FROM &&
    "Set PLAYWRIGHT_REQUIRE_FROM to run offline browser fixtures",
}, async (t) => {
  const { chromium } = createRequire(process.env.PLAYWRIGHT_REQUIRE_FROM)("playwright");
  const browser = await chromium.launch({
    headless: true,
    executablePath: process.env.ITCY_BROWSER_EXECUTABLE || undefined,
  });
  try {
    const page = await browser.newPage();
    await page.route("**/*", (route) => route.abort());
    await t.test("redesigned reply selects Boardy, not its parent or nested quote", async () => {
      await page.setContent(`
        <article><a href="/Interchouette/status/100">parent</a>
          <div dir="auto" lang="en">Parent body</div></article>
        <article>
          <a href="/boardyai">Boardy</a><a href="/boardyai">@boardyai</a>
          <div dir="auto" lang="en">A real Rust build<br>with <a href="https://t.co/123" title="https://example.com/guide">a guide</a>.</div>
          <article><a href="/someone/status/300">quote</a><div dir="auto" lang="en">Quoted text</div></article>
          <a href="/boardyai/status/200">timestamp</a>
        </article>
      `);
      assert.deepEqual(await extractStatus(page, "200"), {
        status_id: "200",
        url: "https://x.com/boardyai/status/200",
        author: "Boardy (@boardyai)",
        text: "A real Rust build\nwith https://example.com/guide.",
      });
      assert.equal(await extractStatus(page, "201"), null);
      assert.equal((await extractStatus(page, "300")).text, "Quoted text");
    });
    await t.test("legacy test IDs preserve text and the target permalink", async () => {
      await page.setContent(`
        <article data-testid="tweet">
          <div data-testid="User-Name">Alice<br>@alice</div>
          <div data-testid="tweetText"><div>First line</div><div>Second line</div></div>
          <a href="/alice/status/400/analytics">analytics</a>
          <a href="/alice/status/400">timestamp</a>
        </article>
      `);
      assert.deepEqual(await extractStatus(page, "400"), {
        status_id: "400",
        url: "https://x.com/alice/status/400",
        author: "Alice (@alice)",
        text: "First line\nSecond line",
      });
    });
    await t.test("edited status uses its history link without selecting the quoted post", async () => {
      await page.setContent(`
        <article>
          <a href="/FuturLucide">Futur Lucide</a><a href="/FuturLucide">@FuturLucide</a>
          <div dir="auto" lang="fr">Première partie.<br><br>Texte complet.</div>
          <article><a href="/other/status/999">quote</a><div dir="auto" lang="fr">Texte cité.</div></article>
          <a href="/FuturLucide/status/2129488823453168114/history">Last edited</a>
          <a href="/FuturLucide/status/2129488823453168114/analytics">Views</a>
        </article>
      `);
      assert.deepEqual(await extractStatus(page, "2129488823453168114"), {
        status_id: "2129488823453168114",
        url: "https://x.com/FuturLucide/status/2129488823453168114",
        author: "Futur Lucide (@FuturLucide)",
        text: "Première partie.\n\nTexte complet.",
      });
      assert.equal(await extractStatus(page, "2129488823453168115"), null);
    });
    await t.test("does not mistake quoted target for an outer post or return article chrome", async () => {
      await page.setContent(`
        <article><a href="/alice/status/500">outer</a>
          <article><a href="/bob/status/600">target</a></article>
          <div dir="auto" lang="en">Outer body</div></article>
      `);
      assert.equal(await extractStatus(page, "600"), null);
    });
  } finally {
    await browser.close();
  }
});
