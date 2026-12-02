import { describe, expect, it } from "vitest";
import { EnvelopeError, KekError, envelopeAlg, importKek, keyedHash, openKey, sealKey } from "./secret-box";

const KEK_A = btoa("0123456789abcdef0123456789abcdef");
const KEK_B = btoa("fedcba9876543210fedcba9876543210");
const KEY = "cursor_super_secret";

describe("secret-box", () => {
  it("seals with AES-256-GCM and opens again; the stored text never contains the key", async () => {
    const kek = await importKek(KEK_A);
    const sealed = await sealKey(KEY, kek, "aad1");
    expect(envelopeAlg(sealed)).toBe("aes-256-gcm");
    expect(sealed).not.toContain(KEY);
    expect(await openKey(sealed, kek, "aad1")).toBe(KEY);
    // A fresh IV every time.
    expect(await sealKey(KEY, kek, "aad1")).not.toBe(sealed);
  });

  it("binds the envelope to its slot (AAD) and to its KEK", async () => {
    const kek = await importKek(KEK_A);
    const sealed = await sealKey(KEY, kek, "slot-a");
    await expect(openKey(sealed, kek, "slot-b")).rejects.toMatchObject({ code: "corrupt" });
    await expect(openKey(sealed, await importKek(KEK_B), "slot-a")).rejects.toMatchObject({ code: "kek_mismatch" });
    await expect(openKey(sealed, undefined, "slot-a")).rejects.toMatchObject({ code: "needs_kek" });
  });

  it("without a KEK stores an explicit plaintext envelope that any KEK later reads", async () => {
    const sealed = await sealKey(KEY, undefined, "a");
    expect(JSON.parse(sealed)).toEqual({ v: 1, alg: "plaintext", key: KEY });
    expect(envelopeAlg(sealed)).toBe("plaintext");
    expect(await openKey(sealed, undefined, "a")).toBe(KEY);
    expect(await openKey(sealed, await importKek(KEK_A), "a")).toBe(KEY);
  });

  it("refuses a malformed KEK rather than falling back to plaintext; blank means none", async () => {
    expect(await importKek(undefined)).toBeUndefined();
    expect(await importKek("  ")).toBeUndefined();
    await expect(importKek("c2hvcnQ=")).rejects.toBeInstanceOf(KekError);
    await expect(importKek("!!!not base64!!!")).rejects.toBeInstanceOf(KekError);
    expect((await importKek(KEK_A))!.kid).toMatch(/^[0-9a-f]{12}$/);
  });

  it("reads garbage as corrupt", async () => {
    for (const bad of ["", "{", '{"v":2}', '{"v":1,"alg":"rot13"}', '{"v":1,"alg":"plaintext"}', '{"v":1,"alg":"aes-256-gcm","kid":"x","iv":"!","ct":"!"}']) {
      await expect(openKey(bad, await importKek(KEK_A), "a")).rejects.toBeInstanceOf(EnvelopeError);
    }
    expect(envelopeAlg("{")).toBeUndefined();
  });

  it("keyed hash is stable per pepper and differs across peppers and keys", async () => {
    const p1 = new Uint8Array(32).fill(1);
    const p2 = new Uint8Array(32).fill(2);
    expect(await keyedHash(p1, KEY)).toBe(await keyedHash(p1, KEY));
    expect(await keyedHash(p1, KEY)).not.toBe(await keyedHash(p2, KEY));
    expect(await keyedHash(p1, KEY)).not.toBe(await keyedHash(p1, `${KEY}x`));
    expect(await keyedHash(p1, KEY)).not.toContain(KEY);
  });
});
