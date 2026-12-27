import { expect, chromium, type Page } from '@playwright/test';
import { spawn } from 'node:child_process';
import { X509Certificate, createHash } from 'node:crypto';
import { createInterface } from 'node:readline';
import { once } from 'node:events';

// Test the installed Chrome decoder, pinning only this disposable fixture certificate.
export async function start(name = 'browser_fixture') {
  const child = spawn('cargo', ['test', '--release', '-p', 'corvette-nvr', '--test', 'serve',
    name, '--', '--ignored', '--nocapture'], { stdio: ['pipe', 'pipe', 'inherit'] });
  const closed = once(child, 'close');
  for await (const line of createInterface({ input: child.stdout })) {
    if (!line.startsWith('BROWSER ')) continue;
    const [, origin, pem] = line.split(' ');
    const key = new X509Certificate(Buffer.from(pem, 'base64')).publicKey;
    const pin = createHash('sha256').update(key.export({ type: 'spki', format: 'der' })).digest('base64');
    return { origin, pin, stop: async () => {
      child.stdin.end();
      expect((await closed)[0]).toBe(0);
    }};
  }
  throw Error('NVR fixture exited before startup');
}

export async function signIn(page: Page) {
  await page.getByLabel('Username').fill('guest');
  await page.getByLabel('Password').fill('separate viewer password');
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page.getByRole('heading', { name: 'Live view' })).toBeVisible();
}

export function launch(pin: string, mobile: boolean) {
  return chromium.launchPersistentContext('', { channel: 'chrome', args: [`--ignore-certificate-errors-spki-list=${pin}`],
        isMobile: mobile, hasTouch: mobile,
        viewport: mobile ? { width: 390, height: 844 } : { width: 1440, height: 900 } });
}
