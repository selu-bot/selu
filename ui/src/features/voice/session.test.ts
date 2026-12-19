import { describe, expect, it } from 'vitest'
import { applyServerEvent, endingFor, idleVoice, isSpokenIn, parseServerEvent, voiceSocketUrl, type VoiceState } from './session'

const frame = (event: Record<string, unknown>) => JSON.stringify(event)
const listening: VoiceState = { ...idleVoice, phase: 'listening', target: 'c1', conversationId: 'c1' }
const apply = (state: VoiceState, event: Record<string, unknown>, sounding = false) => {
  const parsed = parseServerEvent(frame(event))
  if (!parsed) throw new Error(`not read: ${frame(event)}`)
  return applyServerEvent(state, parsed, sounding)
}

describe('reading what the Selu says', () => {
  it('skips what it does not know, as the contract asks', () => {
    expect(parseServerEvent(frame({ type: 'something.new', value: 1 }))).toBeNull()
    expect(parseServerEvent(frame({ type: 'state', state: 'daydreaming' }))).toBeNull()
    expect(parseServerEvent('not json')).toBeNull()
    expect(parseServerEvent('[1]')).toBeNull()
    expect(parseServerEvent(frame({ type: 'input.speech_stopped' }))).toBeNull()
  })

  it('reads the opening of a session', () => {
    expect(parseServerEvent(frame({
      type: 'session.ready', session_id: 's1', conversation_id: 'c9', kind: 'speech_to_speech', voice: 'marin', language: 'en',
      audio: { input: { codec: 'pcm16', sample_rate: 24000, channels: 1 }, output: { codec: 'pcm16', sample_rate: 24000, channels: 1 } }, silence_seconds: 60,
    }))).toEqual({ type: 'session.ready', conversationId: 'c9', sessionId: 's1' })
  })
})

describe('the states a person sees', () => {
  it('follows the Selu from listening to working, with its own words, to speaking', () => {
    let state = apply({ ...idleVoice, phase: 'connecting', target: 'new' }, { type: 'session.ready', session_id: 's', conversation_id: 'c1' })
    expect(state).toMatchObject({ phase: 'listening', conversationId: 'c1', target: 'new' })
    state = apply(state, { type: 'state', state: 'thinking' })
    expect(state.phase).toBe('thinking')
    state = apply(state, { type: 'state', state: 'working', label: 'Calendar: list events' })
    expect(state).toMatchObject({ phase: 'working', label: 'Calendar: list events' })
    state = apply(state, { type: 'state', state: 'speaking' })
    expect(state).toMatchObject({ phase: 'speaking', label: null })
    state = apply(state, { type: 'state', state: 'listening' })
    expect(state.phase).toBe('listening')
  })

  it('goes on showing "speaking" while the voice still sounds, although the Selu already listens again', () => {
    expect(apply({ ...listening, phase: 'speaking' }, { type: 'state', state: 'listening' }, true).phase).toBe('speaking')
  })

  it('listens the moment the person talks over the Selu', () => {
    // The line that was forming is cut with the sound: it will never be finished.
    expect(apply({ ...listening, phase: 'speaking', assistantLine: 'Let me tell you a long' }, { type: 'input.speech_started', item_id: 'item_1' })).toMatchObject({ phase: 'listening', assistantLine: '' })
    expect(apply({ ...listening, phase: 'working', label: 'x' }, { type: 'input.speech_started', item_id: null }).phase).toBe('working')
  })

  it('says why a conversation ended', () => {
    expect(endingFor('silence', null)).toBe('silence')
    expect(endingFor('replaced', null)).toBe('replaced')
    expect(endingFor('client', null)).toBe('user')
    expect(endingFor('error', 'on_device')).toBe('voice_unavailable')
    expect(endingFor('something-new', null)).toBe('stopped')
    const over = apply({ ...listening, userLine: 'half a sen', assistantLine: 'Well', question: { id: 'a', text: 'q', risk: null, spokenOk: true, waitingFor: null } }, { type: 'state', state: 'ended', reason: 'replaced', fallback: null })
    // Lines that never became messages go with the conversation.
    expect(over).toMatchObject({ phase: 'ended', ending: 'replaced', userLine: '', assistantLine: '', question: null })
  })
})

describe('the transcript', () => {
  it('lets each unfinished line replace the one before it', () => {
    let state = apply(listening, { type: 'transcript', role: 'user', text: 'What is', final: false, message_id: null })
    state = apply(state, { type: 'transcript', role: 'user', text: 'What is on today', final: false, message_id: null })
    expect(state.userLine).toBe('What is on today')
    state = apply(state, { type: 'transcript', role: 'assistant', text: 'You have', final: false, message_id: null })
    expect(state).toMatchObject({ userLine: 'What is on today', assistantLine: 'You have' })
  })

  it('takes a line away once it is a stored message, and only that side’s line', () => {
    let state: VoiceState = { ...listening, userLine: 'What is on today', assistantLine: 'You have' }
    state = apply(state, { type: 'transcript', role: 'user', text: 'What is on today?', final: true, message_id: 'm1' })
    expect(state).toMatchObject({ userLine: '', assistantLine: 'You have', settled: 1 })
    state = apply(state, { type: 'transcript', role: 'assistant', text: 'You have two meetings', final: false, message_id: null })
    // The assistant's line is one line per answer and is final only at its end.
    expect(state.assistantLine).toBe('You have two meetings')
    state = apply(state, { type: 'transcript', role: 'assistant', text: 'You have two meetings. The first is at ten.', final: true, message_id: 'm2' })
    expect(state).toMatchObject({ assistantLine: '', settled: 2 })
  })

  it('drops forming lines when a session comes back: it starts with what is stored', () => {
    const state = apply({ ...listening, phase: 'reconnecting', userLine: 'half', assistantLine: 'cut' }, { type: 'session.ready', session_id: 's2', conversation_id: 'c1' })
    expect(state).toMatchObject({ phase: 'listening', userLine: '', assistantLine: '' })
  })
})

describe('questions', () => {
  it('shows the question, what is waited for, and takes it away when it is answered', () => {
    let state = apply(listening, { type: 'approval.requested', approval_id: 'a1', text: 'Shall I book it?', risk: 'external', spoken_ok: true })
    expect(state.question).toEqual({ id: 'a1', text: 'Shall I book it?', risk: 'external', spokenOk: true, waitingFor: null })
    state = apply(state, { type: 'approval.waiting', approval_id: 'a1', for: 'answer' })
    expect(state.question?.waitingFor).toBe('answer')
    expect(apply(state, { type: 'approval.resolved', approval_id: 'other', outcome: 'approved' }).question).not.toBeNull()
    expect(apply(state, { type: 'approval.resolved', approval_id: 'a1', outcome: 'approved' }).question).toBeNull()
  })

  it('needs an answer on the screen unless the Selu says a spoken yes is enough', () => {
    expect(apply(listening, { type: 'approval.requested', approval_id: 'a2', text: 'Delete it?', risk: 'destructive', spoken_ok: false }).question?.spokenOk).toBe(false)
    // Said nothing about it: the careful reading.
    expect(apply(listening, { type: 'approval.requested', approval_id: 'a3', text: 'Delete it?' }).question?.spokenOk).toBe(false)
  })
})

describe('where a voice conversation is opened', () => {
  it('is next to the page: secure when the page is, under the Selu’s base path', () => {
    expect(voiceSocketUrl({ protocol: 'https:', host: 'selu.example.com' }, '', 'main')).toBe('wss://selu.example.com/api/v1/voice/sessions?conversation_id=main')
    expect(voiceSocketUrl({ protocol: 'http:', host: 'localhost:3000' }, '/selu', 'new')).toBe('ws://localhost:3000/selu/api/v1/voice/sessions?conversation_id=new')
    expect(voiceSocketUrl({ protocol: 'https:', host: 'h' }, '', 'a b')).toContain('conversation_id=a%20b')
  })

  it('knows which conversation on screen is the one spoken in', () => {
    expect(isSpokenIn(idleVoice, 'c1')).toBe(false)
    expect(isSpokenIn({ ...idleVoice, phase: 'microphone', target: 'c1' }, 'c1')).toBe(true)
    expect(isSpokenIn({ ...idleVoice, phase: 'listening', target: 'new', conversationId: 'c2' }, 'c2')).toBe(true)
    expect(isSpokenIn({ ...idleVoice, phase: 'listening', target: 'new', conversationId: 'c2' }, 'c1')).toBe(false)
    expect(isSpokenIn({ ...idleVoice, phase: 'listening', target: 'c1' }, null)).toBe(false)
  })
})
