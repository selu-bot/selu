import { describe, expect, it } from 'vitest'
import { voiceMessages, voiceProblem, voiceRefusalText } from './VoiceSection'
import type { VoiceRefusal, VoiceSettings } from './api'

const settings = (kind: VoiceSettings['kind']): VoiceSettings => ({ kind, provider_id: kind === 'off' ? '' : 'bedrock', model_id: 'amazon.nova-2-5-sonic', voice: 'tina', thinking_provider_id: '', thinking_model_id: '', silence_seconds: 60 })
const reasons: VoiceRefusal[] = ['credentials', 'not_permitted', 'model_unavailable', 'unreachable', 'other', 'not_set_up']

describe('why the voice does not work', () => {
  it('is nothing to say while no voice service is chosen', () => {
    expect(voiceProblem({ settings: settings('off'), ready: false, problem: { reason: 'credentials', at: '2026-12-20T10:00:00Z' } })).toBeNull()
  })

  it('is the missing access key first, then what the service last refused with', () => {
    expect(voiceProblem({ settings: settings('speech_to_speech'), ready: false, problem: null })).toBe('not_set_up')
    expect(voiceProblem({ settings: settings('speech_to_speech'), ready: true, problem: { reason: 'not_permitted', at: '2026-12-20T10:00:00Z' } })).toBe('not_permitted')
    expect(voiceProblem({ settings: settings('speech_to_speech'), ready: true, problem: null })).toBeNull()
    // A Selu from before this says neither: nothing is wrong as far as the page knows.
    expect(voiceProblem({ settings: settings('speech_to_speech') })).toBeNull()
  })

  it('has its own plain sentence for each reason, in both languages', () => {
    for (const copy of [voiceMessages.en, voiceMessages.de]) {
      const said = reasons.map((reason) => voiceRefusalText(reason, copy))
      expect(new Set(said).size).toBe(reasons.length)
      for (const sentence of said) expect(sentence).not.toMatch(/403|exception|token|endpoint|payload|SigV4/i)
    }
    expect(voiceRefusalText('credentials', voiceMessages.en)).toContain('access key')
    expect(voiceRefusalText('model_unavailable', voiceMessages.de)).toContain('Region')
  })
})
