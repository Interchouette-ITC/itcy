// Copyright (c) 2026 Interchouette-ITC
// SPDX-License-Identifier: BUSL-1.1

import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawn, spawnSync } from "node:child_process";
import net from "node:net";
import test from "node:test";
import { fileURLToPath } from "node:url";
import {
  asOurPostedStatus,
  composerTextMatches,
  readShipPayloads,
  detectPostRejectReason,
  pickLatestOwnPost,
  postedTextMatches,
  replyHasParent,
  resolvePostedStatus,
  statusFromHref,
  statusIdNewer,
  stripQuotedStatusUrl,
} from "./x-ship-resolve.mjs";

test("composer must match the complete text and paragraph breaks", () => {
  const expected = "A sufficiently long matching prefix.\n\nFilename `chat_template.jinja`. ☕️";
  assert.equal(composerTextMatches(expected, expected), true);
  assert.equal(composerTextMatches(expected.slice(0, 24), expected), false);
  assert.equal(composerTextMatches(expected.replace("jinja", " jinja"), expected), false);
  assert.equal(composerTextMatches(expected.replace("\n\n", " "), expected), false);
  assert.equal(composerTextMatches(expected.replace(/☕️$/, ""), expected), false);
  assert.equal(composerTextMatches("", ""), false);
});

test("all payload files are read before any publishing", () => {
  const read = (file) => {
    if (file === "root") return "Root.";
    throw new Error("reply missing");
  };
  assert.throws(() => readShipPayloads(read, "root", "reply"), /reply missing/);
  assert.throws(() => readShipPayloads(() => " ", "root", ""), /empty tweet/);
  assert.deepEqual(readShipPayloads((file) => `${file}.`, "root", "reply"),
    { text: "root.", replyText: "reply." });
});

test("detectPostRejectReason catches duplicate-post copy", () => {
  const t =
    "It looks like you already said that! Let's give other folks a chance to say their piece. Wait a little while before you post again. Not helpful?";
  assert.match(detectPostRejectReason(t), /already said that/i);
  assert.equal(detectPostRejectReason("Home timeline For you Following"), null);
});

test("XPOST-094 clickPost must not re-submit root after Control+Enter", () => {
  const src = fs.readFileSync(
    fileURLToPath(new URL("./post-twitter.mjs", import.meta.url)),
    "utf8"
  );
  const m = src.match(
    /async function clickPost\([\s\S]*?\nasync function latestOwnOnProfile/
  );
  assert.ok(m, "clickPost missing");
  const body = m[0];
  assert.match(body, /Control\+Enter/);
  assert.equal((body.match(/btn\.click/g) || []).length, 0);
  assert.match(src, /postReply\(replyPage,\s*replyText,\s*found/);
});

test("XPOST-095 first pass: one Brave session, root tab then reply tab (no CDP close)", () => {
  const src = fs.readFileSync(
    fileURLToPath(new URL("./post-twitter.mjs", import.meta.url)),
    "utf8"
  );
  // CDP Playwright teardown mid-run kills Brave; exit after ok so shell trap cleans up.
  assert.equal((src.match(/browser\.close\(/g) || []).length, 0);
  assert.match(src, /process\.exit\(0\)/);
  assert.match(src, /readShipPayloads/);
  assert.ok(src.indexOf("readShipPayloads(\n") < src.indexOf("connectOverCDP"),
    "read all payload files before touching the browser");
  assert.equal(/findOwnPostMatchingText|findTimelineRoot|timelineLooksLikeRoot|ALREADY_SAID/.test(src), false);
  assert.match(src, /prepareRootTab/);
  assert.match(src, /replyPage = await context\.newPage\(\)/);
  const rootThenReply =
    src.indexOf("await postRootTweet(") >= 0 ||
    src.indexOf("rootToastHref = await clickPost") >= 0;
  const replyCall = src.indexOf("postReply(replyPage, replyText, found");
  assert.ok(rootThenReply && replyCall > 0, "root Post then reply on separate tab");
});

test("XPOST-263 reply fills and submits the same active composer scope", () => {
  const src = fs.readFileSync(
    fileURLToPath(new URL("./post-twitter.mjs", import.meta.url)),
    "utf8"
  );
  const reply = src.match(/async function postReply\([\s\S]*?\n\}/);
  assert.ok(reply, "postReply missing");
  assert.match(reply[0], /const scope = await activeComposerScope\(replyPage\)/);
  assert.match(reply[0], /fillComposer\(replyPage, replyText, scope\)/);
  assert.match(reply[0], /clickPost\(scope, replyText,/);
  assert.doesNotMatch(reply[0], /clickPost\(replyPage\)/);
});

test("brave lock clears stale file only when flock is free", () => {
  const src = fs.readFileSync(
    fileURLToPath(new URL("./lib/twitter-brave-lock.sh", import.meta.url)),
    "utf8"
  );
  assert.match(src, /twitter_brave_lock_unheld/);
  assert.match(src, /exec 9<>"\$\{lock\}"/);
});

test("ship scripts take brave.lock (no concurrent CDP steal)", () => {
  for (const name of [
    "post-twitter.sh",
    "fetch-twitter-pulse.sh",
    "fetch-twitter-status.sh",
  ]) {
    const src = fs.readFileSync(
      fileURLToPath(new URL(`./${name}`, import.meta.url)),
      "utf8"
    );
    assert.match(src, /twitter_brave_acquire_lock/, name);
    assert.match(src, /twitter_brave_ensure_display/, name);
    assert.match(src, /nohup "\$\{BROWSER_BIN\}"[\s\S]*?9>&- &/, `${name} must not pass the lock to Brave`);
    assert.match(
      src,
      /twitter_brave_port_free|twitter_brave_cdp_ready|twitter_brave_pick_cdp_port/,
      name
    );
    assert.equal(
      /CDP_PORT="\$\{ITCY_TWITTER_CDP_PORT:-9224\}"/.test(src),
      false,
      `${name} must not hard-bind stale :9224`
    );
  }
  const postSh = fs.readFileSync(
    fileURLToPath(new URL("./post-twitter.sh", import.meta.url)),
    "utf8"
  );
  assert.match(postSh, /timeout --signal=TERM/);
});

test("a surviving browser cannot retain the shell's Brave lock", async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "itcy-brave-lock-test-"));
  const lockHelper = fileURLToPath(new URL("./lib/twitter-brave-lock.sh", import.meta.url));
  const child = spawn("bash", ["-c", `
    . "$1"
    twitter_brave_acquire_lock "$2" 2 || exit 1
    sleep 30 9>&- </dev/null >/dev/null 2>&1 &
    echo "$!"
  `, "bash", lockHelper, dir], { stdio: ["ignore", "pipe", "pipe"] });
  let output = "";
  let errors = "";
  child.stdout.on("data", (data) => { output += data; });
  child.stderr.on("data", (data) => { errors += data; });
  let browserPid;
  try {
    const code = await new Promise((resolve, reject) => {
      child.on("error", reject);
      child.on("close", resolve);
    });
    assert.equal(code, 0, errors);
    browserPid = Number(output.trim());
    assert.ok(Number.isInteger(browserPid) && browserPid > 0);
    process.kill(browserPid, 0);
    const probe = spawnSync("flock", ["-n", path.join(dir, "brave.lock"), "true"]);
    assert.equal(probe.status, 0, probe.stderr?.toString());
  } finally {
    if (browserPid) process.kill(browserPid, "SIGTERM");
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("statusFromHref keeps /i/ as handle i", () => {
  const s = statusFromHref("/i/status/2090577804115021919");
  assert.equal(s.handle, "i");
  assert.equal(s.id, "2090577804115021919");
});

test("asOurPostedStatus accepts toast short link as ours", () => {
  const ours = asOurPostedStatus(
    statusFromHref("https://x.com/i/status/2090577804115021919")
  );
  assert.equal(ours.handle, "interchouette");
  assert.equal(
    ours.url,
    "https://x.com/Interchouette/status/2090577804115021919"
  );
});

test("stripQuotedStatusUrl drops only the cited id line", () => {
  const text = [
    "📜 Rust GUI just got a GPU-powered upgrade.",
    "",
    "#Rust #GUI #OpenSource",
    "",
    "https://x.com/milonspace/status/2089661151529574481",
  ].join("\n");
  const out = stripQuotedStatusUrl(text, "2089661151529574481");
  assert.ok(out.includes("Rust GUI"));
  assert.ok(!out.includes("2089661151529574481"));
});

test("pickLatestOwnPost takes newest non-pinned own card", () => {
  const before = "2090000000000000000";
  const ours = "2091000000000000000";
  const cited = "2089661151529574481";
  const found = pickLatestOwnPost(
    {
      toast: null,
      articles: [
        {
          pinned: true,
          snippet: "Pinned old thing",
          statusHrefs: ["/Interchouette/status/100"],
        },
        {
          pinned: false,
          snippet: "whatever X rendered",
          statusHrefs: [
            `/milonspace/status/${cited}`,
            `/Interchouette/status/${ours}`,
          ],
        },
        {
          pinned: false,
          snippet: "older",
          statusHrefs: [`/Interchouette/status/${before}`],
        },
      ],
    },
    [cited],
    before
  );
  assert.equal(found.id, ours);
});

test("newest baseline includes replies after their older root in DOM order", () => {
  const scan = {
    articles: [
      { statusHrefs: ["/Interchouette/status/2125586638105362678"] },
      { statusHrefs: ["/Interchouette/status/2125586702689284353"] },
    ],
  };
  assert.equal(pickLatestOwnPost(scan, [], "").id, "2125586702689284353");
});

test("Relate root resolution cannot select Cisco reply or unrelated newer posts", () => {
  const root = "The new Relate arrives in Rust 🦀, giving AI agents sub-millisecond reads that feel less like querying and more like remembering context. 🤖";
  const scan = {
    toast: null,
    articles: [
      { text: "No downtime means less frantic maintenance on Monday morning. 👀",
        statusHrefs: ["/Interchouette/status/2125586702689284353"] },
      { text: root, statusHrefs: ["/Interchouette/status/2125592539680174343"] },
      { text: "An unrelated new post.", statusHrefs: ["/Interchouette/status/2125604580897804462"] },
    ],
  };
  assert.equal(
    pickLatestOwnPost(scan, [], "2125586638105362678", root).id,
    "2125592539680174343"
  );
  assert.equal(pickLatestOwnPost(scan, [], "", "Missing tweet."), null);
});

test("posted text matching tolerates URL cards but never a missing prose sentence", () => {
  const prose = "A complete reply.\n\n#Rust";
  assert.ok(postedTextMatches(prose, `${prose}\n\nhttps://example.com/article`));
  assert.ok(postedTextMatches(`${prose}\n\nhttps://t.co/123`, `${prose}\n\nhttps://example.com/article`));
  assert.equal(postedTextMatches("A complete", prose), false);
});

test("Carbon root resolves when X capitalizes a mentioned handle", () => {
  const before = "2126306844582809803";
  const id = "2126310551483490365";
  const approved = "Wow, @google really mogged with Carbon, no, not the Gemini model, I mean the C++ successor language. 🦉\n\nBuilders have been waiting for a standard that doesn't need as many patches to feel like modern code. ⚙️";
  const rendered = approved.replace("@google", "@Google");
  const scan = { articles: [{ text: rendered, statusHrefs: [`/Interchouette/status/${id}`] }] };
  assert.equal(pickLatestOwnPost(scan, [], before, approved).id, id);
  assert.equal(postedTextMatches(rendered.replace("Builders", "builders"), approved), false);
  assert.equal(postedTextMatches(rendered.replace("@Google", "@Other"), approved), false);
  assert.equal(postedTextMatches(rendered.replace("patches", "changes"), approved), false);
});

test("Relate reply under Cisco cannot be confirmed as a successful Relate thread", () => {
  const scan = {
    articles: [
      { statusHrefs: ["/Interchouette/status/2125586638105362678"] },
      { statusHrefs: ["/Interchouette/status/2125586702689284353"] },
      { statusHrefs: ["/Interchouette/status/2125592580473651283"] },
    ],
  };
  assert.equal(replyHasParent(scan, "2125592580473651283", "2125592539680174343"), false);
  assert.equal(replyHasParent(scan, "2125592580473651283", "2125586702689284353"), true);
  assert.equal(replyHasParent({ articles: [scan.articles[2]] }, "2125592580473651283", "2125592539680174343"), false);
  const repaired = {
    articles: [
      { statusHrefs: ["/Interchouette/status/2125592539680174343"] },
      scan.articles[2],
    ],
  };
  assert.equal(replyHasParent(repaired, "2125592580473651283", "2125592539680174343"), true);
});

test("standalone reply recognizes another author's parent and requires the immediate parent", () => {
  const parent = { statusHrefs: ["/sidequestforevr/status/2129323336455077978"] };
  const own = { statusHrefs: ["/Interchouette/status/2129575769030697016"] };
  assert.equal(replyHasParent({ articles: [parent, own] }, "2129575769030697016", "2129323336455077978"), true);
  assert.equal(replyHasParent({ articles: [parent, own] }, "2129575769030697016", "123"), false);
  const other = { statusHrefs: ["/someone/status/999"] };
  assert.equal(replyHasParent({ articles: [parent, other, own] }, "2129575769030697016", "2129323336455077978"), false);
  assert.equal(replyHasParent({ articles: [parent, { statusHrefs: ["/someone/status/2129575769030697016"] }] }, "2129575769030697016", "2129323336455077978"), false);
});

test("pickLatestOwnPost refuses old timeline when Post did not create a newer id", () => {
  const before = "2091000000000000000";
  const found = pickLatestOwnPost(
    {
      toast: null,
      articles: [
        {
          pinned: false,
          snippet: "still the previous top tweet",
          statusHrefs: [`/Interchouette/status/${before}`],
        },
      ],
    },
    [],
    before
  );
  assert.equal(found, null);
});

test("pickLatestOwnPost uses toast when present and newer", () => {
  const before = "2090000000000000000";
  const ours = "2092000000000000000";
  const found = pickLatestOwnPost(
    { toast: `/i/status/${ours}`, articles: [] },
    [],
    before
  );
  assert.equal(found.id, ours);
  assert.equal(found.handle, "interchouette");
});

test("resolvePostedStatus prefers clickPost toast over empty/stale profile", () => {
  // Regression: post-twitter used to navigate to profile before reading toast,
  // then fail with "no newer own tweet" even though Post succeeded.
  const before = "2090601395795718223";
  const ours = "2090700000000000001";
  const cited = "2089199040403820928";
  const found = resolvePostedStatus({
    toastHref: `/i/status/${ours}`,
    scan: {
      toast: null,
      articles: [
        {
          pinned: false,
          snippet: "old GPU tweet still on top of stale DOM",
          statusHrefs: [`/Interchouette/status/${before}`],
        },
      ],
    },
    excludeIds: [cited],
    beforeId: before,
  });
  assert.equal(found.id, ours);
  assert.equal(found.via, "toast");
  assert.ok(statusIdNewer(found.id, before));
});

test("resolvePostedStatus root then reply: reply must be newer than parent", () => {
  const root = "2090700000000000001";
  const reply = "2090700000000000002";
  const cited = "2089199040403820928";
  const replyFound = resolvePostedStatus({
    toastHref: `/i/status/${reply}`,
    scan: { toast: null, articles: [] },
    excludeIds: [cited, root],
    beforeId: root,
  });
  assert.equal(replyFound.id, reply);
  assert.equal(replyFound.via, "toast");
  assert.ok(statusIdNewer(replyFound.id, root));
});

test("resolvePostedStatus falls back to profile when toast missing", () => {
  const before = "2090000000000000000";
  const ours = "2091000000000000000";
  const found = resolvePostedStatus({
    toastHref: null,
    scan: {
      toast: null,
      articles: [
        {
          pinned: false,
          snippet: "new",
          statusHrefs: [`/Interchouette/status/${ours}`],
        },
      ],
    },
    excludeIds: [],
    beforeId: before,
  });
  assert.equal(found.id, ours);
  assert.equal(found.via, "profile");
});

test("stale DISPLAY is replaced with a live owned X socket", async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "itcy-x11-"));
  const fakeBin = fs.mkdtempSync(path.join(os.tmpdir(), "itcy-xdpy-"));
  const helper = fileURLToPath(new URL("./lib/twitter-brave-display.sh", import.meta.url));
  const servers = [];
  try {
    fs.writeFileSync(
      path.join(fakeBin, "xdpyinfo"),
      `#!/bin/sh
case "\${DISPLAY}" in
  :12|:12.0) exit 0 ;;
  *) exit 1 ;;
esac
`,
      { mode: 0o755 }
    );
    servers.push(await listenUnix(path.join(dir, "X11")));
    servers.push(await listenUnix(path.join(dir, "X12")));
    const child = spawnSync(
      "bash",
      [
        "-c",
        `. "$1"
         twitter_brave_ensure_display
         printf '%s' "$DISPLAY"`,
        "bash",
        helper,
      ],
      {
        encoding: "utf8",
        env: {
          ...process.env,
          PATH: `${fakeBin}:${process.env.PATH}`,
          DISPLAY: ":11.0",
          ITCY_X11_UNIX_DIR: dir,
          ITCY_TWITTER_HEADLESS: "0",
          HEADLESS: "0",
        },
      }
    );
    assert.equal(child.status, 0, child.stderr);
    assert.equal(child.stdout, ":12");
    assert.match(child.stderr, /DISPLAY=:11\.0 is not usable; using :12/);
  } finally {
    for (const server of servers) {
      server.close();
    }
    fs.rmSync(dir, { recursive: true, force: true });
    fs.rmSync(fakeBin, { recursive: true, force: true });
  }
});

test("headed Brave refuses when no owned X display is live", () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "itcy-x11-empty-"));
  const helper = fileURLToPath(new URL("./lib/twitter-brave-display.sh", import.meta.url));
  try {
    const child = spawnSync(
      "bash",
      ["-c", `. "$1"; twitter_brave_ensure_display`, "bash", helper],
      {
        encoding: "utf8",
        env: {
          ...process.env,
          DISPLAY: ":11.0",
          ITCY_X11_UNIX_DIR: dir,
          HEADLESS: "0",
        },
      }
    );
    assert.notEqual(child.status, 0);
    assert.match(child.stderr, /no live X display for headed Brave/);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("resolvePostedStatus ignores toast that is not newer than beforeId", () => {
  const before = "2091000000000000000";
  const found = resolvePostedStatus({
    toastHref: `/i/status/${before}`,
    scan: { toast: null, articles: [] },
    excludeIds: [],
    beforeId: before,
  });
  assert.equal(found, null);
});

function listenUnix(socketPath) {
  return new Promise((resolve, reject) => {
    const server = net.createServer();
    server.once("error", reject);
    server.listen(socketPath, () => resolve(server));
  });
}
