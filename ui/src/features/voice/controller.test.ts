import { describe, expect, it } from 'vitest'
import type { Snapshot } from '../../api'
import { AudioProblem, RECONNECT_DELAYS_MS, STALLED_BYTES, VoiceController, type AudioHandlers, type VoiceAudio, type VoiceSocket } from './controller'
import type { Cut } from './pcm'
import type { SettledLine, VoiceEnding } from './session'
import { settleLine } from './VoiceProvider'

/** A microphone and speakers that are neither. */
class FakeAudio implements VoiceAudio {
  handlers: AudioHandlers | null = null
  problem: VoiceEnding | null = null
  echoCancelled = true
  played: { bytes: number; itemId: string | null }[] = []
  cuts = 0
  nextCut: Cut = { itemId: null, playedMs: 0, droppedMs: 0 }
  muted = false
  stopped = 0
  prepared = 0
  resumed = 0
  grant: (() => void) | null = null
  waitForGrant = false

  prepare() { this.prepared += 1 }
  async start(handlers: AudioHandlers) {
    if (this.waitForGrant) await new Promise<void>((resolve) => { this.grant = resolve })
    if (this.problem) throw new AudioProblem(this.problem)
    this.handlers = handlers
    return { echoCancelled: this.echoCancelled }
  }
  play(pcm: ArrayBuffer, itemId: string | null) { this.played.push({ bytes: pcm.byteLength, itemId }) }
  async cut() { this.cuts += 1; this.played = []; return this.nextCut }
  setMuted(muted: boolean) { this.muted = muted }
  resume() { this.resumed += 1 }
  stop() { this.stopped += 1; this.handlers = null }
  /** 40 ms of the microphone. */
  hear() { this.handlers?.onFrame(new ArrayBuffer(1920), 0.2) }
}

class FakeSocket implements VoiceSocket {
  sent: (string | ArrayBuffer)[] = []
  closed = false
  bufferedAmount = 0
  onmessage: ((data: string | ArrayBuffer) => void) | null = null
  onclose: (() => void) | null = null
  constructor(readonly target: string) {}
  send(data: string | ArrayBuffer) { this.sent.push(data) }
  close() { this.closed = true }
  /** The Selu says something. */
  tell(event: Record<string, unknown>) { this.onmessage?.(JSON.stringify(event)) }
  sound(bytes = 4800) { this.onmessage?.(new ArrayBuffer(bytes)) }
  /** The connection goes away without a word. */
  drop() { this.onclose?.() }
  get events() { return this.sent.filter((data): data is string => typeof data === 'string').map((data) => JSON.parse(data) as Record<string, unknown>) }
  get audio() { return this.sent.filter((data): data is ArrayBuffer => typeof data !== 'string') }
}

function setup(options: { whyNot?: VoiceEnding | null } = {}) {
  const audio = new FakeAudio()
  const sockets: FakeSocket[] = []
  const settled: { conversationId: string; line: SettledLine }[] = []
  const decided: { id: string; approved: boolean }[] = []
  const timers: { task: () => void; ms: number; cancelled: boolean }[] = []
  const over: (VoiceEnding | null)[] = []
  const controller = new VoiceController({
    audio,
    connect: (target) => { const socket = new FakeSocket(target); sockets.push(socket); return socket },
    whyNot: async () => options.whyNot ?? null,
    decide: async (id, approved) => { decided.push({ id, approved }) },
    onSettled: (conversationId, line) => settled.push({ conversationId, line }),
    onEnded: (state) => over.push(state.ending),
    later: (task, ms) => { const timer = { task, ms, cancelled: false }; timers.push(timer); return () => { timer.cancelled = true } },
  })
  const phases: string[] = []
  controller.subscribe(() => { const phase = controller.getState().phase; if (phases.at(-1) !== phase) phases.push(phase) })
  /** Run the timer that is waiting. */
  const tick = () => { const timer = timers.find((entry) => !entry.cancelled); if (timer) { timer.cancelled = true; timer.task() } return timer?.ms }
  return { audio, sockets, settled, decided, timers, over, controller, phases, tick, last: () => sockets[sockets.length - 1] }
}

const ready = (conversationId = 'c1') => ({ type: 'session.ready', session_id: 's1', conversation_id: conversationId })
/** Let what waits on a promise happen. */
const settle = async () => { for (let turn = 0; turn < 5; turn += 1) await Promise.resolve() }

async function talking(options: Parameters<typeof setup>[0] = {}) {
  const context = setup(options)
  await context.controller.start('c1')
  context.last().tell(ready())
  return context
}

describe('starting and ending', () => {
  it('asks for the microphone inside the click, reaches the Selu, and listens once the Selu says so', async () => {
    const { controller, audio, sockets, phases } = setup()
    const started = controller.start('main')
    // Before anything is awaited: the click itself readies the sound.
    expect(audio.prepared).toBe(1)
    expect(controller.getState().phase).toBe('microphone')
    await started
    expect(controller.getState().phase).toBe('connecting')
    expect(sockets[0].target).toBe('main')
    sockets[0].tell(ready('c-main'))
    expect(controller.getState()).toMatchObject({ phase: 'listening', conversationId: 'c-main' })
    expect(phases).toEqual(['microphone', 'connecting', 'listening'])
  })

  it('sends nothing of the microphone before the Selu has opened the session', async () => {
    const { controller, audio, last } = setup()
    await controller.start('c1')
    audio.hear()
    expect(last().sent).toHaveLength(0)
    last().tell(ready())
    audio.hear()
    audio.hear()
    // Sound goes as binary frames of 40 ms: 960 samples of 16 bits.
    expect(last().audio.map((frame) => frame.byteLength)).toEqual([1920, 1920])
    expect(last().events).toHaveLength(0)
  })

  it('ends at once when the person ends it: the Selu is told, everything is let go, and no sentence is needed', async () => {
    const { controller, audio, last, over } = await talking()
    const socket = last()
    controller.end()
    expect(socket.events).toEqual([{ type: 'session.end' }])
    expect(socket.closed).toBe(true)
    expect(audio.stopped).toBe(1)
    expect(controller.getState().phase).toBe('idle')
    expect(over).toEqual(['user'])
    // Nothing of an ended conversation reaches the page any more.
    socket.sound()
    socket.tell({ type: 'state', state: 'speaking' })
    expect(audio.played).toHaveLength(0)
    expect(controller.getState().phase).toBe('idle')
  })

  it('mutes without ending: no sound leaves, the Selu is told, and unmuting brings it back', async () => {
    const { controller, audio, last } = await talking()
    controller.setMuted(true)
    audio.hear()
    expect(audio.muted).toBe(true)
    expect(last().audio).toHaveLength(0)
    expect(last().events).toEqual([{ type: 'input.muted', muted: true }])
    expect(controller.getState()).toMatchObject({ phase: 'listening', muted: true })
    controller.setMuted(false)
    audio.hear()
    expect(last().audio).toHaveLength(1)
    expect(last().events.at(-1)).toEqual({ type: 'input.muted', muted: false })
  })

  it('lets the microphone go again when the conversation was ended while the browser was still asking', async () => {
    const { controller, audio, sockets } = setup()
    audio.waitForGrant = true
    const started = controller.start('c1')
    controller.end()
    audio.grant?.()
    await started
    expect(controller.getState().phase).toBe('idle')
    expect(sockets).toHaveLength(0)
    expect(audio.stopped).toBe(1)
  })
})

describe('what the browser may refuse', () => {
  for (const problem of ['microphone_denied', 'no_microphone', 'insecure', 'unsupported', 'audio'] as const) {
    it(`says why when there is no microphone to be had (${problem}) and never reaches for the Selu`, async () => {
      const { controller, audio, sockets, over } = setup()
      audio.problem = problem
      await controller.start('c1')
      expect(controller.getState()).toMatchObject({ phase: 'ended', ending: problem })
      expect(sockets).toHaveLength(0)
      expect(over).toEqual([problem])
      controller.dismiss()
      expect(controller.getState().phase).toBe('idle')
    })
  }

  it('says so when the browser holds the sound back, and lets it through again from a click', async () => {
    const { controller, audio } = await talking()
    audio.handlers?.onBlocked(true)
    expect(controller.getState().soundBlocked).toBe(true)
    controller.resumeSound()
    expect(audio.resumed).toBe(1)
    audio.handlers?.onBlocked(false)
    expect(controller.getState().soundBlocked).toBe(false)
  })

  it('ends with a sentence when the microphone goes away in the middle', async () => {
    const { controller, audio } = await talking()
    audio.handlers?.onLost()
    expect(controller.getState()).toMatchObject({ phase: 'ended', ending: 'audio' })
  })

  it('rests the microphone while the Selu speaks when the browser cannot cancel the echo', async () => {
    const { controller, audio, last } = setup()
    audio.echoCancelled = false
    await controller.start('c1')
    last().tell(ready())
    expect(controller.getState().takesTurns).toBe(true)
    audio.handlers?.onSounding(true)
    audio.hear()
    expect(last().audio).toHaveLength(0)
    audio.handlers?.onSounding(false)
    audio.hear()
    expect(last().audio).toHaveLength(1)
  })
})

describe('the Selu speaking, and being talked over', () => {
  it('plays each piece as it arrives, under the piece of speech it belongs to', async () => {
    const { audio, last } = await talking()
    last().tell({ type: 'output.started', item_id: 'item_1' })
    last().tell({ type: 'state', state: 'speaking' })
    last().sound(4800)
    last().sound(9600)
    expect(audio.played).toEqual([{ bytes: 4800, itemId: 'item_1' }, { bytes: 9600, itemId: 'item_1' }])
  })

  it('shows "speaking" for as long as the voice sounds, not only while it arrives', async () => {
    const { controller, audio, last } = await talking()
    last().tell({ type: 'state', state: 'speaking' })
    audio.handlers?.onSounding(true)
    // All of the answer has arrived; the Selu listens again — but the person still hears it.
    last().tell({ type: 'state', state: 'listening' })
    expect(controller.getState().phase).toBe('speaking')
    audio.handlers?.onSounding(false)
    expect(controller.getState().phase).toBe('listening')
  })

  it('cuts the sound the moment the Selu says the person started talking, and says how much was heard', async () => {
    const { controller, audio, last } = await talking()
    last().tell({ type: 'output.started', item_id: 'item_3' })
    last().tell({ type: 'state', state: 'speaking' })
    last().sound()
    audio.handlers?.onSounding(true)
    audio.nextCut = { itemId: 'item_3', playedMs: 1234, droppedMs: 5000 }
    last().tell({ type: 'input.speech_started', item_id: 'item_3' })
    // In the same turn, before anything else can happen: the cut is asked for and the screen listens.
    expect(audio.cuts).toBe(1)
    expect(audio.played).toHaveLength(0)
    expect(controller.getState().phase).toBe('listening')
    await settle()
    expect(last().events).toEqual([{ type: 'output.cleared', item_id: 'item_3', played_ms: 1234 }])
    // What comes after the cut is new speech and is played.
    last().tell({ type: 'output.started', item_id: 'item_4' })
    last().sound()
    expect(audio.played).toEqual([{ bytes: 4800, itemId: 'item_4' }])
  })

  it('reports nothing when nothing was thrown away', async () => {
    const { audio, last } = await talking()
    audio.nextCut = { itemId: 'item_1', playedMs: 900, droppedMs: 0 }
    last().tell({ type: 'input.speech_started', item_id: 'item_1' })
    await settle()
    expect(audio.cuts).toBe(1)
    expect(last().events).toHaveLength(0)
  })

  it('stops an answer on request without ending the conversation', async () => {
    const { controller, audio, last } = await talking()
    last().tell({ type: 'state', state: 'working', label: 'Calendar: list events' })
    expect(controller.getState()).toMatchObject({ phase: 'working', label: 'Calendar: list events' })
    controller.stopAnswer()
    expect(last().events).toEqual([{ type: 'response.cancel' }])
    expect(audio.cuts).toBe(1)
    expect(controller.getState().phase).toBe('working')
  })
})

describe('the transcript settling into the conversation', () => {
  const snapshot = (ids: string[]) => ({ messages: ids.map((id) => ({ id, role: 'user', content: id, created_at: '', compacted: false })) }) as unknown as Snapshot

  it('hands over each finished line once, as the stored message it is', async () => {
    const { controller, last, settled } = await talking()
    last().tell({ type: 'transcript', role: 'user', text: 'What is on', final: false, message_id: null })
    last().tell({ type: 'transcript', role: 'user', text: 'What is on today?', final: true, message_id: 'm1' })
    last().tell({ type: 'transcript', role: 'assistant', text: 'Two', final: false, message_id: null })
    last().tell({ type: 'transcript', role: 'assistant', text: 'Two meetings.', final: false, message_id: null })
    expect(settled).toEqual([{ conversationId: 'c1', line: { messageId: 'm1', role: 'user', text: 'What is on today?' } }])
    expect(controller.getState()).toMatchObject({ userLine: '', assistantLine: 'Two meetings.' })
    // The assistant's line becomes final only at the end of the answer.
    last().tell({ type: 'transcript', role: 'assistant', text: 'Two meetings. The first is at ten.', final: true, message_id: 'm2' })
    expect(settled).toHaveLength(2)
    expect(controller.getState()).toMatchObject({ assistantLine: '', settled: 2 })
  })

  it('never shows a message twice: the same message may also arrive on the conversation’s own stream', () => {
    const line: SettledLine = { messageId: 'm1', role: 'user', text: 'Hello' }
    const first = settleLine(snapshot([]), line, 'now')
    expect(first?.messages).toEqual([{ id: 'm1', role: 'user', content: 'Hello', created_at: 'now', compacted: false, spoken: true }])
    // Settled again, or already put there by the stream: nothing changes.
    expect(settleLine(first, line, 'later')).toBe(first)
    const fromStream = snapshot(['m1'])
    expect(settleLine(fromStream, line, 'now')).toBe(fromStream)
    expect(settleLine(undefined, line, 'now')).toBeUndefined()
  })

  it('drops lines that never became messages when the conversation ends', async () => {
    const { controller, last, settled } = await talking()
    last().tell({ type: 'transcript', role: 'assistant', text: 'Well, I was about to', final: false, message_id: null })
    last().tell({ type: 'state', state: 'ended', reason: 'silence', fallback: null })
    expect(controller.getState()).toMatchObject({ phase: 'ended', ending: 'silence', assistantLine: '' })
    expect(settled).toHaveLength(0)
  })
})

describe('questions', () => {
  it('shows a question a spoken yes answers and sends nothing itself: the Selu decides from what it hears', async () => {
    const { controller, audio, last, decided } = await talking()
    last().tell({ type: 'approval.requested', approval_id: 'a1', text: 'Shall I book the table?', risk: 'external', spoken_ok: true })
    last().tell({ type: 'approval.waiting', approval_id: 'a1', for: 'answer' })
    expect(controller.getState().question).toEqual({ id: 'a1', text: 'Shall I book the table?', risk: 'external', spokenOk: true, waitingFor: 'answer' })
    // The person says yes: only their voice goes to the Selu.
    audio.hear()
    last().tell({ type: 'approval.resolved', approval_id: 'a1', outcome: 'approved' })
    expect(controller.getState().question).toBeNull()
    expect(decided).toHaveLength(0)
    expect(last().events).toHaveLength(0)
    expect(last().audio).toHaveLength(1)
  })

  it('answers a question that needs it on the screen with the ordinary decision, and waits for the Selu to say it is settled', async () => {
    const { controller, last, decided } = await talking()
    last().tell({ type: 'approval.requested', approval_id: 'a2', text: 'Shall I delete the appointment?', risk: 'destructive', spoken_ok: false })
    last().tell({ type: 'approval.waiting', approval_id: 'a2', for: 'tap' })
    expect(controller.getState().question).toMatchObject({ spokenOk: false, waitingFor: 'tap' })
    await controller.answer(true)
    expect(decided).toEqual([{ id: 'a2', approved: true }])
    // Nothing about the answer goes over the voice connection.
    expect(last().events).toHaveLength(0)
    expect(controller.getState().question).not.toBeNull()
    last().tell({ type: 'approval.resolved', approval_id: 'a2', outcome: 'approved' })
    expect(controller.getState().question).toBeNull()
  })

  it('lets a click answer a question a spoken yes would also answer, and a click can say no', async () => {
    const { controller, last, decided } = await talking()
    last().tell({ type: 'approval.requested', approval_id: 'a3', text: 'Shall I send it?', risk: 'external', spoken_ok: true })
    await controller.answer(false)
    expect(decided).toEqual([{ id: 'a3', approved: false }])
  })

  it('takes the question away when nobody answered in time or it was answered elsewhere', async () => {
    for (const outcome of ['unanswered', 'answered_elsewhere', 'denied']) {
      const { controller, last, decided } = await talking()
      last().tell({ type: 'approval.requested', approval_id: 'a4', text: 'Shall I?', risk: 'destructive', spoken_ok: false })
      last().tell({ type: 'approval.resolved', approval_id: 'a4', outcome })
      expect(controller.getState().question).toBeNull()
      expect(decided).toHaveLength(0)
    }
  })

  it('passes on that the Selu could not take the answer', async () => {
    const audio = new FakeAudio()
    const socket = new FakeSocket('c1')
    const controller = new VoiceController({ audio, connect: () => socket, whyNot: async () => null, decide: async () => { throw new Error('gone') }, onSettled: () => undefined })
    await controller.start('c1')
    socket.tell(ready())
    socket.tell({ type: 'approval.requested', approval_id: 'a5', text: 'Shall I?', spoken_ok: false })
    await expect(controller.answer(true)).rejects.toThrow('gone')
    expect(controller.getState().question).not.toBeNull()
  })
})

describe('the ways a conversation ends by itself', () => {
  it('ends on silence when the Selu says so, and does not come back by itself', async () => {
    const { controller, audio, sockets, timers, over } = await talking()
    sockets[0].tell({ type: 'state', state: 'ended', reason: 'silence', fallback: null })
    sockets[0].drop()
    expect(controller.getState()).toMatchObject({ phase: 'ended', ending: 'silence' })
    expect(audio.stopped).toBe(1)
    expect(sockets).toHaveLength(1)
    expect(timers).toHaveLength(0)
    expect(over).toEqual(['silence'])
  })

  it('says that another window took the conversation, and leaves it there', async () => {
    const { controller, sockets, timers } = await talking()
    sockets[0].tell({ type: 'state', state: 'ended', reason: 'replaced', fallback: null })
    sockets[0].drop()
    expect(controller.getState()).toMatchObject({ phase: 'ended', ending: 'replaced' })
    // Coming back would take it away from the newer window again.
    expect(sockets).toHaveLength(1)
    expect(timers).toHaveLength(0)
  })

  it('says that the Selu’s voice cannot be reached, before anything began or in the middle', async () => {
    const before = setup()
    await before.controller.start('c1')
    before.last().tell({ type: 'error', code: 'voice.provider_unavailable', fatal: true })
    before.last().tell({ type: 'state', state: 'ended', reason: 'error', fallback: 'on_device' })
    expect(before.controller.getState()).toMatchObject({ phase: 'ended', ending: 'voice_unavailable' })

    const during = await talking()
    during.last().tell({ type: 'error', code: 'voice.provider_problem', fatal: false })
    expect(during.controller.getState().phase).toBe('listening')
    during.last().tell({ type: 'state', state: 'ended', reason: 'error', fallback: 'on_device' })
    expect(during.controller.getState()).toMatchObject({ phase: 'ended', ending: 'voice_unavailable' })
  })

  it('goes on through a renewal of the voice service’s connection without the person noticing', async () => {
    const { controller, last } = await talking()
    last().tell({ type: 'session.renewed', reason: 'renewed' })
    expect(controller.getState().phase).toBe('listening')
  })
})

describe('losing the connection', () => {
  it('asks the Selu why when the opening is refused, since a browser does not say', async () => {
    for (const [reason, shown] of [['voice_unavailable', 'voice_unavailable'], ['signed_out', 'signed_out'], ['conversation_gone', 'conversation_gone'], [null, 'connection']] as const) {
      const { controller, audio, last, timers } = setup({ whyNot: reason })
      await controller.start('c1')
      last().drop()
      await settle()
      expect(controller.getState()).toMatchObject({ phase: 'ended', ending: shown })
      expect(audio.stopped).toBe(1)
      expect(timers).toHaveLength(0)
    }
  })

  it('comes back by itself in the same conversation, drops what was still playing, and goes on', async () => {
    const { controller, audio, sockets, tick, phases } = await talking()
    sockets[0].tell({ type: 'transcript', role: 'assistant', text: 'As I was say', final: false, message_id: null })
    controller.setMuted(true)
    sockets[0].drop()
    expect(controller.getState()).toMatchObject({ phase: 'reconnecting', assistantLine: '' })
    expect(audio.cuts).toBe(1)
    audio.hear()
    expect(tick()).toBe(RECONNECT_DELAYS_MS[0])
    expect(sockets).toHaveLength(2)
    expect(sockets[1].target).toBe('c1')
    sockets[1].tell(ready())
    expect(controller.getState()).toMatchObject({ phase: 'listening', muted: true })
    // The new session is told that the microphone is still muted.
    expect(sockets[1].events).toEqual([{ type: 'input.muted', muted: true }])
    expect(audio.stopped).toBe(0)
    expect(phases).toContain('reconnecting')
  })

  it('keeps a conversation begun as new in the conversation the Selu made for it', async () => {
    const { controller, sockets, tick } = setup()
    await controller.start('new')
    sockets[0].tell(ready('c-made'))
    sockets[0].drop()
    tick()
    expect(sockets[1].target).toBe('c-made')
  })

  it('tries a few times, each after a longer wait, and then says the connection was interrupted', async () => {
    const { controller, audio, sockets, tick } = await talking()
    sockets[0].drop()
    const waits: (number | undefined)[] = []
    for (let attempt = 0; attempt < RECONNECT_DELAYS_MS.length; attempt += 1) {
      waits.push(tick())
      sockets[sockets.length - 1].drop()
      await settle()
    }
    expect(waits).toEqual(RECONNECT_DELAYS_MS)
    expect(sockets).toHaveLength(1 + RECONNECT_DELAYS_MS.length)
    expect(controller.getState()).toMatchObject({ phase: 'ended', ending: 'connection' })
    expect(audio.stopped).toBe(1)
  })

  it('stops trying when the Selu says why it cannot go on', async () => {
    const { controller, sockets, tick, timers } = await talking({ whyNot: 'signed_out' })
    sockets[0].drop()
    tick()
    sockets[1].drop()
    await settle()
    expect(controller.getState()).toMatchObject({ phase: 'ended', ending: 'signed_out' })
    expect(timers.filter((timer) => !timer.cancelled)).toHaveLength(0)
  })

  it('does not wait for the connection to notice that the network is gone, and tries at once when it is back', async () => {
    const { controller, sockets, timers } = await talking()
    controller.wentOffline()
    expect(controller.getState().phase).toBe('reconnecting')
    expect(sockets[0].closed).toBe(true)
    controller.cameOnline()
    expect(sockets).toHaveLength(2)
    expect(timers.every((timer) => timer.cancelled)).toBe(true)
    sockets[1].tell(ready())
    expect(controller.getState().phase).toBe('listening')
  })

  it('takes sound that no longer leaves as a lost connection (a laptop that slept)', async () => {
    const { controller, audio, last } = await talking()
    last().bufferedAmount = STALLED_BYTES + 1
    audio.hear()
    expect(controller.getState().phase).toBe('reconnecting')
    expect(last().audio).toHaveLength(0)
  })

  it('can be ended while it is trying to come back', async () => {
    const { controller, sockets, timers } = await talking()
    sockets[0].drop()
    controller.end()
    expect(controller.getState().phase).toBe('idle')
    expect(timers.every((timer) => timer.cancelled)).toBe(true)
  })
})

describe('one conversation at a time', () => {
  it('does not start a second one while one runs, and starts again after an ending', async () => {
    const { controller, sockets } = await talking()
    await controller.start('c2')
    expect(sockets).toHaveLength(1)
    sockets[0].tell({ type: 'state', state: 'ended', reason: 'silence', fallback: null })
    await controller.start('c1')
    expect(sockets).toHaveLength(2)
    expect(controller.getState()).toMatchObject({ phase: 'connecting', ending: null })
  })
})
