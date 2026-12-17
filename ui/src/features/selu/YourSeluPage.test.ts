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

  it('keeps the palette underneath free colours', () => {
    const look = changeLook({ palette: 'mint' }, { colors: { from: '#336699', to: '#224466' } })
    expect(look.palette).toBe('mint')
    expect(resolveLook(look).palette).toBeNull()
  })

  it('keeps ids this version does not know', () => {
    expect(changeLook({ body: 'future-body', accessories: ['monocle'] }, { ears: 'none' }))
      .toEqual({ body: 'future-body', ears: 'none', accessories: ['monocle'] })
  })
})

describe('accessories', () => {
  it('puts one accessory in a slot, replacing what was there', () => {
    expect(wearAccessory({ accessories: ['hat', 'glasses'] }, 'head', 'beanie').accessories).toEqual(['glasses', 'beanie'])
  })

  it('empties a slot and leaves the others', () => {
    expect(wearAccessory({ accessories: ['hat', 'glasses', 'monocle'] }, 'head', null).accessories).toEqual(['glasses', 'monocle'])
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
