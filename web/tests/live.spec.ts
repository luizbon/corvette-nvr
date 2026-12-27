import { expect, test, request, type Page, type WebSocket } from '@playwright/test';
import { launch, signIn, start } from './fixture';

async function playing(page: Page, count: number) {
  const tiles = page.locator('video');
  await expect(tiles).toHaveCount(count);
  await expect.poll(() => tiles.evaluateAll(nodes => nodes.every(v =>
    v instanceof HTMLVideoElement && v.videoWidth === 32 && !v.paused && v.getVideoPlaybackQuality().totalVideoFrames >= 2
  )), { timeout: 10000 }).toBe(true);
}

// Delay a parsed snapshot, even if the request is subsequently cancelled.
async function pauseSnapshot(page: Page) {
  return page.evaluateHandle(() => new Promise<() => void>(ready => {
    const original = window.fetch;
    window.fetch = async (...args) => {
      const reply = await original(...args);
      if (args[0] === '/api/live-view') {
        window.fetch = original;
        const snapshot = await reply.json();
        reply.json = () => new Promise(resolve => ready(() => resolve(snapshot)));
      }
      return reply;
    };
    window.dispatchEvent(new Event('pageshow'));
  }));
}

for (const mobile of [false, true]) {
  // @REQ-UI-003 @REQ-STR-002 @REQ-SEC-006
  test(`embedded live dashboard on ${mobile ? 'mobile' : 'desktop'}`, async () => {
    test.setTimeout(60000);
    const fixture = await start();
    const browser = await launch(fixture.pin, mobile);
    try {
      const page = await browser.newPage();
      await page.clock.install();
      const errors: string[] = [];
      page.on('console', m => { if (m.type() === 'error') errors.push(m.text()); });
      page.on('pageerror', err => errors.push(err.message));
      // A reload discards the previous JS context. Count individual sockets even on the same URL.
      const streams = new Map<WebSocket, string>();
      page.on('framenavigated', frame => {
        if (frame === page.mainFrame()) streams.clear();
      });
      const onlyStream = (camera: string) =>
        expect.poll(() => [...streams.values()]).toEqual([`/api/live/${camera}/mse`]);
      const opened: string[] = [];
      page.on('websocket', ws => {
        const path = new URL(ws.url()).pathname;
        opened.push(path);
        streams.set(ws, path);
        ws.on('close', () => streams.delete(ws));
      });
      const cdp = await page.context().newCDPSession(page);
      await cdp.send('Emulation.setHardwareConcurrencyOverride', { hardwareConcurrency: 4 });
      const response = await page.goto(fixture.origin);
      expect(response?.status()).toBe(200);
      const headers = response!.headers();
      expect(headers['x-frame-options']).toBe('DENY');
      expect(headers['x-content-type-options']).toBe('nosniff');
      expect(headers['content-security-policy']).toContain("default-src 'none'");
      expect(headers['content-security-policy']).not.toContain('unsafe');
      await page.evaluate(() => navigator.serviceWorker.ready.then(() => true));
      await expect.poll(async () => (await cdp.send('Page.getInstallabilityErrors')).installabilityErrors).toEqual([]);
      await expect(page.locator('video')).toHaveCount(0);
      await signIn(page);
      await playing(page, 2);
      await expect(page.getByText('private', {exact:true})).toHaveCount(0);
      expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
      await page.getByRole('button', { name: 'Favorite door' }).click();
      await page.getByRole('button', { name: 'Favorites' }).click();
      await playing(page, 1);
      await onlyStream('door');
      await page.getByRole('button', { name: 'All cameras' }).click();
      await playing(page, 2);
      await page.getByRole('button', { name: 'Focus yard' }).click();
      await playing(page, 1);
      await onlyStream('yard');
      await page.getByRole('button', { name: 'Back to grid' }).click();
      await playing(page, 2);
      expect(opened.sort()).toEqual(['door','door','yard','yard'].map(id => `/api/live/${id}/mse`));
      await page.reload();
      await page.getByRole('button', { name: 'Favorites' }).click();
      await playing(page, 1);
      await onlyStream('door');
      await expect(page.getByRole('button', { name: 'Favorite door' })).toHaveAttribute('aria-pressed', 'true');
      if (!mobile) {
        await cdp.send('Emulation.setHardwareConcurrencyOverride', { hardwareConcurrency: 2 });
        await page.reload();
        await playing(page, 1);
        await onlyStream('door');
        await page.getByRole('button', {name:'Next cameras'}).click();
        await playing(page, 1);
        await onlyStream('yard');
        await page.getByRole('button', {name:'Previous cameras'}).click();
        await playing(page, 1);
        await onlyStream('door');
      }
      // Hold an authenticated refresh across sign-out, then run past both
      // the admission poll and player retry deadlines without a reload.
      const pending = await pauseSnapshot(page);
      const attempts = opened.length;
      const requests: string[] = [];
      page.on('request', req => {
        const path = new URL(req.url()).pathname;
        if (path === '/session' || path.startsWith('/api/')) requests.push(`${req.method()} ${path}`);
      });
      await page.getByRole('button', { name: 'Sign out' }).click();
      await expect(page.getByLabel('Username')).toBeVisible();
      await expect.poll(() => streams.size).toBe(0);
      await pending.evaluate(resume => resume());
      await page.clock.runFor(15000);
      expect(opened).toHaveLength(attempts);
      expect(requests).toEqual(['POST /api/logout']);
      await page.reload();
      await expect(page.getByLabel('Username')).toBeVisible();
      await expect(page.locator('video')).toHaveCount(0);
      expect(await page.evaluate(async () => [localStorage.length, sessionStorage.length, ...(await caches.keys())])).toEqual([0, 0]);
      expect(errors).toEqual([]);
    } finally {
      await browser.close();
      await fixture.stop();
    }
  });

  // @REQ-UI-009 @REQ-ING-006
  test(`Live privacy on ${mobile ? 'mobile' : 'desktop'}`, async () => {
    test.setTimeout(60000);
    const fixture = await start();
    const browser = await launch(fixture.pin, mobile);
    const admin = await request.newContext({ baseURL: fixture.origin, ignoreHTTPSErrors: true });
    try {
      expect((await admin.post('/api/login', {data:{user:'admin',password:'local-fixture credential'}})).ok()).toBeTruthy();
      async function hold(on: boolean) {
        const reply = await admin.fetch('/api/door/privacy', {method: on ? 'PUT' : 'DELETE'});
        expect(reply.status()).toBe(204);
      }
      await hold(true);
      const page = await browser.newPage();
      const opened: string[] = [];
      page.on('websocket', socket => opened.push(new URL(socket.url()).pathname));
      await page.goto(fixture.origin);
      await signIn(page);
      await playing(page, 1);
      expect(opened).toEqual(['/api/live/yard/mse']);
      const yard = await page.locator('video').getAttribute('src');
      await hold(false);
      await playing(page, 2);
      await expect(page.locator('article strong')).toHaveText(['door', 'yard']);
      await page.getByLabel('Favorite door').click();
      await expect(page.getByLabel('Favorite door')).toHaveAttribute('aria-pressed','true');
      const other = await browser.newPage();
      await other.goto(fixture.origin);
      await other.getByRole('button', {name:'Favorites'}).click();
      await playing(other, 1);
      await other.getByLabel('Focus door').click();
      const old = await other.locator('video').elementHandle();
      await hold(true);
      await expect(other.locator('video')).toHaveCount(0);
      await expect(other.getByRole('button', {name:'Favorites'})).toHaveAttribute('aria-pressed','true');
      await expect.poll(() => old!.evaluate(v => v.getAttribute('src'))).toBeNull();
      await playing(page, 1);
      expect(await page.locator('video').getAttribute('src')).toBe(yard);
      await page.getByLabel('Focus yard').click();
      await hold(false);
      await playing(other, 1);
      await expect(other.getByLabel('Focus door')).toBeVisible();
      await expect(other.getByLabel('Favorite door')).toHaveAttribute('aria-pressed','true');
      await expect(page.getByLabel('Exit focus')).toBeVisible();
      expect(opened).toEqual(['/api/live/yard/mse','/api/live/door/mse']);
      await page.getByLabel('Exit focus').click();
      await playing(page, 2);

      // If both transitions happen during a poll, the new admission must
      // replace the player even though the camera list didn't change.
      const first = await page.locator('video').first().elementHandle();
      const paused = await pauseSnapshot(page);
      await hold(true);
      await hold(false);
      await paused.evaluate(resume => resume());
      await expect.poll(() => first!.evaluate(v => v.isConnected)).toBe(false);
      await playing(page, 2);
      expect(await page.locator('video').last().getAttribute('src')).toBe(yard);

      const stale = await pauseSnapshot(page);
      await page.evaluate(() => window.dispatchEvent(new Event('pagehide')));
      await expect(page.locator('video')).toHaveCount(0);
      await hold(true);
      await page.evaluate(() => window.dispatchEvent(new Event('pageshow')));
      await playing(page, 1);
      const before = opened.length;
      await stale.evaluate(resume => resume());
      await page.waitForResponse('**/api/live-view');
      expect(opened).toHaveLength(before);
      await expect(page.locator('article strong')).toHaveText(['yard']);
    } finally {
      await admin.dispose();
      await browser.close();
      await fixture.stop();
    }
  });
}

// @REQ-STR-002 @REQ-UI-009
test('Live catches up forward and replaces only a silent socket', async () => {
  test.setTimeout(90000);
  const fixture = await start();
  const browser = await launch(fixture.pin, false);
  try {
    const page = await browser.newPage();
    let silent = false;
    let connections = 0;
    await page.routeWebSocket('**/door/mse', socket => {
      const server = socket.connectToServer();
      const first = ++connections === 1;
      server.onMessage(data => { if (!first || !silent) socket.send(data); });
    });
    await page.goto(fixture.origin);
    await signIn(page);
    await playing(page, 2);
    const door = page.locator('video').first();
    const yard = page.locator('video').last();
    const intact = await yard.getAttribute('src');
    const initial = await door.getAttribute('src');
    // Accumulate a real contiguous buffer, with older frames still retained.
    await expect.poll(() => door.evaluate((v: HTMLVideoElement) => v.currentTime - v.buffered.start(0))).toBeGreaterThan(1);
    const paused = await door.evaluate((v: HTMLVideoElement) => { v.pause(); return v.currentTime; });
    await expect.poll(() => door.evaluate((v: HTMLVideoElement) => v.currentTime), {timeout:10000}).not.toBe(paused);
    expect(await door.evaluate((v: HTMLVideoElement) => v.currentTime)).toBeGreaterThan(paused);
    await door.evaluate((v: HTMLVideoElement) => v.play());
    expect(await door.getAttribute('src')).toBe(initial);
    silent = true;
    await expect(page.locator('.badge').first()).toHaveText('Stream down', {timeout:22000});
    await expect(page.locator('article strong')).toHaveText(['door', 'yard']);
    await expect.poll(() => connections, {timeout:22000}).toBe(2);
    await playing(page, 2);
    const fresh = await door.evaluate((v: HTMLVideoElement) => v.currentTime);
    await expect.poll(() => door.evaluate((v: HTMLVideoElement) => v.currentTime)).toBeGreaterThan(fresh + 1);
    await expect(page.locator('.badge').first()).toHaveText('Live');
    expect(await door.getAttribute('src')).not.toBe(initial);
    expect(await yard.getAttribute('src')).toBe(intact);
    expect(connections).toBe(2);
  } finally {
    await browser.close();
    await fixture.stop();
  }
});
