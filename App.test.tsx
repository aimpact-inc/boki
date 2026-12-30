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
  await app.waitFor("Ready");
  expect(app.texts()).not.toContain("Phone access on");
  expect(app.texts().join("\n")).not.toContain("calendar.create_event");
  expect(app.texts().join("\n")).not.toContain(
    "Creates one calendar event for tomorrow at 09:00.",
  );

  await app.press("id:open-settings");
  await app.press("id:nav-tab-providers");
  await app.waitFor("id:desktop-providers-panel");
  await app.press("id:desktop-provider-add-btn");
  await app.press("id:desktop-provider-custom-btn");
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
  await desktop.waitFor("Ready");
  await desktop.press("id:open-settings");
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
  await desktop.press("id:open-settings");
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

test("desktop creates an independent bot and posts to a channel from the board", async () => {
  const app = await open(".", { width: 1280, height: 900, colorScheme: "dark", platform: "macos" });
  await app.waitFor("Ready");
  await app.press("id:bot-new");
  await app.type("id:bot-name", "Research");
  await app.type("id:bot-instructions", "Collect evidence");
  await app.press("id:bot-save");
  // The name field can already match "Research" while the save is still pending.
  await app.waitFor("id:bot-dialog", { state: "gone" });
  await app.waitFor("Research");
  await app.type("id:desktop-composer-input", "Research draft");
  await app.press("id:inspector-toggle");
  await app.waitFor("id:inspector-close");
  await app.press("id:inspector-close");
  await app.press("id:thread-new-start");
  await app.type("id:thread-title", "Read the filings");
  await app.press("id:thread-save");
  await app.waitFor("id:side-chat");
  await app.waitFor("id:side-composer-input");
  // Beside its bot's chat the name needs no bot in front, and that chat keeps its draft.
  expect(app.texts()).toContain("Read the filings");
  expect(app.value("id:desktop-composer-input")).toBe("Research draft");
  await app.press("id:side-menu");
  await app.press("id:thread-rename");
  await app.waitFor("id:rename-title");
  expect(app.value("id:rename-title")).toBe("Read the filings");
  await app.keyboard.press("escape");
  await app.waitFor("id:rename-title", { state: "gone" });
  await app.press("id:inspector-close");
  await app.press("id:shell-all");
  await app.waitFor("id:home-page");
  await app.press("id:inspector-toggle");
  await app.waitFor("id:inspector-close");
  await app.press("id:inspector-toggle");
  await app.waitFor("id:inspector-close", { state: "gone" });
  await app.press("id:channel-new");
  await app.type("id:channel-dialog-name", "Research desk");
  await app.type("id:channel-dialog-announcement", "Review quarterly results");
  await app.press("id:channel-dialog-save");
  await app.waitFor("id:channel-dialog", { state: "gone" });
  await app.waitFor("id:channel-screen");
  await app.waitFor("Review quarterly results");
  await app.type("id:channel-composer-input", "Check quarterly results @Research");
  await app.waitFor("To Research");
  await app.press("id:channel-send");
  await app.waitFor("id:topic-screen");
  expect(app.texts().join("\n")).toContain("Lead: Research");
  expect(app.texts().join("\n")).toContain("Check quarterly results");
  await app.waitFor("id:topic-worker");
  await app.press("id:topic-worker");
  await app.waitFor("id:side-composer-input");
  await app.waitFor("id:side-back", { state: "gone" });
  await app.press("id:inspector-close");
  await app.press("id:topic-back");
  await app.waitFor("id:topic-row");
  await app.press("id:shell-all");
  await app.waitFor("id:chief-menu");
});

test("desktop model setup, memory, routines and device diagnostics use the live Host", async () => {
  const app = await open(".", { width: 1280, height: 900, colorScheme: "light", platform: "macos" });
  await app.waitFor("id:onboarding");
  await app.press("id:onboarding-model");
  await app.press("id:desktop-provider-add-btn");
  await app.press("id:desktop-provider-custom-btn");
  await app.waitFor("id:desktop-provider-model-input");
  await app.keyboard.press("escape");
  await app.waitFor("id:desktop-provider-model-input", { state: "gone" });
  await app.press("id:nav-tab-chat");
  await app.press("id:thread-menu");
  await app.press("id:bot-memory");
  await app.waitFor("Nothing yet");
  await app.press("id:profile-close");
  await app.press("id:open-settings");
  await app.press("id:nav-tab-updates");
  await app.press("id:device-copy-report");
  await app.waitFor("Copied");
  expect(JSON.parse(app.clipboard() ?? "{}").running).toBe(true);
  await app.press("id:nav-tab-automation");
  await app.waitFor("id:automation-panel");
  await app.press("id:schedule-new");
  await app.type("id:schedule-prompt", "Check the weekly docket");
  await app.press("id:schedule-create");
  await app.waitFor("id:schedule-dialog", { state: "gone" });
  await app.waitFor("id:routine-open");
  await app.press("id:routine-menu");
  await app.press("id:routine-pause");
  await app.waitFor("Boki · Paused");
  await app.press("id:settings-dreaming-switch");
  await app.waitFor("id:dream-time");
  await app.press("id:settings-dreaming-switch");
  await app.waitFor("id:dream-time", { state: "gone" });
  app.onDialog(() => "Remove");
  await app.press("id:routine-menu");
  await app.press("id:routine-end");
  await app.waitFor("id:routine-open", { state: "gone" });
});

test("desktop send indicator stops when the Host accepts an offline message", async () => {
  const app = await open(".", { width: 1280, height: 820, platform: "macos" });
  await app.waitFor("Ready");
  await app.type("id:desktop-composer-input", "Queue my first task");
  await app.press("id:desktop-send-btn");
  await app.waitFor("Queue my first task");
  await app.waitFor("Sending…", { state: "gone" });
  expect(app.texts()).toContain("Queue my first task");
});

test("desktop private tabs and searchable settings retain the active workspace", async () => {
  const app = await open(".", { width: 1280, height: 900, colorScheme: "light", platform: "macos" });
  await app.waitFor("Ready");
  await app.press("id:browser-open");
  await app.waitFor("id:browser-tab-1");
  await app.press("id:browser-add");
  await app.waitFor("id:browser-tab-2");
  await app.press("id:browser-tab-1");
  await app.press("id:browser-more-close");
  await app.waitUntil(() => !app.shows("id:browser-tab-1"));
  await app.waitFor("id:browser-tab-2");
  await app.waitFor("id:browser-more-close", { state: "gone" });
  await app.press("id:browser-close-pane");
  await app.press("id:open-settings");
  await app.press("id:language-pick");
  await app.press("简体中文");
  await app.waitFor("通用");
  await app.press("id:nav-tab-connections");
  await app.waitFor("飞书文档");
  await app.waitFor("钉钉文档");
  await app.waitFor("Notion");
  await app.press("id:nav-tab-messaging");
  await app.waitFor("微信");
  await app.waitFor("在自己的微信里和 Boki 聊天");
  await app.press("id:nav-tab-general");
  await app.press("id:language-pick");
  await app.press("繁體中文");
  await app.waitFor("一般");
  await app.press("id:nav-tab-chat");
  await app.waitFor("機器人");
  await app.press("id:open-settings");
  await app.press("id:language-pick");
  await app.press("English");
  await app.waitFor("General");
  await app.press("id:nav-tab-abilities");
  await app.waitFor("id:abilities-page");
  await app.press("id:nav-tab-connections");
  await app.waitFor("id:connector-services");
  await app.keyboard.press("Meta+k");
  await app.type("id:desktop-quick-dialog", "WeChat");
  await app.keyboard.press("Enter");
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
  await app.waitFor("label:Unpin");
  await app.press("id:report-edit");
  await app.type("id:report-title", " revised");
  await app.press("id:report-save");
  await app.waitFor("id:report-edit");
  await app.waitFor("Quarterly review revised");
  await app.press("id:reports-back");
  await app.waitFor("id:report-item");
});
