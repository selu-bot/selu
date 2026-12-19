import { describe, expect, it } from 'vitest'
import { ApiError } from '../../api'
import type { CatalogueSkill, InstalledSkill, SkillDetail, SkillPart } from './api'
import { skillMessages } from './messages'
import { allCredentials, allTools, declarationProblemKind, missingCredentials, partsToDownload, partsWithAddressList, policyChoices, policyOf, problemsToShow, setupDefaults, setupPayload, sheetView, shownPolicy, skillProblem, skillState, skillsToAdd, updatePhase, watchGroupsOf } from './skills'

const installed = (extra: Partial<InstalledSkill> = {}): InstalledSkill => ({ id: 'mail', name: 'Mail', version: '1.0.0', capability_count: 1, is_bundled: false, setup_complete: true, auto_update: false, update_available: false, marketplace_version: '1.0.0', ...extra })
const entry = (extra: Partial<CatalogueSkill> = {}): CatalogueSkill => ({ id: 'mail', name: 'Mail', description: 'Reads your mail.', version: '1.1.0', author: 'Selu', is_installed: true, installed_version: '1.0.0', update_available: false, entry_json: '{"id":"mail"}', ...extra })
const part = (extra: Partial<SkillPart> = {}): SkillPart => ({ id: 'mail-reader', image_status: 'available', effective_network_mode: 'any', network_access_policy: 'allow', host_policies: [], tools: [], credentials: [], ...extra })

describe('skill list', () => {
  it('treats a tool nobody decided on as blocked', () => {
    expect(policyOf('allow')).toBe('allow')
    expect(policyOf('ask')).toBe('ask')
    expect(policyOf('block')).toBe('block')
    expect(policyOf('not set')).toBe('block')
  })

  it('never offers Allow for a tool that asks by itself, and never shows one that was left over', () => {
    expect(policyChoices()).toEqual(['allow', 'ask', 'block'])
    expect(policyChoices(null)).toEqual(['allow', 'ask', 'block'])
    expect(policyChoices('per_recipient')).toEqual(['ask', 'block'])
    expect(policyChoices('always')).toEqual(['ask', 'block'])
    // Somebody stored Allow before the tool said whom it reaches: what happens is that it asks.
    expect(shownPolicy('allow', 'always')).toBe('ask')
    expect(shownPolicy('allow', 'per_recipient')).toBe('ask')
    expect(shownPolicy('block', 'always')).toBe('block')
    expect(shownPolicy('allow')).toBe('allow')
    // Both languages say why.
    for (const copy of Object.values(skillMessages)) expect([copy.asksAlways, copy.asksPerRecipient].every(Boolean)).toBe(true)
  })

  it('shows set-up before an update', () => {
    expect(skillState(installed())).toBe('ready')
    expect(skillState(installed({ update_available: true }))).toBe('update')
    expect(skillState(installed({ setup_complete: false, update_available: true }))).toBe('setup')
  })

  it('offers only skills that are not on this Selu yet', () => {
    const snapshot = { installed: [installed()], marketplace: [entry(), entry({ id: 'weather', name: 'Weather', is_installed: false }), entry({ id: 'mail', is_installed: false })] }
    expect(skillsToAdd(snapshot).map((item) => item.id)).toEqual(['weather'])
  })
})

describe('the one sheet per skill', () => {
  const snapshot = { installed: [installed(), installed({ id: 'new', setup_complete: false })], marketplace: [entry(), entry({ id: 'weather', is_installed: false })] }

  it('is closed without a chosen skill, without data, or for a skill that is gone', () => {
    expect(sheetView(snapshot, null, null, null).kind).toBe('closed')
    expect(sheetView(undefined, 'mail', null, null).kind).toBe('closed')
    expect(sheetView(snapshot, 'removed', null, null).kind).toBe('closed')
  })

  it('offers to add a skill from the catalogue', () => {
    expect(sheetView(snapshot, 'weather', null, null)).toMatchObject({ kind: 'add', entry: { id: 'weather' } })
  })

  it('shows set-up for a skill that still needs it, and when set-up is asked for again', () => {
    expect(sheetView(snapshot, 'new', null, null)).toMatchObject({ kind: 'setup', update: false })
    expect(sheetView(snapshot, 'mail', { id: 'mail', update: true }, null)).toMatchObject({ kind: 'setup', update: true })
    expect(sheetView(snapshot, 'mail', { id: 'new', update: false }, null).kind).toBe('detail')
  })

  it('shows the skill itself with its catalogue entry, or without one for a skill that is not in the catalogue', () => {
    expect(sheetView(snapshot, 'mail', null, null)).toMatchObject({ kind: 'detail', entry: { id: 'mail' } })
    expect(sheetView({ ...snapshot, marketplace: [] }, 'mail', null, null)).toMatchObject({ kind: 'detail', entry: null })
  })

  it('shows the progress of a running update before anything else', () => {
    expect(sheetView(snapshot, 'mail', { id: 'mail', update: false }, 'mail').kind).toBe('updating')
    expect(sheetView(snapshot, 'mail', null, 'new').kind).toBe('detail')
  })
})

describe('set-up form', () => {
  const setup = {
    steps: [
      { id: 'server', kind: 'input' as const, label: 'Server', description: '', default_value: 'https://mail.example', validation: '' },
      { id: 'check', kind: 'test' as const, label: 'Check', description: '', default_value: '', validation: '' },
    ],
    permissions: [
      { key: 'mail_read', capability_id: 'mail-reader', tool_name: 'read', display_name: 'Read mail', description: '', recommended: 'allow' },
      { key: 'mail_send', capability_id: 'mail-reader', tool_name: 'send', display_name: 'Send mail', description: '', recommended: 'ask' },
    ],
  }

  it('starts with the declared defaults and the suggested permissions', () => {
    expect(setupDefaults(setup)).toEqual({ values: { server: 'https://mail.example' }, policies: { mail_read: 'allow', mail_send: 'ask' } })
  })

  it('sends answers as step_<id> and three policy keys per tool, as the server reads them', () => {
    expect(setupPayload(setup, { server: 'https://my.example' }, { mail_read: 'allow', mail_send: 'block' })).toEqual({
      step_server: 'https://my.example',
      policy_cap_mail_read: 'mail-reader', policy_tool_mail_read: 'read', policy_val_mail_read: 'allow',
      policy_cap_mail_send: 'mail-reader', policy_tool_mail_send: 'send', policy_val_mail_send: 'block',
    })
  })

  it('falls back to the suggestion for a tool without a choice', () => {
    expect(setupPayload(setup, {}, {}).policy_val_mail_send).toBe('ask')
  })
})

describe('update progress', () => {
  const job = { done: false, success: false, progress: 5, message_key: 'agents.update.phase.preparing', redirect_to: null }

  it('moves from preparing through downloading to finishing', () => {
    expect(updatePhase(undefined)).toBe('preparing')
    expect(updatePhase(job)).toBe('preparing')
    expect(updatePhase({ ...job, progress: 45 })).toBe('downloading')
    expect(updatePhase({ ...job, progress: 90 })).toBe('finishing')
  })

  it('tells a finished update from one that needs set-up and one that failed', () => {
    expect(updatePhase({ ...job, done: true, success: true, progress: 100, message_key: 'agents.update.success.updated' })).toBe('done')
    expect(updatePhase({ ...job, done: true, success: true, progress: 100, message_key: 'agents.update.success.setup_required' })).toBe('needs-setup')
    expect(updatePhase({ ...job, done: true, success: true, progress: 100, message_key: 'x', redirect_to: '/app/system/skills' })).toBe('needs-setup')
    expect(updatePhase({ ...job, done: true, success: false, progress: 100, message_key: 'agents.update.error.failed' })).toBe('failed')
  })
})

describe('a skill\'s page', () => {
  const tool = (name: string, capability_id = 'mail-reader') => ({ capability_id, name, display_name: name, description: '', policy: 'allow', global_default: 'allow', has_override: false })
  const credential = (name: string, required: boolean, is_set: boolean) => ({ capability_id: 'mail-reader', name, scope: 'user' as const, description: '', required, is_set })
  const detail: Pick<SkillDetail, 'capabilities' | 'builtin_permissions'> = {
    capabilities: [
      part({ tools: [tool('read'), tool('send')], credentials: [credential('password', true, false), credential('signature', false, false), credential('server', true, true)] }),
      part({ id: 'mail-sync', image_status: 'missing', effective_network_mode: 'allowlist', host_policies: [{ host: 'imap.example', policy: 'allow', source: 'default', removable: false }] }),
      part({ id: 'offline', effective_network_mode: 'none' }),
    ],
    builtin_permissions: [tool('remember', 'builtin')],
  }

  it('lists every tool once, the skill\'s own first', () => {
    expect(allTools(detail).map((item) => item.name)).toEqual(['read', 'send', 'remember'])
  })

  it('names only the required details that are still missing', () => {
    expect(allCredentials(detail)).toHaveLength(3)
    expect(missingCredentials(detail).map((item) => item.name)).toEqual(['password'])
  })

  it('finds the parts that still need a download', () => {
    expect(partsToDownload(detail).map((item) => item.id)).toEqual(['mail-sync'])
  })

  it('shows the address list only where a skill is limited to one, was cut off, or has an address of its own', () => {
    expect(partsWithAddressList(detail).map((item) => item.id)).toEqual(['mail-sync'])
    expect(partsWithAddressList({ capabilities: [part({ network_access_policy: 'deny' })] })).toHaveLength(1)
    expect(partsWithAddressList({ capabilities: [part({ host_policies: [{ host: 'my.example', policy: 'allow', source: 'custom', removable: true }] })] })).toHaveLength(1)
    expect(partsWithAddressList({ capabilities: [part()] })).toHaveLength(0)
  })
})

describe('failures worth their own words', () => {
  it('recognises the server codes and leaves the rest to the general wording', () => {
    expect(skillProblem(new ApiError(503, 'docker_unavailable'))).toBe('docker')
    expect(skillProblem(new ApiError(502, 'marketplace_unavailable'))).toBe('catalogue')
    expect(skillProblem(new ApiError(404, 'agent_not_found'))).toBe('gone')
    expect(skillProblem(new ApiError(409, 'agent_conflict'))).toBe('busy')
    expect(skillProblem(new ApiError(500, 'internal_error'))).toBeNull()
    expect(skillProblem(new TypeError('offline'))).toBeNull()
  })
})

describe('words shown to people', () => {
  it('never calls a skill anything else', () => {
    const banned = /\b(agents?|agenten|plugins?|capabilit(y|ies)|providers?|anbieter|connectors?|triggers?|schedules?|zeitpl[aä]ne?)\b/i
    for (const language of ['en', 'de'] as const) {
      for (const [key, text] of Object.entries(skillMessages[language])) expect(banned.test(text), `${language}.${key}: ${text}`).toBe(false)
    }
  })
})

describe('what a skill can watch', () => {
  const group = (id: string, problems: { code: string; at: string }[] = []): import('../selu/watchingApi').WatchGroup => ({ provider: { id, origin: 'skill', name: id, status: 'ok', needs_newer_selu: false, problems }, items: [] })
  const capability = (id: string) => ({ id }) as SkillPart

  it('finds the groups its own parts declared, and no one else’s', () => {
    const groups = [group('skill:pim'), group('skill:ledger'), group('device:pim'), group('skill:pim-extra')]
    expect(watchGroupsOf({ capabilities: [capability('pim'), capability('pim-extra')] }, groups).map((item) => item.provider.id)).toEqual(['skill:pim', 'skill:pim-extra'])
    expect(watchGroupsOf({ capabilities: [capability('weather-api')] }, groups)).toEqual([])
    expect(watchGroupsOf({ capabilities: [capability('pim')] }, undefined)).toEqual([])
  })

  it('has a plain sentence for every problem, also one it has never heard of', () => {
    expect(declarationProblemKind('tool_not_found')).toBe('tool')
    expect(declarationProblemKind('tool_not_read_only')).toBe('notReadOnly')
    expect(declarationProblemKind('label_missing_language')).toBe('label')
    expect(declarationProblemKind('bad_path')).toBe('path')
    expect(declarationProblemKind('unknown_concept')).toBe('concept')
    expect(declarationProblemKind('unknown_kind')).toBe('kind')
    expect(declarationProblemKind('duplicate_id')).toBe('name')
    expect(declarationProblemKind('bad_value')).toBe('value')
    expect(declarationProblemKind('contract_missing')).toBe('format')
    expect(declarationProblemKind('something_new')).toBe('other')
  })

  it('does not list being made for a newer Selu, or skipped settings, as problems', () => {
    expect(problemsToShow([{ code: 'contract_too_new', at: 'contract' }, { code: 'unknown_key', at: 'watchers[0].colour' }, { code: 'bad_path', at: 'watchers[1].items' }]))
      .toEqual([{ code: 'bad_path', at: 'watchers[1].items' }])
  })
})
