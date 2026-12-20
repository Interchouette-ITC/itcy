// Copyright (c) 2026 Interchouette-ITC
// SPDX-License-Identifier: BUSL-1.1

export async function clickHomeTab(page, nameRe, pinnedTimeline) {
  function locate() {
    const pinned = page.locator(`[role="tab"][data-pinned-timeline="${pinnedTimeline}"]`);
    const named = page.getByRole("tab", { name: nameRe });
    return pinned.or(named).first();
  }
  let tab = locate();
  if ((await tab.count()) === 0) {
    await page.waitForTimeout(2500);
    tab = locate();
  }
  if ((await tab.count()) === 0) {
    await page.reload({ waitUntil: "domcontentloaded", timeout: 60000 });
    await page.waitForTimeout(2000);
    tab = locate();
  }
  if ((await tab.count()) === 0) {
    const names = await page.locator('[role="tab"]').allTextContents();
    throw new Error(`home tab not found: ${pinnedTimeline}; seen=${JSON.stringify(names)}`);
  }
  if ((await tab.getAttribute("aria-selected")) !== "true") {
    await tab.click();
    await page.waitForTimeout(2000);
  }
  return tab;
}

export async function collectPulse(mode, queries, scrapeHome, scrapeSearch, report) {
  const hits = [];
  if (mode === "following" || mode === "digest") {
    try {
      hits.push(...await scrapeHome());
    } catch (error) {
      report(`twitter pulse: home collection failed: ${error.message}`);
    }
  }
  if (mode === "search" || mode === "digest") {
    hits.push(...await scrapeSearch(queries));
  }
  if (hits.length === 0) {
    throw new Error(`twitter pulse: ${mode} returned no readable posts; see collection errors`);
  }
  return hits;
}

export async function collectOnce(page, lane, queryTag, limit) {
  return page.evaluate(
    ({ laneName, queryName, maxHits }) => {
      function ownElements(article, selector) {
        return [...article.querySelectorAll(selector)]
          .filter((element) => element.closest("article") === article &&
            !element.closest(".embedded-tweet"));
      }

      function publisherUrl(link) {
        for (const raw of [link.getAttribute("title"), link.getAttribute("href")]) {
          try {
            const url = new URL(raw);
            if (!["http:", "https:"].includes(url.protocol)) continue;
            if (["x.com", "www.x.com", "twitter.com", "www.twitter.com", "t.co"].includes(url.hostname.toLowerCase())) continue;
            return url.href;
          } catch {
            // Not an absolute publisher URL.
          }
        }
        return null;
      }

      const hits = [];
      const seen = new Set();
      let missingText = 0;
      for (const article of document.querySelectorAll("article")) {
        const links = ownElements(article, 'a[href*="/status/"]');
        const permalink = links.map((link) => {
          try {
            const url = new URL(link.getAttribute("href"), "https://x.com");
            if (!["x.com", "www.x.com", "twitter.com", "www.twitter.com"].includes(url.hostname.toLowerCase())) return null;
            const match = url.pathname.match(/^\/([A-Za-z0-9_]+)\/status\/(\d+)(?:\/history)?\/?$/);
            return match ? { handle: match[1], id: match[2] } : null;
          } catch {
            return null;
          }
        }).find(Boolean);
        if (!permalink) continue;
        const url = `https://x.com/${permalink.handle}/status/${permalink.id}`;
        if (seen.has(url)) continue;
        seen.add(url);

        const body = ownElements(article, '[data-testid="tweetText"], div[dir="auto"][lang]')[0];
        if (!body) {
          missingText++;
          continue;
        }
        const clone = body.cloneNode(true);
        for (const link of clone.querySelectorAll("a[href]")) {
          const publisher = publisherUrl(link);
          if (publisher) link.replaceWith(document.createTextNode(publisher));
        }
        clone.style.cssText = "position:fixed;left:-10000px;top:0;opacity:0;pointer-events:none;white-space:pre-wrap";
        document.body.appendChild(clone);
        const text = clone.innerText.replace(/[ \t]+\n/g, "\n").replace(/\n{3,}/g, "\n\n").trim();
        clone.remove();
        if (!text) {
          missingText++;
          continue;
        }

        const user = ownElements(article, '[data-testid="User-Name"]')[0];
        const profile = ownElements(article, "a[href]").find((link) =>
          (link.getAttribute("href") || "").toLowerCase() === `/${permalink.handle.toLowerCase()}` &&
          link.innerText.trim() && !link.innerText.trim().startsWith("@")
        );
        const display = user?.innerText.split("\n").map((line) => line.trim()).find(Boolean) ||
          profile?.innerText.trim() || "";
        const handle = permalink.handle === "i" ? "" : permalink.handle;
        const who = handle ? (display ? `${display} @${handle}` : `@${handle}`) : (display || "unknown");
        hits.push({
          title: `${who} · ${text}`,
          url,
          subject: text.split(/\s+/).slice(0, 8).join(" "),
          detail: text,
          lane: laneName,
          query: queryName || "",
        });
        if (hits.length >= maxHits) break;
      }
      return { hits, missingText };
    },
    { laneName: lane, queryName: queryTag || "", maxHits: limit },
  );
}
