import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it } from 'vitest'
import type { UsagePeriod } from './api'
import { UsagePeriodPanel, usageMessages } from './UsageSection'
import { canSaveModel, canSaveVoice, formatAmount, isChosen, isUnused, isValidCreativity, modelDefaultsInput, modelRows, reusedShare, roleRows, share, totalTokens, voiceMinutes, voiceOfferingsFor } from './usage'

const counts = (calls: number, input_tokens: number, output_tokens: number, cache_read_tokens = 0, cache_write_tokens = 0) => ({ calls, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens })

// The shape `GET /api/v1/usage` returns for one period.
const today: UsagePeriod = {
  since: '2026-12-14T00:00:00Z',
  totals: counts(3, 1540, 158, 800, 400),
  by_role: [{ role: 'main', ...counts(2, 1500, 150, 800, 400) }, { role: 'utility', ...counts(1, 40, 8) }],
  by_model: [{ provider_id: 'anthropic', model_id: 'big', ...counts(2, 1500, 150, 800, 400) }, { provider_id: 'local', model_id: 'small', ...counts(1, 40, 8) }],
}
const empty: UsagePeriod = { since: '2026-12-14T00:00:00Z', totals: counts(0, 0, 0), by_role: [{ role: 'main', ...counts(0, 0, 0) }, { role: 'utility', ...counts(0, 0, 0) }], by_model: [] }
const services = [{ id: 'anthropic', display_name: 'Anthropic' }]

describe('usage numbers', () => {
  it('writes small amounts exactly and large ones the way the language rounds them', () => {
    expect(formatAmount(0, 'en')).toBe('0')
    expect(formatAmount(-5, 'en')).toBe('0')
    expect(formatAmount(Number.NaN, 'en')).toBe('0')
    expect(formatAmount(1540, 'en')).toBe('1,540')
    expect(formatAmount(1540, 'de')).toBe('1.540')
    expect(formatAmount(12_340, 'en')).toBe('12.3K')
    expect(formatAmount(1_500_000, 'en')).toBe('1.5M')
    expect(formatAmount(1_500_000, 'de')).toBe('1,5 Mio.')
  })

  it('adds what was read and what was written; cached parts are already in what was read', () => {
    expect(totalTokens(today.totals)).toBe(1698)
  })

  it('gives whole percentages and never divides by nothing', () => {
    expect(share(1, 3)).toBe(33)
    expect(share(5, 0)).toBe(0)
    expect(share(0, 5)).toBe(0)
    expect(share(9, 5)).toBe(100)
  })

  it('reports reuse only when something was reused', () => {
    expect(reusedShare(today.totals)).toBe(52)
    expect(reusedShare(counts(1, 100, 10))).toBeNull()
    expect(reusedShare(counts(0, 0, 0))).toBeNull()
  })

  it('knows an unused period', () => {
    expect(isUnused(empty)).toBe(true)
    expect(isUnused(today)).toBe(false)
  })
})

describe('usage breakdowns', () => {
  it('lists the main model first, then background thinking, each with its share of all tokens', () => {
    expect(roleRows(today)).toEqual([
      { role: 'main', calls: 2, tokens: 1650, percent: 97 },
      { role: 'utility', calls: 1, tokens: 48, percent: 3 },
    ])
  })

  it('leaves out a role it has no words for', () => {
    expect(roleRows({ totals: counts(1, 10, 1), by_role: [{ role: 'other', ...counts(1, 10, 1) }] })).toEqual([])
  })

  it('names the service of each model and falls back to its id', () => {
    expect(modelRows(today, services)).toEqual([
      { key: 'anthropic:big', service: 'Anthropic', model: 'big', calls: 2, tokens: 1650, percent: 97 },
      { key: 'local:small', service: 'local', model: 'small', calls: 1, tokens: 48, percent: 3 },
    ])
  })
})

describe('usage summary on the page', () => {
  const render = (period: UsagePeriod, language: 'en' | 'de') => renderToStaticMarkup(createElement(UsagePeriodPanel, { period, services, copy: usageMessages[language], language }))

  it('shows requests, tokens read and written, and who did the work', () => {
    const html = render(today, 'en')
    expect(html).toContain('<dt>Requests</dt><dd><strong>3</strong>')
    expect(html).toContain('<dt>Read</dt><dd><strong>1,540</strong>')
    expect(html).toContain('<dt>Written</dt><dd><strong>158</strong>')
    expect(html).toContain('52% of what was read')
    expect(html).toContain('Answering you and doing things')
    expect(html).toContain('2 requests · 1,650 tokens')
    expect(html).toContain('Background thinking')
    expect(html).toContain('1 request · 48 tokens')
    expect(html).toContain('Anthropic · 2 requests')
  })

  it('is translated', () => {
    const html = render(today, 'de')
    expect(html).toContain('<dt>Anfragen</dt>')
    expect(html).toContain('1 Anfrage · 48 Tokens')
    expect(html).toContain('Denken im Hintergrund')
  })

  it('says so plainly when nothing was used', () => {
    expect(render(empty, 'en')).toBe('<p class="management-muted ai-services-flush">Selu has not used an AI service in this time.</p>')
  })
})

describe('voice conversations under usage', () => {
  const spoken: UsagePeriod = { ...today, voice: { conversations: 2, seconds: 754, by_model: [
    { kind: 'speech_to_speech', provider_id: 'anthropic', model_id: 'talker', conversations: 1, seconds: 700 },
    { kind: 'voice_front', provider_id: 'elsewhere', model_id: 'front', conversations: 1, seconds: 54 },
  ] } }

  it('counts minutes the way people say them', () => {
    expect(voiceMinutes(0, 'en')).toBe('0')
    expect(voiceMinutes(20, 'en')).toBe('1')
    expect(voiceMinutes(90, 'en')).toBe('1.5')
    expect(voiceMinutes(90, 'de')).toBe('1,5')
    expect(voiceMinutes(754, 'en')).toBe('13')
  })

  it('shows each voice model with its conversations and minutes, in both languages', () => {
    const html = (language: 'en' | 'de') => renderToStaticMarkup(createElement(UsagePeriodPanel, { period: spoken, services, copy: usageMessages[language], language }))
    expect(html('en')).toContain('Talking with Selu')
    expect(html('en')).toContain('Anthropic · 1 conversation · 12 min')
    expect(html('en')).toContain('elsewhere · 1 conversation · 1 min')
    expect(html('de')).toContain('Anthropic · 1 Gespräch · 12 Min.')
  })

  it('is left out where nobody talked, and a period with only talking is not empty', () => {
    expect(renderToStaticMarkup(createElement(UsagePeriodPanel, { period: today, services, copy: usageMessages.en, language: 'en' }))).not.toContain('Talking with Selu')
    expect(isUnused({ ...empty, voice: { conversations: 1, seconds: 30, by_model: [] } })).toBe(false)
    expect(isUnused({ ...empty, voice: { conversations: 0, seconds: 0, by_model: [] } })).toBe(true)
  })

  it('needs a service and a model, and a thinking model whole or not at all', () => {
    const base = { kind: 'voice_front', provider_id: 'openai', model_id: 'live', thinking_provider_id: '', thinking_model_id: '' }
    expect(canSaveVoice({ ...base, kind: 'off', provider_id: '', model_id: '' })).toBe(true)
    expect(canSaveVoice(base)).toBe(true)
    expect(canSaveVoice({ ...base, model_id: ' ' })).toBe(false)
    expect(canSaveVoice({ ...base, thinking_provider_id: 'anthropic' })).toBe(false)
    expect(canSaveVoice({ ...base, thinking_provider_id: 'anthropic', thinking_model_id: 'quick' })).toBe(true)
    expect(voiceOfferingsFor([{ kind: 'voice_front' }, { kind: 'speech_to_speech' }], 'voice_front')).toEqual([{ kind: 'voice_front' }])
  })

  it('needs both parts of an access key for Amazon’s voice, or one that is already stored', () => {
    const amazon = { kind: 'speech_to_speech', provider_id: 'bedrock', model_id: 'amazon.nova-2-5-sonic', thinking_provider_id: '', thinking_model_id: '' }
    const key = (stored: boolean, id: string, secret: string) => ({ needed: true, stored, id, secret })
    expect(canSaveVoice(amazon, key(false, '', ''))).toBe(false)
    expect(canSaveVoice(amazon, key(false, 'AKID', ''))).toBe(false)
    expect(canSaveVoice(amazon, key(true, '', 'secret'))).toBe(false)
    expect(canSaveVoice(amazon, key(false, 'AKID', 'secret'))).toBe(true)
    expect(canSaveVoice(amazon, key(true, '', ''))).toBe(true)
    // Other services have no such key to ask for.
    expect(canSaveVoice({ ...amazon, provider_id: 'openai' }, { needed: false, stored: false, id: '', secret: '' })).toBe(true)
  })
})

describe('choosing models', () => {
  it('needs a service and a model for the main model', () => {
    expect(canSaveModel('main', '', '')).toBe(false)
    expect(canSaveModel('main', 'anthropic', '')).toBe(false)
    expect(canSaveModel('main', 'anthropic', 'big')).toBe(true)
  })

  it('lets the background and picture model be left empty, but not half chosen', () => {
    expect(canSaveModel('utility', '', '')).toBe(true)
    expect(canSaveModel('image', '', '')).toBe(true)
    expect(canSaveModel('utility', 'local', '')).toBe(false)
    expect(canSaveModel('utility', 'local', 'small')).toBe(true)
  })

  it('sends only the fields of the slot being changed', () => {
    expect(modelDefaultsInput('main', 'anthropic', 'big', 0.4)).toEqual({ provider_id: 'anthropic', model_id: 'big', temperature: 0.4 })
    expect(modelDefaultsInput('utility', 'local', 'small', 0.4)).toEqual({ utility_provider_id: 'local', utility_model_id: 'small' })
    expect(modelDefaultsInput('image', 'openai', 'pictures', 0.4)).toEqual({ image_provider_id: 'openai', image_model_id: 'pictures' })
  })

  it('sends the choice about pictures from skills with the main model only', () => {
    expect(modelDefaultsInput('main', 'anthropic', 'big', 0.4, 'off')).toEqual({ provider_id: 'anthropic', model_id: 'big', temperature: 0.4, tool_pictures: 'off' })
    expect(modelDefaultsInput('utility', 'local', 'small', 0.4, 'off')).toEqual({ utility_provider_id: 'local', utility_model_id: 'small' })
  })

  it('clears the background model with two empty values, which sends its work back to the main model', () => {
    expect(modelDefaultsInput('utility', '', 'left-over', 0.7)).toEqual({ utility_provider_id: '', utility_model_id: '' })
    expect(modelDefaultsInput('image', '', '', 0.7)).toEqual({ image_provider_id: '', image_model_id: '' })
  })

  it('accepts a creativity from 0 to 2 only', () => {
    expect(isValidCreativity('0')).toBe(true)
    expect(isValidCreativity('0.7')).toBe(true)
    expect(isValidCreativity('2')).toBe(true)
    expect(isValidCreativity('')).toBe(false)
    expect(isValidCreativity('2.1')).toBe(false)
    expect(isValidCreativity('-1')).toBe(false)
    expect(isValidCreativity('warm')).toBe(false)
  })

  it('treats empty ids as "nothing chosen"', () => {
    expect(isChosen({ provider_id: '', model_id: '' })).toBe(false)
    expect(isChosen(undefined)).toBe(false)
    expect(isChosen({ provider_id: 'anthropic', model_id: 'big' })).toBe(true)
  })
})
