// Copyright (c) 2026 Interchouette-ITC
// SPDX-License-Identifier: BUSL-1.1

// X/Twitter discovery via CDP attach to real Brave (work profile copy only).
// Invoked by scripts/fetch-twitter-pulse.sh - prints JSON hits to stdout.
// Search always adds lang:en so results stay English-biased.
// Digest home: For you tab then Following tab (chronological follows), then searches (f=live).
import { createRequire } from "node:module";
import { digestSearchLimit } from "./twitter-digest-search.mjs";
import { clickHomeTab, collectOnce, collectPulse } from "./twitter-pulse-ui.mjs";

const requireFrom = process.env.PLAYWRIGHT_REQUIRE_FROM;
if (!requireFrom) {
  throw new Error("PLAYWRIGHT_REQUIRE_FROM unset (playwright package.json path)");
}
const require = createRequire(requireFrom);
const { chromium } = require("playwright");

const mode = process.argv[2];
const queries = process.argv.slice(3).filter((q) => q && q.trim());
const cdpUrl = process.env.ITCY_TWITTER_CDP_URL || "http://127.0.0.1:9224";
const TARGET_HITS = 20;
const MAX_SCROLLS = 12;

function looksLoggedOut(url, html) {
  const u = (url || "").toLowerCase();
  if (
    u.includes("/i/flow/login") ||
    u.includes("/i/jf/onboarding") ||
    u.includes("/login") ||
    u.includes("mode=login")
  ) {
    return true;
  }
  const h = (html || "").toLowerCase();
  return (
    h.includes("sign in to x") ||
    h.includes("log in to x") ||
    h.includes("e-mail ou nom d’utilisateur") ||
    h.includes("e-mail ou nom d'utilisateur")
  );
}

function withEnglishLang(query) {
  const q = query.trim();
  if (/\blang:en\b/i.test(q)) return q;
  return `${q} lang:en`;
}

function handleFromStatusUrl(url) {
  const m = String(url || "").match(/x\.com\/([^/]+)\/status\/\d+/i);
  if (!m) return "";
  const h = m[1];
  if (!h || h === "i" || h === "intent") return "";
  return h;
}

async function collectWithScroll(page, lane, queryTag, target) {
  const seen = new Set();
  const hits = [];
  let missingText = 0;
  for (let i = 0; i < MAX_SCROLLS && hits.length < target; i++) {
    const batch = await collectOnce(page, lane, queryTag, target);
    missingText += batch.missingText;
    for (const h of batch.hits) {
      if (seen.has(h.url)) continue;
      seen.add(h.url);
      if (!h.query && queryTag) h.query = queryTag;
      const fromUrl = handleFromStatusUrl(h.url);
      if (fromUrl && !/@[A-Za-z0-9_]/.test(h.title)) {
        h.title = `@${fromUrl} · ${h.detail || h.title}`;
      }
      hits.push(h);
      if (hits.length >= target) break;
    }
    if (hits.length >= target) break;
    await page.evaluate(() => window.scrollBy(0, Math.floor(window.innerHeight * 0.9)));
    await page.waitForTimeout(1200);
  }
  if (missingText) {
    console.error(`twitter pulse: skipped ${missingText} textless post observations in ${lane}${queryTag ? ` (${queryTag})` : ""}`);
  }
  return hits.slice(0, target);
}

function assertLoggedIn(page, html, where) {
  if (looksLoggedOut(page.url(), html)) {
    throw new Error(
      `session cold under CDP: login wall on ${where} (gold vault untouched; re-login on pw/profile-x)`,
    );
  }
}

/**
 * Following tab has aria-haspopup=menu and a caret. Second click opens
 * Popular / Recent - never use "Manage timelines".
 */
async function selectFollowingRecent(page) {
  const tab = await clickHomeTab(page, /^(Following|Abonnements)\b/i, "following");
  // Open caret menu on the already-selected Following tab.
  await tab.click();
  await page.waitForTimeout(1200);
  const expanded = await tab.getAttribute("aria-expanded");
  if (expanded !== "true") {
    // Fallback: click the SVG caret inside the tab.
    await tab.locator("svg").last().click({ force: true }).catch(() => {});
    await page.waitForTimeout(1200);
  }
  const recent = page.getByRole("menuitem", { name: /^(Recent|Latest|Récents)$/i }).first();
  if ((await recent.count()) === 0) {
    console.error(
      "twitter pulse: Following menu open but no Recent item; scraping Following as-is",
    );
    await page.keyboard.press("Escape").catch(() => {});
    return false;
  }
  await recent.click();
  await page.waitForTimeout(2000);
  return true;
}

async function scrapeHomeLanes(page) {
  await page.goto("https://x.com/home", {
    waitUntil: "domcontentloaded",
    timeout: 60000,
  });
  await page.waitForTimeout(2000);
  assertLoggedIn(page, await page.content(), "/home");

  const lanes = { for_you: [], following: [] };
  for (const lane of ["for_you", "following"]) {
    try {
      if (lane === "for_you") {
        await clickHomeTab(page, /^(For you|Pour vous)\b/i, "for-you");
      } else {
        await selectFollowingRecent(page);
      }
      lanes[lane] = await collectWithScroll(page, lane, "", TARGET_HITS);
      console.error(`twitter pulse: ${lane} collected ${lanes[lane].length} readable posts`);
    } catch (error) {
      console.error(`twitter pulse: ${lane} collection failed: ${error.message}`);
    }
  }

  // For you wins on URL collision.
  const seen = new Set(lanes.for_you.map((h) => h.url));
  const followingDedup = lanes.following.filter((h) => !seen.has(h.url));
  return lanes.for_you.concat(followingDedup);
}

async function scrapeSearches(page, searchQueries) {
  if (searchQueries.length === 0) return [];
  const seenUrl = new Set();
  const hits = [];
  for (const raw of mode === "digest" ? searchQueries : searchQueries.slice(0, 20)) {
    const qRaw = raw.trim();
    try {
      const q = encodeURIComponent(withEnglishLang(qRaw));
      await page.goto(
        `https://x.com/search?q=${q}&src=typed_query&f=live&lang=en`,
        { waitUntil: "domcontentloaded", timeout: 60000 },
      );
      await page.waitForTimeout(2000);
      assertLoggedIn(page, await page.content(), "search");
      const batch = await collectWithScroll(page, "twitter", qRaw, digestSearchLimit(mode, qRaw));
      console.error(`twitter pulse: search ${qRaw} collected ${batch.length} readable posts`);
      for (const h of batch) {
        if (seenUrl.has(h.url)) continue;
        seenUrl.add(h.url);
        hits.push(h);
      }
    } catch (error) {
      console.error(`twitter pulse: search ${qRaw} failed: ${error.message}`);
      const failedPage = page;
      page = await page.context().newPage();
      await failedPage.close();
    }
  }
  return hits;
}

async function singlePage(context) {
  const existing = context.pages().filter((p) => !p.isClosed());
  if (existing[0]) return existing[0];
  return context.newPage();
}

const browser = await chromium.connectOverCDP(cdpUrl);
const context = browser.contexts()[0] || (await browser.newContext());
await context.addInitScript(() => {
  Object.defineProperty(navigator, "webdriver", {
    get: () => undefined,
  });
});
const page = await singlePage(context);

let hits = [];
try {
  if (!["following", "search", "digest"].includes(mode)) {
    throw new Error(`unknown mode ${mode}`);
  }
  if (mode === "search" && queries.length === 0) throw new Error("search query empty");
  hits = await collectPulse(mode, queries, () => scrapeHomeLanes(page), scrapeSearches.bind(null, page), console.error);
  await new Promise((resolve, reject) => {
    process.stdout.write(JSON.stringify(hits), (error) => error ? reject(error) : resolve());
  });
} catch (e) {
  console.error(e && e.message ? e.message : String(e));
  process.exitCode = 1;
} finally {
  await browser.close();
}
