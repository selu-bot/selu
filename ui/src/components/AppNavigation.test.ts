import { describe, expect, it } from 'vitest'
import { waitingLabel } from './AppNavigation'

describe('the entry of Today when something waits there', () => {
  it('says how many', () => {
    expect(waitingLabel('Today', 2)).toBe('Today, 2 waiting')
    expect(waitingLabel('Today', 1)).toBe('Today, 1 waiting')
  })

  it('is its name alone when nothing waits', () => {
    expect(waitingLabel('Today', 0)).toBe('Today')
  })
})
