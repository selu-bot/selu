/**
 * One voice conversation as the page sees it: what the Selu says over the
 * socket (`reference/voice-sessions`), and what that means for the screen.
 * No browser API in here — the controller does the doing.
 */

/** What the person sees the conversation doing. */
export type VoicePhase =
  | 'idle'
  /** The browser is asking whether this page may use the microphone. */
  | 'microphone'
  /** The Selu is being reached. */
  | 'connecting'
  | 'listening'
  | 'thinking'
  | 'working'
  | 'speaking'
  | 'reconnecting'
  | 'ended'

/** Why a conversation is over. */
export type VoiceEnding =
  /** The person ended it. */
  | 'user'
  | 'silence'
  /** Another window or device took the conversation. */
  | 'replaced'
  /** The Selu's voice service cannot be reached, or is no longer set up. */
  | 'voice_unavailable'
  /** The Selu could not be reached, or was lost and did not come back. */
  | 'connection'
  /** The Selu ended it without saying why. */
  | 'stopped'
  | 'microphone_denied'
  | 'no_microphone'
  /** The microphone or the speakers cannot be used right now, or went away. */
  | 'audio'
  /** The page was not opened over a secure address, so the browser offers no microphone. */
  | 'insecure'
  /** This browser cannot do what a voice conversation needs. */
  | 'unsupported'
  | 'conversation_gone'
  | 'signed_out'

/** Something the Selu asks before it does it. */
export type VoiceQuestion = {
  id: string
  /** The question as the Selu says it aloud. */
  text: string
  risk: string | null
  /** A spoken yes is enough. Otherwise only choosing on the screen answers. */
  spokenOk: boolean
  /** Set once the question was said in full: what is waited for now. */
  waitingFor: 'answer' | 'tap' | null
}

export type VoiceState = {
  phase: VoicePhase
  /** What was asked for: a conversation's id, or `new`. */
  target: string | null
  /** The conversation spoken in, once the Selu has said which. */
  conversationId: string | null
  /** The Selu's own words for what it works on. */
  label: string | null
  muted: boolean
  ending: VoiceEnding | null
  /** What each side is saying, as far as it has got. Not stored yet. */
  userLine: string
  assistantLine: string
  question: VoiceQuestion | null
  /** How many lines of this conversation became stored messages. */
  settled: number
  /** The browser cannot take the Selu's voice out of the microphone, so the microphone rests while the Selu speaks. */
  takesTurns: boolean
  /** The browser holds the sound back until the person touches the page. */
  soundBlocked: boolean
}

export const idleVoice: VoiceState = {
  phase: 'idle', target: null, conversationId: null, label: null, muted: false, ending: null,
  userLine: '', assistantLine: '', question: null, settled: 0, takesTurns: false, soundBlocked: false,
}

/** A line that is finished: it is this stored message of the conversation. */
export type SettledLine = { messageId: string; role: 'user' | 'assistant'; text: string }

export type ServerEvent =
  | { type: 'session.ready'; conversationId: string; sessionId: string }
  | { type: 'state'; state: 'listening' | 'thinking' | 'speaking' | 'working'; label: string | null }
  | { type: 'ended'; reason: string; fallback: string | null }
  | { type: 'transcript'; role: 'user' | 'assistant'; text: string; final: boolean; messageId: string | null }
  | { type: 'input.speech_started'; itemId: string | null }
  | { type: 'output.started'; itemId: string | null }
  | { type: 'approval.requested'; question: VoiceQuestion }
  | { type: 'approval.waiting'; id: string; waitingFor: 'answer' | 'tap' }
  | { type: 'approval.resolved'; id: string; outcome: string }
  | { type: 'session.renewed' }
  | { type: 'error'; code: string; fatal: boolean }

const text = (value: unknown): string | null => typeof value === 'string' && value ? value : null

/** Read one text frame. Anything not known is skipped, as the contract asks. */
export function parseServerEvent(frame: string): ServerEvent | null {
  let raw: Record<string, unknown>
  try {
    const parsed: unknown = JSON.parse(frame)
    if (!parsed || typeof parsed !== 'object') return null
    raw = parsed as Record<string, unknown>
  } catch {
    return null
  }
  switch (raw.type) {
    case 'session.ready': {
      const conversationId = text(raw.conversation_id)
      return conversationId ? { type: 'session.ready', conversationId, sessionId: text(raw.session_id) ?? '' } : null
    }
    case 'state':
      if (raw.state === 'ended') return { type: 'ended', reason: text(raw.reason) ?? '', fallback: text(raw.fallback) }
      if (raw.state === 'listening' || raw.state === 'thinking' || raw.state === 'speaking' || raw.state === 'working') {
        return { type: 'state', state: raw.state, label: raw.state === 'working' ? text(raw.label) : null }
      }
      return null
    case 'transcript': {
      if (raw.role !== 'user' && raw.role !== 'assistant') return null
      return { type: 'transcript', role: raw.role, text: text(raw.text) ?? '', final: raw.final === true, messageId: text(raw.message_id) }
    }
    case 'input.speech_started': return { type: 'input.speech_started', itemId: text(raw.item_id) }
    case 'output.started': return { type: 'output.started', itemId: text(raw.item_id) }
    case 'approval.requested': {
      const id = text(raw.approval_id)
      return id ? { type: 'approval.requested', question: { id, text: text(raw.text) ?? '', risk: text(raw.risk), spokenOk: raw.spoken_ok === true, waitingFor: null } } : null
    }
    case 'approval.waiting': {
      const id = text(raw.approval_id)
      return id && (raw.for === 'answer' || raw.for === 'tap') ? { type: 'approval.waiting', id, waitingFor: raw.for } : null
    }
    case 'approval.resolved': {
      const id = text(raw.approval_id)
      return id ? { type: 'approval.resolved', id, outcome: text(raw.outcome) ?? '' } : null
    }
    case 'session.renewed': return { type: 'session.renewed' }
    case 'error': return { type: 'error', code: text(raw.code) ?? '', fatal: raw.fatal === true }
    default: return null
  }
}

/** Why the Selu says the conversation is over, in the page's terms. */
export function endingFor(reason: string, fallback: string | null): VoiceEnding {
  if (reason === 'silence') return 'silence'
  if (reason === 'replaced') return 'replaced'
  if (reason === 'client') return 'user'
  if (reason === 'error' || fallback) return 'voice_unavailable'
  return 'stopped'
}

/**
 * What an event of the Selu changes on the screen. `sounding` says whether
 * the Selu's voice is still coming out of the speakers: its sound arrives
 * faster than it plays, so the Selu may already listen again while the
 * person still hears it.
 */
export function applyServerEvent(state: VoiceState, event: ServerEvent, sounding = false): VoiceState {
  switch (event.type) {
    case 'session.ready':
      // A session that came back knows what was said; lines that were still forming are gone.
      return { ...state, phase: 'listening', conversationId: event.conversationId, label: null, userLine: '', assistantLine: '', question: null }
    case 'state':
      return { ...state, phase: sounding && event.state !== 'speaking' ? 'speaking' : event.state, label: event.label }
    case 'ended':
      return ended(state, endingFor(event.reason, event.fallback))
    case 'transcript':
      if (event.final) {
        if (!event.messageId) return state
        return { ...state, settled: state.settled + 1, ...(event.role === 'user' ? { userLine: '' } : { assistantLine: '' }) }
      }
      return event.role === 'user' ? { ...state, userLine: event.text } : { ...state, assistantLine: event.text }
    case 'input.speech_started':
      // What the Selu was saying is cut, and so is the line that was forming with it; it listens.
      return { ...state, phase: state.phase === 'speaking' ? 'listening' : state.phase, assistantLine: '' }
    case 'approval.requested':
      return { ...state, question: event.question }
    case 'approval.waiting':
      return state.question?.id === event.id ? { ...state, question: { ...state.question, waitingFor: event.waitingFor } } : state
    case 'approval.resolved':
      return state.question?.id === event.id ? { ...state, question: null } : state
    default:
      return state
  }
}

/** The conversation is over. Lines that never became messages go with it. */
export function ended(state: VoiceState, ending: VoiceEnding): VoiceState {
  return { ...state, phase: 'ended', ending, label: null, userLine: '', assistantLine: '', question: null, muted: false, soundBlocked: false }
}

/** The address of a voice conversation, next to the page's own address. */
export function voiceSocketUrl(page: { protocol: string; host: string }, basePath: string, target: string): string {
  const scheme = page.protocol === 'https:' ? 'wss:' : 'ws:'
  return `${scheme}//${page.host}${basePath}/api/v1/voice/sessions?conversation_id=${encodeURIComponent(target)}`
}

/** Whether this conversation is the one being spoken in (or about to be). */
export function isSpokenIn(state: VoiceState, conversationId: string | null): boolean {
  if (state.phase === 'idle' || !conversationId) return false
  return state.conversationId === conversationId || state.target === conversationId
}
