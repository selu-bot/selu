import { describe, expect, it } from 'vitest'
import { canThink, missingForService, stepsFor, suggestedModel } from './welcome'

describe('first steps', () => {
  it('asks only an administrator to connect the AI service', () => {
    expect(stepsFor(true)).toEqual(['service', 'selu', 'phone'])
    expect(stepsFor(false)).toEqual(['selu', 'phone'])
  })

  it('knows when a model to think with is chosen', () => {
    expect(canThink(undefined)).toBe(false)
    expect(canThink({ default_model: { provider_id: '', model_id: '' } })).toBe(false)
    expect(canThink({ default_model: { provider_id: 'anthropic', model_id: '' } })).toBe(false)
    expect(canThink({ default_model: { provider_id: 'anthropic', model_id: 'claude' } })).toBe(true)
  })

  it('asks for a key or an address only where one is needed and not yet saved', () => {
    const cloud = { requires_api_key: true, requires_base_url: false, has_api_key: false }
    expect(missingForService(cloud, ' ', '')).toBe(true)
    expect(missingForService(cloud, 'sk-1', '')).toBe(false)
    expect(missingForService({ ...cloud, has_api_key: true }, '', '')).toBe(false)
    const local = { requires_api_key: false, requires_base_url: true, has_api_key: false }
    expect(missingForService(local, '', '')).toBe(true)
    expect(missingForService(local, '', 'http://localhost:11434')).toBe(false)
  })

  it('suggests the chosen model when it is on offer, otherwise the first', () => {
    const models = [{ id: 'a' }, { id: 'b' }]
    expect(suggestedModel(models, 'b')).toBe('b')
    expect(suggestedModel(models, 'gone')).toBe('a')
    expect(suggestedModel([], 'b')).toBe('')
  })
})
