import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from 'react'
import { ArrowDown, Play } from 'lucide-react'
import type { Message, SlashCommand } from '../../api'
import { ActivityTrail, ApprovalCard, ConversationMessage, StreamingMessage } from '../../components/ConversationMessage'
import { Composer } from '../../components/Composer'
import { t } from '../../i18n'
import { isSpokenIn } from '../voice/session'
import { VoiceBar, VoiceLines, VoiceQuestion } from '../voice/VoiceBar'
import { useVoice } from '../voice/VoiceProvider'
import { arrivalAtTop, NEAR_TOP_PX, type ConversationThread } from './useConversationThread'

type ThreadViewProps = {
  thread: ConversationThread
  language: string
  timezone: string
  supportsPhotoUploads: boolean
  commands: SlashCommand[]
  /** Shown above the first message. */
  intro?: ReactNode
  /** Draws a message differently (a card in the Selu chat). Return null for the ordinary message. */
  renderMessage?: (message: Message) => ReactNode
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
export function ConversationThreadView({ thread, language, timezone, supportsPhotoUploads, commands, intro, renderMessage, showCard, pinApproval = false, pinned, focusComposerKey, openAtId, readOnlyNote }: ThreadViewProps) {
  const viewport = useRef<HTMLDivElement>(null)
  const openedAt = useRef<string | null>(null)
  const [showJump, setShowJump] = useState(false)
  const { snapshot, visibleMessages, active } = thread
  const approval = snapshot.data?.pending_approval ?? null
  // A voice conversation held here takes the composer's place; what is said forms at the end of the messages.
  const voice = useVoice()
  const spoken = isSpokenIn(voice.state, thread.id)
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
    // Older messages above are no reason to go to the end.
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
      {visibleMessages.map((message) => renderMessage?.(message) ?? <ConversationMessage key={message.id} message={message} language={language} timezone={timezone} onShowAbout={message.about_card_id ? showCard?.(message.about_card_id) : undefined} feedback={message.id === thread.latestReplyId && thread.id ? { rating: snapshot.data?.latest_turn_rating ?? null, busy: thread.rateTurn.isPending, onRate: (rating) => thread.rateTurn.mutate({ id: thread.id!, rating }) } : undefined} />)}
      {thread.canGoOn && !approval && !spoken && !readOnlyNote && <button type="button" className="go-on" title={t('goOnHint')} onClick={thread.goOn}><Play aria-hidden="true" />{t('goOn')}</button>}
      <ActivityTrail items={thread.progress} active={active} />
      {!pinApproval && approvalCard}
      <StreamingMessage parts={thread.streamedParts} text={thread.streamedText} />
      {spoken && <VoiceLines withoutAssistant={Boolean(thread.streamedText) || thread.streamedParts.length > 0} />}
    </div></div>
    {showJump && <button className="jump-to-latest" onClick={() => { viewport.current?.scrollTo({ top: viewport.current.scrollHeight, behavior: 'smooth' }); setShowJump(false) }}><ArrowDown />{t('jumpToLatest')}</button>}
    {/* What the conversation itself waits for comes first; a card that asks follows once that is answered. */}
    {spoken && voice.state.question ? <VoiceQuestion /> : pinApproval && approvalCard ? <div className="pinned-approval">{approvalCard}</div> : pinned && <div className="pinned-approval">{pinned}</div>}
    {readOnlyNote ? <p className="composer composer-elsewhere" role="note">{readOnlyNote}</p> : spoken && thread.id ? <VoiceBar restartIn={thread.id} /> : <Composer
      value={thread.draft}
      photos={thread.photos}
      supportsPhotoUploads={supportsPhotoUploads}
      photoSelectionBusy={thread.photoSelectionBusy}
      onChange={thread.changeDraft}
      onAddPhotos={(files) => void thread.addPhotos(files)}
      onRemovePhoto={thread.removePhoto}
      onSend={thread.submit}
      disabled={thread.sending || active}
      busy={active}
      commands={commands}
      onTalk={canTalk ? () => void voice.controller?.start(thread.id!) : undefined}
      reply={thread.reply}
      onCancelReply={() => thread.answer(null)}
    />}
  </>
}

function MessageSkeleton() { return <div className="message-skeleton" aria-label={t('loading')}><i /><span><b /><b /><b /></span></div> }
