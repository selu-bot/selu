import { apiRequest } from '../../api'

// The server still names these routes and fields after "agents"; people only
// ever see the word "skill". Types list the fields this feature reads.
export type ModelSelection = { provider_id: string; model_id: string; temperature?: number | null }
export type InstalledSkill = { id: string; name: string; version: string; capability_count: number; is_bundled: boolean; setup_complete: boolean; auto_update: boolean; update_available: boolean; marketplace_version: string; audience?: AudienceKind; people_count?: number }
/** Who a skill is for: everyone on this Selu, or only the people an admin chose. */
export type AudienceKind = 'everyone' | 'chosen'
export type SkillAudience = { audience: AudienceKind; people: { id: string; display_name: string; has: boolean }[]; can_restrict: boolean }
export type PersonSkill = { id: string; name: string; has: boolean; audience: AudienceKind }
export type CatalogueSkill = { id: string; name: string; description: string; version: string; author: string; is_installed: boolean; installed_version: string; update_available: boolean; entry_json: string; average_rating?: number | null; rating_count?: number | null }
export type SkillsSnapshot = { installed: InstalledSkill[]; marketplace: CatalogueSkill[]; marketplace_error: boolean; default_model: ModelSelection }
export type Policy = 'allow' | 'ask' | 'block'
/**
 * How a tool asks by itself, whatever is set for it: for each recipient
 * until the person said "just do it" for that one, or every time. Such a
 * tool cannot be set to Allow.
 */
export type Asks = 'per_recipient' | 'always'
export type Tool = { capability_id: string; name: string; display_name: string; description: string; policy: string; global_default: string; has_override: boolean; asks?: Asks | null }
export type Credential = { capability_id: string; name: string; scope: 'system' | 'user'; description: string; required: boolean; is_set: boolean; set_at?: string | null }
export type HostRule = { host: string; policy: string; source: string; removable: boolean }
export type SkillPart = { id: string; image_status: string; effective_network_mode: string; network_access_policy: string; host_policies: HostRule[]; tools: Tool[]; credentials: Credential[] }
export type SkillDetail = { id: string; name: string; version: string; is_bundled: boolean; setup_complete: boolean; auto_update: boolean; capabilities: SkillPart[]; builtin_permissions: Tool[] }
export type SetupStep = { id: string; kind: 'input' | 'test'; label: string; description: string; default_value: string; validation: string }
export type SetupPermission = { key: string; capability_id: string; tool_name: string; display_name: string; description: string; recommended: string; asks?: Asks | null }
export type SkillSetup = { agent_id: string; agent_name: string; update_flow: boolean; steps: SetupStep[]; permissions: SetupPermission[]; discovery_warning: boolean }
export type UpdateJob = { job_id: string; agent_id: string; agent_name: string; target_version: string; progress: number; message_key: string; done: boolean; success: boolean; redirect_to?: string | null; error_key?: string | null }

const json = (method: string, body?: unknown): RequestInit => ({ method, headers: body === undefined ? undefined : { 'Content-Type': 'application/json' }, body: body === undefined ? undefined : JSON.stringify(body) })
const skill = (id: string, suffix = '') => `/api/v1/agents/${encodeURIComponent(id)}${suffix}`

export const skillsApi = {
  list: () => apiRequest<SkillsSnapshot>('/api/v1/agents'),
  detail: (id: string) => apiRequest<SkillDetail>(skill(id)),
  add: (entry_json: string, audience: AudienceKind = 'everyone', user_ids: string[] = []) => apiRequest<{ ok: boolean }>('/api/v1/agents/install', json('POST', audience === 'chosen' ? { entry_json, audience, user_ids } : { entry_json })),
  audience: (id: string) => apiRequest<SkillAudience>(skill(id, '/audience')),
  setAudience: (id: string, audience: AudienceKind, user_ids: string[]) => apiRequest<SkillAudience>(skill(id, '/audience'), json('PUT', audience === 'chosen' ? { audience, user_ids } : { audience })),
  personSkills: (personId: string) => apiRequest<{ skills: PersonSkill[] }>(`/api/v1/users/${encodeURIComponent(personId)}/skills`),
  setPersonSkill: (personId: string, skillId: string, has: boolean) => apiRequest<{ skills: PersonSkill[] }>(`/api/v1/users/${encodeURIComponent(personId)}/skills/${encodeURIComponent(skillId)}`, json('PUT', { has })),
  remove: (id: string) => apiRequest<void>(skill(id), { method: 'DELETE' }),
  setup: (id: string, update = false) => apiRequest<SkillSetup>(skill(id, `/setup${update ? '?flow=update' : ''}`)),
  completeSetup: (id: string, values: Record<string, string>, update = false) => apiRequest<void>(skill(id, '/setup'), json('POST', { values, flow: update ? 'update' : undefined })),
  testSetup: (id: string, step: string, values: Record<string, string>) => apiRequest<{ ok: boolean; status?: number | null }>(skill(id, `/setup/test/${encodeURIComponent(step)}`), json('POST', { values })),
  setAutoUpdate: (id: string, enabled: boolean) => apiRequest<void>(skill(id, '/auto-update'), json('PATCH', { enabled })),
  setPermission: (id: string, tool: Pick<Tool, 'capability_id' | 'name'>, policy: Policy) => apiRequest<void>(skill(id, '/permissions'), json('PUT', { capability_id: tool.capability_id, tool_name: tool.name, policy, scope: 'user' })),
  resetPermission: (id: string, tool: Pick<Tool, 'capability_id' | 'name'>) => apiRequest<void>(skill(id, '/permissions'), json('DELETE', { capability_id: tool.capability_id, tool_name: tool.name })),
  setCredential: (id: string, credential: Pick<Credential, 'capability_id' | 'name' | 'scope'>, value: string) => apiRequest<void>(skill(id, '/credentials'), json('PUT', { capability_id: credential.capability_id, credential_name: credential.name, scope: credential.scope, value })),
  removeCredential: (id: string, credential: Pick<Credential, 'capability_id' | 'name' | 'scope'>) => apiRequest<void>(skill(id, `/credentials/${credential.scope}/${encodeURIComponent(credential.capability_id)}/${encodeURIComponent(credential.name)}`), { method: 'DELETE' }),
  setNetworkAccess: (id: string, partId: string, allowed: boolean) => apiRequest<void>(skill(id, '/network/access'), json('PUT', { capability_id: partId, access: allowed ? 'allow' : 'deny' })),
  allowHost: (id: string, partId: string, host: string) => apiRequest<void>(skill(id, '/network/hosts'), json('PUT', { capability_id: partId, host, policy: 'allow' })),
  removeHost: (id: string, partId: string, host: string) => apiRequest<void>(skill(id, '/network/hosts'), json('DELETE', { capability_id: partId, host })),
  download: (id: string, partId: string) => apiRequest<void>(skill(id, `/capabilities/${encodeURIComponent(partId)}/image`), json('POST')),
  rate: (id: string, rating: number) => apiRequest<void>(skill(id, '/rating'), json('PUT', { rating })),
  checkUpdates: () => apiRequest<void>('/api/v1/agents/check-updates', json('POST')),
  startUpdate: (entry_json: string) => apiRequest<{ job_id: string }>('/api/v1/agents/updates', json('POST', { entry_json })),
  updateStatus: (jobId: string) => apiRequest<UpdateJob>(`/api/v1/agents/updates/${encodeURIComponent(jobId)}`),
}
