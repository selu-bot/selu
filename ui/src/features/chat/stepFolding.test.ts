import { describe, expect, it } from 'vitest'
import type { Message } from '../../api'
import { conversationRows, foldIsOpen, isStepMessage, isToolCallPlaceholder, runningSteps, stepKind, stepLines, stepsOf, toggleFold, toldSteps, type Place, type Row } from './stepFolding'

let next = 0
const message = (role: Message['role'], content: string, extra: Partial<Message> = {}): Message => ({ id: `m${next += 1}`, role, content, created_at: '2026-12-22T10:00:00Z', compacted: false, ...extra })
const said = (content = 'Can you move it?') => message('user', content)
const answer = (content = 'Done.') => message('assistant', content)
/** A "[calling …]" stand-in with its calls as the server stores them. */
const calls = (...names: string[]) => message('assistant', names.map((name) => `[calling ${name}]`).join('\n'), { tool_calls: names.map((name, index) => ({ id: `${name}#${index}`, name, arguments: {} })) })
const result = (callId: string | null, content = 'ok', failed = false) => message('tool', content, { tool_call_id: callId, failed })
const shape = (rows: Row[]) => rows.map((row) => row.type === 'message' ? row.message.role : `${row.type}:${row.messages.length}`)

describe('what counts as a step', () => {
  it('is a "[calling …]" stand-in or what a tool gave back', () => {
    expect(isStepMessage(calls('calendar_list'))).toBe(true)
    expect(isStepMessage(message('assistant', '[calling a]\n[calling b]'))).toBe(true)
    expect(isStepMessage(result('x'))).toBe(true)
    expect(isStepMessage(answer('I saw [calling support] in the notes.'))).toBe(false)
    expect(isStepMessage(said('[calling me]'))).toBe(false)
    expect(isToolCallPlaceholder(result('x'))).toBe(false)
  })

  it('reads what a step worked with off the tool’s name', () => {
    expect(stepKind('google-calendar__list_events')).toBe('calendar')
    expect(stepKind('memory_search')).toBe('memory')
    expect(stepKind('web-browser__search')).toBe('webSearch')
    expect(stepKind('gmail__read_inbox')).toBe('email')
    expect(stepKind('get_forecast')).toBe('weather')
    expect(stepKind('geocode')).toBe('location')
    expect(stepKind('read_pdf')).toBe('document')
    expect(stepKind('describe_photo')).toBe('image')
    expect(stepKind('private_internal_tool')).toBe('other')
  })
})

describe('the steps of a run', () => {
  it('pairs a result with the call it names, whatever the order', () => {
    const call = calls('calendar_list', 'memory_search')
    const memory = result('memory_search#1', 'remembered')
    const calendar = result('calendar_list#0', 'events')
    expect(stepsOf([call, memory, calendar])).toEqual([
      { kind: 'calendar', failed: false, result: calendar },
      { kind: 'memory', failed: false, result: memory },
    ])
  })

  it('pairs by order when nothing names the call', () => {
    const first = message('tool', 'one')
    const second = message('tool', 'two')
    const steps = stepsOf([message('assistant', '[calling calendar_list]\n[calling get_forecast]'), first, second])
    expect(steps.map((step) => [step.kind, step.result?.content])).toEqual([['calendar', 'one'], ['weather', 'two']])
  })

  it('never gives a named result to another call, and the unnamed one takes what is left', () => {
    const call = calls('calendar_list', 'memory_search')
    const unnamed = message('tool', 'left over')
    const named = result('calendar_list#0', 'events')
    const steps = stepsOf([call, unnamed, named])
    expect(steps.map((step) => step.result?.content)).toEqual(['events', 'left over'])
  })

  it('takes the names from the text when the calls are not stored', () => {
    expect(stepsOf([message('assistant', '[calling web-browser__search]\n[calling fixture_unknown_step]')]).map((step) => step.kind)).toEqual(['webSearch', 'other'])
    // Stored calls win over the text.
    expect(stepsOf([message('assistant', '[calling persisted_placeholder]', { tool_calls: [{ name: 'memory_search' }] })]).map((step) => step.kind)).toEqual(['memory'])
  })

  it('counts what a tool gave back with no call before it as a step of its own', () => {
    const orphan = result('gone', 'something')
    const call = calls('calendar_list')
    expect(stepsOf([orphan, call])).toEqual([{ kind: 'other', failed: false, result: orphan }, { kind: 'calendar', failed: false, result: null }])
  })

  it('knows a step that did not work by its result', () => {
    const steps = stepsOf([calls('calendar_list', 'calendar_add'), result('calendar_list#0'), result('calendar_add#1', 'no', true)])
    expect(steps.map((step) => step.failed)).toEqual([false, true])
    // A server from before says nothing: then it worked.
    expect(stepsOf([calls('calendar_list'), message('tool', 'ok')])[0].failed).toBe(false)
  })
})

describe('the rows of a conversation', () => {
  it('makes one row of steps that follow each other', () => {
    const rows = conversationRows([said(), calls('calendar_list'), result('calendar_list#0'), calls('calendar_add'), result('calendar_add#0'), answer()])
    expect(shape(rows)).toEqual(['user', 'steps:4', 'assistant'])
    expect(rows[1].type === 'steps' && rows[1].steps.length).toBe(2)
  })

  it('splits the steps where something was said between them', () => {
    const rows = conversationRows([said(), calls('calendar_list'), result('calendar_list#0'), answer('One moment…'), calls('calendar_add'), result('calendar_add#0'), answer()])
    expect(shape(rows)).toEqual(['user', 'steps:2', 'assistant', 'steps:2', 'assistant'])
  })

  it('leaves out what is hidden without splitting the steps around it', () => {
    const card = answer('**Rain**\n\nUmbrella.')
    const messages = [said(), calls('calendar_list'), result('calendar_list#0'), card, calls('calendar_add'), result('calendar_add#0'), answer()]
    expect(shape(conversationRows(messages, new Map<string, Place>([[card.id, 'hidden']])))).toEqual(['user', 'steps:4', 'assistant'])
    // A card that shows splits them, whole or as a line.
    expect(shape(conversationRows(messages, new Map<string, Place>([[card.id, 'whole']])))).toEqual(['user', 'steps:2', 'assistant', 'steps:2', 'assistant'])
    expect(shape(conversationRows(messages, new Map<string, Place>([[card.id, 'folded']])))).toEqual(['user', 'steps:2', 'fold:1', 'steps:2', 'assistant'])
  })

  it('never shows a note of the system’s, and it splits nothing', () => {
    expect(shape(conversationRows([calls('calendar_list'), message('system', 'note'), result('calendar_list#0')]))).toEqual(['steps:2'])
  })

  it('makes one row of folded messages that follow each other', () => {
    const [a, b, c] = [answer('a'), answer('b'), answer('c')]
    const places = new Map<string, Place>([[a.id, 'folded'], [b.id, 'folded'], [c.id, 'folded']])
    expect(shape(conversationRows([a, b, said(), c], places))).toEqual(['fold:2', 'user', 'fold:1'])
  })

  it('names a row after its last message, so it is the same row when older messages join above', () => {
    const [call, back] = [calls('calendar_list'), result('calendar_list#0')]
    const before = conversationRows([back, answer()])
    const after = conversationRows([said(), call, back, answer()])
    expect(before[0].id).toBe(after[1].id)
  })
})

describe('the steps of a turn that is under way', () => {
  it('are the last run of steps while nothing was said after it', () => {
    const rows = conversationRows([said(), calls('a'), result('a#0'), answer(), said(), calls('calendar_list'), result('calendar_list#0')])
    expect(runningSteps(rows)).toBe(rows[rows.length - 1])
  })

  it('are none once the question was only just asked: the steps before belong to an earlier turn', () => {
    expect(runningSteps(conversationRows([said(), calls('a'), result('a#0'), answer(), said()]))).toBeNull()
    expect(runningSteps(conversationRows([said(), calls('a'), result('a#0'), answer()]))).toBeNull()
    expect(runningSteps([])).toBeNull()
  })

  it('are still the last run when a card arrived meanwhile', () => {
    const [whole, folded] = [answer('card'), answer('card')]
    const places = new Map<string, Place>([[whole.id, 'whole'], [folded.id, 'folded']])
    const rows = conversationRows([said(), calls('a'), result('a#0'), whole, folded], places)
    expect(runningSteps(rows)).toBe(rows[1])
  })
})

describe('what the lines say', () => {
  const step = (name: string, failed = false) => ({ kind: stepKind(name), failed, result: null })

  it('counts the steps and names what they worked with, in the order it came up', () => {
    const lines = stepLines([step('calendar_list'), step('web_search'), step('calendar_add'), step('fixture'), step('memory_search')])
    expect(lines.done).toEqual({ count: 5, kinds: ['calendar', 'webSearch', 'memory'] })
    expect(lines.failed).toBeNull()
  })

  it('names three things at most and never "other"', () => {
    expect(stepLines([step('calendar'), step('weather'), step('email'), step('memory'), step('x')]).done).toEqual({ count: 5, kinds: ['calendar', 'weather', 'email'] })
    expect(stepLines([step('x'), step('y')]).done).toEqual({ count: 2, kinds: [] })
  })

  it('keeps steps that did not work out of the count and in a line of their own', () => {
    const lines = stepLines([step('calendar_list'), step('calendar_add', true), step('web_search'), step('send_mail', true)])
    expect(lines.done).toEqual({ count: 2, kinds: ['calendar', 'webSearch'] })
    expect(lines.failed).toEqual({ count: 2, kinds: ['calendar', 'email'] })
  })

  it('has only the line of what did not work when nothing worked', () => {
    const lines = stepLines([step('calendar_add', true)])
    expect(lines.done).toBeNull()
    expect(lines.failed).toEqual({ count: 1, kinds: ['calendar'] })
  })

  it('tells equal steps that follow each other once, with how often and everything that came back', () => {
    const [one, two] = [result(null, 'one'), result(null, 'two')]
    const told = toldSteps([
      { kind: 'calendar', failed: false, result: one }, { kind: 'calendar', failed: false, result: null }, { kind: 'calendar', failed: false, result: two },
      { kind: 'webSearch', failed: false, result: null }, { kind: 'calendar', failed: false, result: null },
    ])
    expect(told).toEqual([{ kind: 'calendar', count: 3, results: [one, two] }, { kind: 'webSearch', count: 1, results: [] }, { kind: 'calendar', count: 1, results: [] }])
  })
})

describe('which lines are open', () => {
  it('opens and closes a line by its messages', () => {
    const open = toggleFold(new Set(), ['a', 'b'])
    expect(foldIsOpen(open, ['a', 'b'])).toBe(true)
    expect(foldIsOpen(open, ['c'])).toBe(false)
    expect(foldIsOpen(toggleFold(open, ['a', 'b']), ['a', 'b'])).toBe(false)
  })

  it('keeps a line open when a message joins it, and closes all of it', () => {
    const open = toggleFold(new Set(), ['b'])
    expect(foldIsOpen(open, ['a', 'b', 'c'])).toBe(true)
    expect([...toggleFold(open, ['a', 'b', 'c'])]).toEqual([])
  })
})
