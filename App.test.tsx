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
  expect(app.texts()).toContain("Remote listeners · 0");
  expect(app.texts().join("\n")).not.toContain("calendar.create_event");
  expect(app.texts().join("\n")).not.toContain(
    "Creates one calendar event for tomorrow at 09:00.",
  );

  await app.press("id:open-settings");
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
  await app.waitFor("Remote listeners · 1");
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
  await desktop.press("id:open-settings");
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
  await desktop.press("id:open-settings");
  await desktop.press("id:nav-tab-remote");
  await desktop.waitFor("id:desktop-relay-card");
  await desktop.waitFor("id:desktop-lan-direct-card");
  await desktop.waitFor("id:desktop-relay-status-badge");
  expect(desktop.texts()).toContain("Disabled");
  expect(desktop.texts()).toContain("Remote listeners · 0");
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
  await app.press("id:bot-new");
  await app.type("id:bot-name", "Research");
  await app.type("id:bot-instructions", "Collect evidence");
  await app.press("id:bot-save");
  // The name field can already match "Research" while the save is still pending.
  await app.waitUntil(() => !app.shows("id:bot-dialog-backdrop"));
  await app.waitFor("Research");
  await app.type("id:desktop-composer-input", "Research draft");
  await app.press("id:inspector-toggle");
  await app.waitFor("id:inspector-close");
  await app.press("id:inspector-close");
  await app.press("id:group-new");
  await app.type("id:group-dialog-name", "Research desk");
  await app.type("id:group-dialog-announcement", "Review quarterly results");
  await app.press("id:group-dialog-save");
  await app.waitUntil(() => !app.shows("id:group-dialog-backdrop"));
  await app.waitFor("id:group-screen");
  await app.waitFor("Review quarterly results");
  await app.type("id:group-composer-input", "Check quarterly results @Research");
  await app.waitFor("To Research");
  await app.press("id:group-send");
  await app.waitFor("id:topic-screen");
  expect(app.texts().join("\n")).toContain("Lead · Research");
  expect(app.texts().join("\n")).toContain("Check quarterly results");
  await app.press("id:topic-back");
  await app.waitFor("id:topic-row");
  await app.press("id:shell-all");
  await app.waitFor("id:chief-menu");
});

test("desktop model setup, memory, routines and device diagnostics use the live Host", async () => {
  const app = await open(".", { width: 1280, height: 900, colorScheme: "light", platform: "macos" });
  await app.waitFor("id:onboarding");
  await app.press("id:onboarding-model");
  await app.waitFor("id:desktop-provider-model-input");
  await app.press("id:nav-tab-chat");
  await app.press("id:thread-menu");
  await app.press("id:bot-memory");
  await app.waitFor("No matching memory.");
  await app.press("id:memory-close");
  await app.press("id:open-settings");
  await app.press("id:nav-tab-device");
  await app.waitFor("Personal Host running");
  await app.press("id:nav-tab-automation");
  await app.waitFor("id:automation-panel");
  await app.type("id:schedule-prompt", "Check the weekly docket");
  await app.press("id:schedule-create");
  await app.waitFor("id:routine-pause");
  await app.press("id:routine-pause");
  await app.waitFor("Resume");
  await app.press("id:settings-dreaming-switch");
  await app.waitFor("Enabled · 09:00 UTC");
  await app.press("id:settings-dreaming-switch");
  await app.waitFor("Off");
  await app.press("id:routine-end");
  await app.waitFor("id:routine-open", { state: "gone" });
});

test("desktop send indicator stops when the Host accepts an offline message", async () => {
  const app = await open(".", { width: 1280, height: 820, platform: "macos" });
  await app.waitFor("Main");
  await app.type("id:desktop-composer-input", "Queue my first task");
  await app.press("id:desktop-send-btn");
  await app.waitFor("Queue my first task");
  await app.waitFor("Sending…", { state: "gone" });
  expect(app.texts()).toContain("Queue my first task");
});

test("desktop private tabs and searchable settings retain the active workspace", async () => {
  const app = await open(".", { width: 1280, height: 900, colorScheme: "light", platform: "macos" });
  await app.waitFor("Remote listeners · 0");
  await app.press("id:browser-open");
  await app.waitFor("id:browser-tab-1");
  await app.press("id:browser-add");
  await app.waitFor("id:browser-tab-2");
  await app.press("id:browser-tab-1");
  await app.press("id:browser-more-close");
  await app.waitUntil(() => !app.shows("id:browser-tab-1"));
  await app.waitFor("id:browser-tab-2");
  await app.press("id:browser-more-close");
  await app.waitFor("id:browser-tab-3");
  await app.press("id:browser-close-pane");
  await app.press("id:open-settings");
  await app.press("id:language-zh-hans");
  await app.waitFor("通用");
  await app.press("id:nav-tab-connections");
  await app.waitFor("飞书文档");
  await app.waitFor("钉钉文档");
  await app.waitFor("Notion");
  await app.press("id:nav-tab-channels");
  await app.waitFor("连接微信");
  await app.press("id:nav-tab-general");
  await app.press("id:language-zh-hant");
  await app.waitFor("一般");
  await app.press("id:nav-tab-chat");
  await app.waitFor("傳送");
  await app.press("id:open-settings");
  await app.press("id:language-en");
  await app.waitFor("General");
  await app.press("id:nav-tab-abilities");
  await app.waitFor("id:abilities-page");
  await app.press("id:nav-tab-connections");
  await app.waitFor("id:connections-page");
  await app.type("id:settings-search", "WeChat");
  await app.waitUntil(() => !app.shows("id:nav-tab-updates"));
  await app.press("id:nav-tab-channels");
  await app.waitFor("id:wechat-connect");
});

test("desktop report editor saves, pins and revises a report with the native editor", async () => {
  const app = await open(".", {width: 1380, height: 900, colorScheme: "light", platform: "macos"});
  await app.waitFor("id:report-library");
  await app.press("id:report-library");
  await app.waitFor("id:report-new");
  await app.press("id:report-new");
  await app.waitFor("id:report-editor");
  await app.type("id:report-title", "Quarterly review");
  await app.type("id:report-date", "2026-12-27");
  await app.type("id:report-body", "Operations update");
  await app.press("id:report-save");
  await app.waitFor("id:report-edit");
  await app.waitFor("Operations update");
  await app.press("id:report-pin");
  await app.waitFor("Unpin report");
  await app.press("id:report-edit");
  await app.type("id:report-title", " revised");
  await app.press("id:report-save");
  await app.waitFor("id:report-edit");
  await app.waitUntil(() => app.texts().some(t => t.includes("v2")));
  await app.press("id:reports-back");
  await app.waitFor("id:report-item");
});
