import { describe, expect, it } from 'vitest'
import { microphoneProblem } from './audio'

const named = (name: string) => Object.assign(new Error('refused'), { name })

describe('why the microphone did not start', () => {
  it('knows a refusal, whatever the browser calls it', () => {
    expect(microphoneProblem(named('NotAllowedError'))).toBe('microphone_denied')
    expect(microphoneProblem(named('SecurityError'))).toBe('microphone_denied')
    expect(microphoneProblem(named('PermissionDeniedError'))).toBe('microphone_denied')
  })

  it('knows a computer without a microphone', () => {
    expect(microphoneProblem(named('NotFoundError'))).toBe('no_microphone')
    expect(microphoneProblem(named('DevicesNotFoundError'))).toBe('no_microphone')
    expect(microphoneProblem(named('OverconstrainedError'))).toBe('no_microphone')
  })

  it('says only that sound is not available for anything else', () => {
    expect(microphoneProblem(named('NotReadableError'))).toBe('audio')
    expect(microphoneProblem('nothing an error')).toBe('audio')
  })
})
