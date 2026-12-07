// Copyright (c) 2026 Interchouette-ITC
// SPDX-License-Identifier: BUSL-1.1

/** Pure helpers for Brave X ship URL resolve (unit-tested). */

/** Compare the complete composer payload, including paragraph breaks and code punctuation. */
export function composerTextMatches(got, wanted) {
  const normalize = (value) => String(value || "")
    .replace(/\r\n/g, "\n")
    .replace(/\u00a0/g, " ")
    .replace(/\u200b/g, "")
    .trim();
  return normalize(wanted).length > 0 && normalize(got) === normalize(wanted);
}

/** Read both files before connecting to the browser or posting a root. */
export function readShipPayloads(readText, rootFile, replyFile) {
  const text = readText(rootFile).trim();
  if (!text) throw new Error("empty tweet text");
  const replyText = replyFile ? readText(replyFile).trim() : null;
  if (replyFile && !replyText) throw new Error("overflow reply file empty");
  return { text, replyText };
}

export function statusFromHref(href) {
  if (!href) return null;
  const path = String(href).split("?")[0];
  const m = path.match(/\/(i|[A-Za-z0-9_]+)\/status\/(\d+)/);
  if (!m) return null;
  const handle = m[1].toLowerCase();
  const id = m[2];
  const url =
    handle === "i"
      ? `https://x.com/i/status/${id}`
      : `https://x.com/${handle}/status/${id}`;
  return { id, handle, url };
}

/** Toast short links use `/i/status/<id>` — treat as ours only in toast context. */
export function asOurPostedStatus(s) {
  if (!s) return null;
  if (s.handle === "interchouette") return s;
  if (s.handle === "i") {
    return {
      id: s.id,
      handle: "interchouette",
      url: `https://x.com/Interchouette/status/${s.id}`,
    };
  }
  return null;
}

/**
 * X rejection copy after Post (duplicate, rate limit, soft errors).
 * Pure: pass page innerText / HTML text Content, not a Playwright handle.
 * @returns {string|null}
 */
export function detectPostRejectReason(pageText) {
  const body = String(pageText || "").replace(/\s+/g, " ").trim();
  if (!body) return null;
  const patterns = [
    /It looks like you already said that/i,
    /Wait a little while before you post again/i,
    /Something went wrong\.?\s*Try again/i,
    /You are over the character limit/i,
    /Whoops!\s*You already said that/i,
  ];
  for (const re of patterns) {
    const m = body.match(re);
    if (m) return m[0].trim();
  }
  return null;
}

/** Normalize X timeline / compose text (curly quotes, NBSP) for matching. */
export function normalizeShipText(s) {
  return String(s || "")
    .normalize("NFKC")
    .replace(/[\u2018\u2019\u2032\u00B4`]/g, "'")
    .replace(/\u00A0/g, " ")
    .replace(/\s+/g, " ")
    .trim();
}

/** Drop a bare status URL that duplicates an attached cited status. */
export function stripQuotedStatusUrl(text, qid) {
  const id = String(qid || "").trim();
  if (!id) return text;
  const lines = String(text || "")
    .split("\n")
    .filter((line) => {
      const t = line.trim();
      if (!t.startsWith("https://")) return true;
      const s = statusFromHref(t);
      return !(s && s.id === id);
    });
  while (lines.length && !lines[lines.length - 1].trim()) lines.pop();
  while (lines.length && !lines[0].trim()) lines.shift();
  return lines.join("\n");
}

export function statusIdNewer(a, b) {
  try {
    return BigInt(a) > BigInt(b);
  } catch {
    return String(a) > String(b);
  }
}

function ownStatusFromHrefs(hrefs) {
  for (const href of hrefs || []) {
    const s = statusFromHref(href);
    if (s && s.handle === "interchouette") return s;
  }
  return null;
}

export function postedTextMatches(got, wanted) {
  const prose = (text) => normalizeShipText(String(text || "").replace(/https?:\/\/\S+/g, ""))
    .replace(/(^|[^A-Za-z0-9_@])@([A-Za-z0-9_]{1,15})\b/g,
      (_, prefix, handle) => `${prefix}@${handle.toLowerCase()}`);
  return prose(wanted).length > 0 && prose(got) === prose(wanted);
}

export function replyHasParent(scan, replyId, parentId) {
  let preceding = null;
  for (const article of scan.articles || []) {
    const status = (article.statusHrefs || []).map(statusFromHref).find(Boolean);
    if (!status) continue;
    if (status.id === replyId && status.handle === "interchouette") {
      return preceding === parentId;
    }
    preceding = status.id;
  }
  return false;
}

/**
 * Prefer Post-click toast href (captured before profile navigation destroys it).
 * Profile timeline scan is fallback only.
 *
 * Root ship: beforeId = newest own post before click.
 * Reply ship: beforeId = parent root id; excludeIds includes parent + cited quote.
 */
export function resolvePostedStatus({ toastHref, scan, excludeIds, beforeId, expectedText }) {
  const skip = new Set((excludeIds || []).map(String));
  const fromToast = asOurPostedStatus(statusFromHref(toastHref));
  if (fromToast && !skip.has(fromToast.id)) {
    if (!beforeId || statusIdNewer(fromToast.id, beforeId)) {
      return { ...fromToast, via: "toast" };
    }
  }
  const fromScan = pickLatestOwnPost(scan, excludeIds, beforeId, expectedText);
  if (!fromScan) return null;
  return { ...fromScan, via: fromScan.via || "profile" };
}

/**
 * Profile Posts: skip pinned and choose the highest status ID, not DOM order.
 * Optional beforeId: must be strictly newer (so a failed Post does not claim an old tweet).
 * excludeIds: never return these (e.g. cited status id).
 */
export function pickLatestOwnPost(scan, excludeIds, beforeId, expectedText) {
  const skip = new Set((excludeIds || []).map(String));
  const toast = asOurPostedStatus(statusFromHref(scan && scan.toast));
  if (!expectedText && toast && !skip.has(toast.id)) {
    if (!beforeId || statusIdNewer(toast.id, beforeId)) {
      return { ...toast, via: "toast" };
    }
  }

  let latest = null;
  for (const art of (scan && scan.articles) || []) {
    if (art.pinned) continue;
    const own = ownStatusFromHrefs(art.statusHrefs);
    if (!own || skip.has(own.id)) continue;
    if (beforeId && !statusIdNewer(own.id, beforeId)) continue;
    if (expectedText && !postedTextMatches(art.text, expectedText)) continue;
    if (!latest || statusIdNewer(own.id, latest.id)) {
      latest = { ...own, snippet: art.snippet || "", via: "profile" };
    }
  }
  return latest;
}
