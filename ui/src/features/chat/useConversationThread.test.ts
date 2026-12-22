import { describe, expect, it, vi } from 'vitest'
import { ApiError, api } from '../../api'
import { aboutFields, arrivalAtTop, cardIsGone, cardSentWith, isSomethingToSee, keepOlder, NEAR_TOP_PX, offersGoOn, pageIsInFront, placeMessage, readBackUntil, refusedWhileWorking, whatSendingDoes, withOlderPage, withoutMessage } from './useConversationThread'

describe('telling the server that a conversation is on screen', () => {
  it('is for what the phone would otherwise be notified of', () => {
    expect(isSomethingToSee({ type: 'run.updated', payload: { status: 'completed' } })).toBe(true)
    expect(isSomethingToSee({ type: 'run.updated', payload: { status: 'failed' } })).toBe(true)
    expect(isSomethingToSee({ type: 'run.error', payload: {} })).toBe(true)
    expect(isSomethingToSee({ type: 'approval.requested', payload: {} })).toBe(true)
  })

  it('is not for a run that is still under way or for anything else', () => {
    expect(isSomethingToSee({ type: 'run.updated', payload: { status: 'running' } })).toBe(false)
    expect(isSomethingToSee({ type: 'run.updated', payload: { status: 'waiting_for_approval' } })).toBe(false)
    expect(isSomethingToSee({ type: 'run.updated', payload: {} })).toBe(false)
    expect(isSomethingToSee({ type: 'message.text_delta', payload: { text: 'Hi' } })).toBe(false)
    expect(isSomethingToSee({ type: 'approval.decided', payload: {} })).toBe(false)
    expect(isSomethingToSee({ type: 'card.created', payload: {} })).toBe(false)
  })

  it('only counts a page that shows and has the focus', () => {
    expect(pageIsInFront({ visibilityState: 'visible', hasFocus: () => true })).toBe(true)
    // Another window is in front, or the tab is in the background.
    expect(pageIsInFront({ visibilityState: 'visible', hasFocus: () => false })).toBe(false)
    expect(pageIsInFront({ visibilityState: 'hidden', hasFocus: () => true })).toBe(false)
  })
})

describe('a message that is announced', () => {
  const message = (id: string, created_at: string) => ({ id, role: 'assistant', content: id, created_at, spoken: true }) as Parameters<typeof placeMessage>[1]

  it('goes to the end when it is the newest', () => {
    const before = [message('a', '2026-12-19T21:17:01.000Z'), message('b', '2026-12-19T21:17:05.000Z')]
    expect(placeMessage(before, message('c', '2026-12-19T21:17:09.000Z')).map((entry) => entry.id)).toEqual(['a', 'b', 'c'])
  })

  it('stands where it was said when its words were recognised late', () => {
    // The answer began before the question's words had been written down.
    const before = [message('answer-1', '2026-12-19T21:17:01.000Z'), message('answer-2', '2026-12-19T21:17:09.000Z')]
    expect(placeMessage(before, message('objection', '2026-12-19T21:17:05.000Z')).map((entry) => entry.id)).toEqual(['answer-1', 'objection', 'answer-2'])
  })

  it('goes to the end when it was written, whatever the clocks say', () => {
    const before = [message('a', '2026-12-19T21:17:05.000Z')]
    const written = { ...message('b', '2026-12-19T21:17:01.000Z'), spoken: false }
    expect(placeMessage(before, written).map((entry) => entry.id)).toEqual(['a', 'b'])
  })

  it('goes to the end when a time cannot be read', () => {
    const before = [message('a', '2026-12-19T21:17:01.000Z')]
    expect(placeMessage(before, message('b', 'soon')).map((entry) => entry.id)).toEqual(['a', 'b'])
  })
})

describe('what is sent while a card is being answered', () => {
  const about = { cardId: 'card-1', title: 'Karin asks about Friday' }

  it('is sent with the card beside the words, which stay as they were typed', async () => {
    const fetch = vi.fn(async (_input: RequestInfo | URL, _init?: RequestInit) => new Response(JSON.stringify({ run: { id: 'r1' } }), { status: 200 }))
    vi.stubGlobal('document', { querySelector: () => ({ getAttribute: () => '' }) })
    vi.stubGlobal('fetch', fetch)
    try {
      await api.send('main', 'Tell her Friday works', 'm1', [], cardSentWith('Tell her Friday works', about)?.cardId ?? null)
      expect(String(fetch.mock.calls[0]?.[0])).toContain('/api/v1/conversations/main/messages')
      expect(JSON.parse(String(fetch.mock.calls[0]?.[1]?.body))).toEqual({ text: 'Tell her Friday works', client_message_id: 'm1', about_card_id: 'card-1' })
      // Photos with no words: still nothing but the card beside them.
      await api.send('main', '', 'm2', [], cardSentWith('', about)?.cardId ?? null)
      expect(JSON.parse(String(fetch.mock.calls[1]?.[1]?.body))).toEqual({ text: '', client_message_id: 'm2', about_card_id: 'card-1' })
    } finally {
      vi.unstubAllGlobals()
    }
  })

  it('names no card when none is being answered, and a command is about none', async () => {
    expect(cardSentWith('Tell her Friday works', null)).toBeNull()
    expect(cardSentWith('/new', about)).toBeNull()
    const fetch = vi.fn(async (_input: RequestInfo | URL, _init?: RequestInit) => new Response(JSON.stringify({ run: { id: 'r1' } }), { status: 200 }))
    vi.stubGlobal('document', { querySelector: () => ({ getAttribute: () => '' }) })
    vi.stubGlobal('fetch', fetch)
    try {
      await api.send('main', '/new', 'm1', [], cardSentWith('/new', about)?.cardId ?? null)
      expect(JSON.parse(String(fetch.mock.calls[0]?.[1]?.body))).toEqual({ text: '/new', client_message_id: 'm1' })
    } finally {
      vi.unstubAllGlobals()
    }
  })

  it('shows at once what the server will return: the card by id and its title on one line', () => {
    expect(aboutFields({ cardId: 'card-1', title: 'Two\nlines ' })).toEqual({ about_card_id: 'card-1', about_card_title: 'Two lines' })
    expect(aboutFields(null)).toEqual({ about_card_id: null, about_card_title: null })
  })

  it('tells a card that is gone from every other reason a message was not sent', () => {
    expect(cardIsGone(new ApiError(404, 'conversation.about_card_not_found', 'gone'))).toBe(true)
    expect(cardIsGone(new ApiError(404, 'conversation.not_found'))).toBe(false)
    expect(cardIsGone(new ApiError(409, 'conversation.run_in_progress'))).toBe(false)
    expect(cardIsGone(new Error('offline'))).toBe(false)
  })
})

describe('reading further back than the snapshot carries', () => {
  const message = (id: string) => ({ id, role: 'user', content: id, created_at: '2026-12-21T10:00:00.000Z', compacted: false }) as Parameters<typeof placeMessage>[1]
  const run = (from: number, to: number) => Array.from({ length: to - from + 1 }, (_, index) => message(`m${from + index}`))
  const ids = (shown: { messages: { id: string }[] }) => shown.messages.map((entry) => entry.id)

  it('shows the snapshot as it is while nothing older was read', () => {
    const snapshot = run(51, 250)
    expect(keepOlder(null, snapshot, true)).toEqual({ messages: snapshot, hasOlder: true })
    expect(keepOlder({ messages: snapshot, hasOlder: true }, snapshot, true)).toEqual({ messages: snapshot, hasOlder: true })
    expect(keepOlder(null, [], false)).toEqual({ messages: [], hasOlder: false })
    // A Selu from before says nothing about older messages: there are none to ask for.
    expect(keepOlder(null, snapshot, false).hasOlder).toBe(false)
  })

  it('puts an older page above, each message once and in order', () => {
    const shown = { messages: run(51, 250), hasOlder: true }
    const more = withOlderPage(shown, { messages: run(1, 50), has_older: false })
    expect(ids(more)).toEqual(ids({ messages: run(1, 250) }))
    expect(more.hasOlder).toBe(false)
    // A page that reaches into what is shown adds only what is new.
    const overlapping = withOlderPage(shown, { messages: run(31, 60), has_older: true })
    expect(ids(overlapping)).toEqual(ids({ messages: run(31, 250) }))
    expect(overlapping.hasOlder).toBe(true)
    expect(withOlderPage(shown, { messages: [], has_older: false })).toEqual({ messages: shown.messages, hasOlder: false })
  })

  it('keeps the older pages when the snapshot is read again', () => {
    const shown = withOlderPage({ messages: run(51, 250), hasOlder: true }, { messages: run(11, 50), has_older: true })
    // The same snapshot again, and one that moved on by ten messages:
    // what slid out of it stays, nothing twice, nothing missing.
    expect(ids(keepOlder(shown, run(51, 250), true))).toEqual(ids({ messages: run(11, 250) }))
    const later = keepOlder(shown, run(61, 260), true)
    expect(ids(later)).toEqual(ids({ messages: run(11, 260) }))
    // Whether there is more is what the oldest page said, not the snapshot.
    expect(later.hasOlder).toBe(true)
    expect(keepOlder({ ...shown, hasOlder: false }, run(61, 260), true).hasOlder).toBe(false)
    // And again, from there: the pages are carried from reading to reading.
    expect(ids(keepOlder(later, run(71, 270), true))).toEqual(ids({ messages: run(11, 270) }))
  })

  it('keeps what slid out of the snapshot even when no older page was read', () => {
    expect(ids(keepOlder({ messages: run(51, 250), hasOlder: true }, run(53, 252), true))).toEqual(ids({ messages: run(51, 252) }))
  })

  it('lets the snapshot be right within its own reach', () => {
    const shown = withOlderPage({ messages: run(51, 250), hasOlder: true }, { messages: run(11, 50), has_older: true })
    // m100 was deleted, m251 is new, and a message sent from here (not stored when the page was read) is in the snapshot's cache.
    const snapshot = [...run(51, 99), ...run(101, 251), message('just-sent')]
    expect(ids(keepOlder(shown, snapshot, true))).toEqual([...ids({ messages: run(11, 50) }), ...snapshot.map((entry) => entry.id)])
  })

  it('lets the older pages go when the snapshot no longer joins them', () => {
    const shown = withOlderPage({ messages: run(51, 250), hasOlder: true }, { messages: run(11, 50), has_older: true })
    // Everything shown has slid out of the newest 200: a gap would be between them.
    expect(keepOlder(shown, run(300, 499), true)).toEqual({ messages: run(300, 499), hasOlder: true })
    // The conversation was emptied, or is the snapshot's whole.
    expect(keepOlder(shown, [], false)).toEqual({ messages: [], hasOlder: false })
    expect(ids(keepOlder(shown, run(240, 250), false))).toEqual(ids({ messages: run(240, 250) }))
  })

  it('asks for the page before the first message shown', async () => {
    const fetch = vi.fn(async (_input: RequestInfo | URL, _init?: RequestInit) => new Response(JSON.stringify({ messages: [], has_older: false, has_newer: true }), { status: 200 }))
    vi.stubGlobal('document', { querySelector: () => ({ getAttribute: () => '' }) })
    vi.stubGlobal('fetch', fetch)
    try {
      expect(await api.olderMessages('main', 'm 51', 100)).toEqual({ messages: [], has_older: false, has_newer: true })
      expect(String(fetch.mock.calls[0]?.[0])).toContain('/api/v1/conversations/main/messages?before=m%2051&limit=100')
      expect(fetch.mock.calls[0]?.[1]?.method ?? 'GET').toBe('GET')
    } finally {
      vi.unstubAllGlobals()
    }
  })

  it('loads one page for one arrival at the top', () => {
    // Opened at the top, on the way to the end: nothing is asked for.
    let state = arrivalAtTop(false, 0)
    expect(state).toEqual({ ready: false, load: false })
    state = arrivalAtTop(state.ready, 900)
    expect(state).toEqual({ ready: true, load: false })
    // Scrolling up: the first position near the top asks, the following ones do not.
    state = arrivalAtTop(state.ready, NEAR_TOP_PX)
    expect(state).toEqual({ ready: false, load: true })
    for (const top of [200, 80, 0, 0, 30]) {
      state = arrivalAtTop(state.ready, top)
      expect(state).toEqual({ ready: false, load: false })
    }
    // The page stands above now, the reader is further down — and arrives again.
    state = arrivalAtTop(state.ready, 4000)
    expect(arrivalAtTop(state.ready, 100)).toEqual({ ready: false, load: true })
  })

  it('reads back to a card’s place and gives up after five pages', async () => {
    // There after three pages.
    let pages = 0
    expect(await readBackUntil(() => pages === 3, async () => { pages += 1; return true })).toBe(true)
    expect(pages).toBe(3)
    // Already there: nothing is read.
    const never = vi.fn(async () => true)
    expect(await readBackUntil(() => true, never)).toBe(true)
    expect(never).not.toHaveBeenCalled()
    // Never there: five pages, then it stays as it is.
    const always = vi.fn(async () => true)
    expect(await readBackUntil(() => false, always)).toBe(false)
    expect(always).toHaveBeenCalledTimes(5)
    // Nothing older, or a page that could not be read: it stops at once.
    const nothing = vi.fn(async () => false)
    expect(await readBackUntil(() => false, nothing)).toBe(false)
    expect(nothing).toHaveBeenCalledTimes(1)
  })
})

describe('offering "go on"', () => {
  it('is for a conversation that ends with a reply saying the work had to stop', () => {
    expect(offersGoOn([{ role: 'user' }, { role: 'assistant', paused: true }])).toBe(true)
  })

  it('is gone once anything follows that reply, and is never there for an ordinary one', () => {
    expect(offersGoOn([{ role: 'assistant', paused: true }, { role: 'user' }])).toBe(false)
    expect(offersGoOn([{ role: 'assistant', paused: true }, { role: 'assistant' }])).toBe(false)
    expect(offersGoOn([{ role: 'user' }, { role: 'assistant' }])).toBe(false)
    expect(offersGoOn([{ role: 'user' }, { role: 'assistant', paused: false }])).toBe(false)
    expect(offersGoOn([])).toBe(false)
    // A card that came by itself is not something said.
    expect(offersGoOn([{ role: 'assistant', paused: true }, { role: 'assistant', card_id: 'c1' }])).toBe(true)
    expect(offersGoOn([{ role: 'assistant', paused: true }, { role: 'user' }, { role: 'assistant', card_id: 'c1' }])).toBe(false)
  })
})

describe('writing while the Selu works', () => {
  const idle = { text: 'Hello', photos: 0, active: false, mustWait: false, sending: false }

  it('sends: the message goes to the turn that is running', () => {
    expect(whatSendingDoes(idle)).toBe('start')
    expect(whatSendingDoes({ ...idle, active: true })).toBe('steer')
    expect(whatSendingDoes({ ...idle, active: true, text: '', photos: 1 })).toBe('steer')
  })

  it('keeps a command for when the reply is there', () => {
    expect(whatSendingDoes({ ...idle, active: true, text: '/model' })).toBe('command-later')
    expect(whatSendingDoes({ ...idle, text: '/model' })).toBe('start')
  })

  it('sends nothing without words or a photo, twice at once, or to a server that takes nothing meanwhile', () => {
    expect(whatSendingDoes({ ...idle, text: '  ' })).toBe('nothing')
    expect(whatSendingDoes({ ...idle, active: true, sending: true })).toBe('nothing')
    expect(whatSendingDoes({ ...idle, active: true, mustWait: true })).toBe('nothing')
    // Once the reply is there, such a server takes the next message as ever.
    expect(whatSendingDoes({ ...idle, mustWait: false })).toBe('start')
  })

  it('knows the answer of a server that takes no message while the Selu works', () => {
    expect(refusedWhileWorking(new ApiError(409, 'conversation.run_in_progress'))).toBe(true)
    expect(refusedWhileWorking(new ApiError(409, 'conversation.connection_gone'))).toBe(false)
    expect(refusedWhileWorking(new ApiError(500, 'internal_error'))).toBe(false)
    expect(refusedWhileWorking(new Error('offline'))).toBe(false)
  })

  it('takes the message that did not get there out of the conversation again', () => {
    const message = (id: string) => ({ id, role: 'user' as const, content: id, created_at: '2031-03-04T09:30:00Z', compacted: false })
    const before = { messages: [message('one'), message('two')] }
    expect(withoutMessage(before, 'two')?.messages.map((each) => each.id)).toEqual(['one'])
    expect(withoutMessage(before, 'three')?.messages).toHaveLength(2)
    expect(withoutMessage(undefined, 'two')).toBeUndefined()
  })
})
