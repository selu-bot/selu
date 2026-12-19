/// <reference path="./worklets.d.ts" />
import { FRAME_SAMPLES, PcmFramer, Resampler, VOICE_SAMPLE_RATE, loudness } from './pcm'

/**
 * The microphone, on the audio thread: whatever rate the browser captures at
 * becomes 24 kHz PCM in pieces of 40 ms, handed to the page ready to send.
 */
class CaptureProcessor extends AudioWorkletProcessor {
  private readonly resampler = new Resampler(sampleRate, VOICE_SAMPLE_RATE)
  private readonly framer = new PcmFramer(FRAME_SAMPLES)
  private mixed = new Float32Array(128)

  process(inputs: Float32Array[][]): boolean {
    const channels = inputs[0]
    if (!channels?.length || !channels[0].length) return true
    let mono = channels[0]
    if (channels.length > 1) {
      if (this.mixed.length !== mono.length) this.mixed = new Float32Array(mono.length)
      this.mixed.fill(0)
      for (const channel of channels) for (let index = 0; index < channel.length; index += 1) this.mixed[index] += channel[index] / channels.length
      mono = this.mixed
    }
    const level = loudness(mono)
    for (const frame of this.framer.push(this.resampler.process(mono))) this.port.postMessage({ frame, level }, [frame])
    return true
  }
}

registerProcessor('selu-voice-capture', CaptureProcessor)
