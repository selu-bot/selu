/**
 * Sound as a voice conversation carries it: 16-bit signed little-endian PCM,
 * one channel, 24 000 Hz, both ways. Everything here is plain arithmetic with
 * no browser API in it, so the audio worklets and the tests share it.
 */

/** The rate the Selu takes and gives. */
export const VOICE_SAMPLE_RATE = 24_000
/** One piece of microphone sound: 40 ms. */
export const FRAME_SAMPLES = 960

/**
 * Changes the sample rate of a stream that arrives in pieces. A windowed-sinc
 * filter keeps what the new rate cannot carry out of the result, and the
 * state kept between pieces makes the output the same however the input is
 * cut — so there is no click where two pieces meet.
 */
export class Resampler {
  private readonly step: number
  private readonly scale: number
  private readonly reach: number
  private readonly passthrough: boolean
  private buffer: Float32Array
  private filled: number
  private position: number

  constructor(readonly inputRate: number, readonly outputRate: number, zeroCrossings = 8) {
    this.passthrough = inputRate === outputRate
    this.step = inputRate / outputRate
    // Going down, the filter cuts just below half the new rate.
    this.scale = Math.min(1, outputRate / inputRate) * 0.94
    this.reach = Math.ceil(zeroCrossings / this.scale)
    this.buffer = new Float32Array(this.reach * 2 + 4096)
    this.filled = this.reach
    this.position = this.reach
  }

  /** Forget what came before: the next piece starts a new stream. */
  reset() {
    this.buffer.fill(0)
    this.filled = this.reach
    this.position = this.reach
  }

  process(input: Float32Array): Float32Array {
    if (this.passthrough) return input.slice()
    this.append(input)
    const { reach, scale, step, buffer } = this
    const count = Math.max(0, Math.floor((this.filled - 1 - reach - this.position) / step) + 1)
    const output = new Float32Array(count)
    let position = this.position
    for (let n = 0; n < count; n += 1) {
      const first = Math.ceil(position - reach)
      const last = Math.floor(position + reach)
      let sum = 0
      let weight = 0
      for (let index = first; index <= last; index += 1) {
        const distance = position - index
        const x = Math.PI * distance * scale
        const sinc = x === 0 ? 1 : Math.sin(x) / x
        // The window is exactly zero at the edge, so a sample that is only just in reach weighs nothing.
        const tap = sinc * (0.5 + 0.5 * Math.cos(Math.PI * distance / reach))
        sum += buffer[index] * tap
        weight += tap
      }
      output[n] = weight === 0 ? 0 : sum / weight
      position += step
    }
    // Keep only what the next output still reaches back to.
    const drop = Math.max(0, Math.floor(position) - reach - 1)
    if (drop > 0) {
      buffer.copyWithin(0, drop, this.filled)
      this.filled -= drop
      position -= drop
    }
    this.position = position
    return output
  }

  private append(input: Float32Array) {
    const needed = this.filled + input.length
    if (needed > this.buffer.length) {
      const grown = new Float32Array(Math.max(needed, this.buffer.length * 2))
      grown.set(this.buffer.subarray(0, this.filled))
      this.buffer = grown
    }
    this.buffer.set(input, this.filled)
    this.filled = needed
  }
}

/** Cuts a stream of samples into pieces of one length, as little-endian 16-bit PCM. */
export class PcmFramer {
  private readonly pending: Float32Array
  private filled = 0

  constructor(readonly frameSamples = FRAME_SAMPLES) {
    this.pending = new Float32Array(frameSamples)
  }

  reset() { this.filled = 0 }

  /** The whole frames `samples` completes. What is left over waits for the next call. */
  push(samples: Float32Array): ArrayBuffer[] {
    const frames: ArrayBuffer[] = []
    let offset = 0
    while (offset < samples.length) {
      const take = Math.min(this.frameSamples - this.filled, samples.length - offset)
      this.pending.set(samples.subarray(offset, offset + take), this.filled)
      this.filled += take
      offset += take
      if (this.filled === this.frameSamples) {
        frames.push(encodePcm16(this.pending))
        this.filled = 0
      }
    }
    return frames
  }
}

/** Samples from -1 to 1 as 16-bit little-endian PCM. What is louder than full scale is held at it. */
export function encodePcm16(samples: Float32Array): ArrayBuffer {
  const bytes = new ArrayBuffer(samples.length * 2)
  const view = new DataView(bytes)
  for (let index = 0; index < samples.length; index += 1) {
    const value = Math.max(-1, Math.min(1, samples[index]))
    view.setInt16(index * 2, Math.round(value < 0 ? value * 0x8000 : value * 0x7fff), true)
  }
  return bytes
}

/**
 * Reads 16-bit little-endian PCM that arrives in pieces of any size. A piece
 * that ends in the middle of a sample leaves that byte for the next one.
 */
export class PcmReader {
  private carry: number | null = null

  reset() { this.carry = null }

  read(chunk: ArrayBuffer): Float32Array {
    let bytes = new Uint8Array(chunk)
    if (this.carry !== null) {
      const joined = new Uint8Array(bytes.length + 1)
      joined[0] = this.carry
      joined.set(bytes, 1)
      bytes = joined
      this.carry = null
    }
    if (bytes.length % 2 === 1) this.carry = bytes[bytes.length - 1]
    const count = Math.floor(bytes.length / 2)
    const view = new DataView(bytes.buffer, bytes.byteOffset, count * 2)
    const samples = new Float32Array(count)
    for (let index = 0; index < count; index += 1) samples[index] = view.getInt16(index * 2, true) / 0x8000
    return samples
  }
}

/** How loud a piece of sound is, from 0 to 1. */
export function loudness(samples: Float32Array): number {
  if (!samples.length) return 0
  let sum = 0
  for (let index = 0; index < samples.length; index += 1) sum += samples[index] * samples[index]
  return Math.sqrt(sum / samples.length)
}

/** What a cut threw away, and how much of the piece of speech had been heard. */
export type Cut = { itemId: string | null; playedMs: number; droppedMs: number }

type Queued = { samples: Float32Array; offset: number; itemId: string | null }

/**
 * What the Selu says, waiting to be played. Sound arrives faster than it
 * plays, so it queues here; the audio thread takes what it needs for each
 * moment. Playing starts with the first piece. A cut empties the queue at
 * once: all that still sounds is a fade of a few milliseconds, so that the
 * stop itself is not heard as a click.
 */
export class PlaybackQueue {
  private queue: Queued[] = []
  private queued = 0
  private readonly resampler: Resampler
  private readonly fadeFrames: number
  private playingItem: string | null = null
  private playedOfItem = 0
  /** Frames of the Selu's voice handed to the speakers since the start. */
  playedTotal = 0

  constructor(readonly outputRate: number, fadeMs = 4) {
    this.resampler = new Resampler(VOICE_SAMPLE_RATE, outputRate)
    this.fadeFrames = Math.max(1, Math.round(outputRate * fadeMs / 1000))
  }

  /** Frames waiting to be played. */
  get waiting() { return this.queued }

  /** Add a piece of the Selu's voice (at 24 kHz). `itemId` names the piece of speech it belongs to. */
  push(samples: Float32Array, itemId: string | null) {
    const resampled = this.resampler.process(samples)
    if (!resampled.length) return
    this.queue.push({ samples: resampled, offset: 0, itemId })
    this.queued += resampled.length
  }

  /** Fill `output` with what is next; silence where nothing waits. Returns the frames of voice written. */
  pull(output: Float32Array): number {
    let written = 0
    while (written < output.length && this.queue.length) {
      const head = this.queue[0]
      if (head.itemId !== this.playingItem) {
        this.playingItem = head.itemId
        this.playedOfItem = 0
      }
      const take = Math.min(output.length - written, head.samples.length - head.offset)
      output.set(head.samples.subarray(head.offset, head.offset + take), written)
      head.offset += take
      written += take
      this.playedOfItem += take
      if (head.offset === head.samples.length) this.queue.shift()
    }
    if (written < output.length) output.fill(0, written)
    this.queued -= written
    this.playedTotal += written
    return written
  }

  /** The person started talking: throw away everything that has not been played. */
  cut(): Cut {
    const itemId = this.queue[0]?.itemId ?? this.playingItem
    const playedOfItem = this.queue.length && this.queue[0].itemId !== this.playingItem ? 0 : this.playedOfItem
    const dropped = this.queued
    // The next few milliseconds, faded to nothing, are all that is kept.
    const fade = new Float32Array(Math.min(this.fadeFrames, dropped))
    let filled = 0
    for (const entry of this.queue) {
      if (filled === fade.length) break
      const take = Math.min(fade.length - filled, entry.samples.length - entry.offset)
      fade.set(entry.samples.subarray(entry.offset, entry.offset + take), filled)
      filled += take
    }
    for (let index = 0; index < fade.length; index += 1) fade[index] *= 1 - (index + 1) / fade.length
    this.queue = fade.length ? [{ samples: fade, offset: 0, itemId }] : []
    this.queued = fade.length
    this.resampler.reset()
    const toMs = (frames: number) => Math.round(frames * 1000 / this.outputRate)
    return { itemId, playedMs: toMs(playedOfItem), droppedMs: toMs(dropped - fade.length) }
  }
}
