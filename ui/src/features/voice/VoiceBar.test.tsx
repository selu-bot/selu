import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it, vi } from 'vitest'
import { WelcomeState } from '../chat/ChatPage'
import { canStartAgain, endingSentence, statusOf, voiceCopy } from './copy'
import { idleVoice, type VoiceEnding, type VoicePhase, type VoiceState } from './session'
import { VoiceBarView, VoiceLinesView, VoiceQuestionView } from './VoiceBar'
import { offersLiveVoice } from './VoiceProvider'

const copy = voiceCopy.en
const actions = { onMute: vi.fn(), onStop: vi.fn(), onEnd: vi.fn(), onAgain: vi.fn(), onDismiss: vi.fn(), onSound: vi.fn() }
const during = (phase: VoicePhase, extra: Partial<VoiceState> = {}): VoiceState => ({ ...idleVoice, phase, target: 'c1', conversationId: 'c1', ...extra })
const bar = (state: VoiceState) => renderToStaticMarkup(createElement(VoiceBarView, { state, name: 'Mira', copy, actions }))

describe('whether there is a voice control at all', () => {
  it('only when the Selu says it holds voice conversations itself', () => {
    expect(offersLiveVoice({ voice: { mode: 'live', kind: 'speech_to_speech', voice: 'marin' } })).toBe(true)
    expect(offersLiveVoice({ voice: { mode: 'on_device', reason: 'not_set_up' } })).toBe(false)
    // A Selu from before live voice says nothing about it.
    expect(offersLiveVoice({})).toBe(false)
    expect(offersLiveVoice({ voice: null })).toBe(false)
    expect(offersLiveVoice(undefined)).toBe(false)
  })

  it('offers to start a new conversation by talking only then', () => {
    const without = renderToStaticMarkup(createElement(WelcomeState, { onCreate: vi.fn() }))
    expect(without).not.toContain('Start talking')
    const withVoice = renderToStaticMarkup(createElement(WelcomeState, { onCreate: vi.fn(), onTalk: vi.fn() }))
    expect(withVoice).toContain('Start talking')
  })
})

describe('what the person sees while talking', () => {
  it('says that the browser is asking for the microphone, with only a way out', () => {
    const html = bar(during('microphone'))
    expect(html).toContain('Allow the microphone')
    expect(html).toContain('whether Mira may hear you')
    expect(html).toContain('End')
    expect(html).not.toContain('aria-label="Mute"')
  })

  it('says where the sound goes while the Selu is being reached', () => {
    const html = bar(during('connecting'))
    expect(html).toContain('Getting ready…')
    expect(html).toContain('goes to your Selu and the voice service set up there')
  })

  it('listens, and offers to mute and to end', () => {
    const html = bar(during('listening'))
    expect(html).toContain('I’m listening')
    expect(html).toContain('you can speak while Mira is speaking, too')
    expect(html).toContain('aria-label="Mute"')
    expect(html).toContain('aria-pressed="false"')
    expect(html).not.toContain('Stop the answer')
  })

  it('shows what the Selu works on in the Selu’s own words, and offers to stop it', () => {
    const html = bar(during('working', { label: 'Calendar: list events' }))
    expect(html).toContain('Calendar: list events')
    expect(html).toContain('aria-label="Stop the answer"')
    expect(bar(during('working'))).toContain('Mira is working')
    expect(bar(during('thinking'))).toContain('Mira is working')
  })

  it('says when the Selu speaks', () => {
    const html = bar(during('speaking'))
    expect(html).toContain('Mira is speaking')
    expect(html).toContain('aria-label="Stop the answer"')
  })

  it('says when the microphone is off and offers to switch it back on', () => {
    const html = bar(during('listening', { muted: true }))
    expect(html).toContain('Microphone off')
    expect(html).toContain('Mira can’t hear you right now.')
    expect(html).toContain('aria-label="Unmute"')
    expect(html).toContain('aria-pressed="true"')
  })

  it('says when it is reconnecting', () => {
    const html = bar(during('reconnecting'))
    expect(html).toContain('Reconnecting…')
    expect(html).toContain('Nothing you said is lost')
  })

  it('says when the browser cannot listen while the Selu speaks', () => {
    expect(bar(during('listening', { takesTurns: true }))).toContain('can’t listen while Mira is speaking')
  })

  it('offers to turn the sound on when the browser holds it back', () => {
    expect(bar(during('speaking', { soundBlocked: true }))).toContain('Turn sound on')
    expect(bar(during('speaking'))).not.toContain('Turn sound on')
  })
})

describe('how a conversation ended, and why', () => {
  const endings: VoiceEnding[] = ['silence', 'replaced', 'voice_unavailable', 'connection', 'stopped', 'microphone_denied', 'no_microphone', 'audio', 'insecure', 'unsupported', 'conversation_gone', 'signed_out']

  it('has a sentence for every ending, in both languages, and none for the person’s own', () => {
    for (const ending of endings) {
      expect(endingSentence(ending, voiceCopy.en)).toBeTruthy()
      expect(endingSentence(ending, voiceCopy.de)).toBeTruthy()
      expect(endingSentence(ending, voiceCopy.de)).not.toBe(endingSentence(ending, voiceCopy.en))
    }
    expect(endingSentence('user', copy)).toBeNull()
  })

  it('shows the sentence and a way to put it away', () => {
    const html = bar(during('ended', { ending: 'replaced' }))
    expect(html).toContain('Voice ended')
    expect(html).toContain('in another window or on your phone')
    expect(html).toContain('role="alert"')
    expect(html).toContain('Close')
    expect(html).toContain('Start talking')
    expect(html).not.toContain('aria-label="Mute"')
  })

  it('says plainly that a page without a secure address has no microphone, and offers nothing that cannot work', () => {
    const html = bar(during('ended', { ending: 'insecure' }))
    expect(html).toContain('only lets a page use the microphone over a secure address')
    expect(html).toContain('https://')
    expect(html).not.toContain('Start talking')
    expect(canStartAgain('insecure')).toBe(false)
    expect(canStartAgain('voice_unavailable')).toBe(false)
    expect(canStartAgain('microphone_denied')).toBe(true)
  })

  it('names what to do when the microphone was refused or is missing', () => {
    expect(bar(during('ended', { ending: 'microphone_denied' }))).toContain('Allow it for this page in your browser')
    expect(bar(during('ended', { ending: 'no_microphone' }))).toContain('No microphone was found')
  })

  it('never shows a code or a technical word', () => {
    for (const language of [voiceCopy.en, voiceCopy.de]) {
      for (const text of Object.values(language)) expect(text).not.toMatch(/websocket|socket|pcm|provider|session|agent|plugin|endpoint|error code/i)
    }
  })
})

describe('a question asked aloud', () => {
  const question = { id: 'a1', text: 'Shall I book the table for two?', risk: 'external', spokenOk: true, waitingFor: 'answer' as const }
  const render = (overrides: Partial<typeof question> & { spokenOk?: boolean } = {}, muted = false) =>
    renderToStaticMarkup(createElement(VoiceQuestionView, { question: { ...question, ...overrides }, muted, busy: false, copy, onAnswer: vi.fn() }))

  it('is shown as well as spoken, with both answers', () => {
    const html = render()
    expect(html).toContain('Your confirmation is needed')
    expect(html).toContain('Shall I book the table for two?')
    expect(html).toContain('Say yes or no — or choose here.')
    expect(html).toContain('Yes, go ahead')
    expect(html).toContain('>No<')
  })

  it('says that a spoken yes is not enough when it is not', () => {
    const html = render({ spokenOk: false, risk: 'destructive' })
    expect(html).toContain('This one needs your answer here. A spoken yes isn’t enough.')
    expect(html).not.toContain('Say yes or no')
  })

  it('says how to answer while the microphone is off', () => {
    expect(render({}, true)).toContain('switch the microphone back on and say it')
  })
})

describe('the lines being said', () => {
  it('shows each side’s line while it forms and nothing when there is none', () => {
    expect(renderToStaticMarkup(createElement(VoiceLinesView, { userLine: '', assistantLine: '', name: 'Mira', copy }))).toBe('')
    const html = renderToStaticMarkup(createElement(VoiceLinesView, { userLine: 'What is on', assistantLine: 'You have two', name: 'Mira', copy }))
    expect(html).toContain('What is on')
    expect(html).toContain('You have two')
    expect(html.match(/is-forming/g)).toHaveLength(2)
  })
})

describe('the status in words', () => {
  it('uses the same words in German as the iPhone app', () => {
    expect(statusOf(during('listening'), voiceCopy.de, 'Selu').title).toBe('Ich höre zu')
    expect(statusOf(during('speaking'), voiceCopy.de, 'Selu').title).toBe('Selu antwortet')
    expect(statusOf(during('thinking'), voiceCopy.de, 'Selu').title).toBe('Selu kümmert sich darum')
    expect(statusOf(during('reconnecting'), voiceCopy.de, 'Selu').title).toBe('Verbindung wird wiederhergestellt …')
  })
})
