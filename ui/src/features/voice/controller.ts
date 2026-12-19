import type { Cut } from './pcm'
import { applyServerEvent, ended, idleVoice, parseServerEvent, type SettledLine, type VoiceEnding, type VoiceState } from './session'

/** The microphone or the speakers could not be had; `ending` says why. */
export class AudioProblem extends Error {
  constructor(readonly ending: VoiceEnding) { super(ending) }
}

export type AudioHandlers = {
  /** 40 ms of the microphone, ready to send, and how loud it was (0 to 1). */
  onFrame: (pcm: ArrayBuffer, level: number) => void
  /** The Selu's voice started or stopped coming out of the speakers. */
  onSounding: (sounding: boolean) => void
  /** The microphone went away (unplugged, or the permission was taken back). */
  onLost: () => void
  /** The browser holds the sound back until the person touches the page, or lets it through again. */
  onBlocked: (blocked: boolean) => void
}

/** The microphone and the speakers, as the conversation needs them. */
export interface VoiceAudio {
  /** Called inside the click itself: a browser only gives sound to a page the person touched. */
  prepare(): void
  /** Ask for the microphone and start listening. Rejects with an `AudioProblem`. */
  start(handlers: AudioHandlers): Promise<{ echoCancelled: boolean }>
  /** Play the next piece of the Selu's voice, right after what is already waiting. */
  play(pcm: ArrayBuffer, itemId: string | null): void
  /** Throw away what has not been played yet, now. */
  cut(): Promise<Cut>
  setMuted(muted: boolean): void
  /** Ask the browser to let the sound through again; call from a click. */
  resume(): void
  /** Let go of the microphone and the speakers. */
  stop(): void
}

/** The connection of one voice conversation. */
export interface VoiceSocket {
  send(data: string | ArrayBuffer): void
  close(): void
  /** Bytes handed over that have not left yet. */
  readonly bufferedAmount: number
  onmessage: ((data: string | ArrayBuffer) => void) | null
  /** The connection is gone, however that happened. */
  onclose: (() => void) | null
}

export type VoiceDeps = {
  audio: VoiceAudio
  connect: (target: string) => VoiceSocket
  /** A browser does not say why a connection was refused, so the Selu is asked. Null: no reason to be found. */
  whyNot: (target: string) => Promise<VoiceEnding | null>
  /** The person chose yes or no on the screen. */
  decide: (approvalId: string, approved: boolean) => Promise<void>
  /** A line is finished and stored as this message. */
  onSettled: (conversationId: string, line: SettledLine) => void
  /** The conversation is over (for whatever reason). */
  onEnded?: (state: VoiceState) => void
  /** Run `task` after `ms`; the returned function calls it off. */
  later?: (task: () => void, ms: number) => () => void
}

/** How long to wait before each try to come back after the connection was lost. */
export const RECONNECT_DELAYS_MS = [400, 1000, 2000, 4000, 8000]
/** Sound that does not leave for this long means the connection is stuck: three seconds of it. */
export const STALLED_BYTES = 3 * 24_000 * 2

/**
 * One voice conversation from the click to its end: the microphone goes to
 * the Selu, what the Selu says is played, and what happens on the way is
 * turned into what the person sees. The Selu decides everything about the
 * conversation itself; this only carries sound and shows state.
 */
export class VoiceController {
  private state: VoiceState = idleVoice
  private readonly listeners = new Set<() => void>()
  private readonly levelListeners = new Set<(level: number) => void>()
  private readonly later: (task: () => void, ms: number) => () => void
  private socket: VoiceSocket | null = null
  /** Counts conversations, so that an answer arriving for an earlier one is dropped. */
  private run = 0
  /** The Selu has opened the session: sound may be sent. */
  private ready = false
  private everReady = false
  private sounding = false
  private serverPhase: 'listening' | 'thinking' | 'speaking' | 'working' = 'listening'
  private currentItem: string | null = null
  private attempt = 0
  private cancelRetry: (() => void) | null = null

  constructor(private readonly deps: VoiceDeps) {
    this.later = deps.later ?? ((task, ms) => { const timer = setTimeout(task, ms); return () => clearTimeout(timer) })
  }

  getState = () => this.state
  subscribe = (listener: () => void) => { this.listeners.add(listener); return () => { this.listeners.delete(listener) } }
  /** How loud the microphone is, 25 times a second while a conversation runs. */
  onLevel = (listener: (level: number) => void) => { this.levelListeners.add(listener); return () => { this.levelListeners.delete(listener) } }

  private set(next: VoiceState) {
    if (next === this.state) return
    this.state = next
    this.listeners.forEach((listener) => listener())
  }

  private get active() { return this.state.phase !== 'idle' && this.state.phase !== 'ended' }

  /** Start talking in a conversation (its id), or in a new one (`new`). Call from a click. */
  async start(target: string) {
    if (this.active) return
    const run = ++this.run
    this.ready = false
    this.everReady = false
    this.sounding = false
    this.attempt = 0
    this.currentItem = null
    this.set({ ...idleVoice, phase: 'microphone', target })
    this.deps.audio.prepare()
    let echoCancelled: boolean
    try {
      ({ echoCancelled } = await this.deps.audio.start({
        onFrame: (pcm, level) => { if (run === this.run) this.heard(pcm, level) },
        onSounding: (sounding) => { if (run === this.run) this.setSounding(sounding) },
        onLost: () => { if (run === this.run) this.finish('audio') },
        onBlocked: (blocked) => { if (run === this.run && this.active) this.set({ ...this.state, soundBlocked: blocked }) },
      }))
    } catch (error) {
      if (run !== this.run) return
      this.finish(error instanceof AudioProblem ? error.ending : 'audio')
      return
    }
    // Ended while the browser was still asking.
    if (run !== this.run) return
    this.set({ ...this.state, phase: 'connecting', takesTurns: !echoCancelled })
    this.open()
  }

  /** The person ends the conversation. */
  end() {
    if (!this.active) { this.dismiss(); return }
    this.say({ type: 'session.end' })
    this.finish('user')
  }

  /** Put away the sentence about how the conversation ended. */
  dismiss() {
    if (this.state.phase === 'ended') this.set(idleVoice)
  }

  setMuted(muted: boolean) {
    if (!this.active || this.state.muted === muted) return
    this.deps.audio.setMuted(muted)
    this.set({ ...this.state, muted })
    if (this.ready) this.say({ type: 'input.muted', muted })
  }

  /** Stop what the Selu is saying or working on, without ending the conversation. */
  stopAnswer() {
    if (!this.ready) return
    this.say({ type: 'response.cancel' })
    void this.cutSound()
  }

  /** Yes or no, chosen on the screen. Rejects when the Selu could not take the answer. */
  async answer(approved: boolean) {
    const question = this.state.question
    if (!question) return
    await this.deps.decide(question.id, approved)
    // The Selu says so itself; this only covers a session that is already over.
    if (this.state.question?.id === question.id && !this.ready) this.set({ ...this.state, question: null })
  }

  /** Let the sound through again after the browser held it back. Call from a click. */
  resumeSound() { this.deps.audio.resume() }

  /** The computer lost its network: no need to wait until the connection notices. */
  wentOffline() {
    if (this.active && this.everReady && this.state.phase !== 'reconnecting') this.lost()
  }

  /** The network is back: try now instead of waiting for the next turn. */
  cameOnline() {
    if (this.state.phase !== 'reconnecting' || !this.cancelRetry) return
    this.cancelRetry()
    this.cancelRetry = null
    this.open()
  }

  // ── The connection ──────────────────────────────────────────────────────

  private open() {
    const run = this.run
    const socket = this.deps.connect(this.state.conversationId ?? this.state.target ?? 'main')
    this.socket = socket
    socket.onmessage = (data) => { if (this.socket === socket) this.received(data) }
    socket.onclose = () => { if (this.socket === socket && run === this.run) this.lost() }
  }

  private say(message: Record<string, unknown>) {
    try { this.socket?.send(JSON.stringify(message)) } catch { /* A connection that is gone is noticed where it closes. */ }
  }

  private received(data: string | ArrayBuffer) {
    if (typeof data !== 'string') {
      this.deps.audio.play(data, this.currentItem)
      return
    }
    const event = parseServerEvent(data)
    if (!event) return
    if (event.type === 'session.ready') {
      this.ready = true
      this.everReady = true
      this.attempt = 0
      this.serverPhase = 'listening'
      this.set(applyServerEvent(this.state, event))
      if (this.state.muted) this.say({ type: 'input.muted', muted: true })
      return
    }
    if (event.type === 'ended') {
      const next = applyServerEvent(this.state, event)
      this.finish(next.ending ?? 'stopped')
      return
    }
    if (event.type === 'state') this.serverPhase = event.state
    if (event.type === 'output.started') this.currentItem = event.itemId
    if (event.type === 'input.speech_started') void this.cutSound(event.itemId)
    if (event.type === 'transcript' && event.final && event.messageId && this.state.conversationId) {
      this.deps.onSettled(this.state.conversationId, { messageId: event.messageId, role: event.role, text: event.text })
    }
    this.set(applyServerEvent(this.state, event, this.sounding))
  }

  /** The person talks over the Selu, or stopped it: nothing queued may go on playing. */
  private async cutSound(itemId: string | null = null) {
    const run = this.run
    this.setSounding(false)
    const cut = await this.deps.audio.cut()
    if (run !== this.run || !this.ready) return
    const item = cut.itemId ?? itemId
    // Only when something was thrown away does the Selu need to know how much was heard.
    if (item && cut.droppedMs > 0) this.say({ type: 'output.cleared', item_id: item, played_ms: cut.playedMs })
  }

  private setSounding(sounding: boolean) {
    this.sounding = sounding
    const phase = this.state.phase
    if (sounding && (phase === 'listening' || phase === 'thinking' || phase === 'working')) this.set({ ...this.state, phase: 'speaking' })
    else if (!sounding && phase === 'speaking' && this.serverPhase !== 'speaking') this.set({ ...this.state, phase: this.serverPhase })
  }

  private heard(pcm: ArrayBuffer, level: number) {
    this.levelListeners.forEach((listener) => listener(this.state.muted ? 0 : level))
    const socket = this.socket
    if (!socket || !this.ready || this.state.muted) return
    // Without echo cancelling the Selu would hear itself, so the microphone rests while it speaks.
    if (this.state.takesTurns && this.sounding) return
    if (socket.bufferedAmount > STALLED_BYTES) { this.lost(); return }
    try { socket.send(pcm) } catch { this.lost() }
  }

  /** The connection is gone without the Selu having ended the conversation. */
  private lost() {
    if (!this.active) return
    const socket = this.socket
    this.socket = null
    this.ready = false
    if (socket) { socket.onmessage = null; socket.onclose = null; try { socket.close() } catch { /* already gone */ } }
    this.setSounding(false)
    void this.deps.audio.cut()
    const run = this.run
    if (!this.everReady || this.attempt > 0) {
      // Refused, or still not there: find out whether trying again makes sense.
      void this.deps.whyNot(this.state.conversationId ?? this.state.target ?? 'main').catch(() => null).then((reason) => {
        if (run !== this.run || !this.active || this.ready) return
        if (reason) this.finish(reason)
        else if (!this.everReady) this.finish('connection')
      })
      if (!this.everReady) return
    }
    if (this.attempt >= RECONNECT_DELAYS_MS.length) { this.finish('connection'); return }
    const delay = RECONNECT_DELAYS_MS[this.attempt]
    this.attempt += 1
    this.set({ ...this.state, phase: 'reconnecting', label: null, userLine: '', assistantLine: '', question: null })
    this.cancelRetry?.()
    this.cancelRetry = this.later(() => {
      this.cancelRetry = null
      if (run === this.run && this.state.phase === 'reconnecting') this.open()
    }, delay)
  }

  /** Over: let go of everything. The person's own ending needs no sentence. */
  private finish(ending: VoiceEnding) {
    if (this.state.phase === 'idle' || this.state.phase === 'ended') return
    this.run += 1
    this.ready = false
    this.cancelRetry?.()
    this.cancelRetry = null
    const socket = this.socket
    this.socket = null
    if (socket) { socket.onmessage = null; socket.onclose = null; try { socket.close() } catch { /* already gone */ } }
    this.deps.audio.stop()
    this.sounding = false
    this.levelListeners.forEach((listener) => listener(0))
    const over = ended(this.state, ending)
    this.set(ending === 'user' ? idleVoice : over)
    this.deps.onEnded?.(over)
  }
}
