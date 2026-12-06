// Copyright (c) 2026 Interchouette-ITC
// SPDX-License-Identifier: BUSL-1.1

import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { createServer } from 'node:http';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

test('public fetch rejects HTTP 401 instead of returning an error page', {
  skip: !process.env.PLAYWRIGHT_REQUIRE_FROM || !process.env.ITCY_BROWSER_EXECUTABLE,
}, async () => {
  const server = createServer((request, response) => {
    response.writeHead(request.url === '/denied' ? 401 : 200, { 'Content-Type': 'text/html' });
    response.end(request.url === '/denied' ? '<html><body>Unauthorized</body></html>' : '<html><body>Article text</body></html>');
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const script = fileURLToPath(new URL('./fetch-public-page.mjs', import.meta.url));
  const base = `http://127.0.0.1:${server.address().port}`;
  const run = (path) => new Promise((resolve, reject) => {
    const child = spawn(process.execPath, [script, `${base}${path}`], { env: process.env });
    let stdout = '';
    let stderr = '';
    child.stdout.on('data', (data) => { stdout += data; });
    child.stderr.on('data', (data) => { stderr += data; });
    child.on('error', reject);
    child.on('close', (code) => resolve({ code, stdout, stderr }));
  });
  try {
    const denied = await run('/denied');
    assert.notEqual(denied.code, 0);
    assert.match(denied.stderr, /HTTP 401/);
    assert.equal(denied.stdout, '');
    const ok = await run('/ok');
    assert.equal(ok.code, 0, ok.stderr);
    assert.match(ok.stdout, /Article text/);
  } finally {
    await new Promise((resolve, reject) => server.close((error) => error ? reject(error) : resolve()));
  }
});
