export interface MobilePairingExpiration {
  expiresAtMs: number | null;
  remainingMs: number;
  isExpired: boolean;
}

/**
 * Encodes the payload the mobile app's QR scanner expects.
 *
 * Keep the server URL and token in this in-memory payload only. Callers must not
 * place either value in navigation URLs, persistent storage, or logs.
 */
export function encodeMobilePairingPayload(server_url: string, token: string, other_server_urls: string[] = []): string {
  // Further addresses of the same Selu (for away from home) ride along as
  // `urls`; the app tries `url` first.
  return JSON.stringify(other_server_urls.length ? { url: server_url, token, urls: other_server_urls } : { url: server_url, token });
}

/**
 * Computes the pairing-code expiration state from explicit inputs so callers
 * can update countdowns without introducing storage or logging side effects.
 * Invalid expiration timestamps fail closed as expired.
 */
export function parseMobilePairingTimestamp(value: string): number {
  const sqliteUtc = /^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}(?:\.\d+)?$/;
  return Date.parse(sqliteUtc.test(value) ? `${value.replace(" ", "T")}Z` : value);
}

export function getMobilePairingExpiration(
  expires_at: string,
  nowMs: number,
): MobilePairingExpiration {
  const expiresAtMs = parseMobilePairingTimestamp(expires_at);

  if (!Number.isFinite(expiresAtMs)) {
    return {
      expiresAtMs: null,
      remainingMs: 0,
      isExpired: true,
    };
  }

  return {
    expiresAtMs,
    remainingMs: Math.max(0, expiresAtMs - nowMs),
    isExpired: expiresAtMs <= nowMs,
  };
}
