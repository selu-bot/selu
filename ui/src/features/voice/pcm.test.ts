import { describe, expect, it } from 'vitest'
import { FRAME_SAMPLES, PcmFramer, PcmReader, PlaybackQueue, Resampler, VOICE_SAMPLE_RATE, encodePcm16, loudness } from './pcm'

const tone = (hz: number, rate: number, seconds: number, amplitude = 0.5) =>
  Float32Array.from({ length: Math.round(rate * seconds) }, (_, index) => amplitude * Math.sin(2 * Math.PI * hz * index / rate))

/** The pitch of a tone, from how often it crosses zero going up. */
function pitch(samples: Float32Array, rate: number): number {
  let crossings = 0
  for (let index = 1; index < samples.length; index += 1) if (samples[index - 1] < 0 && samples[index] >= 0) crossings += 1
  return crossings * rate / samples.length
}

const peak = (samples: Float32Array) => samples.reduce((max, value) => Math.max(max, Math.abs(value)), 0)

function inPieces(resampler: Resampler, input: Float32Array, size: number): Float32Array {
  const parts: Float32Array[] = []
  for (let offset = 0; offset < input.length; offset += size) parts.push(resampler.process(input.subarray(offset, offset + size)))
  const joined = new Float32Array(parts.reduce((sum, part) => sum + part.length, 0))
  let at = 0
  for (const part of parts) { joined.set(part, at); at += part.length }
  return joined
}

describe('bringing the microphone to 24 kHz', () => {
  for (const rate of [48_000, 44_100, 16_000, 96_000]) {
    it(`keeps the pitch, the loudness and the length of a tone captured at ${rate} Hz`, () => {
      const output = inPieces(new Resampler(rate, VOICE_SAMPLE_RATE), tone(440, rate, 1), 128)
      // As long as the input, less only the filter's own short delay.
      expect(Math.abs(output.length - VOICE_SAMPLE_RATE)).toBeLessThan(40)
      const steady = output.subarray(2400, output.length - 2400)
      expect(pitch(steady, VOICE_SAMPLE_RATE)).toBeGreaterThan(436)
      expect(pitch(steady, VOICE_SAMPLE_RATE)).toBeLessThan(444)
      expect(peak(steady)).toBeGreaterThan(0.48)
      expect(peak(steady)).toBeLessThan(0.52)
    })
  }

  it('gives the same sound however the input is cut into pieces', () => {
    const input = tone(700, 44_100, 0.5)
    const whole = new Resampler(44_100, VOICE_SAMPLE_RATE).process(input)
    for (const size of [128, 441, 1000]) {
      const pieces = inPieces(new Resampler(44_100, VOICE_SAMPLE_RATE), input, size)
      expect(pieces.length).toBe(whole.length)
      let worst = 0
      for (let index = 0; index < whole.length; index += 1) worst = Math.max(worst, Math.abs(whole[index] - pieces[index]))
      expect(worst).toBeLessThan(1e-6)
    }
  })

  it('keeps out what 24 kHz cannot carry instead of folding it into the voice', () => {
    // 15 kHz is above half of 24 kHz: unfiltered it would come out as a 9 kHz whistle.
    const output = new Resampler(48_000, VOICE_SAMPLE_RATE).process(tone(15_000, 48_000, 0.5))
    expect(peak(output.subarray(1000, output.length - 1000))).toBeLessThan(0.02)
  })

  it('passes sound through untouched when the rates already match', () => {
    const input = tone(440, VOICE_SAMPLE_RATE, 0.1)
    expect(Array.from(new Resampler(VOICE_SAMPLE_RATE, VOICE_SAMPLE_RATE).process(input))).toEqual(Array.from(input))
  })
})

describe('framing the microphone for the Selu', () => {
  it('sends whole pieces of 40 ms as 16-bit little-endian PCM and keeps the rest for the next piece', () => {
    const framer = new PcmFramer()
    expect(framer.push(new Float32Array(500))).toHaveLength(0)
    const frames = framer.push(new Float32Array(FRAME_SAMPLES * 2))
    expect(frames).toHaveLength(2)
    for (const frame of frames) expect(frame.byteLength).toBe(FRAME_SAMPLES * 2)
    // 500 + 1920 = 2420 samples in: two frames out, 500 waiting.
    expect(framer.push(new Float32Array(459))).toHaveLength(0)
    expect(framer.push(new Float32Array(1))).toHaveLength(1)
  })

  it('writes each sample low byte first and holds what is too loud at full scale', () => {
    const bytes = new Uint8Array(encodePcm16(Float32Array.from([0, 0.5, -0.5, 1, -1, 3, -3])))
    const view = new DataView(bytes.buffer)
    expect([0, 1, 2, 3, 4, 5, 6].map((index) => view.getInt16(index * 2, true))).toEqual([0, 16384, -16384, 32767, -32768, 32767, -32768])
    // 16384 is 0x4000: little-endian puts 0x00 first.
    expect([bytes[2], bytes[3]]).toEqual([0x00, 0x40])
  })

  it('reads what the Selu sends, also when a piece ends in the middle of a sample', () => {
    const pcm = new Uint8Array(encodePcm16(Float32Array.from([0.25, -0.25, 0.5])))
    const reader = new PcmReader()
    const first = reader.read(pcm.slice(0, 3).buffer)
    const second = reader.read(pcm.slice(3).buffer)
    expect(first.length + second.length).toBe(3)
    expect([...first, ...second].map((value) => Math.round(value * 100) / 100)).toEqual([0.25, -0.25, 0.5])
  })

  it('measures how loud a piece is', () => {
    expect(loudness(new Float32Array(100))).toBe(0)
    expect(loudness(tone(440, 24_000, 0.1, 1))).toBeCloseTo(Math.SQRT1_2, 2)
  })
})

describe('playing what the Selu says', () => {
  const pull = (queue: PlaybackQueue, frames: number) => { const out = new Float32Array(frames); const written = queue.pull(out); return { out, written } }

  it('starts with the first piece and plays silence only when nothing waits', () => {
    const queue = new PlaybackQueue(48_000)
    expect(pull(queue, 128).written).toBe(0)
    queue.push(tone(440, VOICE_SAMPLE_RATE, 0.1), 'item_1')
    const { out, written } = pull(queue, 128)
    expect(written).toBe(128)
    expect(peak(out)).toBeGreaterThan(0)
  })

  it('joins the pieces without a gap or a jump between them', () => {
    const whole = tone(440, VOICE_SAMPLE_RATE, 1)
    const queue = new PlaybackQueue(48_000)
    // Pieces of uneven size, as a network delivers them.
    let offset = 0
    for (const size of [2400, 700, 4800, 1, 3333, 12_766]) { queue.push(whole.subarray(offset, offset + size), 'item_1'); offset += size }
    const frames = queue.waiting
    expect(Math.abs(frames - 48_000)).toBeLessThan(80)
    const { out } = pull(queue, frames)
    // A 440 Hz tone at half scale never moves more than 0.03 between two samples at 48 kHz; a gap or a click would.
    let jump = 0
    for (let index = 1; index < out.length; index += 1) jump = Math.max(jump, Math.abs(out[index] - out[index - 1]))
    expect(jump).toBeLessThan(0.035)
    expect(pitch(out.subarray(4800, out.length - 4800), 48_000)).toBeGreaterThan(437)
    expect(pitch(out.subarray(4800, out.length - 4800), 48_000)).toBeLessThan(443)
  })

  it('throws away everything that waits when the person talks over the Selu', () => {
    const queue = new PlaybackQueue(48_000)
    queue.push(tone(440, VOICE_SAMPLE_RATE, 10), 'item_7')
    pull(queue, 24_000)
    const cut = queue.cut()
    expect(cut.itemId).toBe('item_7')
    expect(cut.playedMs).toBe(500)
    expect(cut.droppedMs).toBeGreaterThan(9400)
    // What is left is a fade of a few milliseconds — nothing of the ten seconds goes on playing.
    expect(queue.waiting).toBeLessThanOrEqual(48_000 * 0.004)
    const { out, written } = pull(queue, 4800)
    expect(written).toBeLessThanOrEqual(192)
    expect(peak(out.subarray(written))).toBe(0)
    expect(Math.abs(out[written - 1])).toBeLessThan(0.01)
    expect(pull(queue, 4800).written).toBe(0)
  })

  it('plays what comes after a cut from its first sample, as a new piece of speech', () => {
    const queue = new PlaybackQueue(48_000)
    queue.push(tone(440, VOICE_SAMPLE_RATE, 2), 'item_1')
    pull(queue, 4800)
    queue.cut()
    pull(queue, 480)
    queue.push(tone(440, VOICE_SAMPLE_RATE, 1), 'item_2')
    pull(queue, 9600)
    const cut = queue.cut()
    expect(cut.itemId).toBe('item_2')
    expect(cut.playedMs).toBe(200)
  })

  it('has nothing to report when everything had been played', () => {
    const queue = new PlaybackQueue(24_000)
    queue.push(tone(440, VOICE_SAMPLE_RATE, 0.1), 'item_1')
    pull(queue, 4800)
    expect(queue.cut()).toEqual({ itemId: 'item_1', playedMs: 100, droppedMs: 0 })
  })
})
