import { describe, expect, it } from 'vitest'
import { resolveLook } from '../../components/seluCharacterModel'
import { changeLook, dayStartShown, wearAccessory } from './YourSeluPage'

describe('changing the look', () => {
  it('keeps everything else when one part changes', () => {
    expect(changeLook({ body: 'round', ears: 'floppy', accessories: ['hat'] }, { body: 'tall' }))
      .toEqual({ body: 'tall', ears: 'floppy', accessories: ['hat'] })
  })

  it('drops free colours when a palette is chosen, so the palette shows', () => {
    const look = changeLook({ palette: 'coral', colors: { from: '#336699', to: '#224466' } }, { palette: 'mint' })
    expect(look).toEqual({ palette: 'mint' })
    expect(resolveLook(look).palette).toBe('mint')
  })

  it('writes a colour an older app does not know with its two colours, so that app shows them too', () => {
    const look = changeLook({ body: 'tall', colors: { from: '#336699', to: '#224466' } }, { palette: 'candy' })
    expect(look).toEqual({ body: 'tall', palette: 'candy', colors: { from: '#ff8fc7', to: '#6cb8ff' } })
    expect(resolveLook(look).palette).toBe('candy')
    // Going back to a colour from before leaves nothing of it behind.
    expect(changeLook(look, { palette: 'sky' })).toEqual({ body: 'tall', palette: 'sky' })
  })

  it('keeps the palette underneath free colours', () => {
    const look = changeLook({ palette: 'mint' }, { colors: { from: '#336699', to: '#224466' } })
    expect(look.palette).toBe('mint')
    expect(resolveLook(look).palette).toBeNull()
  })

  it('keeps ids this version does not know', () => {
    expect(changeLook({ body: 'future-body', accessories: ['hoverboard'] }, { ears: 'none' }))
      .toEqual({ body: 'future-body', ears: 'none', accessories: ['hoverboard'] })
  })
})

describe('accessories', () => {
  it('puts one accessory in a slot, replacing what was there', () => {
    expect(wearAccessory({ accessories: ['hat', 'glasses'] }, 'head', 'beanie').accessories).toEqual(['glasses', 'beanie'])
  })

  it('empties a slot and leaves the others', () => {
    expect(wearAccessory({ accessories: ['hat', 'glasses', 'hoverboard'] }, 'head', null).accessories).toEqual(['glasses', 'hoverboard'])
    // A new place is emptied like an old one, and something in another place stays.
    expect(wearAccessory({ accessories: ['cape', 'cattail', 'hat'] }, 'back', 'wings').accessories).toEqual(['cattail', 'hat', 'wings'])
  })

  it('what is put on is what is drawn', () => {
    const look = wearAccessory(wearAccessory({}, 'neck', 'bowtie'), 'face', 'glasses')
    expect(resolveLook(look).accessories.map((part) => part.id)).toEqual(['bowtie', 'glasses'])
  })
})

describe('the start of the day', () => {
  it('is the end of quiet hours until a time is set or learned', () => {
    expect(dayStartShown({ day_start_local: null, quiet_end_local: '07:00' })).toBe('07:00')
    expect(dayStartShown({ day_start_local: '06:15', quiet_end_local: '07:00' })).toBe('06:15')
  })
})
