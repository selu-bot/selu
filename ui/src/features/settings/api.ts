import { apiRequest } from '../../api'

export type PasswordReceipt = { status: string; other_sessions_revoked: number }
export type PairingToken = { token: string; server_url: string; other_server_urls?: string[]; expires_at: string }
export type CacheVolume = { id: string; capability: string; owner_display_name?: string; last_used: string; size_bytes?: number; state: string }
const json = (method: string, body: unknown): RequestInit => ({ method, headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) })
const segment = encodeURIComponent
export const settingsApi = {
  changePassword: (currentPassword: string, newPassword: string) => apiRequest<PasswordReceipt>('/api/v1/users/me/password', json('PUT', { current_password: currentPassword, new_password: newPassword })),
  createPairingToken: () => apiRequest<PairingToken>('/api/v1/users/me/mobile-pairing-tokens', { method: 'POST' }),
  cacheVolumes: () => apiRequest<CacheVolume[]>('/api/v1/cache-volumes'),
  deleteCacheVolume: (id: string) => apiRequest<void>(`/api/v1/cache-volumes/${segment(id)}`, { method: 'DELETE' }),
}
