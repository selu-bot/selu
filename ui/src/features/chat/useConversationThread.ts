import { useEffect, useMemo, useRef, useState } from 'react'
import { useMutation, useQuery, useQueryClient, type QueryClient } from '@tanstack/react-query'
import { ApiError, api, type ConversationEvent, type Message, type MessagePage, type Run, type Session, type Snapshot, type TurnRating } from '../../api'
import { t } from '../../i18n'
import { useNotices } from '../../notices'
import { removeConversation, type ConversationPages } from '../../shared/conversations'
import { photoUploadPayload, preparePhotoFiles, type SelectedPhoto } from '../../shared/photoUploads'
import { FileSelectionError, fileIds, fileLimits, filesUnderWay, optimisticFiles, sortChosen, type SelectedFile } from '../../shared/fileUploads'
import { useFileDrafts } from '../../shared/useFileDrafts'
import type { CardReply } from '../../shared/cardQuote'
import { failedSendQueryKey, messageIdForSend, type RetryableSend } from '../../shared/sendRetry'
import { isToolCallPlaceholder } from './stepFolding'
import { HOME_KEY, cardFromEvent, dropCardEverywhere, readApprovalsAgain, removedIdFromEvent, showCardEverywhere } from '../home/forYouApi'

// The one empty list for "no progress" and "nothing streamed". It has to be
// the same list on every render: the conversation goes to its end when
// either changes, and a new empty list each time read as a change — so a
// line opened in the chat, or the minute passing, threw the chat to its end.
const NOTHING: string[] = []
const ACTIVE_RUN_STATUSES = ['queued', 'running', 'waiting_for_approval', 'cancelling']
const TERMINAL_RUN_STATUSES = ['completed', 'failed', 'cancelled', 'interrupted']
/** How long "a reply just finished" lasts: long enough for the Selu to hop twice. */
const JUST_COMPLETED_MS = 2500
/** How many older messages one arrival at the top brings. */
const OLDER_PAGE = 100
/** Looking for a card's place further back: this many messages a time, this many times. */
const SEARCH_PAGE = 200
const SEARCH_PAGES = 5

/** What the chat shows of a conversation: its snapshot, and above it what was read further back. */
export type Shown = { messages: Message[]; hasOlder: boolean }
type Held = Shown & { id: string | null; source: Message[] | undefined }

/**
 * One conversation on the chat transport: the snapshot, the live events
 * stream after its cursor, optimistic idempotent sending, approvals and
 * feedback. The conversation list page and the Selu chat both run on it.
 */
export function useConversationThread(selected: string | null) {
  const cache = useQueryClient()
  const notices = useNotices()
  const [draft, setDraft] = useState('')
  const [photos, setPhotos] = useState<SelectedPhoto[]>([])
  // PDFs go to the conversation as soon as they are chosen; the message names them.
  const session = useQuery<Session>({ queryKey: ['session'], queryFn: api.session, staleTime: Infinity }).data
  const takesFiles = session?.supports_file_uploads === true
  const fileDrafts = useFileDrafts(selected, fileLimits(session))
  const files = fileDrafts.files
  const [retryMessageId, setRetryMessageId] = useState<string | null>(null)
  // The card being answered: what is sent next is about it.
  const [reply, setReply] = useState<CardReply | null>(null)
  const [photoSelectionBusy, setPhotoSelectionBusy] = useState(false)
  const [streamedParts, setStreamedParts] = useState<Record<string, string[]>>({})
  const [streamedText, setStreamedText] = useState<Record<string, string>>({})
  const [progressItems, setProgressItems] = useState<Record<string, string[]>>({})
  const streamedTextRef = useRef<Record<string, string>>({})
  // What the character reacts to: the stream going down, something going
  // wrong, and a reply that finished a moment ago.
  const [streamDown, setStreamDown] = useState(false)
  const [failed, setFailed] = useState(false)
  const [justCompleted, setJustCompleted] = useState(false)
  // The server here took no message while the Selu was working (an older
  // one): from then on a message waits for the reply, as it always did.
  const [waitsForReply, setWaitsForReply] = useState(false)

  const snapshot = useQuery({
    queryKey: ['conversation', selected],
    queryFn: () => api.snapshot(selected!),
    enabled: selected !== null,
  })
  // The snapshot is read again after every run and carries only the newest
  // messages. What was read further back stays above it for as long as the
  // two still join; it is worked out while rendering, so no reading of the
  // snapshot is ever shown without it.
  const [held, setHeld] = useState<Held>({ id: null, source: undefined, messages: [], hasOlder: false })
  const source = snapshot.data?.messages
  let shown = held
  if (held.id !== selected || held.source !== source) {
    shown = { id: selected, source, ...keepOlder(held.id === selected ? held : null, source ?? [], snapshot.data?.has_older === true) }
    setHeld(shown)
  }
  const shownNow = useRef(shown)
  shownNow.current = shown
  const [loadingOlder, setLoadingOlder] = useState(false)
  const olderUnderWay = useRef<Promise<boolean> | null>(null)
  /**
   * Reads the messages just before the first one shown and puts them above.
   * One reading at a time: a second call waits for the first. Answers
   * whether messages were added; a failure is told in the usual notice.
   */
  const loadOlder = (limit = OLDER_PAGE): Promise<boolean> => {
    if (olderUnderWay.current) return olderUnderWay.current
    const from = shownNow.current
    const first = from.messages[0]
    if (!selected || from.id !== selected || !from.hasOlder || !first) return Promise.resolve(false)
    setLoadingOlder(true)
    const reading = api.olderMessages(selected, first.id, limit).then((page) => {
      // Only where it still belongs: the same conversation, with the same message at its top.
      const now = shownNow.current
      if (now.id !== selected || now.messages[0]?.id !== first.id) return false
      const next = { ...now, ...withOlderPage(now, page) }
      shownNow.current = next
      setHeld(next)
      return true
    }).catch((error: unknown) => {
      notices.error(error, t('olderMessagesNotLoaded'))
      return false
    }).finally(() => {
      olderUnderWay.current = null
      setLoadingOlder(false)
    })
    olderUnderWay.current = reading
    return reading
  }
  /** Reads further back until a message that `found` knows is among those shown — or gives up after a thousand. */
  const loadOlderUntil = (found: (message: Message) => boolean) => readBackUntil(() => shownNow.current.messages.some(found), () => loadOlder(SEARCH_PAGE))
  const failedSend = useQuery<RetryableSend | null>({
    queryKey: failedSendQueryKey(selected ?? ''),
    queryFn: () => Promise.resolve(null),
    enabled: false,
  })
  useEffect(() => {
    if (!selected || !failedSend.data) return
    setDraft(failedSend.data.text)
    setPhotos(failedSend.data.photos)
    fileDrafts.restore(failedSend.data.files ?? [])
    setRetryMessageId(failedSend.data.messageId)
    cache.setQueryData(failedSendQueryKey(selected), null)
  }, [cache, failedSend.data, selected])

  useEffect(() => {
    setFailed(false)
    setJustCompleted(false)
    setWaitsForReply(false)
  }, [selected])

  useEffect(() => {
    const cursor = snapshot.data?.event_cursor
    if (cursor === undefined) return
    const source = api.events(cursor, (event) => {
      updateEphemeralState(event, setStreamedText, setStreamedParts, setProgressItems, streamedTextRef)
      applyEvent(cache, event)
      if (event.conversation_id !== selected) return
      // Seen as it arrived: the phone need not say it again. Quiet when it
      // cannot be said — the phone then notifies, which is the safe side.
      if (isSomethingToSee(event) && pageIsInFront(document)) void api.seen(event.conversation_id).catch(() => undefined)
      if (event.type === 'run.created') { setFailed(false); setJustCompleted(false) }
      else if (event.type === 'run.error') setFailed(true)
      else if (event.type === 'run.updated') {
        const status = String(event.payload.status)
        if (status === 'completed') setJustCompleted(true)
        else if (status === 'failed' || status === 'interrupted') setFailed(true)
      }
    }, () => {
      setStreamDown(true)
      void cache.invalidateQueries({ queryKey: ['conversations'] })
      if (selected) void cache.invalidateQueries({ queryKey: ['conversation', selected] })
    })
    source.addEventListener('open', () => setStreamDown(false))
    return () => source.close()
  }, [cache, selected, snapshot.data?.event_cursor])

  useEffect(() => {
    if (!justCompleted) return
    const timer = window.setTimeout(() => setJustCompleted(false), JUST_COMPLETED_MS)
    return () => window.clearTimeout(timer)
  }, [justCompleted])

  const send = useMutation({
    // `meanwhile`: the Selu was working when it was sent — the message goes to the turn that is running.
    mutationFn: ({ text, about, messageId, selectedPhotos, selectedFiles }: { text: string; about: CardReply | null; messageId: string; selectedPhotos: SelectedPhoto[]; selectedFiles: SelectedFile[]; meanwhile: boolean }) => api.send(selected!, text, messageId, photoUploadPayload(selectedPhotos), cardSentWith(text, about)?.cardId ?? null, fileIds(selectedFiles)),
    onMutate: ({ text, about, messageId, selectedPhotos, selectedFiles }) => {
      cache.setQueryData<Snapshot>(['conversation', selected], (old) => old ? {
        ...old,
        messages: old.messages.some((message) => message.id === messageId) ? old.messages : [...old.messages, {
          id: messageId,
          role: 'user',
          content: text,
          created_at: new Date().toISOString(),
          compacted: false,
          ...aboutFields(cardSentWith(text, about)),
          attachments: [...selectedPhotos.map(({ filename, mime_type, preview_url, size_bytes }) => ({ filename, mime_type, preview_url, size_bytes })), ...optimisticFiles(selectedFiles)],
        }],
      } : old)
      setDraft('')
      setPhotos([])
      fileDrafts.clear()
      setRetryMessageId(null)
      setReply(null)
      setFailed(false)
    },
    onError: (error, variables) => {
      // A server that takes no message while the Selu works: nothing went
      // wrong. The words go back to the field, the message leaves the
      // conversation again, and from here on sending waits for the reply.
      if (variables.meanwhile && refusedWhileWorking(error)) {
        cache.setQueryData<Snapshot>(['conversation', selected], (old) => withoutMessage(old, variables.messageId))
        setDraft(variables.text)
        setReply(variables.about)
        setPhotos(variables.selectedPhotos)
        fileDrafts.restore(variables.selectedFiles)
        setWaitsForReply(true)
        notices.error(error)
        return
      }
      // It goes back as it was typed, with the card on the composer again —
      // unless the card itself is what is gone: then only the words.
      setDraft(variables.text)
      setReply(cardIsGone(error) ? null : variables.about)
      if (cardIsGone(error)) void cache.invalidateQueries({ queryKey: ['cards'] })
      setPhotos(variables.selectedPhotos)
      // A file that is no longer there cannot be sent again: only the others come back.
      fileDrafts.restore(fileIsGone(error) ? [] : variables.selectedFiles)
      setRetryMessageId(variables.messageId)
      setFailed(true)
      notices.error(error, t('messageNotSent'))
    },
    onSettled: () => void cache.invalidateQueries({ queryKey: ['conversations'] }),
  })
  const decideApproval = useMutation({
    mutationFn: ({ id, approved, draft }: { id: string; approved: boolean; draft?: string }) => api.decideApproval(id, approved, draft),
    onSuccess: (_result, { approved }) => {
      void cache.invalidateQueries({ queryKey: ['conversation', selected] })
      void cache.invalidateQueries({ queryKey: ['approvals'] })
      notices.info(approved ? t('approvalGranted') : t('approvalDenied'))
    },
    // Somebody may have answered elsewhere first: show what is true now.
    onError: (error) => { notices.error(error); void cache.invalidateQueries({ queryKey: ['conversation', selected] }); void cache.invalidateQueries({ queryKey: ['approvals'] }) },
  })
  const rateTurn = useMutation({
    mutationFn: ({ id, rating }: { id: string; rating: TurnRating }) => api.rateLatestTurn(id, rating),
    onMutate: ({ id, rating }) => {
      const previous = cache.getQueryData<Snapshot>(['conversation', id])?.latest_turn_rating ?? null
      cache.setQueryData<Snapshot>(['conversation', id], (old) => old ? { ...old, latest_turn_rating: rating } : old)
      return { previous }
    },
    onError: (error, { id }, context) => {
      cache.setQueryData<Snapshot>(['conversation', id], (old) => old ? { ...old, latest_turn_rating: context?.previous ?? null } : old)
      notices.error(error, t('feedbackNotSaved'))
    },
  })

  const active = snapshot.data?.runs.some((run) => ACTIVE_RUN_STATUSES.includes(run.status)) ?? false
  const visibleMessages = useMemo(() => shown.messages.filter((message) => !message.compacted), [shown.messages])
  const latestReplyId = active ? null : [...visibleMessages].reverse().find((message) => message.role === 'assistant' && !isToolCallPlaceholder(message))?.id ?? null

  // What was chosen, dropped or pasted: photos go into the message, PDFs to
  // the conversation. Anything else is not taken, and that is said.
  const addPhotos = async (chosen: File[]) => {
    const { photos: pictures, pdfs, others } = sortChosen(chosen)
    if (others.length || (pdfs.length && !takesFiles)) notices.error(new FileSelectionError('conversation.file_unsupported'), t('filesNotAdded'))
    if (takesFiles) { setRetryMessageId(null); fileDrafts.add(pdfs) }
    if (!pictures.length) return
    setPhotoSelectionBusy(true)
    try {
      const prepared = await preparePhotoFiles(pictures, photos)
      setRetryMessageId(null)
      setPhotos((current) => [...current, ...prepared])
    } catch (error) {
      notices.error(error, t('photosNotAdded'))
    } finally {
      setPhotoSelectionBusy(false)
    }
  }
  // The newest message is a reply that says the work had to stop before it
  // was done: "go on" is offered as a button, and is an ordinary message.
  const paused = pausedReply(visibleMessages)
  const canGoOn = !active && !send.isPending && paused !== null && !draft.trim() && photos.length === 0 && files.length === 0 && !reply
  const goOn = () => {
    if (!selected || !canGoOn) return
    send.mutate({ text: t('goOn'), about: null, messageId: messageIdForSend(null), selectedPhotos: [], selectedFiles: [], meanwhile: false })
  }

  // While the Selu works a message can still be sent: it steers what is
  // going on. Only a server that refused one makes sending wait — until
  // that turn is over; the next one is tried again.
  const mustWait = active && waitsForReply
  useEffect(() => { if (!active) setWaitsForReply(false) }, [active])
  const submit = () => {
    const text = draft.trim()
    if (!selected) return
    // A file still on its way: the message waits for it.
    if (filesUnderWay(files)) return
    const what = whatSendingDoes({ text, photos: photos.length + files.length, active, mustWait, sending: send.isPending })
    if (what === 'command-later') notices.info(t('commandAfterReply'))
    if (what !== 'start' && what !== 'steer') return
    send.mutate({ text, about: reply, messageId: messageIdForSend(retryMessageId), selectedPhotos: photos, selectedFiles: files, meanwhile: what === 'steer' })
  }

  return {
    id: selected,
    snapshot,
    visibleMessages,
    latestReplyId,
    /** There are stored messages before the first one shown. */
    hasOlder: shown.hasOlder,
    loadingOlder,
    loadOlder: () => loadOlder(),
    loadOlderUntil,
    /** Selu is working on a reply. */
    active,
    /** Selu is working and what is written has to wait for the reply (the server takes nothing meanwhile). */
    mustWait,
    progress: selected ? progressItems[selected] ?? NOTHING : NOTHING,
    streamedParts: selected ? streamedParts[selected] ?? NOTHING : NOTHING,
    streamedText: selected ? streamedText[selected] ?? '' : '',
    streamDown,
    failed,
    justCompleted,
    draft,
    photos,
    /** PDFs on the message: on their way to the server, or there. */
    files,
    photoSelectionBusy,
    sending: send.isPending,
    changeDraft: (value: string) => { setDraft(value); setRetryMessageId(null) },
    addPhotos,
    reply,
    /** Start answering a card, or another one instead; `null` backs out. */
    answer: (card: CardReply | null) => { setReply(card); setRetryMessageId(null) },
    removePhoto: (id: string) => { setRetryMessageId(null); setPhotos((current) => current.filter((photo) => photo.id !== id)) },
    removeFile: (id: string) => { setRetryMessageId(null); fileDrafts.remove(id) },
    submit,
    /** The Selu stopped before it was done and nothing else is being written: "go on" can be said with one tap. */
    canGoOn,
    /** The reply "Go on" stands under. */
    goOnAfterId: canGoOn ? paused?.id ?? null : null,
    goOn,
    decideApproval,
    rateTurn,
  }
}

export type ConversationThread = ReturnType<typeof useConversationThread>

/**
 * What is shown once the snapshot was read again: the snapshot, and above
 * it everything shown before that is older than its first message. Nothing
 * that is still stored is dropped — the messages that slid out of the
 * snapshot's newest 200 stay too. Within its own reach the snapshot is
 * right: what it no longer has there is gone. When the two no longer join
 * (nothing of the snapshot was shown before), what was read further back is
 * let go rather than shown with a gap.
 */
export function keepOlder(before: Shown | null, snapshot: Message[], snapshotHasOlder: boolean): Shown {
  const fresh = { messages: snapshot, hasOlder: snapshotHasOlder }
  // A snapshot with nothing before it is the whole conversation.
  if (!before || !snapshotHasOlder || snapshot.length === 0) return fresh
  const inSnapshot = new Set(snapshot.map((message) => message.id))
  const joins = before.messages.findIndex((message) => inSnapshot.has(message.id))
  if (joins <= 0) return fresh
  return { messages: [...before.messages.slice(0, joins), ...snapshot], hasOlder: before.hasOlder }
}

/** An older page above what is shown. A message both have is shown once, where it already stands. */
export function withOlderPage(shown: Shown, page: Pick<MessagePage, 'messages' | 'has_older'>): Shown {
  const known = new Set(shown.messages.map((message) => message.id))
  return { messages: [...page.messages.filter((message) => !known.has(message.id)), ...shown.messages], hasOlder: page.has_older }
}

/**
 * Reads further back, a page at a time, until what is looked for is there.
 * It stops when a page could not be read or there is nothing older, and
 * after `pages` pages at the latest. Answers whether it is there.
 */
export async function readBackUntil(isThere: () => boolean, loadOlder: () => Promise<boolean>, pages = SEARCH_PAGES): Promise<boolean> {
  for (let page = 0; page < pages && !isThere(); page += 1) {
    if (!(await loadOlder())) break
  }
  return isThere()
}

/** How close to the top of the messages counts as having arrived there. */
export const NEAR_TOP_PX = 240

/**
 * Whether a scroll position asks for older messages. One arrival near the
 * top asks once: `ready` goes with the asking and comes back when the
 * person has been further down again (which they are as soon as a page
 * stands above what they were reading).
 */
/**
 * The reply the conversation ends with, when it says the work had to stop
 * before it was done. The person's next words or another reply after it,
 * and there is none. A card that came by itself after it changes nothing:
 * the Selu does not count it as said either when it is asked to go on.
 */
export function pausedReply<M extends Pick<Message, 'role' | 'paused' | 'card_id'>>(messages: M[]): M | null {
  for (let index = messages.length - 1; index >= 0; index -= 1) {
    const message = messages[index]
    if (message.card_id) continue
    return message.role === 'assistant' && message.paused === true ? message : null
  }
  return null
}

/** Whether "Go on" is offered: see `pausedReply`. */
export function offersGoOn(messages: Pick<Message, 'role' | 'paused' | 'card_id'>[]): boolean {
  return pausedReply(messages) !== null
}

export function arrivalAtTop(ready: boolean, scrollTop: number): { ready: boolean; load: boolean } {
  if (scrollTop > NEAR_TOP_PX) return { ready: true, load: false }
  return { ready: false, load: ready }
}

/**
 * The card a message is sent with while one is being answered. The words go
 * as they were typed; the card travels beside them. A message that begins
 * with "/" is a command for the Selu itself and is about no card.
 */
export function cardSentWith(text: string, about: CardReply | null): CardReply | null {
  return about && !text.startsWith('/') ? about : null
}

/** How a message names the card it is about, as the server returns it. */
export function aboutFields(about: CardReply | null): Pick<Message, 'about_card_id' | 'about_card_title'> {
  return { about_card_id: about?.cardId ?? null, about_card_title: about ? about.title.split(/\s+/).filter(Boolean).join(' ') : null }
}

/**
 * What pressing send does right now. `start`: the message begins a turn.
 * `steer`: the Selu is working, and the message goes to the turn that is
 * running. `command-later`: a command is for the server, not for a running
 * turn — it is said so and stays in the field. `nothing`: there is nothing
 * to send, a message is on its way, or the server takes none until the
 * reply is there.
 */
export function whatSendingDoes({ text, photos, active, mustWait, sending }: { text: string; photos: number; active: boolean; mustWait: boolean; sending: boolean }): 'start' | 'steer' | 'command-later' | 'nothing' {
  if ((!text.trim() && photos === 0) || sending || mustWait) return 'nothing'
  if (!active) return 'start'
  return text.trim().startsWith('/') ? 'command-later' : 'steer'
}

/** The message named a file the conversation no longer has. */
export function fileIsGone(error: unknown): boolean {
  return error instanceof ApiError && error.code === 'conversation.file_not_found'
}

/** The server took no message because the Selu is still at work: an older server, or work that takes none. */
export function refusedWhileWorking(error: unknown): boolean {
  return error instanceof ApiError && error.status === 409 && error.code === 'conversation.run_in_progress'
}

/** The conversation without a message that was shown before it was sent and did not get there. */
export function withoutMessage<S extends Pick<Snapshot, 'messages'>>(snapshot: S | undefined, messageId: string): S | undefined {
  return snapshot ? { ...snapshot, messages: snapshot.messages.filter((message) => message.id !== messageId) } : snapshot
}

/** The server refused a message because the card it was about is not there (any more). */
export function cardIsGone(error: unknown): boolean {
  return error instanceof ApiError && error.code === 'conversation.about_card_not_found'
}

/**
 * A new message goes to the end — except in a voice conversation, where it
 * goes where its time puts it: what the person said is often recognised
 * only after the answer to it has begun, and still belongs before it.
 */
export function placeMessage(messages: Message[], message: Message): Message[] {
  // Only what was spoken: a written message is the newest there is, and
  // this browser's clock may differ from the server's.
  const at = message.spoken ? Date.parse(message.created_at) : Number.NaN
  if (Number.isNaN(at)) return [...messages, message]
  let index = messages.length
  while (index > 0) {
    const before = Date.parse(messages[index - 1].created_at)
    if (Number.isNaN(before) || before <= at) break
    index -= 1
  }
  return [...messages.slice(0, index), message, ...messages.slice(index)]
}

/**
 * What the phone would be notified of when nobody is looking: the answer is
 * there, it did not work, or the Selu stopped to ask for a yes or no.
 */
export function isSomethingToSee(event: Pick<ConversationEvent, 'type' | 'payload'>): boolean {
  if (event.type === 'approval.requested' || event.type === 'run.error') return true
  return event.type === 'run.updated' && ['completed', 'failed'].includes(String(event.payload.status))
}

/** Whether somebody is looking at this page: it is showing and has the focus. */
export function pageIsInFront(page: Pick<Document, 'visibilityState' | 'hasFocus'>): boolean {
  return page.visibilityState === 'visible' && page.hasFocus()
}

function updateEphemeralState(event: ConversationEvent, setText: React.Dispatch<React.SetStateAction<Record<string, string>>>, setParts: React.Dispatch<React.SetStateAction<Record<string, string[]>>>, setProgress: React.Dispatch<React.SetStateAction<Record<string, string[]>>>, textRef: React.MutableRefObject<Record<string, string>>) {
  const id = event.conversation_id
  const clearText = () => setText((current) => { const next = { ...current, [id]: '' }; textRef.current = next; return next })
  const clearStream = () => { clearText(); setParts((current) => ({ ...current, [id]: [] })) }
  if (event.type === 'message.text_delta' && typeof event.payload.text === 'string') setText((current) => { const next = { ...current, [id]: `${current[id] ?? ''}${event.payload.text}` }; textRef.current = next; return next })
  else if (event.type === 'message.part_finished') { const part = textRef.current[id] ?? ''; if (part) setParts((current) => ({ ...current, [id]: [...(current[id] ?? []), part] })); clearText() }
  else if (event.type === 'run.progress' && typeof event.payload.label === 'string') setProgress((current) => ({ ...current, [id]: [...(current[id] ?? []), event.payload.label as string] }))
  else if (event.type === 'run.created') { setProgress((current) => ({ ...current, [id]: [] })); clearStream() }
  else if (event.type === 'run.output_finished' || event.type === 'run.error' || (event.type === 'run.updated' && TERMINAL_RUN_STATUSES.includes(String(event.payload.status)))) clearStream()
}

function applyEvent(cache: QueryClient, event: ConversationEvent) {
  if (event.type === 'card.created' || event.type === 'card.updated') {
    const card = cardFromEvent(event)
    if (card) showCardEverywhere(cache, card)
    return
  }
  // A card is gone for good: it leaves every list and the chat it stood in.
  if (event.type === 'card.removed') {
    const cardId = removedIdFromEvent(event, 'card_id')
    if (cardId) dropCardEverywhere(cache, cardId)
    return
  }
  // The Selu did something: the line about what it did last is read again.
  if (event.type === 'activity.created' || event.type === 'activity.updated' || event.type === 'activity.removed') { void cache.invalidateQueries({ queryKey: HOME_KEY }); return }
  // A question was asked or answered — here or on the phone:
  // it shows up, or goes away, everywhere at once.
  if (event.type === 'approval.requested' || event.type === 'approval.decided') readApprovalsAgain(cache)
  if (event.type === 'conversation.deleted') { cache.setQueryData<ConversationPages>(['conversations'], (old) => removeConversation(old, event.conversation_id)); cache.removeQueries({ queryKey: ['conversation', event.conversation_id] }); return }
  let runEnded = false
  cache.setQueryData<Snapshot>(['conversation', event.conversation_id], (old) => {
    if (!old) return old
    if (event.type === 'message.created') { const message = event.payload.message as Message | undefined; if (message && !old.messages.some((existing) => existing.id === message.id)) return { ...old, messages: placeMessage(old.messages, message) } }
    if (event.type === 'run.created') { const run = event.payload.run as Run | undefined; if (run && !old.runs.some((existing) => existing.id === run.id)) return { ...old, runs: [...old.runs, run] } }
    if (event.type === 'run.updated') { const runId = event.payload.run_id; const status = event.payload.status; if (typeof runId === 'string' && typeof status === 'string') { runEnded = TERMINAL_RUN_STATUSES.includes(status); return { ...old, runs: old.runs.map((run) => run.id === runId ? { ...run, status } : run) } } }
    return old
  })
  if (event.type.startsWith('run.') || event.type === 'conversation.changed') void cache.invalidateQueries({ queryKey: ['conversations'] })
  // A card that arrived is also a message in the Selu chat.
  if (event.type === 'conversation.changed' && event.payload.source === 'card') { void cache.invalidateQueries({ queryKey: ['cards'] }); void cache.invalidateQueries({ queryKey: HOME_KEY }) }
  if (runEnded || ['run.output_finished', 'run.error', 'conversation.changed', 'approval.requested', 'approval.decided'].includes(event.type)) void cache.invalidateQueries({ queryKey: ['conversation', event.conversation_id] })
}
