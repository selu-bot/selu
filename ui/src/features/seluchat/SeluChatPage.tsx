import { useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { Link, useNavigate } from '@tanstack/react-router'
import { ChevronDown, Layers, Menu } from 'lucide-react'
import { api, type Message } from '../../api'
import { SeluCharacter } from '../../components/SeluCharacter'
import { resolveSeluState, type SeluState } from '../../components/seluCharacterModel'
import { defineTranslations, t, useTranslations } from '../../i18n'
import { useQueryErrorNotice } from '../../notices'
import { formatInTimeZone } from '../../shared/dateTime'
import { Button, EmptyState } from '../../shared/ui'
import { ConversationThreadView } from '../chat/ConversationThreadView'
import { foldIsOpen, toggleFold } from '../chat/stepFolding'
import { useConversationThread } from '../chat/useConversationThread'
import { CardView, PinnedApprovalCard, useCardControls } from '../home/CardView'
import { ALL_CARDS_KEY, HOME_KEY, forYouApi, isOpenCard, oldestWaitingApproval, type Card } from '../home/forYouApi'
import { formatWhen, quietEntry } from '../home/QuietLine'
import { MAIN_CONVERSATION_KEY, seluApi } from '../selu/api'
import { isQuietTime } from '../selu/quietHours'
import { SeluIdentityProvider } from '../../components/SeluIdentity'
import { useAppChrome } from '../shell/useAppChrome'
import { statusOf, voiceCopy } from '../voice/copy'
import { isSpokenIn } from '../voice/session'
import { useVoice } from '../voice/VoiceProvider'
import { cardForMessage, cardLine, cardPlaces, chatCardsOf } from './chatFolding'
import './SeluChatPage.css'

export { cardForMessage }

const messages = defineTranslations(
  {
    quiet: 'All quiet.',
    oneThing: 'One thing for you.',
    manyThings: '{count} things for you.',
    showThing: 'Show me',
    needsOk: 'I need your OK for something.',
    thinking: 'Thinking…',
    done: 'Done.',
    wentWrong: 'Something went wrong. Try once more?',
    reconnecting: 'Reconnecting…',
    resting: 'Resting. Write to me any time.',
    welcomeTitle: 'This is where you and {name} talk',
    welcomeBody: 'One conversation that keeps going. What {name} notices for you shows up here too.',
    unavailableTitle: 'Couldn’t open your chat with {name}',
    unavailableBody: 'Selu may still be starting, or it needs an update. Your other conversations are on Today.',
    retry: 'Try again',
    quietLine: '{summary} · {time}',
    seeActivity: 'See what {name} has been doing',
    cardsNewOne: '1 new card · also on Today', cardsNewMany: '{count} new cards · also on Today',
    cardsEarlierOne: '1 earlier card', cardsEarlierMany: '{count} earlier cards',
    cardsShowOne: 'Show it here', cardsShowMany: 'Show them here', cardsHideOne: 'Hide it', cardsHideMany: 'Hide them',
  },
  {
    quiet: 'Alles ruhig.',
    oneThing: 'Eine Sache für dich.',
    manyThings: '{count} Dinge für dich.',
    showThing: 'Zeig es mir',
    needsOk: 'Ich brauche dein Okay für etwas.',
    thinking: 'Ich denke nach…',
    done: 'Erledigt.',
    wentWrong: 'Da ist etwas schiefgelaufen. Noch einmal versuchen?',
    reconnecting: 'Verbindung wird wiederhergestellt…',
    resting: 'Ich ruhe mich aus. Schreib mir jederzeit.',
    welcomeTitle: 'Hier unterhältst du dich mit {name}',
    welcomeBody: 'Eine Unterhaltung, die immer weitergeht. Was {name} für dich bemerkt, erscheint auch hier.',
    unavailableTitle: 'Dein Chat mit {name} konnte nicht geöffnet werden',
    unavailableBody: 'Vielleicht startet Selu noch oder braucht ein Update. Deine anderen Unterhaltungen findest du unter Heute.',
    retry: 'Erneut versuchen',
    quietLine: '{summary} · {time}',
    seeActivity: 'Ansehen, was {name} getan hat',
    cardsNewOne: '1 neue Karte · auch unter Heute', cardsNewMany: '{count} neue Karten · auch unter Heute',
    cardsEarlierOne: '1 frühere Karte', cardsEarlierMany: '{count} frühere Karten',
    cardsShowOne: 'Hier zeigen', cardsShowMany: 'Hier zeigen', cardsHideOne: 'Ausblenden', cardsHideMany: 'Ausblenden',
  },
)

type Copy = Record<keyof typeof messages.en, string>

/**
 * The card a message about it can go to: one that is still there and has
 * its place among the messages the chat has read — or may have it further
 * back, while there are older messages left to read (`mayBeFurtherBack`):
 * going to it then reads back until its place is there. A card that is
 * gone has nowhere to go to, and neither has one whose place is not among
 * the messages when there is nothing older, or was looked for in vain.
 */
export function cardToShow(cardId: string, cards: Card[], messages: Message[], mayBeFurtherBack = false): Card | null {
  const card = cards.find((candidate) => candidate.id === cardId)
  if (!card) return null
  return mayBeFurtherBack || messages.some((message) => cardForMessage(message, [card])) ? card : null
}

/**
 * The one line under the Selu's name: what it is doing, or what it has. What
 * is waiting is said in the server's own sentence when there is one, so the
 * web, the phone and its widgets use the same words.
 */
export function statusLine(state: SeluState, facts: { openCards: number; streamDown: boolean; pendingApproval: boolean; serverLine?: string | null }, copy: Copy): string {
  switch (state) {
    case 'asleep': return facts.streamDown ? copy.reconnecting : copy.resting
    case 'sorry': return copy.wentWrong
    case 'thinking': return copy.thinking
    case 'has-something':
      if (facts.openCards === 0) return copy.needsOk
      return facts.serverLine || (facts.openCards === 1 ? copy.oneThing : copy.manyThings.replace('{count}', String(facts.openCards)))
    case 'pleased': return copy.done
    default: return facts.serverLine || copy.quiet
  }
}

/** What the line of folded cards says, and what it says to somebody who cannot see it. */
export function foldedCardsLine(line: { kind: 'new' | 'earlier'; count: number }, open: boolean, copy: Copy): { text: string; label: string } {
  const one = line.count === 1
  const text = (line.kind === 'new' ? (one ? copy.cardsNewOne : copy.cardsNewMany) : (one ? copy.cardsEarlierOne : copy.cardsEarlierMany)).replace('{count}', String(line.count))
  const does = open ? (one ? copy.cardsHideOne : copy.cardsHideMany) : (one ? copy.cardsShowOne : copy.cardsShowMany)
  return { text, label: `${text.replace(' · ', ', ')}. ${does}` }
}

const cardElementId = (cardId: string) => `selu-card-${cardId}`

/** A card that has not been opened yet; answering it, or arriving at it, opens it. */
const isUnopened = (card: Card) => ['pending', 'delivered', 'seen'].includes(card.status)

/**
 * The Selu chat: one continuous conversation, led by the animated Selu.
 * `cardId` is the card to arrive at; with `answering` the person arrives
 * answering it ("Reply" on Today).
 */
export function SeluChatPage({ cardId, answering = false }: { cardId: string | null; answering?: boolean }) {
  const copy = useTranslations(messages)
  const cache = useQueryClient()
  const { navigation, navCollapsed, language, openMobileNavigation, session, persona } = useAppChrome('selu')
  const name = persona.data?.name?.trim() || 'Selu'
  const timezone = session.data?.timezone ?? 'UTC'
  const locale = language === 'de' ? 'de-DE' : 'en-US'

  const main = useQuery({ queryKey: MAIN_CONVERSATION_KEY, queryFn: seluApi.mainConversation, staleTime: Infinity, retry: 1 })
  const thread = useConversationThread(main.data?.id ?? null)
  const commands = useQuery({ queryKey: ['commands', language], queryFn: () => api.commands(language), staleTime: Infinity })
  const cards = useQuery({ queryKey: ALL_CARDS_KEY, queryFn: forYouApi.allCards })
  // The Selu's own sentence about now, and the last thing it did quietly.
  const home = useQuery({ queryKey: HOME_KEY, queryFn: forYouApi.home })
  useQueryErrorNotice(session.error ?? thread.snapshot.error)
  const allCards = useMemo(() => cards.data?.cards ?? [], [cards.data])
  const openCards = useMemo(() => allCards.filter(isOpenCard), [allCards])

  // The card that was asked to be answered. It is named on the composer as
  // soon as it is known here; `turn` tells one press from the next.
  const [asked, setAsked] = useState<{ cardId: string; turn: number } | null>(answering && cardId ? { cardId, turn: 0 } : null)
  const controls = useCardControls({
    timezone,
    inChat: true,
    onReply: (id) => setAsked((before) => ({ cardId: id, turn: (before?.turn ?? 0) + 1 })),
    // The Selu does what the button said right here; its reply follows on the stream.
    onStarted: (done) => void cache.invalidateQueries({ queryKey: ['conversation', done.conversation_id] }),
  })
  // Arriving from "Reply" or a notification counts as having opened the card.
  const arrivedAt = allCards.find((card) => card.id === cardId)
  const arrivedUnopened = arrivedAt && isUnopened(arrivedAt) ? arrivedAt : null
  const markedOpened = useRef<string | null>(null)
  useEffect(() => {
    if (!arrivedUnopened || markedOpened.current === arrivedUnopened.id) return
    markedOpened.current = arrivedUnopened.id
    controls.opened(arrivedUnopened)
  })
  // Answering: the bar on the composer names the card, and another card's
  // "Reply" takes the bar over. Answering a card opens it.
  const answered = useRef<typeof asked>(null)
  useEffect(() => {
    if (!asked || answered.current === asked) return
    const card = allCards.find((candidate) => candidate.id === asked.cardId)
    if (!card) return
    answered.current = asked
    thread.answer({ cardId: card.id, title: card.title })
    // A button of the card that leads here has the server note that itself.
    if (isUnopened(card) && markedOpened.current !== card.id && controls.busyId !== card.id) { markedOpened.current = card.id; controls.opened(card) }
  })
  // A card that is gone for good cannot be answered any more.
  const replyingTo = thread.reply?.cardId ?? null
  const replyGone = replyingTo !== null && cards.isSuccess && !allCards.some((card) => card.id === replyingTo)
  useEffect(() => { if (replyGone) thread.answer(null) })
  // The address says "answering" only on the way in: reloading the page, or
  // coming back to it, does not start an answer again.
  const navigate = useNavigate()
  useEffect(() => {
    if (answering && cardId) void navigate({ to: '/app/selu', search: { card: cardId }, replace: true })
  }, [answering, cardId, navigate])

  const [now, setNow] = useState(Date.now)
  useEffect(() => {
    const timer = window.setInterval(() => setNow(Date.now()), 60_000)
    return () => window.clearInterval(timer)
  }, [])
  const pendingApproval = Boolean(thread.snapshot.data?.pending_approval)
  // What the Selu asked on its own stays above the composer until it is answered.
  const waitingCard = oldestWaitingApproval(openCards)
  const state = resolveSeluState({
    streamDown: thread.streamDown,
    quietHours: persona.data ? isQuietTime(now, persona.data.quiet_start_local, persona.data.quiet_end_local, timezone) : false,
    hasError: thread.failed || main.isError,
    runActive: thread.active,
    pendingCards: openCards.length,
    pendingApproval,
    justCompleted: thread.justCompleted,
  })
  // The server's sentence counts only while it speaks of the same cards as the chat shows.
  const serverLine = home.data && home.data.cards.length === openCards.length ? home.data.selu.status_line : null
  // While the two talk, the line under the name says what the conversation is doing.
  const voice = useVoice()
  const voiceWords = useTranslations(voiceCopy)
  const talking = isSpokenIn(voice.state, main.data?.id ?? null) && voice.state.phase !== 'ended'
  const status = talking ? statusOf(voice.state, voiceWords, name).title : statusLine(state, { openCards: openCards.length, streamDown: thread.streamDown, pendingApproval, serverLine }, copy)
  // Going to a card's place in the chat. When it is further back than the
  // chat has read, older messages are read until it is there (a thousand
  // at most); a card looked for in vain is remembered, so nothing offers to
  // go to it again.
  const [shown, setShown] = useState<string | null>(null)
  const [going, setGoing] = useState<{ id: string; framed: boolean } | null>(null)
  const [notFound, setNotFound] = useState<ReadonlySet<string>>(() => new Set())
  // The cards the person was led to in this visit — the one arrived at, and
  // every one gone to since. They stand whole at their place whatever was
  // chosen under "Cards in the chat", so there is something to go to.
  const [ledTo, setLedTo] = useState<ReadonlySet<string>>(() => new Set())
  if (cardId && !ledTo.has(cardId)) setLedTo(new Set(ledTo).add(cardId))
  const places = useMemo(
    () => cardPlaces(thread.visibleMessages, allCards, chatCardsOf(persona.data?.chat_cards), { answering: replyingTo, ledTo }),
    [thread.visibleMessages, allCards, persona.data?.chat_cards, replyingTo, ledTo],
  )
  // Which lines of folded cards are open, by message.
  const [openFolds, setOpenFolds] = useState<ReadonlySet<string>>(() => new Set())
  const { loadOlderUntil } = thread
  const mayBeFurtherBack = (id: string) => thread.hasOlder && !notFound.has(id)
  const placeOf = (id: string) => cardToShow(id, allCards, thread.visibleMessages, mayBeFurtherBack(id))
  const readBackTo = (card: Card) => loadOlderUntil((message) => cardForMessage(message, [card]) !== null).then((found) => {
    if (found) return
    setNotFound((before) => new Set(before).add(card.id))
    setGoing((before) => before?.id === card.id ? null : before)
  })
  const goToCard = (id: string, framed = false) => {
    const card = placeOf(id)
    if (!card) return
    setGoing({ id, framed })
    setLedTo((before) => before.has(id) ? before : new Set(before).add(id))
    if (!thread.visibleMessages.some((message) => cardForMessage(message, [card]))) void readBackTo(card)
  }
  // Once the card stands among the messages it is brought into view; from
  // a message about it, it is framed as well and the keyboard is on it.
  useEffect(() => {
    const place = going ? document.getElementById(cardElementId(going.id)) : null
    if (!going || !place) return
    setGoing(null)
    if (!going.framed) { place.scrollIntoView({ behavior: 'smooth', block: 'center' }); return }
    setShown(going.id)
    place.scrollIntoView({ behavior: window.matchMedia('(prefers-reduced-motion: reduce)').matches ? 'auto' : 'smooth', block: 'center' })
    place.focus({ preventScroll: true })
  })
  // Arriving at a card whose place is further back: read back to it once;
  // the messages open at it as soon as it is there.
  const arrivedFor = useRef<string | null>(null)
  useEffect(() => {
    if (!cardId || arrivedFor.current === cardId || !thread.snapshot.isSuccess || !arrivedAt) return
    arrivedFor.current = cardId
    if (!thread.visibleMessages.some((message) => cardForMessage(message, [arrivedAt])) && thread.hasOlder) void readBackTo(arrivedAt)
  })
  // The oldest card that is still open and has a place in the chat.
  const oldestOpen = [...openCards].reverse().find((card) => placeOf(card.id))
  // The quiet line: while nothing is going on, the last thing it looked at and left alone.
  const quiet = (state === 'resting' || (state === 'asleep' && !thread.streamDown)) && openCards.length === 0 ? quietEntry(home.data?.activity) : null

  // From a message about a card to the card.
  const showCard = (id: string) => placeOf(id) ? () => goToCard(id, true) : undefined

  const renderMessage = (message: Message) => {
    const card = cardForMessage(message, allCards)
    if (!card) return null
    return <div key={message.id} id={cardElementId(card.id)} className="selu-chat-card" tabIndex={-1}>
      <CardView
        card={card}
        controls={controls}
        time={formatInTimeZone(card.created_at, locale, timezone, { weekday: 'short', hour: 'numeric', minute: '2-digit' })}
        // The card being answered stays framed; otherwise the one arrived at.
        highlighted={(replyingTo ?? shown ?? cardId) === card.id}
        // While the question is kept above the composer, it is answered there and only there.
        answeredBelow={!pendingApproval && waitingCard?.id === card.id}
      />
    </div>
  }

  // Cards that came by themselves as one quiet line at their place; opened, they stand under it.
  const renderFold = (group: Message[], draw: (message: Message) => ReactNode) => {
    const ids = group.map((message) => message.id)
    const open = foldIsOpen(openFolds, ids)
    const line = foldedCardsLine(cardLine(group, allCards), open, copy)
    return <div className="selu-card-fold">
      <button type="button" className="fold-line" aria-expanded={open} aria-label={line.label} onClick={() => setOpenFolds((before) => toggleFold(before, ids))}>
        <span className="fold-line-mark is-plain" aria-hidden="true"><Layers /></span>
        <span>{line.text}</span>
        <ChevronDown className="fold-line-chevron" aria-hidden="true" />
      </button>
      {open && group.map(draw)}
    </div>
  }

  const isEmpty = thread.snapshot.isSuccess && !thread.visibleMessages.some((message) => places.get(message.id) !== 'hidden') && !thread.active
  return <SeluIdentityProvider name={persona.data?.name} look={persona.data?.look}><main className={`home-shell selu-chat-shell mobile-chat-open${navCollapsed ? ' nav-collapsed' : ''}`}>
    {navigation}
    <section className="chat-workspace selu-chat" aria-label={name}>
      <div className="ambient-light" aria-hidden="true" />
      <header className="selu-chat-header">
        <button className="icon-button mobile-menu" onClick={openMobileNavigation} aria-label={t('openNavigation')}><Menu /></button>
        <SeluCharacter look={persona.data?.look} state={state} name={name} className="selu-chat-character" />
        <div className="selu-chat-heading">
          <h1>{name}</h1>
          {oldestOpen
            ? <button type="button" className="selu-chat-status is-link" title={copy.showThing} onClick={() => goToCard(oldestOpen.id)}>{status}</button>
            : <p className="selu-chat-status">{status}</p>}
          {quiet && <Link to="/app/your-selu" hash="activity" className="selu-chat-quiet" title={copy.seeActivity.replace('{name}', name)}>
            {copy.quietLine.replace('{summary}', quiet.summary).replace('{time}', formatWhen(quiet.created_at, locale, timezone, now))}
          </Link>}
        </div>
      </header>
      {main.isError
        ? <div className="selu-chat-unavailable">
          <EmptyState
            title={copy.unavailableTitle.replace('{name}', name)}
            description={copy.unavailableBody}
            action={<Button variant="primary" onClick={() => void main.refetch()} disabled={main.isFetching}>{copy.retry}</Button>}
          />
        </div>
        : <ConversationThreadView
          thread={thread}
          language={language}
          timezone={timezone}
          supportsPhotoUploads={session.data?.supports_photo_uploads === true}
          supportsFileUploads={session.data?.supports_file_uploads === true}
          commands={commands.data?.commands ?? []}
          intro={isEmpty && <div className="selu-chat-welcome">
            <h2>{copy.welcomeTitle.replace('{name}', name)}</h2>
            <p>{copy.welcomeBody.replace('{name}', name)}</p>
          </div>}
          renderMessage={renderMessage}
          places={places}
          renderFold={renderFold}
          foldsOpen={openFolds}
          showCard={showCard}
          pinApproval
          pinned={waitingCard && <PinnedApprovalCard card={waitingCard} controls={controls} onShow={() => goToCard(waitingCard.id)} />}
          focusComposerKey={asked ? `${asked.cardId}:${asked.turn}` : cardId}
          openAtId={cardId ? cardElementId(cardId) : null}
        />}
    </section>
  </main></SeluIdentityProvider>
}
