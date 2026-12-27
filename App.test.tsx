import { type App, expect, open, test } from "nsh/test";

/** Turns on the owner's own address on the phone page, and copies the code it draws. */
async function pairingCode(app: App, address: string): Promise<string> {
  await app.press("id:desktop-remote-enable-switch");
  await app.waitFor("id:desktop-pairing-qr-card");
  await app.press("id:desktop-tunnel-address-add-btn");
  await app.type("id:desktop-remote-tunnel-input", address);
  await app.press("id:desktop-tunnel-save-btn");
  await app.waitFor("id:desktop-pairing-qr");
  expect(app.texts().join("\n")).not.toContain("byok-remote://");
  await app.press("id:desktop-copy-pairing-uri");
  await app.waitFor("Copied");
  const code = app.clipboard() ?? "";
  expect(code.startsWith("byok-remote://v1/pair?")).toBe(true);
  return code;
}

test("desktop workbench boots clean SQLite Main thread, saves provider, and pairs QR", async () => {
  const app = await open(".", {
    width: 1280,
    height: 820,
    colorScheme: "light",
    platform: "macos",
  });
  await app.waitFor("id:desktop-shell");
  await app.waitFor("id:boki-corgi-header");
  await app.waitFor("Main chat");
  await app.waitFor("Ready");
  expect(app.texts()).not.toContain("Phone access on");
  expect(app.texts().join("\n")).not.toContain("calendar.create_event");
  expect(app.texts().join("\n")).not.toContain(
    "Creates one calendar event for tomorrow at 09:00.",
  );

  await app.press("id:nav-settings");
  await app.press("id:nav-tab-providers");
  await app.waitFor("id:desktop-providers-panel");
  await app.press("id:desktop-provider-add-btn");
  await app.type("id:desktop-provider-name-input", "openai-ui");
  await app.type("id:desktop-provider-url-input", "https://api.openai.com/v1");
  await app.type("id:desktop-provider-model-input", "gpt-4.1-mini");
  await app.type("id:desktop-provider-key-input", "sk-ui-only-test-key");
  await app.press("id:desktop-provider-save-btn");
  await app.waitFor("openai-ui");
  await app.waitFor("Key saved");
  expect(app.texts().join("\n")).not.toContain("sk-ui-only-test-key");

  await app.press("id:nav-tab-remote");
  await app.waitFor("id:desktop-remote-panel");
  await pairingCode(app, "https://boki-tunnel.example");
  await app.press("id:nav-tab-chat");
  await app.waitFor("Phone access on");
});

test("mobile shell fails closed on invalid QR and omits AlwaysAllow", async () => {
  const app = await open(".", {
    width: 390,
    height: 844,
    colorScheme: "dark",
    reducedMotion: true,
    platform: "ios",
  });
  await app.waitFor("id:mobile-shell");
  expect(app.texts()).not.toContain("Always allow");
  await app.press("id:mobile-add-address-btn");
  await app.type("id:mobile-tunnel-input", "https://my-boki.example");
  await app.type("id:mobile-pairing-code-input", "code-123");
  await app.press("id:mobile-pair-connect-btn");
  await app.waitFor("id:mobile-pairing-error");
  await app.waitFor("id:mobile-pairing-screen");
  expect(app.texts()).not.toContain("Connected");
});

test("desktop and mobile live pair, message persists to SQLite Turns, and revoke end to end", async () => {
  const desktop = await open(".", {
    width: 1280,
    height: 820,
    colorScheme: "light",
    platform: "macos",
  });
  await desktop.waitFor("id:desktop-shell");
  await desktop.waitFor("Main chat");
  await desktop.press("id:nav-settings");
  await desktop.press("id:nav-tab-remote");
  await desktop.waitFor("id:desktop-remote-panel");
  const qrUri = await pairingCode(desktop, "https://boki-e2e.example");
  const portMatch = desktop.texts().join("\n").match(/127\.0\.0\.1:(\d+)/);
  expect(portMatch).toBeTruthy();
  const loopbackUrl = `http://127.0.0.1:${portMatch?.[1]}`;

  const mobile = await open(".", {
    width: 390,
    height: 844,
    colorScheme: "light",
    reducedMotion: true,
    platform: "ios",
  });
  await mobile.waitFor("id:mobile-shell");
  await mobile.press("id:mobile-add-address-btn");
  await mobile.type("id:mobile-tunnel-input", loopbackUrl);
  await mobile.type("id:mobile-pairing-code-input", qrUri);
  await mobile.press("id:mobile-pair-connect-btn");
  await mobile.waitFor("id:mobile-chat-screen");
  await mobile.waitFor("id:mobile-reconcile-banner", { state: "gone" });
  expect(mobile.texts()).not.toContain("Always allow");

  await mobile.type("id:mobile-composer-input", "Live mobile note");
  await mobile.press("id:mobile-send-btn");
  await mobile.waitFor("Live mobile note");

  await desktop.waitFor("id:desktop-revoke-phone-btn");
  desktop.onDialog(() => "Remove");
  await desktop.press("id:desktop-revoke-phone-btn");
  await mobile.waitFor("id:mobile-revoked-banner");
  await desktop.press("id:nav-tab-chat");
  await desktop.waitFor("Live mobile note");
});

test("desktop relay and LAN direct controls default off and blank URL pairing fails closed on bad QR", async () => {
  const desktop = await open(".", {
    width: 1280,
    height: 820,
    colorScheme: "light",
    platform: "macos",
  });
  await desktop.waitFor("id:desktop-shell");
  await desktop.waitFor("Ready");
  await desktop.press("id:nav-settings");
  await desktop.press("id:nav-tab-remote");
  await desktop.waitFor("id:desktop-relay-card");
  await desktop.waitFor("id:desktop-lan-direct-card");
  await desktop.waitFor("id:desktop-relay-status-badge");
  // Every way in is off, and there is no code to scan.
  expect(desktop.texts().filter((t) => t === "Off").length).toBe(3);
  await desktop.waitFor("id:desktop-pairing-qr-card", { state: "gone" });

  // A relay needs its address first; closing the form leaves it off.
  await desktop.press("id:desktop-remote-relay-switch");
  await desktop.waitFor("id:desktop-remote-relay-input");
  await desktop.press("Cancel");
  await desktop.waitFor("id:desktop-remote-relay-input", { state: "gone" });
  expect(desktop.texts().filter((t) => t === "Off").length).toBe(3);

  const mobile = await open(".", {
    width: 390,
    height: 844,
    colorScheme: "light",
    reducedMotion: true,
    platform: "ios",
  });
  await mobile.waitFor("id:mobile-shell");
  await mobile.type("id:mobile-pairing-code-input", "not-a-valid-qr");
  await mobile.press("id:mobile-pair-connect-btn");
  await mobile.waitFor("id:mobile-pairing-screen");
  await mobile.waitFor("id:mobile-pairing-error");
  await mobile.waitFor("id:mobile-route-badge", { state: "gone" });
});
