// Copyright (c) 2026 Interchouette-ITC
// SPDX-License-Identifier: BUSL-1.1

import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import {
  activeComposerScope,
  composerBox,
  composerText,
  profilePostButton,
  replyButton,
  scanProfileTimeline,
  submitPostButton,
} from "./x-ship-ui.mjs";
import { pickLatestOwnPost, replyHasParent } from "./x-ship-resolve.mjs";

test("composerText reads textarea values, not their empty innerText", async () => {
  const text = "Rust.\n\n`code` \u{1f989}";
  for (const element of [
    { value: text, innerText: "" },
    { innerText: text },
  ]) {
    assert.equal(await composerText({ evaluate: (fn) => fn(element) }), text);
  }
});

test("legacy and redesigned X controls", {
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
    await t.test("reply control is scoped to the intended parent across X layouts", async () => {
      await page.setContent(`
        <article><a href="/other/status/999">other</a>
          <button aria-label="0 Replies. Reply">Other reply</button></article>
        <article><a href="/Interchouette/status/123">parent</a>
          <button aria-label="0 Replies. Reply">Parent reply</button></article>
      `);
      assert.equal(await replyButton(page, "123").innerText(), "Parent reply");
      assert.equal(await replyButton(page, "456").count(), 0);
      await page.setContent(`
        <article><a href="/Interchouette/status/123">parent</a>
          <button data-testid="reply">Legacy reply</button></article>
      `);
      assert.equal(await replyButton(page, "123").innerText(), "Legacy reply");
      await page.setContent('<a href="/compose/post?in_reply_to=123">Reply link</a>');
      assert.equal(await replyButton(page, "123").innerText(), "Reply link");
    });
    await t.test("edited parent history link selects its own reply, not a quoted post", async () => {
      await page.setContent(`
        <article>
          <article>
            <a href="/other/status/999">quoted post</a>
            <button aria-label="1 Reply. Reply">Quoted reply</button>
          </article>
          <a href="/FuturLucide/status/123/history">Last edited</a>
          <a href="/FuturLucide/status/123/analytics">Views</a>
          <button aria-label="10 Replies. Reply">Parent reply</button>
          <textarea placeholder="Post your reply"></textarea><button>Reply</button>
        </article>
      `);
      assert.equal(await replyButton(page, "123").innerText(), "Parent reply");
      assert.equal(await replyButton(page, "999").innerText(), "Quoted reply");
      assert.equal(await replyButton(page, "12").count(), 0);
      const scan = await scanProfileTimeline(page);
      assert.deepEqual(scan.articles[0].statusHrefs, ["/FuturLucide/status/123"]);
    });
    await t.test("redesigned sidebar excludes reply and quote links", async () => {
      await page.setContent(`
        <a href="/compose/post?in_reply_to=123">Reply</a>
        <a href="/compose/post?quote=456">Quote</a>
        <a id="sidebar-compose-post" aria-label="Post" href="/compose/post">Post</a>
      `);
      assert.equal(await profilePostButton(page).getAttribute("id"), "sidebar-compose-post");
      await page.locator("#sidebar-compose-post").evaluate((el) => el.removeAttribute("id"));
      assert.equal(await profilePostButton(page).getAttribute("href"), "/compose/post");
    });
    await t.test("redesigned dialog uses a textarea and native disabled button", async () => {
      await page.setContent(`
        <button data-testid="tweetButtonInline">Post</button>
        <textarea aria-label="What's happening?" hidden></textarea>
        <div role="dialog">
          <textarea aria-label="What's happening?" placeholder="What's happening?"></textarea>
          <button>Schedule post</button><button disabled>Post</button>
        </div>
      `);
      const dialog = page.locator('[role="dialog"]').filter({ has: composerBox(page) });
      assert.equal(await dialog.count(), 1);
      const box = composerBox(dialog);
      const payload = "Rust.\n\n`model.onnx` \u{1f989}";
      await box.fill(payload);
      assert.equal(await composerText(box), payload);
      const button = submitPostButton(dialog);
      assert.equal(await button.innerText(), "Post");
      assert.equal(await button.isEnabled(), false);
      await button.evaluate((el) => { el.disabled = false; });
      assert.equal(await button.isEnabled(), true);
    });
    await t.test("legacy contenteditable and test IDs still work", async () => {
      await page.setContent(`
        <a data-testid="SideNav_NewTweet_Button" href="/compose/tweet">Post</a>
        <div role="dialog">
          <div contenteditable="true" style="white-space: pre-wrap" data-testid="tweetTextarea_0"></div>
          <button data-testid="tweetButton" aria-disabled="true">Post</button>
        </div>
      `);
      assert.equal(await profilePostButton(page).getAttribute("href"), "/compose/tweet");
      const dialog = page.locator('[role="dialog"]').filter({ has: composerBox(page) });
      const box = composerBox(dialog);
      await box.fill("Legacy text.");
      assert.equal(await composerText(box), "Legacy text.");
      assert.equal(await submitPostButton(dialog).isEnabled(), false);
    });
    await t.test("reply dialog selects Reply rather than background Post", async () => {
      await page.setContent(`
        <button>Post</button>
        <div role="dialog"><textarea placeholder="What's happening?"></textarea>
          <button>Reply</button>
        </div>
      `);
      const dialog = page.locator('[role="dialog"]').filter({ has: composerBox(page) });
      assert.equal(await submitPostButton(dialog).innerText(), "Reply");
    });
    await t.test("live redesigned reply label works without root-post placeholder or test IDs", async () => {
      await page.setContent(`
        <textarea aria-label="Post your reply" placeholder="Post your reply" rows="1"></textarea>
        <button disabled>Reply</button>
        <div role="dialog">
          <textarea aria-label="Post your reply" aria-multiline="true"
            placeholder="Post your reply" rows="4"></textarea>
          <button disabled>Reply</button>
        </div>
        <script>
          document.querySelector('[role="dialog"] textarea').addEventListener("input", (event) => {
            document.querySelector('[role="dialog"] button').disabled = !event.target.value.trim();
          });
        </script>
      `);
      const scope = await activeComposerScope(page);
      assert.notEqual(scope, page, "reply dialog must be recognized");
      const payload = "Full second tweet.\n\nReply with \u{1f989} and \`code\`.";
      await composerBox(scope).fill(payload);
      assert.equal(await composerText(composerBox(scope)), payload);
      assert.equal(await page.locator("body > textarea").inputValue(), "");
      assert.equal(await submitPostButton(scope).isEnabled(), true);
    });
    for (const legacy of [false, true]) {
      await t.test(`reply scopes text and submit together (${legacy ? "legacy" : "redesigned"})`, async () => {
        const composer = legacy
          ? '<div contenteditable="true" style="white-space: pre-wrap" data-testid="tweetTextarea_0"></div>'
          : '<textarea placeholder="What\'s happening?"></textarea>';
        await page.setContent(`
          <section id="inline">
            ${composer}
            <button data-testid="tweetButtonInline" disabled>Reply</button>
          </section>
          <div role="dialog">
            ${composer}
            <button ${legacy ? 'data-testid="tweetButton"' : ""} disabled>Reply</button>
          </div>
          <script>
            document.querySelector('[role="dialog"]').addEventListener("input", (event) => {
              const text = event.target.value || event.target.innerText;
              document.querySelector('[role="dialog"] button').disabled = !text.trim();
            });
          </script>
        `);
        const scope = await activeComposerScope(page);
        assert.equal(await scope.getAttribute("role"), "dialog");
        const payload = legacy
          ? "Second tweet. Complete reply with \u{1f989} and \`code\`."
          : "Second tweet.\n\nComplete reply with \u{1f989} and \`code\`.";
        if (legacy) {
          await composerBox(scope).click();
          await page.keyboard.insertText(payload);
        } else {
          await composerBox(scope).fill(payload);
        }
        assert.equal(await composerText(composerBox(scope)), payload);
        assert.equal(await composerText(composerBox(page.locator("#inline"))), "");
        assert.equal(await submitPostButton(scope).isEnabled(), true);
        assert.equal(await page.locator("#inline button").isEnabled(), false);
      });
    }
    await t.test("inline reply remains available without a visible dialog", async () => {
      await page.setContent(`
        <textarea placeholder="What's happening?"></textarea><button>Reply</button>
        <div role="dialog" hidden>
          <textarea placeholder="What's happening?"></textarea><button disabled>Reply</button>
        </div>
      `);
      const scope = await activeComposerScope(page);
      assert.equal(scope, page);
      await composerBox(scope).fill("Inline reply.");
      assert.equal(await composerText(composerBox(scope)), "Inline reply.");
      assert.equal(await submitPostButton(scope).isEnabled(), true);
    });
    await t.test("redesigned timeline pairs full body with permalink, not analytics or link card", async () => {
      await page.setContent(`
        <article>
          <a href="/Interchouette/status/123">1h</a>
          <div dir="auto" lang="en">Complete reply.

#Rust

<a href="https://t.co/abc" title="https://example.com/full-article">example.com/full…</a></div>
          <a href="/Interchouette/status/123/analytics">20 Views</a>
          <div>Unrelated link card preview text.</div>
        </article>
      `);
      const scan = await scanProfileTimeline(page);
      assert.deepEqual(scan.articles[0].statusHrefs, ["/Interchouette/status/123"]);
      assert.equal(scan.articles[0].text, "Complete reply.\n\n#Rust\n\nhttps://example.com/full-article");
    });
    await t.test("standalone reply resolves on the parent conversation with a foreign author", async () => {
      await page.setContent(`
        <article><a href="/sidequestforevr/status/2129323336455077978">Parent</a>
          <div dir="auto" lang="fr">Une question.</div></article>
        <article><a href="/Interchouette/status/2129575769030697016">Reply</a>
          <div dir="auto" lang="fr">Une réponse. 🦉</div></article>
      `);
      const scan = await scanProfileTimeline(page);
      const found = pickLatestOwnPost(scan, ["2129323336455077978"], "2129323336455077978", "Une réponse. 🦉");
      assert.equal(found?.id, "2129575769030697016");
      assert.equal(replyHasParent(scan, found.id, "2129323336455077978"), true);
    });
    await t.test("confirmation recognizes edited parent even when quote link comes first", async () => {
      await page.setContent(`
        <article>
          <a href="/quoted/status/999">quoted post</a>
          <a href="/FuturLucide/status/123/history">Last edited</a>
        </article>
        <article>
          <a href="/Interchouette/status/456">reply</a>
          <div dir="auto" lang="en">A complete reply.</div>
        </article>
      `);
      const scan = await scanProfileTimeline(page);
      assert.deepEqual(scan.articles[0].statusHrefs, [
        "/FuturLucide/status/123", "/quoted/status/999",
      ]);
      assert.equal(replyHasParent(scan, "456", "123"), true);
      assert.equal(replyHasParent(scan, "456", "999"), false);
    });
    await t.test("quoted nested article does not break parent confirmation", async () => {
      await page.setContent(`
        <article>
          <a href="/FuturLucide/status/123/history">Last edited</a>
          <div dir="auto" lang="fr">Parent text.</div>
          <article>
            <a href="/quoted/status/999">quoted post</a>
            <div dir="auto" lang="en">Quoted text.</div>
          </article>
        </article>
        <article>
          <a href="/Interchouette/status/456">reply</a>
          <div dir="auto" lang="en">A complete reply.</div>
        </article>
      `);
      const scan = await scanProfileTimeline(page);
      assert.equal(scan.articles.length, 2);
      assert.equal(replyHasParent(scan, "456", "123"), true);
      assert.equal(replyHasParent(scan, "456", "999"), false);
      assert.equal(pickLatestOwnPost(scan, [], "123", "Quoted text."), null);
    });
    await t.test("Carbon captured card resolves despite X canonicalizing handle case", async () => {
      await page.setContent(`
        <article>
          <a href="/Interchouette/status/2126310551483490365">40s</a>
          <div dir="auto" lang="en"><span>Wow, </span><span><a href="/Google">@Google</a></span><span> really mogged with Carbon, no, not the Gemini model, I mean the C++ successor language. 🦉

Builders have been waiting for a standard that doesn't need as many patches to feel like modern code. ⚙️</span></div>
          <a href="/Interchouette/status/2126310551483490365/analytics">2 Views</a>
        </article>
      `);
      const scan = await scanProfileTimeline(page);
      const approved = "Wow, @google really mogged with Carbon, no, not the Gemini model, I mean the C++ successor language. 🦉\n\nBuilders have been waiting for a standard that doesn't need as many patches to feel like modern code. ⚙️";
      assert.equal(pickLatestOwnPost(scan, [], "2126306844582809803", approved)?.id, "2126310551483490365");
    });
  } finally {
    await browser.close();
  }
});
