import { describe, expect, it } from "vitest";
import {
  extractSafeHeaders,
  generateWebhookToken,
  isValidWebhookToken,
  sha256Hex,
  timingSafeEqualHex,
  validateChannelName,
  WEBHOOK_TOKEN_PREFIX,
  webhookBaseOrigin,
  webhookUrl
} from "./webhooks";

describe("webhook helpers", () => {
  it("generates high-entropy URL-safe tokens with the zwh_ prefix", () => {
    const a = generateWebhookToken();
    const b = generateWebhookToken();
    expect(a).not.toBe(b);
    expect(a.startsWith(WEBHOOK_TOKEN_PREFIX)).toBe(true);
    expect(a.length).toBe(WEBHOOK_TOKEN_PREFIX.length + 43);
    expect(isValidWebhookToken(a)).toBe(true);
    expect(isValidWebhookToken("zwh_too_short")).toBe(false);
    expect(isValidWebhookToken("not_a_token")).toBe(false);
    expect(isValidWebhookToken("zwh_" + "!".repeat(43))).toBe(false);
  });

  it("hashes tokens deterministically and compares in constant time", async () => {
    const tok = generateWebhookToken();
    const h1 = await sha256Hex(tok);
    const h2 = await sha256Hex(tok);
    const other = await sha256Hex(generateWebhookToken());
    expect(h1).toHaveLength(64);
    expect(timingSafeEqualHex(h1, h2)).toBe(true);
    expect(timingSafeEqualHex(h1, other)).toBe(false);
    expect(timingSafeEqualHex(h1, h1.slice(0, 10))).toBe(false);
  });

  it("validates and trims channel names", () => {
    expect(validateChannelName("  GitHub Deploys  ")).toEqual({ ok: true, name: "GitHub Deploys" });
    expect(validateChannelName("   ")).toEqual({ ok: false, message: "Channel name cannot be empty." });
    expect(validateChannelName("a\nb")).toEqual({
      ok: false,
      message: "Channel name cannot contain control characters."
    });
    expect(validateChannelName("x".repeat(61))).toEqual({
      ok: false,
      message: "Channel name must be at most 60 characters."
    });
  });

  it("forwards only allowlisted safe headers and strips secrets", () => {
    const headers = new Headers({
      "content-type": "application/json",
      "user-agent": "GitHub-Hookshot/123",
      "x-github-event": "push",
      "x-linear-event": "Issue",
      "x-webhook-token": "zwh_secret",
      authorization: "Bearer secret",
      cookie: "session=abc",
      "cf-connecting-ip": "1.2.3.4"
    });
    expect(extractSafeHeaders(headers)).toEqual({
      "user-agent": "GitHub-Hookshot/123",
      "x-github-event": "push",
      "x-linear-event": "Issue"
    });
  });

  it("builds webhook URLs against PUBLIC_ORIGIN when configured", () => {
    const env = { PUBLIC_ORIGIN: "https://edge.zeron.sh/" } as never;
    const url = new URL("http://127.0.0.1:8787/webhooks");
    expect(webhookUrl(webhookBaseOrigin(env, url), "zwh_abc")).toBe("https://edge.zeron.sh/webhooks/zwh_abc");
    const fallback = {} as never;
    expect(webhookUrl(webhookBaseOrigin(fallback, url), "zwh_abc")).toBe("http://127.0.0.1:8787/webhooks/zwh_abc");
  });
});
