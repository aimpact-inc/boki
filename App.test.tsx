import { expect, open, test } from "nsh/test";

test("desktop workbench renders Corgi header and ToolGate approval bar", async () => {
  const app = await open(".", {
    width: 1280,
    height: 820,
    colorScheme: "light",
    platform: "macos",
  });
  await app.waitFor("id:desktop-shell");
  await app.waitFor("id:boki-corgi-header");
  expect(app.texts()).toContain("Needs your decision");
  expect(app.texts()).toContain("Host · 0 TCP ports");
});

test("mobile shell enforces reconciliation gate and omits AlwaysAllow", async () => {
  const app = await open(".", {
    width: 390,
    height: 844,
    colorScheme: "dark",
    reducedMotion: true,
    platform: "ios",
  });
  await app.waitFor("id:mobile-shell");
  expect(app.texts()).not.toContain("Always allow (Desktop)");
  await app.type("id:mobile-tunnel-input", "https://my-boki.example");
  await app.press("id:mobile-pair-connect-btn");
  await app.waitFor("id:mobile-reconcile-banner");
  expect(await app.enabled("id:mobile-approve-once")).toBe(false);
});
