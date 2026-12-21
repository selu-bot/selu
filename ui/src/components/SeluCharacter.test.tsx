import { createElement, Fragment } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, describe, expect, it } from 'vitest'
import { setLanguage } from '../i18n'
import { BrandMark } from './BrandMark'
import { SeluCharacter, describeSeluState, figureGeometry } from './SeluCharacter'
import rawCatalogue from './selu-character.json'
import versionOne from './selu-character.v1.json'
import {
  ACCESSORY_SLOTS, POSE_KEYS, REQUIRED_BODY_ANCHORS, SELU_STATES, WEB_STATES, blendedPose, blinkFactor, blushFor, characterLook, characterOf, contrastRatio,
  isReadableBodyColor, isRimmed, loopDelta, nudgeBodyColor, parseLook, readCatalogue, resolveLook, resolveSeluState, sameLook, seluCatalogue, settlingOf, springProgress,
  surpriseLook, withOwnColours, withPalette,
} from './seluCharacterModel'
import { characterLabels } from '../features/character/labels'

afterEach(() => setLanguage('en'))

const render = (props: Parameters<typeof SeluCharacter>[0]) => renderToStaticMarkup(createElement(SeluCharacter, props))
const brand = resolveLook(undefined)

describe('the character file', () => {
  it('parses, and nothing in it is left out as undrawable', () => {
    const raw = rawCatalogue as unknown as { bodies: unknown[]; ears: unknown[]; palettes: unknown[]; accessories: { shapes: unknown[] }[]; states: { id: string }[] }
    const catalogue = readCatalogue(rawCatalogue)
    expect(catalogue.bodies).toHaveLength(raw.bodies.length)
    expect(catalogue.ears).toHaveLength(raw.ears.length)
    expect(catalogue.palettes).toHaveLength(raw.palettes.length)
    expect(catalogue.accessories).toHaveLength(raw.accessories.length)
    catalogue.accessories.forEach((part, index) => expect(part.shapes, part.id).toHaveLength(raw.accessories[index].shapes.length))
    expect(raw.states.map((state) => state.id)).toEqual([...SELU_STATES])
    expect(catalogue.viewbox).toBe(64)
  })

  it('still has every part of version 1, first and unchanged', () => {
    const old = readCatalogue(versionOne)
    expect(old.bodies.map((part) => part.id)).toEqual(['round', 'square', 'tall', 'drop'])
    expect(old.ears.map((part) => part.id)).toEqual(['round', 'pointed', 'floppy', 'none'])
    expect(old.palettes.map((part) => part.id)).toEqual(['coral', 'sky', 'mint', 'lilac', 'sun', 'slate'])
    expect(old.accessories.map((part) => part.id)).toEqual(['glasses', 'hat', 'bow', 'scarf', 'headphones', 'beanie', 'bowtie'])
    // A body may gain an anchor, and ears an offset for it; nothing else about an old part may change.
    const added = (name: string) => name === 'tail' || name.startsWith('lobe_')
    const withoutTail = (body: typeof old.bodies[number]) => ({ ...body, anchors: Object.fromEntries(Object.entries(body.anchors).filter(([name]) => !added(name))) })
    const withoutNewOffsets = (ears: typeof old.ears[number]) => ({ ...ears, offsets: Object.fromEntries(Object.entries(ears.offsets).filter(([name]) => !added(name))) })
    expect(seluCatalogue.bodies.slice(0, 4).map(withoutTail)).toEqual(old.bodies)
    expect(seluCatalogue.ears.slice(0, 4).map(withoutNewOffsets)).toEqual(old.ears)
    expect(seluCatalogue.palettes.slice(0, 6)).toEqual(old.palettes)
    expect(seluCatalogue.accessories.slice(0, 7)).toEqual(old.accessories)
    expect(seluCatalogue.face).toEqual(old.face)
    expect(seluCatalogue.fill).toEqual(old.fill)
    expect(seluCatalogue.states).toEqual(old.states)
    for (const palette of seluCatalogue.palettes.slice(6)) expect(palette.since, palette.id).toBe(2)
  })

  it('has the slots both clients offer, each with something in it, and draws every slot', () => {
    expect((rawCatalogue as unknown as { slots: string[] }).slots).toEqual([...ACCESSORY_SLOTS])
    expect([...seluCatalogue.drawOrder].sort()).toEqual([...ACCESSORY_SLOTS].sort())
    for (const slot of ACCESSORY_SLOTS) expect(seluCatalogue.accessories.some((part) => part.slot === slot), slot).toBe(true)
    const ids = [seluCatalogue.bodies, seluCatalogue.ears, seluCatalogue.palettes, seluCatalogue.accessories, seluCatalogue.characters].map((parts) => parts.map((part) => part.id))
    for (const group of ids) expect(new Set(group).size).toBe(group.length)
    // Ids the web once used for something else stay unused: a look saved back then must not change.
    for (const palette of ['blush', 'sunrise']) expect(seluCatalogue.palettes.map((part) => part.id)).not.toContain(palette)
  })

  it('has a word for every part, slot and ready-made character, in English and German', () => {
    const keys = [
      ...seluCatalogue.bodies.map((part) => `body.${part.id}`), ...seluCatalogue.ears.map((part) => `ears.${part.id}`),
      ...seluCatalogue.palettes.map((part) => `palette.${part.id}`), ...seluCatalogue.accessories.map((part) => `accessory.${part.id}`),
      ...ACCESSORY_SLOTS.map((slot) => `slot.${slot}`), ...seluCatalogue.characters.map((part) => `character.${part.id}`),
    ]
    for (const language of ['en', 'de'] as const) {
      const words = characterLabels[language] as Record<string, string>
      for (const key of keys) expect(words[key], `${language} ${key}`).toBeTruthy()
      for (const word of Object.values(words)) expect(word).not.toMatch(/agent|trigger|schedule|source|connector|plugin|signal|auslöser|zeitplan|quelle|konnektor/i)
    }
  })

  it('gives every body every anchor the face and every accessory need', () => {
    const needed = new Set<string>(REQUIRED_BODY_ANCHORS)
    for (const part of seluCatalogue.accessories) {
      for (const shape of part.shapes) {
        needed.add(shape.anchor)
        if (shape.fit === 'outline') { needed.add('side_left'); needed.add('side_right') }
      }
    }
    for (const body of seluCatalogue.bodies) {
      for (const anchor of needed) expect(body.anchors[anchor], `${body.id}.${anchor}`).toEqual({ x: expect.any(Number), y: expect.any(Number) })
      expect(body.anchors.side_right.x, body.id).toBeGreaterThan(body.anchors.side_left.x)
    }
  })

  it('draws every accessory on every body with every ears', () => {
    for (const body of seluCatalogue.bodies) {
      for (const ears of seluCatalogue.ears) {
        for (const part of seluCatalogue.accessories) {
          // Every pair once would be thousands of pictures: every body with the brand ears, every ears with the brand body.
          if (body.id !== 'round' && ears.id !== 'round') continue
          const html = render({ look: { body: body.id, ears: ears.id, accessories: [part.id] } })
          // One group per layer the accessory draws on, and between them every shape.
          const bare = render({ look: { body: body.id, ears: ears.id } })
          // What is defined to clip by is not a shape of the accessory.
          const count = (text: string, what: string) => text.replace(/<defs>.*?<\/defs>/g, '').split(what).length - 1
          expect(count(html, `data-part="${part.id}"`), `${part.id} on ${body.id}/${ears.id}`).toBe(new Set(part.shapes.map((shape) => shape.layer)).size)
          // And once more, behind everything, each shape that gets the rim.
          expect(count(html, '<path') - count(bare, '<path'), `${part.id} on ${body.id}/${ears.id}`).toBe(part.shapes.length + part.shapes.filter(isRimmed).length)
          expect(count(html, `data-rim-of="${part.id}"`), `${part.id} on ${body.id}/${ears.id}`).toBe(part.shapes.some(isRimmed) ? 1 : 0)
        }
      }
    }
  })

  it('leaves out what cannot be drawn instead of failing', () => {
    const raw = JSON.parse(JSON.stringify(rawCatalogue))
    delete raw.bodies[1].anchors.crown
    raw.accessories[0].slot = 'hoverboard'
    raw.accessories[1].shapes[0].fill = 'sparkles'
    raw.palettes[1].from = 'blue'
    const catalogue = readCatalogue(raw)
    expect(catalogue.bodies.map((part) => part.id)).not.toContain('square')
    expect(catalogue.accessories.map((part) => part.id)).not.toContain('glasses')
    expect(catalogue.accessories.find((part) => part.id === 'hat')?.shapes).toHaveLength(2)
    expect(catalogue.palettes.map((part) => part.id)).not.toContain('sky')
    expect(() => readCatalogue({})).toThrow()
  })
})

describe('reading a look', () => {
  it('gives the brand look when nothing is stored', () => {
    for (const input of [undefined, null, {}, '{}', '']) {
      const look = resolveLook(input)
      expect(look.body.id).toBe('round')
      expect(look.ears.id).toBe('round')
      expect(look.palette).toBe('coral')
      expect([look.from, look.to, look.shadow]).toEqual(['#ff7eb3', '#ff6b5a', '#ff695b'])
      expect(look.blush).toBe('#ff4070')
      expect(look.accessories).toEqual([])
    }
  })

  it('reads ids, a palette and accessories, from an object or from JSON text', () => {
    const stored = { body: 'tall', ears: 'pointed', palette: 'sky', accessories: ['glasses', 'scarf'] }
    for (const input of [stored, JSON.stringify(stored)]) {
      const look = resolveLook(input)
      expect(look.body.id).toBe('tall')
      expect(look.ears.id).toBe('pointed')
      expect(look.palette).toBe('sky')
      expect([look.from, look.to, look.shadow]).toEqual(['#6cc3ff', '#4a8cff', '#4a8cff'])
      expect(look.accessories.map((part) => part.id)).toEqual(['scarf', 'glasses'])
    }
  })

  it('lets colours win over the palette only when both stops are valid', () => {
    const free = resolveLook({ palette: 'mint', colors: { from: '#F6A13C', to: 'd9482b' } })
    expect(free.palette).toBeNull()
    expect([free.from, free.to, free.shadow, free.nudged]).toEqual(['#f6a13c', '#d9482b', '#d9482b', false])
    for (const colors of [{ from: 'red', to: '#d9482b' }, { from: '#f6a13c' }, { from: '#fa3', to: '#d9482b' }, 'mint', 7]) {
      expect(resolveLook({ palette: 'mint', colors }).palette, JSON.stringify(colors)).toBe('mint')
    }
  })

  it('falls back to the brand default for unknown ids and never throws', () => {
    const strange = { body: 'cube', ears: 'feelers', palette: 'ultraviolet', accessories: ['hoverboard', 42, null] }
    expect(resolveLook(strange)).toEqual(brand)
    for (const input of ['not json', [1, 2], 12, true, { body: 3, ears: {}, palette: [], accessories: 'hat' }]) expect(resolveLook(input)).toEqual(brand)
    // The old web ids are gone: no aliases.
    expect(resolveLook({ palette: 'blush' }).palette).toBe('coral')
    expect(resolveLook({ palette: 'sunrise' }).palette).toBe('coral')
  })

  it('keeps ids it does not know, so saving does not damage a newer look', () => {
    expect(parseLook({ body: 'cube', palette: 'ultraviolet', accessories: ['hoverboard', 4], extra: true })).toEqual({ body: 'cube', palette: 'ultraviolet', accessories: ['hoverboard'] })
    expect(parseLook('{"accessories":[]}')).toEqual({})
  })

  it('wears one accessory per slot, the first named wins, and draws them in the order of the file whatever order they were put on in', () => {
    const look = resolveLook({ accessories: ['hat', 'beanie', 'glasses', 'bow', 'headphones', 'scarf', 'bowtie'] })
    expect(look.accessories.map((part) => part.id)).toEqual(['scarf', 'glasses', 'headphones', 'hat'])
    expect(resolveLook({ accessories: ['beanie', 'bowtie', 'hat', 'scarf'] }).accessories.map((part) => part.id)).toEqual(['bowtie', 'beanie'])
    const worn = ['cape', 'cattail', 'spots', 'freckles', 'tie', 'moustache', 'mask', 'earrings', 'crown', 'sparkles']
    expect(resolveLook({ accessories: [...worn].reverse() }).accessories.map((part) => part.id)).toEqual(worn)
    expect(resolveLook({ accessories: worn }).accessories.map((part) => part.slot)).toEqual(seluCatalogue.drawOrder)
  })
})

describe('a look from version 2 and an app from before it', () => {
  const old = readCatalogue(versionOne)

  it('writes a new colour with its two colours beside its id, and an old colour by id alone', () => {
    expect(withPalette({ body: 'tall', colors: { from: '#123456', to: '#654321' } }, 'mint')).toEqual({ body: 'tall', palette: 'mint' })
    const look = withPalette({ body: 'tall' }, 'aurora')
    expect(look).toEqual({ body: 'tall', palette: 'aurora', colors: { from: '#5fd9b0', to: '#7a7fe0' } })
    // Written either way it is drawn the same, and the editors mark the preset.
    const byId = resolveLook({ body: 'tall', palette: 'aurora' })
    expect(resolveLook(look)).toEqual(byId)
    expect(byId.palette).toBe('aurora')
    // Picking own colours from there starts with what is on screen and is no longer the preset.
    const own = withOwnColours(look, look.colors!)
    expect(own).toEqual({ body: 'tall', colors: { from: '#5fd9b0', to: '#7a7fe0' } })
    expect(resolveLook(own).palette).toBeNull()
    expect(withOwnColours({ palette: 'mint' }, { from: '#336699', to: '#224466' })).toEqual({ palette: 'mint', colors: { from: '#336699', to: '#224466' } })
    // A colour picked freely is still nobody's preset.
    expect(resolveLook({ palette: 'aurora', colors: { from: '#5fd9b0', to: '#7a7fe1' } }).palette).toBeNull()
  })

  it('draws every colour of version 2 the same whether it is named or written out', () => {
    for (const palette of seluCatalogue.palettes.filter((each) => each.since >= 2)) {
      const { palette: _id, ...written } = resolveLook(withPalette({}, palette.id))
      const { palette: _same, ...named } = resolveLook({ palette: palette.id })
      expect(written, palette.id).toEqual(named)
      expect(named.nudged, palette.id).toBe(false)
    }
  })

  it('gives an app from before a whole Selu for every ready-made character: the same colours, parts it knows, the brand part for the rest', () => {
    for (const preset of seluCatalogue.characters) {
      const stored = characterLook(preset.id)!
      const now = resolveLook(stored)
      const then = resolveLook(stored, old)
      expect([then.from, then.to], preset.id).toEqual([now.from, now.to])
      expect(then.body.id, preset.id).toBe(old.bodies.some((part) => part.id === now.body.id) ? now.body.id : 'round')
      expect(then.ears.id, preset.id).toBe(old.ears.some((part) => part.id === now.ears.id) ? now.ears.id : 'round')
      expect(then.accessories.map((part) => part.id).sort(), preset.id)
        .toEqual(now.accessories.map((part) => part.id).filter((id) => old.accessories.some((part) => part.id === id)).sort())
      // What the old app reads is what it saves back: nothing of the look is lost.
      expect(parseLook(JSON.parse(JSON.stringify(parseLook(stored)))), preset.id).toEqual(stored)
      expect(Object.keys(stored).every((key) => ['body', 'ears', 'colors', 'palette', 'accessories'].includes(key)), preset.id).toBe(true)
    }
  })

  it('draws every look of version 1 from the same parts as before', () => {
    for (const body of old.bodies) for (const ears of old.ears) for (const palette of old.palettes) {
      const look = { body: body.id, ears: ears.id, palette: palette.id, accessories: old.accessories.map((part) => part.id) }
      const now = resolveLook(look)
      const then = resolveLook(look, old)
      // Anchors that came later (the tail, the lobes) and the ears' offsets for them are no part of an old look.
      const known = <T,>(points: Record<string, T>) => Object.fromEntries(Object.entries(points).filter(([name]) => name !== 'tail' && !name.startsWith('lobe_')))
      const parts = (look: typeof now) => ({ ...look, body: { ...look.body, anchors: known(look.body.anchors) }, ears: { ...look.ears, offsets: known(look.ears.offsets) }, accessories: [] })
      expect(parts(now)).toEqual(parts(then))
      expect(now.accessories.map((part) => part.id).sort()).toEqual(then.accessories.map((part) => part.id).sort())
      const html = render({ look })
      expect(html).not.toContain('selu-ear-inner')
      expect(html).not.toContain('data-layer="skin"')
    }
  })
})

describe('ready-made characters and surprises', () => {
  it('makes every ready-made character from parts that exist, and tells them apart', () => {
    expect(seluCatalogue.characters.length).toBeGreaterThan(20)
    expect(seluCatalogue.characters[0]).toEqual({ id: 'original', look: {} })
    for (const preset of seluCatalogue.characters) {
      const { look } = preset
      if (look.body) expect(seluCatalogue.bodies.map((part) => part.id), preset.id).toContain(look.body)
      if (look.ears) expect(seluCatalogue.ears.map((part) => part.id), preset.id).toContain(look.ears)
      if (look.palette) expect(seluCatalogue.palettes.map((part) => part.id), preset.id).toContain(look.palette)
      // Nothing it names is dropped: every accessory is known and has a slot of its own.
      expect(resolveLook(look).accessories, preset.id).toHaveLength(look.accessories?.length ?? 0)
      expect(characterOf(characterLook(preset.id)), preset.id).toBe(preset.id)
    }
    expect(characterOf({ body: 'tall' })).toBeNull()
    expect(characterOf({})).toBe('original')
    expect(characterLook('nobody')).toBeNull()
    expect(sameLook({ accessories: ['hat', 'glasses'] }, { body: 'round', accessories: ['glasses', 'hat'] })).toBe(true)
  })

  it('surprises with a whole look made of parts that exist, one thing per place', () => {
    let seed = 7
    const random = () => { seed = (seed * 16807) % 2147483647; return (seed - 1) / 2147483646 }
    const seen = new Set<string>()
    for (let round = 0; round < 300; round += 1) {
      const look = surpriseLook(random)
      const resolved = resolveLook(look)
      expect(resolved.body.id).toBe(look.body)
      expect(resolved.ears.id).toBe(look.ears)
      expect(resolved.palette).toBe(look.palette)
      expect(resolved.nudged).toBe(false)
      expect(resolved.accessories).toHaveLength(look.accessories?.length ?? 0)
      expect(JSON.stringify(look).length).toBeLessThan(1024)
      seen.add(JSON.stringify(look))
    }
    expect(seen.size).toBeGreaterThan(250)
    expect(surpriseLook(() => 0)).toEqual({ body: 'round', ears: 'round', palette: 'coral', accessories: seluCatalogue.accessories.length ? ACCESSORY_SLOTS.map((slot) => seluCatalogue.accessories.find((part) => part.slot === slot)!.id) : [] })
    expect(surpriseLook(() => 0.999999).accessories).toBeUndefined()
  })
})

describe('colours', () => {
  it('keeps every preset readable without touching it', () => {
    for (const palette of seluCatalogue.palettes) {
      expect(isReadableBodyColor(palette.from), palette.id).toBe(true)
      expect(isReadableBodyColor(palette.to), palette.id).toBe(true)
    }
  })

  it('darkens a colour that would hide the eyes and lightens one that would hide the smile, keeping the hue', () => {
    const pale = nudgeBodyColor('#fdfdfd')
    expect(pale.nudged).toBe(true)
    expect(contrastRatio(pale.color, '#ffffff')).toBeGreaterThanOrEqual(1.6)
    const dark = nudgeBodyColor('#1b1a33')
    expect(dark.nudged).toBe(true)
    expect(contrastRatio(dark.color, seluCatalogue.face.ink)).toBeGreaterThanOrEqual(2.5)
    expect(contrastRatio(dark.color, '#000000')).toBeGreaterThanOrEqual(3)
    for (const { color } of [pale, dark]) expect(isReadableBodyColor(color)).toBe(true)
    expect(nudgeBodyColor('#ff6b5a')).toEqual({ color: '#ff6b5a', nudged: false })
    expect(resolveLook({ colors: { from: '#fff6c9', to: '#000000' } }).nudged).toBe(true)
  })

  it('derives the blush from the body: the brand pink where it stays clean, a deeper shade of the body elsewhere', () => {
    expect(blushFor('#ff7eb3', '#ff6b5a')).toBe('#ff4070')
    for (const id of ['sky', 'mint']) {
      const palette = seluCatalogue.palettes.find((part) => part.id === id)!
      const blush = blushFor(palette.from, palette.to)
      expect(blush, id).toMatch(/^#[0-9a-f]{6}$/)
      expect(blush, id).not.toBe('#ff4070')
      expect(resolveLook({ palette: id }).blush).toBe(blush)
    }
    // On grey the brand pink adds colour instead of taking it away.
    expect(blushFor('#808080', '#808080')).toBe('#ff4070')
  })
})

describe('poses over time', () => {
  const resting = seluCatalogue.states.resting

  it('rests in the brand pose, with a full pose for every state', () => {
    expect(resting.pose).toEqual({ eye_dx: 1.2, eye_dy: -1.2, eye_open: 1, smile_curve: 1, smile_open: 0, ear_tilt: 0, ear_lift: 0, body_dx: 0, body_dy: 0, squash: 0, scale: 1, tilt: 0, cheek: 1, saturation: 1 })
    expect(resting.still).toEqual(resting.pose)
    for (const state of SELU_STATES) {
      expect(Object.keys(seluCatalogue.states[state].pose), state).toEqual([...POSE_KEYS])
      expect(Object.keys(seluCatalogue.states[state].still), state).toEqual([...POSE_KEYS])
    }
    expect(seluCatalogue.states.asleep.pose).toMatchObject({ eye_open: 0, saturation: 0.45 })
    expect(seluCatalogue.states.listening.level).toMatchObject({ ear_lift: 3, ear_tilt: 7, scale: 0.05, eye_dx: 0 })
  })

  it('floats, bobs and hops as the file says', () => {
    expect(loopDelta(resting.loop!, 0).body_dy).toBeCloseTo(0)
    expect(loopDelta(resting.loop!, 1.9)).toMatchObject({ body_dy: -3, tilt: 1.5 })
    const bob = seluCatalogue.states.thinking.loop!
    expect(loopDelta(bob, 1.7 / 4).body_dy).toBeCloseTo(1.3)
    const hop = seluCatalogue.states.pleased.loop!
    expect(loopDelta(hop, 0.25)).toMatchObject({ body_dy: -6, squash: -0.06 })
    expect(loopDelta(hop, 1).body_dy).toBe(0)
    expect(loopDelta(hop, 1.75).body_dy).toBeCloseTo(-6)
    expect(loopDelta(hop, 2.1).body_dy).toBe(0)
    expect(loopDelta(hop, 3.25).body_dy).toBe(0)
  })

  it('lets pleased settle to resting after the same time as on iOS: when the second hop lands', () => {
    expect(settlingOf('pleased')).toEqual({ after: 2, into: 'resting' })
    for (const state of SELU_STATES.filter((each) => each !== 'pleased')) expect(settlingOf(state), state).toBeNull()
  })

  it('blinks at 2.8 s and then every 6 s, only in states that blink', () => {
    expect(blinkFactor(1)).toBe(1)
    expect(blinkFactor(2.92)).toBeCloseTo(0.12)
    expect(blinkFactor(3.2)).toBe(1)
    expect(blinkFactor(8.92)).toBeCloseTo(0.12)
    expect(blendedPose({ resting: 1 }, 0, () => 2.92).eye_open).toBeCloseTo(0.12)
    expect(blendedPose({ pleased: 1 }, 0, () => 2.92).eye_open).toBeCloseTo(0.92)
  })

  it('blends two states while a spring carries one into the other', () => {
    const half = blendedPose({ resting: 0.5, sorry: 0.5 }, 0, () => 0)
    expect(half.body_dy).toBeCloseTo(1.25)
    expect(half.smile_curve).toBeCloseTo(0.4)
    expect(springProgress(0)).toBe(0)
    expect(springProgress(0.2)).toBeGreaterThan(0.5)
    expect(Math.max(...[0.3, 0.4, 0.5].map((time) => springProgress(time)))).toBeGreaterThan(1)
    expect(springProgress(3)).toBeCloseTo(1, 3)
  })

  it('follows the level while listening and speaking', () => {
    const loud = blendedPose({ listening: 1 }, 1, () => 0)
    expect(loud.ear_lift).toBeCloseTo(3.8)
    expect(loud.scale).toBeCloseTo(1.05)
    // A real level replaces the fixed talking rhythm.
    expect(blendedPose({ speaking: 1 }, 0.5, () => 0.19).smile_open).toBeCloseTo(0.52)
    expect(blendedPose({ speaking: 1 }, 0, () => 0.19).smile_open).toBeGreaterThan(0.52)
  })
})

describe('resolveSeluState', () => {
  it('rests when nothing is going on', () => {
    expect(resolveSeluState({})).toBe('resting')
  })

  it('follows the priority order, the first that applies wins', () => {
    expect(WEB_STATES).toEqual(['asleep', 'sorry', 'thinking', 'has-something', 'pleased', 'resting'])
    const everything = { streamDown: true, hasError: true, runActive: true, pendingCards: 2, pendingApproval: true, justCompleted: true }
    expect(resolveSeluState(everything)).toBe('asleep')
    expect(resolveSeluState({ ...everything, streamDown: false })).toBe('sorry')
    expect(resolveSeluState({ ...everything, streamDown: false, hasError: false })).toBe('thinking')
    expect(resolveSeluState({ ...everything, streamDown: false, hasError: false, runActive: false })).toBe('has-something')
    expect(resolveSeluState({ pendingApproval: true, justCompleted: true })).toBe('has-something')
    expect(resolveSeluState({ justCompleted: true })).toBe('pleased')
  })

  it('sleeps in quiet hours only while nothing is waiting', () => {
    expect(resolveSeluState({ quietHours: true })).toBe('asleep')
    expect(resolveSeluState({ quietHours: true, justCompleted: true })).toBe('asleep')
    expect(resolveSeluState({ quietHours: true, pendingCards: 1 })).toBe('has-something')
    expect(resolveSeluState({ quietHours: true, runActive: true })).toBe('thinking')
    expect(resolveSeluState({ quietHours: true, hasError: true })).toBe('sorry')
  })
})

describe('SeluCharacter', () => {
  it('draws the brand mark when resting with no look', () => {
    const html = render({})
    expect(html).toContain('data-state="resting"')
    expect(html).toContain('viewBox="0 0 64 64"')
    expect(html).toContain(`d="${brand.body.d}"`)
    expect(html).toContain('translate(21 14) scale(1 1) rotate(0 3 6)')
    expect(html).toContain('translate(43 14) scale(-1 1) rotate(0 3 6)')
    expect(html).toContain('stop-color="#ff7eb3"')
    expect(html).toContain('stop-color="#ff6b5a"')
    expect(html).toContain('flood-color="#ff695b"')
    expect(html).toContain('d="M27 42.5 Q32 47 37 42.5"')
    expect(html).toContain('translate(1.2 -1.2)')
    expect(html).toContain('filter:none')
    expect(html).not.toContain('selu-accessory')
  })

  it('gives two instances their own gradient, shadow and clip', () => {
    const html = renderToStaticMarkup(createElement(Fragment, null, createElement(SeluCharacter, {}), createElement(SeluCharacter, {})))
    const ids = [...html.matchAll(/ id="([^"]+)"/g)].map((match) => match[1])
    expect(ids).toHaveLength(6)
    expect(new Set(ids).size).toBe(6)
    for (const id of ids) {
      expect(id).toMatch(/^[A-Za-z][\w-]*$/)
      expect(html).toContain(`url(#${id})`)
    }
  })

  it('shows the still pose of every state', () => {
    const asleep = render({ state: 'asleep' })
    expect(asleep).toContain('data-state="asleep"')
    expect(asleep).toContain('filter:saturate(0.45)')
    expect(asleep).toContain('class="selu-lid"')
    const pleased = figureGeometry(seluCatalogue.states.pleased.still, brand)
    expect(pleased.head).toContain('translate(0 -2)')
    expect(pleased.mouth).toMatch(/Z$/)
    expect(pleased.mouthFill).toBe(seluCatalogue.face.ink)
    expect(figureGeometry(seluCatalogue.states.asleep.still, brand)).toMatchObject({ eyeOpacity: '0', lidOpacity: '1' })
    expect(figureGeometry(seluCatalogue.states.resting.still, brand)).toMatchObject({ eyeOpacity: '1', lidOpacity: '0', mouthFill: 'none', cheekOpacity: '0.2' })
    // The pupil stays inside the white of the eye.
    expect(figureGeometry({ ...seluCatalogue.states.resting.pose, eye_dx: 9, eye_dy: -9 }, brand).pupil).toBe('translate(2.2 -3)')
    for (const state of SELU_STATES) expect(render({ state }), state).toContain(`data-state="${state}"`)
  })

  it('draws a look with another body, ears, free colours and two accessories', () => {
    const html = render({ look: { body: 'tall', ears: 'pointed', colors: { from: '#8fd3ff', to: '#3a6ff2' }, accessories: ['glasses', 'scarf'] } })
    expect(html).toContain(seluCatalogue.bodies.find((part) => part.id === 'tall')!.d)
    expect(html).toContain(seluCatalogue.ears.find((part) => part.id === 'pointed')!.d)
    expect(html).toContain('data-part="glasses"')
    expect(html).toContain('data-part="scarf"')
    expect(html).toContain('stop-color="#8fd3ff"')
    expect(html).toContain('flood-color="#3a6ff2"')
    // The scarf is kept inside the body outline.
    expect(html).toMatch(/<clipPath id="[^"]+-body">/)
  })

  it('fits the headband to the head of whatever body wears it', () => {
    // The body itself, the band, and the band's rim behind it.
    for (const body of seluCatalogue.bodies) {
      const html = render({ look: { body: body.id, accessories: ['headphones'] } })
      expect(html, body.id).toMatch(/<clipPath id="[^"]+-above">/)
      expect(html.match(new RegExp(`d="${body.d.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}"`, 'g')), body.id).toHaveLength(3)
    }
    expect(render({ look: { ears: 'none' } })).not.toContain('class="selu-ear"')
  })

  it('leaves no gap between a fitted band and the head, and describes it truthfully for a renderer that cannot trace', () => {
    const bands = seluCatalogue.accessories.flatMap((part) => part.shapes.filter((shape) => shape.fit === 'outline'))
    expect(bands.length).toBeGreaterThan(0)
    const body = seluCatalogue.defaultBody
    const left = body.anchors.side_left, right = body.anchors.side_right, top = body.anchors.head_top
    const middle = { x: (left.x + right.x) / 2, y: (left.y + right.y) / 2, half: (right.x - left.x) / 2 }
    for (const band of bands) {
      // The inner edge of the stroke lies behind the body wherever the band is.
      expect(band.strokeWidth / 2).toBeGreaterThan(band.grow)
      // The fallback path is the default body's outline (a circle of radius
      // 24 around 32,35) grown by 'grow', above the line through its sides.
      const grown = 1 + band.grow / middle.half
      const radius = 24 * grown
      const centreY = middle.y + (35 - middle.y) * grown
      const reach = Math.sqrt(radius ** 2 - (centreY - middle.y) ** 2)
      const [, startX, startY, rx, ry, endX, endY] = band.d.match(/^M(-?[\d.]+) (-?[\d.]+) A([\d.]+) ([\d.]+) 0 0 1 (-?[\d.]+) (-?[\d.]+)$/)!.map(Number)
      expect(rx).toBeCloseTo(radius, 1)
      expect(ry).toBeCloseTo(radius, 1)
      expect(startX).toBeCloseTo(-reach, 1)
      expect(endX).toBeCloseTo(reach, 1)
      expect(startY).toBeCloseTo(middle.y - top.y, 1)
      expect(endY).toBeCloseTo(middle.y - top.y, 1)
    }
  })

  it('draws an unknown look exactly like the brand look', () => {
    const strip = (html: string) => html.replace(/selu-[\w-]+?-(fill|shadow|eye)/g, 'id-$1')
    expect(strip(render({ look: { body: 'cube', ears: 'feelers', palette: 'ultraviolet', accessories: ['hoverboard'] } }))).toBe(strip(render({})))
  })

  it('draws what is on the skin under the face, the ears’ inner shapes under the body, and one shape of an accessory on a layer of its own', () => {
    const masked = render({ look: { accessories: ['mask'] } })
    expect(masked.indexOf('data-layer="skin"')).toBeGreaterThan(masked.indexOf('class="selu-body"'))
    expect(masked.indexOf('data-layer="skin"')).toBeLessThan(masked.indexOf('class="selu-eye"'))
    const cat = render({ look: { ears: 'cat' } })
    expect(cat.match(/class="selu-ear-inner"/g)).toHaveLength(2)
    expect(cat.lastIndexOf('class="selu-ear-inner"')).toBeLessThan(cat.indexOf('class="selu-body"'))
    const band = render({ look: { accessories: ['headband'] } })
    expect(band.indexOf('data-layer="back"')).toBeLessThan(band.indexOf('class="selu-body"'))
    expect(band.indexOf('data-layer="front"')).toBeGreaterThan(band.indexOf('class="selu-smile"'))
    // The glass bubble is the whole outline of whatever body wears it.
    for (const body of seluCatalogue.bodies) {
      const html = render({ look: { body: body.id, ears: 'none', accessories: ['helmet'] } })
      // The body, the bubble, and the outline the glint on the glass is kept inside.
      expect(html.split(`d="${body.d}"`), body.id).toHaveLength(4)
      expect(html, body.id).not.toMatch(/-above"/)
    }
  })

  it('puts a light rim behind every dark outline, so it holds on a dark page, and behind nothing else', () => {
    expect(seluCatalogue.rim).toEqual({ color: '#ffffff', opacity: 0.75, width: 0.55 })
    // A catalogue from before has none, and is drawn as it was.
    const { rim: _, ...before } = rawCatalogue as Record<string, unknown>
    expect(readCatalogue(before).rim).toBeNull()
    expect(render({})).not.toContain('selu-rim')
    const html = render({ look: { accessories: ['glasses', 'hat'] } })
    // One group, see-through as a whole, before the ears, the body and every part.
    expect(html.split('class="selu-rims"')).toHaveLength(2)
    expect(html).toContain('<g class="selu-rims" opacity="0.75">')
    expect(html.indexOf('class="selu-rims"')).toBeLessThan(html.indexOf('class="selu-ear'))
    expect(html.indexOf('class="selu-rims"')).toBeLessThan(html.indexOf('data-part="glasses"'))
    // A line of ink is drawn wider by the rim on each side; a filled shape of ink gets the rim alone.
    const glasses = seluCatalogue.accessories.find((part) => part.id === 'glasses')!
    const line = glasses.shapes.find((shape) => shape.stroke === 'ink')!
    expect(html).toMatch(new RegExp(`fill="none" stroke="#ffffff"[^>]* stroke-width="${Math.round((line.strokeWidth + 1.1) * 1000) / 1000}"`))
    // Nothing on the skin or kept inside the body gets one, and nothing whose edge is not ink.
    for (const part of seluCatalogue.accessories) {
      for (const shape of part.shapes) {
        if (shape.layer === 'skin' || shape.clip) expect(isRimmed(shape), part.id).toBe(false)
        if (shape.stroke && shape.stroke !== 'ink') expect(isRimmed(shape), part.id).toBe(false)
      }
    }
  })

  it('paints a part in the body’s colours with the body’s own gradient, wherever the part is moved to', () => {
    const html = render({ look: { body: 'pear', accessories: ['mask'] } })
    const moved = html.match(/<linearGradient id="([^"]+-fill-\d+)"[^>]*gradientTransform="([^"]+)"/)
    expect(moved).not.toBeNull()
    expect(html).toContain(`fill="url(#${moved![1]})"`)
  })

  it('leaves the eyes free under the mask, and hangs earrings where the ears end', () => {
    const mask = seluCatalogue.accessories.find((part) => part.id === 'mask')!
    const openings = mask.shapes.filter((shape) => shape.fill === 'body' && shape.clip)
    expect(openings.map((shape) => shape.anchor)).toEqual(['eye_left', 'eye_right'])
    const earrings = seluCatalogue.accessories.find((part) => part.id === 'earrings')!
    expect(new Set(earrings.shapes.map((shape) => shape.anchor))).toEqual(new Set(['lobe_left', 'lobe_right']))
    for (const body of seluCatalogue.bodies) {
      expect(body.anchors.lobe_left, body.id).toBeDefined()
      expect(body.anchors.lobe_right, body.id).toBeDefined()
      // The lobes are where the sides are, except where the head is narrower than the body.
      if (body.id !== 'pear') expect([body.anchors.lobe_left, body.anchors.lobe_right], body.id).toEqual([body.anchors.side_left, body.anchors.side_right])
    }
  })

  it('is one image labelled with the name and the state, in English and German', () => {
    expect(describeSeluState('thinking', 'Mira', 'en')).toBe('Mira is thinking')
    expect(describeSeluState('thinking', 'Mira', 'de')).toBe('Mira denkt nach')
    expect(describeSeluState('has-something', 'Mira', 'de')).toBe('Mira hat etwas für dich')
    expect(describeSeluState('resting', '  ', 'en')).toBe('Selu is here for you')
    for (const language of ['en', 'de'] as const) {
      for (const state of SELU_STATES) expect(describeSeluState(state, 'Mira', language)).toMatch(/^Mira \S/)
    }

    const english = render({ state: 'thinking', name: 'Mira' })
    expect(english.match(/role="img"/g)).toHaveLength(1)
    expect(english).toContain('aria-label="Mira is thinking"')
    setLanguage('de')
    expect(render({ state: 'asleep', name: 'Mira' })).toContain('aria-label="Mira schläft"')
  })

  it('has a quiet live region that says nothing until something changes', () => {
    const html = render({ state: 'has-something', name: 'Mira' })
    expect(html).toContain('<span class="sr-only" role="status" aria-live="polite"></span>')
    expect(render({ state: 'has-something', announce: false })).not.toContain('aria-live')
  })

  it('stays silent inside the brand lockup, which carries the label', () => {
    const html = renderToStaticMarkup(createElement(BrandMark, { animated: true }))
    expect(html).toContain('aria-label="selu"')
    expect(html).toContain('aria-hidden="true"')
    expect(html).toContain('brand-face')
    expect(html).not.toContain('role="img"')
    expect(html).not.toContain('aria-live')
  })
})
