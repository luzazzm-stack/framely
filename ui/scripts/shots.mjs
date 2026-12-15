// Screenshots of the mock dev build. Usage: node scripts/shots.mjs [baseUrl]
// Needs `npm run dev` running. Uses the installed Chrome via playwright-core.
import { chromium } from 'playwright-core';
import { mkdirSync, existsSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const base = process.argv[2] ?? 'http://127.0.0.1:1420/';
const out = join(dirname(fileURLToPath(import.meta.url)), '..', 'shots');
mkdirSync(out, { recursive: true });

const chromePaths = [
  'C:/Program Files/Google/Chrome/Application/chrome.exe',
  'C:/Program Files (x86)/Google/Chrome/Application/chrome.exe',
];
const executablePath = chromePaths.find((p) => existsSync(p));
const browser = await chromium.launch({ headless: true, executablePath });
const ctx = await browser.newContext({ viewport: { width: 1280, height: 960 } });
const files = [];
const shot = async (page, name, height = 960) => {
  const file = join(out, name);
  await page.setViewportSize({ width: 1280, height });
  await page.waitForTimeout(150);
  await page.screenshot({ path: file });
  files.push(file);
};
const errors = [];
const watch = (page) => {
  page.on('pageerror', (e) => errors.push(String(e)));
  page.on('console', (m) => m.type() === 'error' && errors.push(m.text()));
};

// Setup
{
  const page = await ctx.newPage();
  watch(page);
  await page.goto(base);
  await page.getByRole('button', { name: 'Start setup' }).click();
  await page.waitForFunction(() => {
    const b = document.querySelector('[role=progressbar][aria-label="Downloading the video engine"]');
    return b && Number(b.getAttribute('aria-valuenow')) >= 60;
  }, null, { timeout: 30000 });
  await shot(page, 'setup.png');
  await page.close();
}

// Models, with one download running
{
  const page = await ctx.newPage();
  watch(page);
  await page.goto(base + '?installed=1#/models');
  await page.locator('article.model-card').nth(7).waitFor();
  await page.getByRole('article', { name: 'Wan 2.2 A14B Text to Video' }).getByRole('button', { name: 'Install' }).click();
  await page.waitForTimeout(2500);
  console.log('model cards:', await page.locator('article.model-card').count(), 'badges:', await page.locator('.model-card .badge').count());
  await shot(page, 'models.png', 1500);
  // Gallery / downloads / settings extras
  await page.goto(base + '?installed=1#/downloads');
  await page.waitForTimeout(400);
  await shot(page, 'downloads.png');
  await page.close();
}

// Create, with a job running
{
  const page = await ctx.newPage();
  watch(page);
  await page.goto(base + '?installed=1#/create');
  await page.locator('#prompt').fill('Slow drone shot over a misty mountain village at sunrise, prayer flags moving in the wind.');
  const gen = page.getByRole('button', { name: /^Generate/ });
  await gen.waitFor();
  await page.waitForFunction(() => {
    const b = [...document.querySelectorAll('button')].find((x) => x.textContent?.startsWith('Generate'));
    return b && !b.disabled;
  }, null, { timeout: 15000 });
  await gen.click();
  await page.waitForFunction(() => {
    const b = document.querySelector('[role=progressbar][aria-label="Video progress"]');
    return b && Number(b.getAttribute('aria-valuenow')) >= 48;
  }, null, { timeout: 30000 });
  await shot(page, 'create.png');
  await page.close();
}

// Gallery and settings (extra)
{
  const page = await ctx.newPage();
  watch(page);
  await page.goto(base + '?installed=1#/gallery');
  await page.locator('.gal-card').first().waitFor();
  await shot(page, 'gallery.png', 760);
  await page.goto(base + '?installed=1#/settings');
  await page.waitForTimeout(400);
  await shot(page, 'settings.png');
  await page.close();
}

await browser.close();
console.log(files.join('\n'));
console.log('console/page errors:', errors.length ? errors : 'none');
