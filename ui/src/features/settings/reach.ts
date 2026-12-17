import { apiRequest } from '../../api'

export type Tried = { address: string; ok: boolean; ms?: number }
export type PhoneReach = { id: string; name: string; last_seen_at: string | null; tested_at: string | null; results: Tried[] }
export type NotificationRoute = 'relay' | 'sealed_relay' | 'own_key' | 'off'
export type Reach = { main: string; addresses: string[]; may_change: boolean; phones: PhoneReach[]; notifications: NotificationRoute; notifications_stuck?: boolean }

export const reachApi = {
  get: () => apiRequest<Reach>('/api/v1/reach'),
  setAddresses: (addresses: string[]) => apiRequest<{ addresses: string[] }>('/api/v1/reach/addresses', { method: 'PUT', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ addresses }) }),
}

/** A full http or https address, as the server will keep it — or null when it is not one. */
export function cleanAddress(value: string): string | null {
  const text = value.trim()
  if (!text || text.length > 200) return null
  try {
    const url = new URL(text)
    if ((url.protocol !== 'http:' && url.protocol !== 'https:') || !url.hostname || url.username || url.password || url.search || url.hash) return null
    return url.href.replace(/\/+$/, '')
  } catch {
    return null
  }
}

/** Whether an address only works on the home network (or on this machine itself). */
export function onlyAtHome(address: string): boolean {
  let host: string
  try { host = new URL(address).hostname.toLowerCase() } catch { return false }
  if (host === 'localhost' || host.endsWith('.local') || host.endsWith('.lan') || host.endsWith('.home.arpa') || host === '[::1]') return true
  const parts = host.split('.').map(Number)
  if (parts.length !== 4 || parts.some((part) => !Number.isInteger(part))) return false
  const [a, b] = parts
  // 100.64.0.0/10 is what Tailscale hands out: reachable from anywhere the phone is signed in.
  return a === 10 || a === 127 || (a === 192 && b === 168) || (a === 172 && b >= 16 && b <= 31) || (a === 169 && b === 254)
}

export type Verdict = 'unchecked' | 'home-only' | 'away-ready' | 'unreached'

/**
 * What one phone's last check says: it never checked, nothing answered, only
 * home addresses answered, or an address that also works away from home did.
 */
export function verdict(phone: PhoneReach): Verdict {
  if (!phone.tested_at || !phone.results.length) return 'unchecked'
  const reached = phone.results.filter((tried) => tried.ok)
  if (!reached.length) return 'unreached'
  return reached.some((tried) => !onlyAtHome(tried.address)) ? 'away-ready' : 'home-only'
}

/** The phone app only talks to secure addresses. */
export function phoneCanUse(address: string): boolean {
  try { return new URL(address).protocol === 'https:' } catch { return false }
}

/** The port this Selu answers on, for the Tailscale command. */
export function localPort(main: string): string {
  try {
    const url = new URL(main)
    return url.port || (url.protocol === 'https:' ? '443' : '80')
  } catch {
    return '3000'
  }
}

/** What a secure Tailscale address looks like, for the steps and the placeholder. */
export const TAILSCALE_EXAMPLE = 'https://my-mac.tail1234.ts.net'
