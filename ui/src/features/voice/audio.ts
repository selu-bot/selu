import captureUrl from './captureWorklet?worker&url'
import playbackUrl from './playbackWorklet?worker&url'
import { AudioProblem, type AudioHandlers, type VoiceAudio } from './controller'
import type { Cut } from './pcm'
import type { VoiceEnding } from './session'

const NOTHING_CUT: Cut = { itemId: null, playedMs: 0, droppedMs: 0 }

/** Why the browser did not hand over a microphone. */
export function microphoneProblem(error: unknown): VoiceEnding {
  const name = error instanceof Error ? error.name : ''
  if (name === 'NotAllowedError' || name === 'SecurityError' || name === 'PermissionDeniedError') return 'microphone_denied'
  if (name === 'NotFoundError' || name === 'DevicesNotFoundError' || name === 'OverconstrainedError') return 'no_microphone'
  return 'audio'
}

/**
 * The microphone and the speakers of a browser.
 *
 * The microphone is asked for with the browser's own echo cancelling, noise
 * suppression and gain control: taking the Selu's voice out of what the
 * microphone hears is the browser's job, and it is what makes talking over
 * the Selu possible. Capturing, resampling and playing all happen on the
 * audio thread (two worklets); the page only passes pieces along.
 */
export class BrowserVoiceAudio implements VoiceAudio {
  private context: AudioContext | null = null
  private stream: MediaStream | null = null
  private nodes: AudioNode[] = []
  private playback: AudioWorkletNode | null = null
  private handlers: AudioHandlers | null = null
  private readonly cuts = new Map<number, (cut: Cut) => void>()
  private nextCut = 0
  /** Counts starts and stops, so that a microphone granted after the end is let go again. */
  private token = 0

  prepare() {
    this.stop()
    if (!window.isSecureContext || typeof AudioWorkletNode === 'undefined') return
    const Context = window.AudioContext ?? (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext
    if (!Context) return
    try {
      this.context = new Context({ latencyHint: 'interactive' })
      // Inside the click: from here on the page may make sound.
      void this.context.resume().catch(() => undefined)
    } catch {
      this.context = null
    }
  }

  async start(handlers: AudioHandlers): Promise<{ echoCancelled: boolean }> {
    const token = this.token
    // A browser gives no microphone to a page that was not opened over a secure address.
    if (!window.isSecureContext) throw new AudioProblem('insecure')
    if (!navigator.mediaDevices?.getUserMedia || !this.context?.audioWorklet) throw new AudioProblem('unsupported')
    let stream: MediaStream
    try {
      stream = await navigator.mediaDevices.getUserMedia({
        audio: { echoCancellation: true, noiseSuppression: true, autoGainControl: true, channelCount: 1 },
        video: false,
      })
    } catch (error) {
      throw new AudioProblem(microphoneProblem(error))
    }
    const release = () => stream.getTracks().forEach((track) => track.stop())
    if (token !== this.token) { release(); throw new AudioProblem('audio') }
    const track = stream.getAudioTracks()[0]
    if (!track) { release(); throw new AudioProblem('no_microphone') }
    try {
      let context = this.context
      let source: MediaStreamAudioSourceNode
      try {
        source = context.createMediaStreamSource(stream)
      } catch {
        // A browser that cannot bring the microphone to the speakers' rate: run everything at the microphone's.
        void context.close().catch(() => undefined)
        context = new AudioContext({ latencyHint: 'interactive', sampleRate: track.getSettings().sampleRate })
        this.context = context
        source = context.createMediaStreamSource(stream)
      }
      await Promise.all([context.audioWorklet.addModule(captureUrl), context.audioWorklet.addModule(playbackUrl)])
      if (token !== this.token) throw new Error('stopped')
      const capture = new AudioWorkletNode(context, 'selu-voice-capture', { numberOfInputs: 1, numberOfOutputs: 1, channelCount: 1, channelCountMode: 'explicit' })
      // The capture node makes no sound; it hangs on the output only so that the browser keeps it running.
      const silent = context.createGain()
      silent.gain.value = 0
      source.connect(capture).connect(silent).connect(context.destination)
      const playback = new AudioWorkletNode(context, 'selu-voice-playback', { numberOfInputs: 0, numberOfOutputs: 1, outputChannelCount: [1] })
      playback.connect(context.destination)

      capture.port.onmessage = (event: MessageEvent<{ frame: ArrayBuffer; level: number }>) => this.handlers?.onFrame(event.data.frame, event.data.level)
      playback.port.onmessage = (event: MessageEvent<{ type: 'sounding' | 'quiet' } | ({ type: 'cut'; id: number } & Cut)>) => {
        const message = event.data
        if (message.type === 'cut') {
          this.cuts.get(message.id)?.({ itemId: message.itemId, playedMs: message.playedMs, droppedMs: message.droppedMs })
          this.cuts.delete(message.id)
        } else {
          this.handlers?.onSounding(message.type === 'sounding')
        }
      }
      track.addEventListener('ended', () => { if (this.stream === stream) this.handlers?.onLost() })
      context.addEventListener('statechange', () => { if (this.context === context) this.handlers?.onBlocked(context.state !== 'running') })
      document.addEventListener('visibilitychange', this.cameToFront)

      this.stream = stream
      this.nodes = [source, capture, silent, playback]
      this.playback = playback
      this.handlers = handlers
      if (context.state !== 'running') {
        await context.resume().catch(() => undefined)
        if ((context.state as AudioContextState) !== 'running') handlers.onBlocked(true)
      }
    } catch (error) {
      release()
      if (token === this.token) this.stop()
      throw error instanceof AudioProblem ? error : new AudioProblem(token === this.token ? 'unsupported' : 'audio')
    }
    return { echoCancelled: track.getSettings().echoCancellation !== false }
  }

  play(pcm: ArrayBuffer, itemId: string | null) {
    this.playback?.port.postMessage({ type: 'audio', pcm, itemId }, [pcm])
  }

  cut(): Promise<Cut> {
    const playback = this.playback
    if (!playback) return Promise.resolve(NOTHING_CUT)
    const id = ++this.nextCut
    return new Promise((resolve) => {
      // The audio thread answers within a few milliseconds; never wait on it for longer.
      const timer = window.setTimeout(() => { this.cuts.delete(id); resolve(NOTHING_CUT) }, 500)
      this.cuts.set(id, (cut) => { window.clearTimeout(timer); resolve(cut) })
      playback.port.postMessage({ type: 'cut', id })
    })
  }

  setMuted(muted: boolean) {
    this.stream?.getAudioTracks().forEach((track) => { track.enabled = !muted })
  }

  resume() {
    void this.context?.resume().catch(() => undefined)
  }

  stop() {
    this.token += 1
    document.removeEventListener('visibilitychange', this.cameToFront)
    this.handlers = null
    this.stream?.getTracks().forEach((track) => track.stop())
    this.stream = null
    this.nodes.forEach((node) => { try { node.disconnect() } catch { /* already apart */ } })
    this.nodes = []
    this.playback = null
    this.cuts.forEach((resolve) => resolve(NOTHING_CUT))
    this.cuts.clear()
    const context = this.context
    this.context = null
    if (context && context.state !== 'closed') void context.close().catch(() => undefined)
  }

  /** A phone pauses the sound of a page that is put away; pick it up again when the page is back. */
  private readonly cameToFront = () => {
    if (document.visibilityState === 'visible' && this.context && this.context.state !== 'running') this.resume()
  }
}
