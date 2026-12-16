import { defineConfig, devices, type Project } from "@playwright/test";

const PORT = 1430;
// One address for every run, so a second server on the port fails to start
// instead of quietly binding the other IP version and serving another app.
const HOST = "127.0.0.1";
const APP_URL = `http://${HOST}:${PORT}/tests/ui/app.html`;
const VIEWPORT = { width: 1280, height: 800 };
// Playwright's WebKit poses as Safari on a Mac; the app runs in WebKitGTK, which says Linux.
const WEBKITGTK_USER_AGENT =
  "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15";

const browsers: Project[] = [
  { name: "chromium", use: { ...devices["Desktop Chrome"], viewport: VIEWPORT } },
  { name: "webkit", use: { browserName: "webkit", viewport: VIEWPORT, userAgent: WEBKITGTK_USER_AGENT } },
];

// Chromium alone by default: Playwright's WebKit needs Ubuntu's libraries (see docs/development.md).
const chosen = (process.env.UI_TEST_BROWSERS ?? "chromium").split(",");
const unknown = chosen.filter((name) => !browsers.some((browser) => browser.name === name));
if (unknown.length > 0) throw new Error(`UI_TEST_BROWSERS names unknown browsers: ${unknown.join(", ")}`);

// Each choice of browsers builds and writes into its own folders, so a Chromium run on the host
// and a WebKit run in its container can share a checkout at once.
const RUN_NAME = chosen.join("-");
const BUILD_DIR = `dist-ui-tests/${RUN_NAME}`;

export default defineConfig({
  testDir: "tests/ui",
  fullyParallel: true,
  // Each worker is a browser. GitHub's 2-core machines would get one by
  // default; tests mostly wait, so three fit. Four locally keeps a laptop cool.
  workers: process.env.CI ? 3 : 4,
  use: { baseURL: APP_URL, trace: "retain-on-failure" },
  outputDir: `test-results/${RUN_NAME}`,
  projects: browsers.filter((browser) => chosen.includes(browser.name ?? "")),
  webServer: {
    command: `pnpm exec vite build --config vite.ui-tests.config.ts --outDir ${BUILD_DIR} --logLevel error && pnpm exec vite preview --config vite.ui-tests.config.ts --outDir ${BUILD_DIR} --host ${HOST} --port ${PORT} --strictPort`,
    url: APP_URL,
    // Building comes first.
    timeout: 180_000,
  },
});
