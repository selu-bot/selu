import { describe, expect, it } from 'vitest'
import { checkTone, countdown, fieldKey, imageSource, inOrder, inputFor, lostByLeaving, needingYou, safeLink, secondsLeft, showsInput, statusTone, stepIsOver, stepMissing, stepValues, stillMissing, valuesToSend, withSkill, worstLoss, type MySkill, type SkillField, type StepField } from './mySkillsApi'
import { connectableSkill, rowConnects, type WatchGroup, type WatchItem } from './watchingApi'

const field = (name: string, extra: Partial<SkillField> = {}): SkillField => ({ capability_id: 'lists', name, label: name, hint: null, required: true, secret: true, is_set: false, set_at: null, ...extra })
const skill = (id: string, status: string, fields: SkillField[] = []): MySkill => ({ id, name: id, status, status_line: '', fields, provider_ids: [`skill:${id}`], can_check: false, check: null })
const group = (skillInfo?: { id: string; status: string } | null): Pick<WatchGroup, 'provider'> => ({
  provider: { id: 'skill:lists', origin: 'skill', name: 'Lists', status: 'ok', needs_newer_selu: false, problems: [], skill: skillInfo },
})
const row = (code: string | null): Pick<WatchItem, 'problem'> => ({ problem: code ? { code, message: '' } : null })

describe('what a person fills in for a skill', () => {
  it('sends only what was typed into, trimmed, and never a key the server did not list', () => {
    const fields = [field('MAIL', { secret: false }), field('PW'), field('NOTE', { required: false })]
    const typed = { [fieldKey(fields[0])]: ' a@b.example ', [fieldKey(fields[1])]: '   ', [fieldKey({ capability_id: 'other', name: 'PW' })]: 'stray' }
    expect(valuesToSend(fields, typed)).toEqual([{ capability_id: 'lists', name: 'MAIL', value: 'a@b.example' }])
  })

  it('asks for the required fields that are neither stored nor typed', () => {
    const fields = [field('MAIL'), field('PW', { is_set: true }), field('NOTE', { required: false })]
    expect(stillMissing(fields, {}).map((entry) => entry.name)).toEqual(['MAIL'])
    expect(stillMissing(fields, { [fieldKey(fields[0])]: 'x' })).toEqual([])
    expect(stillMissing(fields, { [fieldKey(fields[0])]: '  ' }).map((entry) => entry.name)).toEqual(['MAIL'])
  })

  it('shows an input for what is not stored yet and for what is being replaced, never a stored value', () => {
    const stored = field('PW', { is_set: true })
    expect(showsInput(field('MAIL'), new Set())).toBe(true)
    expect(showsInput(stored, new Set())).toBe(false)
    expect(showsInput(stored, new Set([fieldKey(stored)]))).toBe(true)
  })

  it('tells two fields of the same name in different parts apart', () => {
    expect(fieldKey({ capability_id: 'a', name: 'KEY' })).not.toBe(fieldKey({ capability_id: 'b', name: 'KEY' }))
  })
})

describe('the list of skills', () => {
  it('puts what waits for the person first and keeps the server’s order otherwise', () => {
    const skills = [skill('a', 'connected'), skill('b', 'needs_you'), skill('c', 'waiting'), skill('d', 'needs_you')]
    expect(inOrder(skills).map((entry) => entry.id)).toEqual(['b', 'd', 'a', 'c'])
    expect(needingYou(skills)).toBe(2)
    expect(needingYou(undefined)).toBe(0)
  })

  it('replaces one skill by what the server answered', () => {
    const skills = [skill('a', 'needs_you'), skill('b', 'connected')]
    expect(withSkill(skills, skill('a', 'connected'))?.map((entry) => entry.status)).toEqual(['connected', 'connected'])
    expect(withSkill(undefined, skill('a', 'connected'))).toBeUndefined()
  })

  it('treats a status or an outcome it does not know as nothing special', () => {
    expect(statusTone('connected')).toBe('success')
    expect(statusTone('needs_you')).toBe('warning')
    expect(statusTone('waiting')).toBe('info')
    expect(statusTone('something_new')).toBe('neutral')
    expect(checkTone({ outcome: 'worked' })).toBe('success')
    expect(checkTone({ outcome: 'failed' })).toBe('error')
    expect(checkTone({ outcome: 'something_new' })).toBe('info')
    expect(checkTone(null)).toBe('info')
  })
})

describe('Connect in What I watch', () => {
  it('is offered only where the person can connect the skill themselves', () => {
    expect(connectableSkill(group({ id: 'lists', status: 'needs_you' }))).toBe('lists')
    // Waiting for whoever looks after this Selu: there is no form for this person.
    expect(connectableSkill(group({ id: 'lists', status: 'waiting' }))).toBeNull()
    expect(connectableSkill(group({ id: 'lists', status: 'connected' }))).toBeNull()
    // An older Selu, a phone, Selu's own: no skill named.
    expect(connectableSkill(group())).toBeNull()
    expect(connectableSkill(group(null))).toBeNull()
  })

  it('is offered on a row only when connecting is what puts it right', () => {
    const connectable = group({ id: 'lists', status: 'needs_you' })
    expect(rowConnects(connectable, row('not_set_up'))).toBe('lists')
    expect(rowConnects(connectable, row('blocked'))).toBeNull()
    expect(rowConnects(connectable, row('tool_failed'))).toBeNull()
    expect(rowConnects(connectable, row(null))).toBeNull()
    expect(rowConnects(group({ id: 'lists', status: 'waiting' }), row('not_set_up'))).toBeNull()
  })
})

describe('leaving while a skill leads through its steps', () => {
  it('costs the code while one is shown, so the sheet asks first', () => {
    expect(lostByLeaving({ state: 'show', code: 'ABCD-EFGH' })).toBe('code')
    // Something else to use on the other side: a picture to scan, a page to open.
    expect(lostByLeaving({ state: 'show', code: null })).toBe('shown')
    expect(lostByLeaving({ state: 'show', code: '  ' })).toBe('shown')
    expect(lostByLeaving({ state: 'show' })).toBe('shown')
  })

  it('costs nothing before anything is shown and once the steps are over', () => {
    expect(lostByLeaving(null)).toBeNull()
    expect(lostByLeaving(undefined)).toBeNull()
    expect(lostByLeaving({ state: 'input' })).toBeNull()
    expect(lostByLeaving({ state: 'done' })).toBeNull()
    // A code a failed step still carries is of no use any more.
    expect(lostByLeaving({ state: 'failed', code: 'ABCD-EFGH' })).toBeNull()
    expect(lostByLeaving({ state: 'something-new' })).toBeNull()
  })

  it('asks about the code first when several things are under way', () => {
    expect(worstLoss([])).toBeNull()
    expect(worstLoss(['shown'])).toBe('shown')
    expect(worstLoss(['shown', 'code', 'shown'])).toBe('code')
    expect(worstLoss(new Map([['a', 'shown' as const]]).values())).toBe('shown')
  })
})

describe('the steps a skill leads through itself', () => {
  const asked = (name: string, extra: Partial<StepField> = {}): StepField => ({ name, label: name, type: 'text', hint: null, required: true, ...extra })

  it('sends what was typed into the step’s own fields, trimmed, and nothing else', () => {
    const fields = [asked('number', { type: 'phone' }), asked('note', { required: false })]
    expect(stepValues(fields, { number: ' +00 123 ', note: '  ', stray: 'x' })).toEqual({ number: '+00 123' })
    expect(stepMissing(fields, { note: 'x' })).toEqual(['number'])
    expect(stepMissing(fields, { number: ' 1 ' })).toEqual([])
  })

  it('gives every kind of field the right keyboard and hides only what is secret', () => {
    expect(inputFor({ type: 'phone' })).toEqual({ type: 'tel', inputMode: 'tel', secret: false })
    expect(inputFor({ type: 'email' })).toEqual({ type: 'email', inputMode: 'email', secret: false })
    expect(inputFor({ type: 'number' })).toEqual({ type: 'text', inputMode: 'numeric', secret: false })
    expect(inputFor({ type: 'secret' }).secret).toBe(true)
    expect(inputFor({ type: 'code' })).toEqual({ type: 'text', inputMode: 'text', secret: false })
    expect(inputFor({ type: 'something-new' })).toEqual({ type: 'text', inputMode: 'text', secret: false })
  })

  it('counts down to the moment a code runs out and never below zero', () => {
    const now = Date.parse('2026-12-19T10:00:00Z')
    expect(secondsLeft('2026-12-19T10:02:40Z', now)).toBe(160)
    expect(secondsLeft('2026-12-19T09:59:00Z', now)).toBe(0)
    expect(secondsLeft(null, now)).toBeNull()
    expect(secondsLeft('soon', now)).toBeNull()
    expect(countdown(160)).toBe('2:40')
    expect(countdown(5)).toBe('0:05')
  })

  it('shows only pictures and links of the kinds that are safe to show', () => {
    expect(imageSource({ media_type: 'image/png', data: 'iVBORw0KGgo=' })).toBe('data:image/png;base64,iVBORw0KGgo=')
    expect(imageSource({ media_type: 'image/svg+xml', data: 'PHN2Zz4=' })).toBeNull()
    expect(imageSource({ media_type: 'image/png', data: '"><script>' })).toBeNull()
    expect(imageSource(null)).toBeNull()
    expect(safeLink({ url: 'https://example.org/sign-in?x=1' })).toBe('https://example.org/sign-in?x=1')
    expect(safeLink({ url: 'http://example.org' })).toBeNull()
    expect(safeLink({ url: 'javascript:alert(1)' })).toBeNull()
    expect(safeLink({ url: 'not a link' })).toBeNull()
    expect(safeLink(null)).toBeNull()
  })

  it('knows when connecting is over, and shows a pause as something to wait for', () => {
    expect(stepIsOver({ state: 'done' })).toBe(true)
    expect(stepIsOver({ state: 'failed' })).toBe(true)
    expect(stepIsOver({ state: 'show' })).toBe(false)
    expect(stepIsOver({ state: 'input' })).toBe(false)
    expect(statusTone('paused')).toBe('info')
  })
})
