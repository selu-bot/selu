import { ApiError } from '../../api'
import type { CatalogueSkill, Credential, InstalledSkill, Policy, SkillDetail, SkillPart, SkillSetup, SkillsSnapshot, Tool, UpdateJob } from './api'

/** The server reports "not set" for a tool nobody decided on; such a tool is blocked. */
export function policyOf(value: string): Policy {
  return value === 'allow' || value === 'ask' ? value : 'block'
}

export type SkillState = 'setup' | 'update' | 'ready'
export function skillState(skill: Pick<InstalledSkill, 'setup_complete' | 'update_available'>): SkillState {
  if (!skill.setup_complete) return 'setup'
  return skill.update_available ? 'update' : 'ready'
}

/** Catalogue entries that are not on this Selu yet. */
export function skillsToAdd(snapshot: Pick<SkillsSnapshot, 'installed' | 'marketplace'>): CatalogueSkill[] {
  const installed = new Set(snapshot.installed.map((skill) => skill.id))
  return snapshot.marketplace.filter((entry) => !entry.is_installed && !installed.has(entry.id))
}

export type SheetView =
  | { kind: 'closed' }
  | { kind: 'add'; entry: CatalogueSkill }
  | { kind: 'setup'; skill: InstalledSkill; update: boolean }
  | { kind: 'updating'; skill: InstalledSkill }
  | { kind: 'detail'; skill: InstalledSkill; entry: CatalogueSkill | null }

/**
 * What the one sheet shows for the chosen skill. A skill that is being updated
 * shows its progress, one that still needs set-up shows the set-up steps, an
 * installed one shows its page, and one from the catalogue offers to add it.
 */
export function sheetView(
  snapshot: Pick<SkillsSnapshot, 'installed' | 'marketplace'> | undefined,
  openId: string | null,
  setup: { id: string; update: boolean } | null,
  updatingId: string | null,
): SheetView {
  if (!snapshot || !openId) return { kind: 'closed' }
  const skill = snapshot.installed.find((item) => item.id === openId)
  const entry = snapshot.marketplace.find((item) => item.id === openId) ?? null
  if (skill) {
    if (updatingId === openId) return { kind: 'updating', skill }
    if (setup?.id === openId) return { kind: 'setup', skill, update: setup.update }
    if (!skill.setup_complete) return { kind: 'setup', skill, update: false }
    return { kind: 'detail', skill, entry }
  }
  return entry ? { kind: 'add', entry } : { kind: 'closed' }
}

/** The answers a set-up form starts with: declared defaults and the author's recommended permissions. */
export function setupDefaults(setup: Pick<SkillSetup, 'steps' | 'permissions'>) {
  return {
    values: Object.fromEntries(setup.steps.filter((step) => step.kind === 'input').map((step) => [step.id, step.default_value])) as Record<string, string>,
    policies: Object.fromEntries(setup.permissions.map((permission) => [permission.key, policyOf(permission.recommended)])) as Record<string, Policy>,
  }
}

/** The flat key/value form the set-up endpoint reads: `step_<id>` answers and three `policy_*` keys per tool. */
export function setupPayload(setup: Pick<SkillSetup, 'permissions'>, values: Record<string, string>, policies: Record<string, Policy>): Record<string, string> {
  const payload: Record<string, string> = {}
  for (const [id, value] of Object.entries(values)) payload[`step_${id}`] = value
  for (const permission of setup.permissions) {
    payload[`policy_cap_${permission.key}`] = permission.capability_id
    payload[`policy_tool_${permission.key}`] = permission.tool_name
    payload[`policy_val_${permission.key}`] = policies[permission.key] ?? policyOf(permission.recommended)
  }
  return payload
}

export type UpdatePhase = 'preparing' | 'downloading' | 'finishing' | 'done' | 'needs-setup' | 'failed'
export function updatePhase(job: Pick<UpdateJob, 'done' | 'success' | 'progress' | 'message_key' | 'redirect_to'> | undefined): UpdatePhase {
  if (!job) return 'preparing'
  if (job.done) {
    if (!job.success) return 'failed'
    return job.redirect_to || job.message_key.endsWith('setup_required') ? 'needs-setup' : 'done'
  }
  if (job.progress >= 90) return 'finishing'
  return job.progress >= 20 ? 'downloading' : 'preparing'
}

export function allTools(detail: Pick<SkillDetail, 'capabilities' | 'builtin_permissions'>): Tool[] {
  return [...detail.capabilities.flatMap((part) => part.tools), ...detail.builtin_permissions]
}

export function allCredentials(detail: Pick<SkillDetail, 'capabilities'>): Credential[] {
  return detail.capabilities.flatMap((part) => part.credentials)
}

/** Required private details that nobody has saved yet — the skill cannot work without them. */
export function missingCredentials(detail: Pick<SkillDetail, 'capabilities'>): Credential[] {
  return allCredentials(detail).filter((credential) => credential.required && !credential.is_set)
}

/** Parts of the skill whose files still have to be downloaded before it can run. */
export function partsToDownload(detail: Pick<SkillDetail, 'capabilities'>): SkillPart[] {
  return detail.capabilities.filter((part) => part.image_status === 'missing')
}

/**
 * Parts that may only reach a list of addresses, or that were cut off from the
 * internet. Only these need the "advanced" address list: a skill pointed at
 * your own server cannot reach it until its address is on the list.
 */
export function partsWithAddressList(detail: Pick<SkillDetail, 'capabilities'>): SkillPart[] {
  return detail.capabilities.filter((part) => part.effective_network_mode === 'allowlist' || part.network_access_policy === 'deny' || part.host_policies.some((rule) => rule.removable))
}

export const credentialKey = (credential: Pick<Credential, 'capability_id' | 'name' | 'scope'>) => `${credential.scope}:${credential.capability_id}:${credential.name}`
export const toolKey = (tool: Pick<Tool, 'capability_id' | 'name'>) => `${tool.capability_id}:${tool.name}`

export type SkillProblem = 'docker' | 'catalogue' | 'gone' | 'busy' | null
/** The few failures worth explaining in their own words; everything else gets the general wording. */
export function skillProblem(error: unknown): SkillProblem {
  if (!(error instanceof ApiError)) return null
  switch (error.code) {
    case 'docker_unavailable': return 'docker'
    case 'marketplace_unavailable': return 'catalogue'
    case 'agent_not_found': case 'agent_setup_not_found': case 'capability_not_found': return 'gone'
    case 'agent_conflict': return 'busy'
    default: return null
  }
}
