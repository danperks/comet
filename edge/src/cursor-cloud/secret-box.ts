/**
 * At-rest envelope for Cursor API keys (account-do.ts).
 *
 * With `CURSOR_CLOUD_KEK` (base64 of 32 bytes) set, a key is sealed with
 * AES-256-GCM; the account, user and slot are the AAD, so a sealed key cannot
 * be moved to another slot or user. Without a KEK (self-host) the key is
 * stored in an envelope that says so out loud (`alg: "plaintext"`): the
 * storage format never silently depends on configuration, and a later KEK
 * upgrades plaintext envelopes on first read.
 *
 * Pure WebCrypto: the same code runs in workerd and the Node unit tier.
 */

export type KeyEnvelope =
  | { v: 1; alg: "plaintext"; key: string }
  | { v: 1; alg: "aes-256-gcm"; kid: string; iv: string; ct: string };

/** A KEK that is set but unusable: refuse to store keys rather than fall back to plaintext. */
export class KekError extends Error {}

/** The envelope can't be opened with what is configured now. */
export class EnvelopeError extends Error {
  constructor(
    readonly code: "needs_kek" | "kek_mismatch" | "corrupt",
    message: string
  ) {
    super(message);
  }
}

export interface Kek {
  readonly key: CryptoKey;
  /** Short, non-secret fingerprint so a rotated KEK reads as a mismatch, not corruption. */
  readonly kid: string;
}

const b64decode = (text: string): Uint8Array | undefined => {
  const normalized = text.replace(/-/g, "+").replace(/_/g, "/").replace(/=+$/, "");
  if (!/^[A-Za-z0-9+/]*$/.test(normalized) || normalized.length % 4 === 1) return undefined;
  try {
    const binary = atob(normalized);
    return Uint8Array.from(binary, (c) => c.charCodeAt(0));
  } catch {
    return undefined;
  }
};

const b64encode = (bytes: Uint8Array): string => {
  let binary = "";
  for (const byte of bytes) binary += String.fromCharCode(byte);
  return btoa(binary);
};

const hex = (bytes: Uint8Array): string => [...bytes].map((b) => b.toString(16).padStart(2, "0")).join("");

/** `undefined` when no KEK is configured; throws {@link KekError} when it is configured wrongly. */
export const importKek = async (raw: string | undefined): Promise<Kek | undefined> => {
  const text = raw?.trim();
  if (!text) return undefined;
  const bytes = b64decode(text);
  if (!bytes || bytes.length !== 32) throw new KekError("CURSOR_CLOUD_KEK must be base64 of exactly 32 bytes.");
  const key = await crypto.subtle.importKey("raw", bytes, "AES-GCM", false, ["encrypt", "decrypt"]);
  const kid = hex(new Uint8Array(await crypto.subtle.digest("SHA-256", bytes))).slice(0, 12);
  return { key, kid };
};

const aadBytes = (aad: string): Uint8Array => new TextEncoder().encode(aad);

/** Seal `apiKey` for storage. The result is the JSON text of a {@link KeyEnvelope}. */
export const sealKey = async (apiKey: string, kek: Kek | undefined, aad: string): Promise<string> => {
  if (!kek) return JSON.stringify({ v: 1, alg: "plaintext", key: apiKey } satisfies KeyEnvelope);
  const iv = crypto.getRandomValues(new Uint8Array(12));
  const ct = new Uint8Array(
    await crypto.subtle.encrypt({ name: "AES-GCM", iv, additionalData: aadBytes(aad) }, kek.key, new TextEncoder().encode(apiKey))
  );
  return JSON.stringify({ v: 1, alg: "aes-256-gcm", kid: kek.kid, iv: b64encode(iv), ct: b64encode(ct) } satisfies KeyEnvelope);
};

/** The envelope's algorithm, without opening it (`undefined` for anything unreadable). */
export const envelopeAlg = (stored: string): KeyEnvelope["alg"] | undefined => {
  try {
    const parsed = JSON.parse(stored) as Partial<KeyEnvelope>;
    return parsed.v === 1 && (parsed.alg === "plaintext" || parsed.alg === "aes-256-gcm") ? parsed.alg : undefined;
  } catch {
    return undefined;
  }
};

/** Open a stored envelope. Throws {@link EnvelopeError} (never including key material). */
export const openKey = async (stored: string, kek: Kek | undefined, aad: string): Promise<string> => {
  let env: KeyEnvelope;
  try {
    env = JSON.parse(stored) as KeyEnvelope;
  } catch {
    throw new EnvelopeError("corrupt", "Stored key envelope is unreadable.");
  }
  if (env?.v !== 1) throw new EnvelopeError("corrupt", "Stored key envelope is unreadable.");
  if (env.alg === "plaintext") {
    if (typeof env.key !== "string" || env.key === "") throw new EnvelopeError("corrupt", "Stored key envelope is unreadable.");
    return env.key;
  }
  if (env.alg !== "aes-256-gcm") throw new EnvelopeError("corrupt", "Stored key envelope is unreadable.");
  if (!kek) throw new EnvelopeError("needs_kek", "This key is encrypted and CURSOR_CLOUD_KEK is not set.");
  if (env.kid !== kek.kid) throw new EnvelopeError("kek_mismatch", "This key was sealed with a different CURSOR_CLOUD_KEK.");
  const iv = b64decode(env.iv ?? "");
  const ct = b64decode(env.ct ?? "");
  if (!iv || !ct) throw new EnvelopeError("corrupt", "Stored key envelope is unreadable.");
  try {
    const plain = await crypto.subtle.decrypt({ name: "AES-GCM", iv, additionalData: aadBytes(aad) }, kek.key, ct);
    return new TextDecoder().decode(plain);
  } catch {
    throw new EnvelopeError("corrupt", "Stored key envelope could not be authenticated.");
  }
};

/** HMAC-SHA256 hex: a keyed fingerprint (dedup) that is useless without the account's pepper. */
export const keyedHash = async (pepper: Uint8Array, text: string): Promise<string> => {
  const key = await crypto.subtle.importKey("raw", pepper, { name: "HMAC", hash: "SHA-256" }, false, ["sign"]);
  return hex(new Uint8Array(await crypto.subtle.sign("HMAC", key, new TextEncoder().encode(text))));
};
