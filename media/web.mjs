// Screenshots of the web client that the demo daemon serves, desktop and phone, dark and light.
// Run by record.sh: node web.mjs <base-url> <pairing-code> <session-id> <out-dir>
// Needs MEDIA_NODE (the folder holding node_modules/playwright-core) and CHROME (a Chromium).
import { createRequire } from "node:module";

const { chromium } = createRequire(`${process.env.MEDIA_NODE}/`)("playwright-core");
const [base, code, session, out] = process.argv.slice(2);

const viewports = {
  desktop: { viewport: { width: 1440, height: 900 }, deviceScaleFactor: 2 },
  phone: { viewport: { width: 390, height: 844 }, deviceScaleFactor: 3, isMobile: true, hasTouch: true },
};

// Each shot: a page, what must be on it before the picture is taken.
const shots = [
  { name: "overview", path: "/", ready: ".qr" },
  { name: "sessions", path: "/sessions", ready: ".ses" },
  { name: "session", path: `/session?s=${session}`, ready: ".turn" },
  { name: "system", path: "/systeme", ready: ".host" },
];

const browser = await chromium.launch({ executablePath: process.env.CHROME });
const pairing = await browser.newContext({ locale: "en-US" });
const first = await pairing.newPage();
await first.goto(`${base}/pair#${code}`);
await first.waitForURL(`${base}/`);
const state = await pairing.storageState();
await pairing.close();

for (const [device, options] of Object.entries(viewports)) {
  for (const scheme of ["dark", "light"]) {
    const context = await browser.newContext({
      ...options,
      colorScheme: scheme,
      reducedMotion: "reduce",
      locale: "en-US",
      timezoneId: "UTC",
      storageState: state,
    });
    const page = await context.newPage();
    // `tmrw --bg` prints a short id; the page wants the full one.
    await page.goto(base + "/");
    const full = await page.evaluate(async (short) => {
      const snapshot = await (await fetch("/api/snapshot")).json();
      return JSON.stringify(snapshot).match(new RegExp(`"(${short}[0-9a-f-]*)"`))?.[1] ?? short;
    }, session);
    shots.find((shot) => shot.name === "session").path = `/session?s=${full}`;
    for (const shot of shots) {
      await page.goto(base + shot.path);
      await page.waitForSelector(shot.ready).catch(async (error) => {
        await page.screenshot({ path: `${process.env.MEDIA_DEBUG ?? out}/failed-${shot.name}.png` });
        throw error;
      });
      // Fonts, the last deltas of the stream, the end of any transition.
      await page.evaluate(() => document.fonts.ready);
      await page.waitForTimeout(1200);
      const file = `${out}/web-${shot.name}-${device}-${scheme}.png`;
      await page.screenshot({ path: file, caret: "hide", animations: "disabled" });
      console.log(file);
    }
    await context.close();
  }
}
await browser.close();
