// How a conversation is laid out in rows: what the Selu did on the way to an
// answer folds into one line, and so may cards that came by themselves (the
// Selu chat says which). Pure rules, shared word for word with the phone.
import type { Message } from '../../api'

const TOOL_PLACEHOLDER_PATTERN = /^\s*(?:\[calling [^\]\r\n]+\]\s*)+$/
const TOOL_NAME_PATTERN = /\[calling ([^\]\r\n]+)\]/g

/** What a step worked with. `other`: nothing the person has a word for. */
export type StepKind = 'calendar' | 'document' | 'email' | 'image' | 'location' | 'memory' | 'weather' | 'webSearch' | 'other'

/** What a tool works with, read off its name. The long labels and the short names both come from here. */
export function stepKind(toolName: string): StepKind {
  const name = toolName.toLowerCase()
  if (name.includes('memory') || name.includes('knowledge')) return 'memory'
  if (name.includes('location') || name.includes('geocode') || name.includes('address') || name.includes('map')) return 'location'
  if (name.includes('email') || name.includes('mail') || name.includes('inbox')) return 'email'
  if (name.includes('calendar') || name.includes('event')) return 'calendar'
  if (name.includes('weather') || name.includes('forecast')) return 'weather'
  if (name.includes('image') || name.includes('photo') || name.includes('vision')) return 'image'
  if (name.includes('document') || name.includes('file') || name.includes('pdf')) return 'document'
  if (name.includes('web') || name.includes('browser') || name.includes('search') || name.includes('url') || name.includes('http')) return 'webSearch'
  return 'other'
}

type Call = { id: string | null; name: string }

/** The calls of an assistant message that is only "[calling …]"; null for every other message. */
function callsOf(message: Message): Call[] | null {
  if (message.role !== 'assistant' || !TOOL_PLACEHOLDER_PATTERN.test(message.content)) return null
  const structured = structuredCalls(message.tool_calls)
  if (structured.length) return structured
  return [...message.content.matchAll(TOOL_NAME_PATTERN)].map((match) => ({ id: null, name: match[1].trim() }))
}

function structuredCalls(value: unknown): Call[] {
  if (!Array.isArray(value)) return []
  return value.flatMap((item) => {
    if (typeof item !== 'object' || item === null) return []
    const { id, name } = item as { id?: unknown; name?: unknown }
    return typeof name === 'string' && name.trim() ? [{ id: typeof id === 'string' && id ? id : null, name: name.trim() }] : []
  })
}

/// The engine stores a "[calling <tool>]" stand-in for assistant turns that
/// only invoked tools. Recognize the protocol wrapper even when persisted
/// messages omit the optional `tool_calls` metadata.
export function isToolCallPlaceholder(message: Message): boolean {
  return callsOf(message) !== null
}

/** Part of how an answer came about, not of what was said: a "[calling …]" stand-in or what a tool gave back. */
export function isStepMessage(message: Message): boolean {
  return message.role === 'tool' || isToolCallPlaceholder(message)
}

/** One thing the Selu did on the way, with what came back (when it is there). */
export type Step = { kind: StepKind; failed: boolean; result: Message | null }

/**
 * The steps of a run of step messages: its calls in order, each with its
 * result — the tool message that names the call, else the first step before
 * it that still has none. What a tool gave back with no call before it is a
 * step of its own.
 */
export function stepsOf(messages: Message[]): Step[] {
  type Open = { callId: string | null; kind: StepKind; result: Message | null }
  const calls = messages.map((message) => (callsOf(message) ?? []).map((call): Open => ({ callId: call.id, kind: stepKind(call.name), result: null })))
  // By name first, so a result that says whose it is is never given to another.
  const named = new Set<Message>()
  for (const message of messages) {
    if (message.role !== 'tool' || !message.tool_call_id) continue
    const step = calls.flat().find((candidate) => candidate.callId === message.tool_call_id && candidate.result === null)
    if (step) { step.result = message; named.add(message) }
  }
  const steps: Open[] = []
  messages.forEach((message, index) => {
    steps.push(...calls[index])
    if (message.role !== 'tool' || named.has(message)) return
    const waiting = steps.find((step) => step.result === null)
    if (waiting) waiting.result = message
    else steps.push({ callId: null, kind: 'other', result: message })
  })
  return steps.map(({ kind, result }) => ({ kind, result, failed: result?.failed === true }))
}

/** How a card's message stands in the chat. Only the Selu chat says so. */
export type Place = 'whole' | 'folded' | 'hidden'

export type MessageRow = { type: 'message'; id: string; message: Message; /** It stands for a card. */ card: boolean }
export type StepsRow = { type: 'steps'; id: string; messages: Message[]; steps: Step[] }
/** Messages that are one line together until the line is opened. */
export type FoldRow = { type: 'fold'; id: string; messages: Message[] }
export type Row = MessageRow | StepsRow | FoldRow

/**
 * The rows of a conversation. Step messages that follow each other are one
 * row, and so are folded messages; what is hidden is left out and splits
 * nothing, and neither does a note of the system's, which is never shown.
 * A row is named after its last message, so it stays the same row when
 * older messages join above.
 */
export function conversationRows(messages: Message[], places?: ReadonlyMap<string, Place>): Row[] {
  const rows: Row[] = []
  for (const message of messages) {
    const place = places?.get(message.id)
    if (place === 'hidden' || message.role === 'system') continue
    const last = rows[rows.length - 1]
    const type = place === 'folded' ? 'fold' : isStepMessage(message) ? 'steps' : 'message'
    if (type === 'message') rows.push({ type, id: message.id, message, card: place === 'whole' })
    else if (last?.type === type) { last.messages.push(message); last.id = `${type}:${message.id}` }
    else rows.push(type === 'steps' ? { type, id: `steps:${message.id}`, messages: [message], steps: [] } : { type, id: `fold:${message.id}`, messages: [message] })
  }
  for (const row of rows) if (row.type === 'steps') row.steps = stepsOf(row.messages)
  return rows
}

/**
 * The steps of the turn that is under way: the last run of steps, with
 * nothing said after it. Cards that arrived meanwhile do not count as said.
 */
export function runningSteps(rows: Row[]): StepsRow | null {
  for (let index = rows.length - 1; index >= 0; index -= 1) {
    const row = rows[index]
    if (row.type === 'steps') return row
    if (row.type === 'message' && !row.card) return null
  }
  return null
}

/** What a line says about steps: how many, and what they worked with. */
export type StepsSummary = { count: number; kinds: StepKind[] }

const MOST_KINDS = 3

function summaryOf(steps: Step[]): StepsSummary | null {
  if (steps.length === 0) return null
  const kinds = [...new Set(steps.map((step) => step.kind))].filter((kind) => kind !== 'other').slice(0, MOST_KINDS)
  return { count: steps.length, kinds }
}

/** The line of a finished run of steps (`done`) and the line for those that did not work (`failed`). */
export function stepLines(steps: Step[]): { done: StepsSummary | null; failed: StepsSummary | null } {
  return { done: summaryOf(steps.filter((step) => !step.failed)), failed: summaryOf(steps.filter((step) => step.failed)) }
}

/** Equal steps that follow each other are told once, with how often. */
export type ToldStep = { kind: StepKind; count: number; results: Message[] }

export function toldSteps(steps: Step[]): ToldStep[] {
  const told: ToldStep[] = []
  for (const step of steps) {
    const last = told[told.length - 1]
    if (last?.kind === step.kind) { last.count += 1; if (step.result) last.results.push(step.result) }
    else told.push({ kind: step.kind, count: 1, results: step.result ? [step.result] : [] })
  }
  return told
}

/**
 * Which lines are open is kept by message: a line is open when any of its
 * messages is, so it stays open when a message joins it — a new card at its
 * end, older ones above.
 */
export function foldIsOpen(open: ReadonlySet<string>, ids: string[]): boolean {
  return ids.some((id) => open.has(id))
}

/** Opening names every message of the line, closing none of them. */
export function toggleFold(open: ReadonlySet<string>, ids: string[]): ReadonlySet<string> {
  const next = new Set(open)
  if (foldIsOpen(open, ids)) ids.forEach((id) => next.delete(id))
  else ids.forEach((id) => next.add(id))
  return next
}
