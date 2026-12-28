import { expect, test, type Page } from '@playwright/test';
import { launch, signIn, start } from './fixture';

const video = (page: Page) => page.locator('.player video');
const width = (page: Page) => video(page).evaluate((v: HTMLVideoElement) => v.videoWidth);
const position = async (page: Page) => Number(await page.getByLabel('Time', { exact: true }).inputValue());

async function open(page: Page, time: number) {
  const value = await page.evaluate(seconds => {
    const date = new Date(seconds * 1000);
    return new Date(date.getTime() - date.getTimezoneOffset() * 60000).toISOString().slice(0, 19);
  }, time);
  await page.getByLabel('Date and time').fill(value);
  await page.getByRole('button', { name: 'Go' }).click();
}

for (const mobile of [false, true]) {
  // @REQ-REC-008
  test(`recordings play, seek and cross gaps on ${mobile ? 'mobile' : 'desktop'}`, async ({}, info) => {
    test.setTimeout(90000);
    const fixture = await start('recordings_fixture');
    const browser = await launch(fixture.pin, mobile);
    try {
      const page = await browser.newPage();
      const errors: string[] = [];
      page.on('console', m => { if (m.type() === 'error') errors.push(m.text()); });
      page.on('pageerror', error => errors.push(error.message));
      await page.goto(fixture.origin);
      await signIn(page);
      await page.getByRole('button', { name: 'Recordings' }).click();

      // Opens at the newest footage.
      await expect.poll(() => width(page)).toBe(64);
      const rows: { start_time: number }[] = await page.evaluate(async () => (await fetch('/api/door/recordings')).json());
      const first = Math.min(...rows.map(row => row.start_time));
      await expect.poll(() => position(page)).toBeGreaterThanOrEqual(first + 81);
      expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
      await page.screenshot({ path: info.outputPath('recordings.png'), fullPage: true });

      // Across a segment boundary without a pause, then over the missing minute.
      await open(page, first + 8);
      await expect.poll(() => width(page)).toBe(32);
      await expect.poll(() => position(page), { timeout: 10000 }).toBeGreaterThanOrEqual(first + 12);
      expect(await video(page).evaluate((v: HTMLVideoElement) => v.buffered.length)).toBeLessThanOrEqual(2);
      await expect(page.getByRole('status')).toBeEmpty();
      await expect.poll(() => position(page), { timeout: 20000 }).toBeGreaterThanOrEqual(first + 80);
      await expect.poll(() => width(page)).toBe(64);
      await expect(page.getByRole('status')).toContainText('No footage for 60 s');
      await expect(page.getByRole('status')).toHaveText('No more footage in this hour.', { timeout: 20000 });

      // Seek back, pause, then seek into the gap.
      const slider = page.getByLabel('Time', { exact: true });
      await slider.fill(String(first + 3));
      await expect.poll(() => width(page)).toBe(32);
      await expect.poll(() => position(page)).toBeGreaterThanOrEqual(first + 4);
      await page.getByRole('button', { name: 'Pause' }).click();
      const resume = page.getByRole('button', { name: 'Play' });
      await expect(resume).toBeVisible();
      const current = () => video(page).evaluate((v: HTMLVideoElement) => v.currentTime);
      const held = await current();
      await page.waitForTimeout(1500);
      expect(await current()).toBe(held);
      await resume.click();
      await expect.poll(current).toBeGreaterThan(held);
      await slider.fill(String(first + 40));
      await expect(page.getByRole('status')).toContainText('No footage for 40 s');
      await expect.poll(() => width(page)).toBe(64);

      // An hour and a camera without footage are stated, not shown as failures.
      await page.getByRole('button', { name: 'Previous hour' }).click();
      await expect(page.getByText('No footage of door in this hour.')).toBeVisible();
      await page.getByLabel('Camera').selectOption('yard');
      await expect(page.getByText('No footage of yard in this hour.')).toBeVisible();
      await page.getByRole('button', { name: 'Latest' }).click();
      await expect(page.getByText('Nothing recorded on yard yet.')).toBeVisible();
      expect(errors).toEqual([]);
      expect(await page.evaluate(async () => [localStorage.length, sessionStorage.length, ...(await caches.keys())])).toEqual([0, 0]);

      // Footage that expires after listing is skipped like any other gap.
      await page.getByLabel('Camera').selectOption('door');
      await page.route(`**/recordings/${first}-*.mp4`, route => route.fulfill({ status: 404 }));
      await open(page, first + 2);
      await expect.poll(() => position(page), { timeout: 10000 }).toBeGreaterThanOrEqual(first + 11);
      await expect(page.getByRole('alert')).toHaveCount(0);

      // An ended session returns to sign in.
      await page.evaluate(() => fetch('/api/logout', { method: 'POST' }));
      await page.getByRole('button', { name: 'Previous hour' }).click();
      await expect(page.getByLabel('Username')).toBeVisible();
      await expect(page.locator('video')).toHaveCount(0);
    } finally {
      await browser.close();
      await fixture.stop();
    }
  });
}

// @REQ-REC-008 @REQ-REC-001
test('footage with a keyframe each minute plays, seeks and crosses the hour', async () => {
  test.setTimeout(120000);
  const fixture = await start('sparse_keyframes_fixture');
  const browser = await launch(fixture.pin, false);
  try {
    const page = await browser.newPage();
    await page.goto(fixture.origin);
    await signIn(page);
    await page.getByRole('button', { name: 'Recordings' }).click();
    await expect.poll(() => width(page)).toBe(32);
    const rows: { start_time: number }[] = await page.evaluate(async () => (await fetch('/api/door/recordings')).json());
    const first = Math.min(...rows.map(row => row.start_time));
    // The picture gets brighter with each frame after a keyframe, two a second.
    const error = () => video(page).evaluate((v: HTMLVideoElement, first) => {
      const canvas = new OffscreenCanvas(1, 1).getContext('2d')!;
      canvas.drawImage(v, 0, 0, 1, 1);
      const time = Number(document.querySelector<HTMLInputElement>('.strip input')!.value) - first;
      const expected = (40 + time % 60 * 2 - 16) * 255 / 219;
      return Math.abs(canvas.getImageData(0, 0, 1, 1).data[0] - expected);
    }, first);

    // The hour starts 50 seconds into the first minute, without a keyframe.
    await open(page, first + 52);
    // The newest footage may still be playing, so wait for the earlier time.
    await expect.poll(() => position(page), { timeout: 10000 }).toBeLessThan(first + 60);
    await expect.poll(() => position(page), { timeout: 10000 }).toBeGreaterThanOrEqual(first + 53);
    expect(await error()).toBeLessThan(12);
    await expect(page.getByRole('status')).toBeEmpty();

    // Fast enough to discard played footage while its successors still play.
    await open(page, first + 61);
    await expect.poll(() => position(page), { timeout: 10000 }).toBeGreaterThanOrEqual(first + 62);
    await video(page).evaluate((v: HTMLVideoElement) => { v.playbackRate = 8; });
    await expect.poll(() => position(page), { timeout: 40000 }).toBeGreaterThanOrEqual(first + 265);
    expect(await error()).toBeLessThan(25);
    // Over 200 seconds have played since the first loaded keyframe.
    expect(await video(page).evaluate((v: HTMLVideoElement) => v.currentTime - v.buffered.start(0))).toBeLessThan(150);
    await expect(page.getByRole('status')).toHaveText('No more footage in this hour.', { timeout: 20000 });
    await expect(page.getByRole('alert')).toHaveCount(0);

    // Without its keyframe, the rest of that minute is skipped, not shown broken.
    await page.route(`**/recordings/${first + 60}-*.mp4`, route => route.fulfill({ status: 404 }));
    await open(page, first + 85);
    await expect(page.getByRole('status')).toContainText('No footage for 35 s', { timeout: 10000 });
    await expect.poll(() => position(page), { timeout: 10000 }).toBeGreaterThanOrEqual(first + 121);
    expect(await error()).toBeLessThan(12);
  } finally {
    await browser.close();
    await fixture.stop();
  }
});
