import { expect, open, test } from "nsh/test";

test("desktop workbench boots clean SQLite Main thread, saves provider, and pairs QR", async () => {
  const app = await open(".", {
    width: 1280,
    height: 820,
    colorScheme: "light",
    platform: "macos",
  });
  await app.waitFor("id:desktop-shell");
  await app.waitFor("id:boki-corgi-header");
  await app.waitFor("Main");
  expect(app.texts()).toContain("Host · 0 TCP ports");
  expect(app.texts().join("\n")).not.toContain("calendar.create_event");
  expect(app.texts().join("\n")).not.toContain(
    "Creates one calendar event for tomorrow at 09:00.",
  );

  await app.press("id:nav-tab-providers");
  await app.waitFor("id:desktop-providers-panel");
  await app.type("id:desktop-provider-name-input", "openai-ui");
  await app.type("id:desktop-provider-url-input", "https://api.openai.com/v1");
  await app.type("id:desktop-provider-model-input", "gpt-4.1-mini");
  await app.type("id:desktop-provider-key-input", "sk-ui-only-test-key");
  await app.press("id:desktop-provider-save-btn");
  await app.waitFor("openai-ui");
  await app.waitFor("Key stored");
  expect(app.texts().join("\n")).not.toContain("sk-ui-only-test-key");

  await app.press("id:nav-tab-remote");
  await app.waitFor("id:desktop-remote-panel");
  await app.type("id:desktop-remote-tunnel-input", "https://boki-tunnel.example");
  await app.press("id:desktop-remote-enable-switch");
  await app.waitFor("id:desktop-pairing-qr-card");
  await app.waitFor("Host · 1 TCP ports");
  await app.waitFor("QR Pairing Ready");
  expect(
    app.texts().some((t) => t.startsWith("byok-remote://v1/pair?")),
  ).toBe(true);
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
  expect(app.texts()).not.toContain("Always allow (Desktop)");
  await app.type("id:mobile-tunnel-input", "https://my-boki.example");
  await app.type("id:mobile-pairing-code-input", "code-123");
  await app.press("id:mobile-pair-connect-btn");
  await app.waitFor("id:mobile-pairing-screen");
  expect(app.texts()).toContain("Not paired");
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
  await desktop.waitFor("Main");
  await desktop.press("id:nav-tab-remote");
  await desktop.waitFor("id:desktop-remote-panel");
  await desktop.type(
    "id:desktop-remote-tunnel-input",
    "https://boki-e2e.example",
  );
  await desktop.press("id:desktop-remote-enable-switch");
  await desktop.waitFor("QR Pairing Ready");

  const texts = desktop.texts();
  const qrUri = texts.find((t) => t.startsWith("byok-remote://v1/pair?"));
  const bindLine = texts.find((t) => t.startsWith("Bind 127.0.0.1:"));
  expect(qrUri).toBeDefined();
  expect(bindLine).toBeDefined();
  const portMatch = bindLine?.match(/127\.0\.0\.1:(\d+)/);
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
  await mobile.type("id:mobile-tunnel-input", loopbackUrl);
  await mobile.type("id:mobile-pairing-code-input", qrUri ?? "");
  await mobile.press("id:mobile-pair-connect-btn");
  await mobile.waitFor("id:mobile-chat-screen");
  await mobile.waitFor("id:mobile-reconcile-banner", { state: "gone" });
  expect(mobile.texts()).not.toContain("Always allow (Desktop)");

  await mobile.type("id:mobile-composer-input", "Live mobile note");
  await mobile.press("id:mobile-send-btn");
  await mobile.waitFor("Live mobile note");

  await desktop.waitFor("id:desktop-revoke-phone-btn");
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
  await desktop.press("id:nav-tab-remote");
  await desktop.waitFor("id:desktop-relay-card");
  await desktop.waitFor("id:desktop-lan-direct-card");
  await desktop.waitFor("id:desktop-relay-status-badge");
  expect(desktop.texts()).toContain("Disabled");
  expect(desktop.texts()).toContain("Host · 0 TCP ports");
  expect(desktop.texts()).toContain("No direct routes advertised.");

  await desktop.type("id:desktop-remote-relay-input", "https://relay.example");
  await desktop.type("id:desktop-tailnet-addr-input", "100.101.7.3");

  const mobile = await open(".", {
    width: 390,
    height: 844,
    colorScheme: "light",
    reducedMotion: true,
    platform: "ios",
  });
  await mobile.waitFor("id:mobile-shell");
  await mobile.waitFor("Optional if embedded in QR");
  await mobile.type("id:mobile-pairing-code-input", "not-a-valid-qr");
  await mobile.press("id:mobile-pair-connect-btn");
  await mobile.waitFor("id:mobile-pairing-screen");
  expect(mobile.texts()).toContain("Not paired");
  expect(mobile.texts()).not.toContain("Relay");
  expect(mobile.texts()).not.toContain("LAN Direct");
  expect(mobile.texts()).not.toContain("Tailnet");
});

test("desktop creates an independent bot and posts to a group from the board", async () => {
  const app = await open(".", { width: 1280, height: 900, colorScheme: "dark", platform: "macos" });
  await app.waitFor("Main");
  await app.press("id:nav-tab-team");
  await app.waitFor("id:team-panel");
  await app.press("id:team-manage");
  await app.type("id:team-handle", "research");
  await app.type("id:team-name", "Research");
  await app.type("id:team-instructions", "Collect evidence");
  await app.press("id:team-save-bot");
  await app.waitFor("Research · @research");
  await app.type("id:team-group-id", "desk");
  await app.type("id:team-group-name", "Research desk");
  await app.type("id:team-members", "@boki @research");
  await app.press("id:team-create-group");
  await app.waitFor("id:team-group");
  await app.press("id:team-manage");
  await app.press("id:team-group");
  await app.type("id:team-targets", "research");
  await app.type("id:team-body", "Check quarterly results");
  await app.type("id:team-budget", "0");
  await app.press("id:team-post");
  await app.waitFor("id:team-select-topic");
  await app.press("id:team-select-topic");
  expect(app.texts().join("\n")).toContain("Lead @research");
  expect(app.texts().join("\n")).toContain("Check quarterly results");
});
