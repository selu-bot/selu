import { Fragment, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { ArrowDown, Play } from 'lucide-react'
import type { Message, SlashCommand } from '../../api'
import { ApprovalCard, ConversationMessage, StreamingMessage } from '../../components/ConversationMessage'
import { Composer } from '../../components/Composer'
import { t } from '../../i18n'
import { isSpokenIn } from '../voice/session'
import { VoiceBar, VoiceLines, VoiceQuestion } from '../voice/VoiceBar'
import { useVoice } from '../voice/VoiceProvider'
import { LiveStepLine, StepLines } from './StepLines'
import { conversationRows, foldIsOpen, runningSteps, toggleFold, type Place } from './stepFolding'
import { arrivalAtTop, NEAR_TOP_PX, type ConversationThread } from './useConversationThread'

type ThreadViewProps = {
  thread: ConversationThread
  language: string
  timezone: string
  supportsPhotoUploads: boolean
  /** This Selu takes PDFs with a message. */
  supportsFileUploads?: boolean
  commands: SlashCommand[]
  /** Shown above the first message. */
  intro?: ReactNode
  /** Draws a message differently (a card in the Selu chat). Return null for the ordinary message. */
  renderMessage?: (message: Message) => ReactNode
  /** How messages that stand for a card are placed: whole, folded into one line with their neighbours, or not at all. Messages it does not name are shown as they are. */
  places?: ReadonlyMap<string, Place>
  /** Draws messages folded into one line; `draw` draws one of them as it would stand by itself. */
  renderFold?: (messages: Message[], draw: (message: Message) => ReactNode) => ReactNode
  /** Which of the page's own lines are open: any value that is another one whenever a line was opened or closed. */
  foldsOpen?: unknown
  /** For a message about a card: how to go to that card, or nothing when it has no place here (any more). */
  showCard?: (cardId: string) => (() => void) | undefined
  /** Keep an open approval pinned above the composer instead of at the end of the messages. */
  pinApproval?: boolean
  /** Something else that stays above the composer until it is dealt with (a card that asks for the person's okay). */
  pinned?: ReactNode
  /** Moves the keyboard into the composer when this changes. */
  focusComposerKey?: string | null
  /** The id of an element among the messages to open at, instead of the latest message. */
  openAtId?: string | null
  /** The conversation can only be read: this line stands where the composer would be. */
  readOnlyNote?: string | null
}

/** The messages of a conversation, what is happening right now, and the composer. */
export function ConversationThreadView({ thread, language, timezone, supportsPhotoUploads, supportsFileUploads = false, commands, intro, renderMessage, places, renderFold, foldsOpen, showCard, pinApproval = false, pinned, focusComposerKey, openAtId, readOnlyNote }: ThreadViewProps) {
  const viewport = useRef<HTMLDivElement>(null)
  const openedAt = useRef<string | null>(null)
  const [showJump, setShowJump] = useState(false)
  const { snapshot, visibleMessages, active } = thread
  const approval = snapshot.data?.pending_approval ?? null
  // What the Selu did on the way to an answer is one line above the answer.
  // While it is still at it — nothing of the answer is there yet, and it is
  // not waiting for a yes or no — its last steps are told by the one live
  // line at the end instead.
  const rows = useMemo(() => conversationRows(visibleMessages, places), [visibleMessages, places])
  const live = active && !approval && !thread.streamedText
  const running = live ? runningSteps(rows) : null
  // Which lines are open, by message (`foldIsOpen`); "!" marks the line of the steps that did not work.
  const [openSteps, setOpenSteps] = useState<ReadonlySet<string>>(() => new Set())
  // A line opened at the end puts what it holds below the screen and moves
  // nothing — so nothing scrolled, and the way to the latest message has to
  // be offered (or taken back) here.
  useLayoutEffect(() => {
    const node = viewport.current
    if (node) setShowJump(node.scrollHeight - node.scrollTop - node.clientHeight > 180)
  }, [openSteps, foldsOpen])
  const drawMessage = (message: Message) => renderMessage?.(message) ?? <ConversationMessage key={message.id} message={message} language={language} timezone={timezone} onShowAbout={message.about_card_id ? showCard?.(message.about_card_id) : undefined} feedback={message.id === thread.latestReplyId && thread.id ? { rating: snapshot.data?.latest_turn_rating ?? null, busy: thread.rateTurn.isPending, onRate: (rating) => thread.rateTurn.mutate({ id: thread.id!, rating }) } : undefined} />
  // A voice conversation held here takes the composer's place; what is said forms at the end of the messages.
  const voice = useVoice()
  const spoken = isSpokenIn(voice.state, thread.id)
  const goOnAfterId = !approval && !spoken && !readOnlyNote ? thread.goOnAfterId : null
  const canTalk = voice.offered && thread.id !== null && voice.state.phase === 'idle'

  // Older messages come in above what is being read. The first message that
  // was shown is where the reading is held: wherever it stood in the
  // viewport before (noted after every drawing and every scroll), it stands
  // after. The browser's own anchoring is off for the viewport (style.css),
  // so the place is moved once, the same way in every browser.
  const start = useRef<HTMLElement>(null)
  const held = useRef<{ firstId: string | null; element: Element | null; offset: number }>({ firstId: null, element: null, offset: 0 })
  const addedAbove = useRef(false)
  const readyForOlder = useRef(false)
  const { loadOlder, hasOlder } = thread
  // Measured only while something can still come in above.
  const mayGrowAbove = hasOlder || thread.loadingOlder
  const hold = () => {
    const node = viewport.current
    const element = mayGrowAbove ? start.current?.nextElementSibling ?? null : null
    held.current = { firstId: visibleMessages[0]?.id ?? null, element, offset: node && element ? element.getBoundingClientRect().top - node.getBoundingClientRect().top : 0 }
  }
  useLayoutEffect(() => {
    const node = viewport.current
    const before = held.current
    const firstId = visibleMessages[0]?.id ?? null
    if (node && before.firstId !== null && firstId !== before.firstId && visibleMessages.some((message) => message.id === before.firstId)) {
      addedAbove.current = true
      if (before.element?.isConnected) node.scrollTop += before.element.getBoundingClientRect().top - node.getBoundingClientRect().top - before.offset
      // A page that added next to nothing leaves the person at the top,
      // where no further scrolling can ask for the next one.
      if (node.scrollTop <= NEAR_TOP_PX && hasOlder) void loadOlder()
    }
    hold()
  })

  useEffect(() => {
    const node = viewport.current
    if (!node) return
    const above = addedAbove.current
    addedAbove.current = false
    // Arriving at a card: show it once, then follow the conversation as usual.
    const target = openAtId && openedAt.current !== openAtId ? document.getElementById(openAtId) : null
    if (target) {
      openedAt.current = openAtId ?? null
      target.scrollIntoView({ block: 'center' })
      return
    }
    // Older messages above are no reason to go to the end — and neither is
    // a line that was opened or closed: nothing this runs on changes then.
    if (above) return
    if (showJump) return
    node.scrollTo({ top: node.scrollHeight, behavior: 'smooth' })
  }, [openAtId, visibleMessages.length, thread.streamedText, thread.streamedParts, thread.progress, showJump, voice.state.userLine, voice.state.assistantLine])
  useEffect(() => {
    if (focusComposerKey) viewport.current?.parentElement?.querySelector<HTMLTextAreaElement>('.composer textarea')?.focus({ preventScroll: true })
  }, [focusComposerKey])

  // A question asked aloud is shown by the voice conversation itself, once.
  const askedAloud = spoken && voice.state.question !== null && voice.state.question.id === approval?.approval_id
  const approvalCard = approval && !askedAloud && <ApprovalCard key={approval.approval_id} approval={approval} busy={thread.decideApproval.isPending} onDecision={(approved, draft) => thread.decideApproval.mutate({ id: approval.approval_id, approved, draft })} />

  return <>
    <div className="message-viewport" ref={viewport} onScroll={(event) => {
      const node = event.currentTarget; setShowJump(node.scrollHeight - node.scrollTop - node.clientHeight > 180)
      hold()
      // Near the top: the messages before these, once for each arrival there.
      const arrival = arrivalAtTop(readyForOlder.current, node.scrollTop)
      readyForOlder.current = arrival.ready
      if (arrival.load && thread.hasOlder) void thread.loadOlder().then((added) => { if (!added) readyForOlder.current = true })
    }}>
      {thread.loadingOlder && <div className="older-messages-loading" role="status"><span>{t('loadingOlderMessages')}</span></div>}
      <div className="message-column">
      {intro}
      {snapshot.isLoading && <MessageSkeleton />}
      <i hidden ref={start} />
      {rows.map((row) => {
        // "Go on" stands under the reply it belongs to, above cards that came after it.
        if (row.type === 'message') return row.message.id === goOnAfterId
          ? <Fragment key={row.id}>{drawMessage(row.message)}<button type="button" className="go-on" title={t('goOnHint')} onClick={thread.goOn}><Play aria-hidden="true" />{t('goOn')}</button></Fragment>
          : drawMessage(row.message)
        if (row.type === 'fold') return <Fragment key={row.id}>{renderFold?.(row.messages, drawMessage)}</Fragment>
        if (row === running) return null
        const ids = row.messages.map((message) => message.id)
        const failedIds = ids.map((id) => `!${id}`)
        return <StepLines key={row.id} steps={row.steps} open={foldIsOpen(openSteps, ids)} failedOpen={foldIsOpen(openSteps, failedIds)} onToggle={() => setOpenSteps((before) => toggleFold(before, ids))} onToggleFailed={() => setOpenSteps((before) => toggleFold(before, failedIds))} />
      })}
      {!pinApproval && approvalCard}
      <StreamingMessage parts={thread.streamedParts} text={thread.streamedText} />
      {live && <LiveStepLine label={thread.progress[thread.progress.length - 1] ?? null} count={running?.steps.length ?? 0} />}
      {spoken && <VoiceLines withoutAssistant={Boolean(thread.streamedText) || thread.streamedParts.length > 0} />}
    </div></div>
    {showJump && <button className="jump-to-latest" onClick={() => { viewport.current?.scrollTo({ top: viewport.current.scrollHeight, behavior: 'smooth' }); setShowJump(false) }}><ArrowDown />{t('jumpToLatest')}</button>}
    {/* What the conversation itself waits for comes first; a card that asks follows once that is answered. */}
    {spoken && voice.state.question ? <VoiceQuestion /> : pinApproval && approvalCard ? <div className="pinned-approval">{approvalCard}</div> : pinned && <div className="pinned-approval">{pinned}</div>}
    {readOnlyNote ? <p className="composer composer-elsewhere" role="note">{readOnlyNote}</p> : spoken && thread.id ? <VoiceBar restartIn={thread.id} /> : <Composer
      value={thread.draft}
      photos={thread.photos}
      supportsPhotoUploads={supportsPhotoUploads}
      files={thread.files}
      supportsFileUploads={supportsFileUploads}
      onRemoveFile={thread.removeFile}
      photoSelectionBusy={thread.photoSelectionBusy}
      onChange={thread.changeDraft}
      onAddPhotos={(files) => void thread.addPhotos(files)}
      onRemovePhoto={thread.removePhoto}
      onSend={thread.submit}
      disabled={thread.sending || thread.mustWait}
      busy={thread.mustWait}
      steering={active && !thread.mustWait}
      commands={commands}
      onTalk={canTalk ? () => void voice.controller?.start(thread.id!) : undefined}
      reply={thread.reply}
      onCancelReply={() => thread.answer(null)}
    />}
  </>
}

function MessageSkeleton() { return <div className="message-skeleton" aria-label={t('loading')}><i /><span><b /><b /><b /></span></div> }
