/// <reference path="./worklets.d.ts" />
import { PcmReader, PlaybackQueue } from './pcm'

type ToPlayback =
  | { type: 'audio'; pcm: ArrayBuffer; itemId: string | null }
  | { type: 'cut'; id: number }

/**
 * The Selu's voice, on the audio thread. The page hands over each piece as it
 * arrives; this plays them one after another without a gap, and throws away
 * what is left the moment the page says the person started talking.
 */
class PlaybackProcessor extends AudioWorkletProcessor {
  private readonly queue = new PlaybackQueue(sampleRate)
  private readonly reader = new PcmReader()
  private sounding = false

  constructor() {
    super()
    this.port.onmessage = (event: MessageEvent<ToPlayback>) => {
      const message = event.data
      if (message.type === 'audio') {
        this.queue.push(this.reader.read(message.pcm), message.itemId)
      } else if (message.type === 'cut') {
        this.reader.reset()
        this.port.postMessage({ type: 'cut', id: message.id, ...this.queue.cut() })
      }
    }
  }

  process(_inputs: Float32Array[][], outputs: Float32Array[][]): boolean {
    const output = outputs[0]
    if (!output?.length) return true
    const written = this.queue.pull(output[0])
    for (let channel = 1; channel < output.length; channel += 1) output[channel].set(output[0])
    const sounding = written > 0
    if (sounding !== this.sounding) {
      this.sounding = sounding
      this.port.postMessage({ type: sounding ? 'sounding' : 'quiet' })
    }
    return true
  }
}

registerProcessor('selu-voice-playback', PlaybackProcessor)
