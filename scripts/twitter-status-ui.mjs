// Copyright (c) 2026 Interchouette-ITC
// SPDX-License-Identifier: BUSL-1.1

export async function extractStatus(page, wantId) {
  return page.evaluate((id) => {
    function ownElements(article, selector) {
      return [...article.querySelectorAll(selector)]
        .filter((element) => element.closest("article") === article);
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

    for (const article of document.querySelectorAll("article")) {
      const links = ownElements(article, 'a[href*="/status/"]');
      const permalink = links.map((link) => {
        try {
          const url = new URL(link.getAttribute("href"), "https://x.com");
          if (!["x.com", "www.x.com", "twitter.com", "www.twitter.com"].includes(url.hostname.toLowerCase())) return null;
          const match = url.pathname.match(/^\/([A-Za-z0-9_]+)\/status\/(\d+)(?:\/history)?\/?$/);
          return match && match[2] === id ? { handle: match[1], id: match[2] } : null;
        } catch {
          return null;
        }
      }).find(Boolean);
      if (!permalink) continue;

      const body = ownElements(article, '[data-testid="tweetText"], div[dir="auto"][lang]')[0];
      if (!body) continue;
      const clone = body.cloneNode(true);
      for (const link of clone.querySelectorAll("a[href]")) {
        const url = publisherUrl(link);
        if (url) link.replaceWith(document.createTextNode(url));
      }
      clone.style.cssText = "position:fixed;left:-10000px;top:0;opacity:0;pointer-events:none;white-space:pre-wrap";
      document.body.appendChild(clone);
      const text = clone.innerText.replace(/[ \t]+\n/g, "\n").replace(/\n{3,}/g, "\n\n").trim();
      clone.remove();
      if (!text) continue;

      const user = ownElements(article, '[data-testid="User-Name"]')[0];
      const handle = permalink.handle === "i" ? "" : permalink.handle;
      const profileLinks = ownElements(article, 'a[href]');
      const profile = profileLinks.find((link) =>
        handle && (link.getAttribute("href") || "").toLowerCase() === `/${handle.toLowerCase()}` &&
        link.innerText.trim() && !link.innerText.trim().startsWith("@")
      );
      const display = user?.innerText.split("\n").map((line) => line.trim()).find(Boolean) ||
        profile?.innerText.trim() || "";
      return {
        status_id: permalink.id,
        url: `https://x.com/${permalink.handle}/status/${permalink.id}`,
        author: handle ? (display ? `${display} (@${handle})` : `@${handle}`) : (display || "unknown"),
        text,
      };
    }
    return null;
  }, wantId || "");
}
