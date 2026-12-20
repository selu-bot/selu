import { Fragment, useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Check, Clock3, Pencil, Reply, ShieldCheck, Sparkles, ThumbsDown, ThumbsUp, Trash2, X } from 'lucide-react'
import ReactMarkdown from 'react-markdown'
import remarkGfm from 'remark-gfm'
import { api, type ApprovalDraft, type ApprovalRecipient, type WaitingApproval } from '../../api'
import { ApprovalDraftView, changedDraft, draftProblem } from '../../components/ApprovalDraft'
import { defineTranslations, t, useLanguage, useTranslations } from '../../i18n'
import { useNotices } from '../../notices'
import { formatInTimeZone } from '../../shared/dateTime'
import { Button, ConfirmDialog, Menu } from '../../shared/ui'
import { WAITING_APPROVALS_KEY, cardActions, dropCardEverywhere, forYouApi, isApprovalCard, isOpenCard, readApprovalsAgain, showCardEverywhere, type ActionDone, type Card, type CardAction, type CardFeedback } from './forYouApi'
import { LinkSkillSheet } from '../selu/LinkSkill'
import { snoozeChoices, type SnoozeChoice } from './snooze'
import './ForYou.css'

const messages = defineTranslations(
  {
    why: 'Why you’re seeing this',
    gotIt: 'Got it',
    dismiss: 'Dismiss',
    reply: 'Reply',
    updateError: 'Couldn’t update this',
    actionError: 'Couldn’t do that',
    feedbackLabel: 'Was this worth your time?',
    useful: 'Useful',
    lessLikeThis: 'Less like this',
    thanksUseful: 'Thanks — I’ll remember that.',
    thanksLess: 'Okay — fewer of these.',
    feedbackError: 'Couldn’t save what you said',
    later: 'Later',
    laterHour: 'In an hour',
    laterEvening: 'This evening',
    laterTomorrow: 'Tomorrow morning',
    laterWeek: 'In a week',
    putAway: 'Put away for now',
    snoozeError: 'Couldn’t put this away',
    comesBack: 'Comes back: {time}',
    statusActed: 'Taken care of',
    statusDismissed: 'Dismissed',
    statusExpired: 'No longer current',
    okayNeeded: 'Your okay is needed',
    statusAllowed: 'You allowed this',
    statusNotAllowed: 'You said not now',
    statusAskedTooLong: 'Nobody answered in time, so nothing was done',
    answerError: 'Couldn’t pass on your answer',
    allowed: 'Thanks — I’m on it.',
    notAllowed: 'Okay — I’ll leave it.',
    answerBelow: 'Waiting for your answer below.',
    remove: 'Delete',
    removeWhat: 'Delete: {what}',
    removeTitle: 'Delete this for good?',
    removeBody: 'It disappears here and from your chat, and it can’t be brought back. What already showed up on your phone’s screen stays there until you clear it.',
    removeAsking: 'It still waits for your answer. If you delete it, nothing is done.',
    removeCancel: 'Keep it',
    removed: 'Deleted',
    removeError: 'Couldn’t delete this',
  },
  {
    why: 'Warum du das siehst',
    gotIt: 'Verstanden',
    dismiss: 'Ausblenden',
    reply: 'Antworten',
    updateError: 'Das konnte nicht geändert werden',
    actionError: 'Das hat nicht geklappt',
    feedbackLabel: 'War das deine Zeit wert?',
    useful: 'Hilfreich',
    lessLikeThis: 'Weniger davon',
    thanksUseful: 'Danke – das merke ich mir.',
    thanksLess: 'In Ordnung – davon gibt es weniger.',
    feedbackError: 'Deine Rückmeldung wurde nicht gespeichert',
    later: 'Später',
    laterHour: 'In einer Stunde',
    laterEvening: 'Heute Abend',
    laterTomorrow: 'Morgen früh',
    laterWeek: 'In einer Woche',
    putAway: 'Für jetzt weggelegt',
    snoozeError: 'Das konnte nicht weggelegt werden',
    comesBack: 'Kommt wieder: {time}',
    statusActed: 'Erledigt',
    statusDismissed: 'Zur Seite gelegt',
    statusExpired: 'Nicht mehr aktuell',
    okayNeeded: 'Deine Zustimmung ist nötig',
    statusAllowed: 'Du hast das erlaubt',
    statusNotAllowed: 'Du hast „Jetzt nicht“ gesagt',
    statusAskedTooLong: 'Niemand hat rechtzeitig geantwortet, deshalb ist nichts passiert',
    answerError: 'Deine Antwort konnte nicht weitergegeben werden',
    allowed: 'Danke – ich kümmere mich darum.',
    notAllowed: 'In Ordnung – ich lasse es.',
    answerBelow: 'Wartet unten auf deine Antwort.',
    remove: 'Löschen',
    removeWhat: 'Löschen: {what}',
    removeTitle: 'Endgültig löschen?',
    removeBody: 'Es verschwindet hier und aus deinem Chat und lässt sich nicht zurückholen. Was schon auf dem Bildschirm deines Handys erschienen ist, bleibt dort, bis du es wegwischst.',
    removeAsking: 'Es wartet noch auf deine Antwort. Wenn du es löschst, wird nichts getan.',
    removeCancel: 'Behalten',
    removed: 'Gelöscht',
    removeError: 'Das konnte nicht gelöscht werden',
  },
)

type Copy = { [K in keyof typeof messages.en]: string }
const REMARK_PLUGINS = [remarkGfm]
const LATER_LABEL: Record<SnoozeChoice['id'], keyof Copy> = { hour: 'laterHour', evening: 'laterEvening', tomorrow: 'laterTomorrow', week: 'laterWeek' }
const BACK_AT: Intl.DateTimeFormatOptions = { weekday: 'short', hour: 'numeric', minute: '2-digit' }

/** Which of the two answers a stored feedback counts as. */
export function feedbackSide(feedback: Card['feedback']): 'useful' | 'less' | null {
  if (feedback === 'useful' || feedback === 'more_like_this') return 'useful'
  if (feedback === 'less_like_this' || feedback === 'not_useful') return 'less'
  return null
}

/** The one line a card that is no longer open carries instead of its buttons. */
export function closedLine(card: Card, copy: Pick<Copy, 'comesBack' | 'statusActed' | 'statusDismissed' | 'statusExpired' | 'statusAllowed' | 'statusNotAllowed' | 'statusAskedTooLong'>, formatTime: (value: string) => string): string | null {
  // A card that asked says how it was answered.
  if (isApprovalCard(card)) {
    switch (card.status) {
      case 'acted': return copy.statusAllowed
      case 'dismissed': return copy.statusNotAllowed
      case 'expired': return copy.statusAskedTooLong
      default: return null
    }
  }
  switch (card.status) {
    case 'acted': return copy.statusActed
    // Put away by the Selu because it was dealt with — in a reply, or by the person somewhere else: that is taken care of, not set aside.
    case 'dismissed': return card.put_away_because === 'carried_out' || card.put_away_because === 'dealt_with_elsewhere' ? copy.statusActed : copy.statusDismissed
    case 'expired': return copy.statusExpired
    case 'snoozed': return card.snoozed_until ? copy.comesBack.replace('{time}', formatTime(card.snoozed_until)) : null
    default: return null
  }
}

export type CardControls = ReturnType<typeof useCardControls>

/** A question on a card with a text the person may change. */
export type CardDraft = { id: string; draft: ApprovalDraft; recipient?: ApprovalRecipient | null }

/** The questions that wait on this card and carry a text that may be changed, oldest first. */
export function draftsOnCard(approvals: WaitingApproval[] | undefined, card: Pick<Card, 'id'>): CardDraft[] {
  return (approvals ?? []).flatMap((approval) => approval.card_id === card.id && approval.status === 'pending' && approval.draft ? [{ id: approval.id, draft: approval.draft, recipient: approval.recipient }] : [])
}

/** What goes with a yes: the texts the person really changed, by question. Nothing when they left every draft alone. */
export function changedDrafts(drafts: CardDraft[], edits: Record<string, string> | null): Record<string, string> | undefined {
  if (!edits) return undefined
  const changed = Object.fromEntries(drafts.flatMap(({ id, draft }) => {
    const mine = changedDraft(draft, edits[id] ?? null)
    return mine === undefined ? [] : [[id, mine]]
  }))
  return Object.keys(changed).length ? changed : undefined
}

/** A changed text that cannot be sent as it is keeps the yes from being given. */
export const draftsBlocked = (drafts: CardDraft[], edits: Record<string, string> | null) =>
  edits !== null && drafts.some(({ id, draft }) => draftProblem(edits[id] ?? draft.text, draft.max_chars) !== null)

/**
 * The texts on a card that asks, while the person changes them: the yes
 * sends their wording, and "keep my draft" goes back to what was drafted.
 */
function useCardDrafts(card: Card, controls: CardControls) {
  // Drawn without the list of what waits (a test, an older caller): no drafts.
  const drafts = isApprovalCard(card) && isOpenCard(card) ? controls.draftsOn?.(card) ?? [] : []
  const [edits, setEdits] = useState<Record<string, string> | null>(null)
  return {
    drafts, edits,
    blocked: draftsBlocked(drafts, edits),
    start: () => setEdits(Object.fromEntries(drafts.map(({ id, draft }) => [id, draft.text]))),
    keep: () => setEdits(null),
    changed: () => changedDrafts(drafts, edits),
    fields: (busy: boolean) => edits && <div className="card-drafts">{drafts.map(({ id, draft, recipient }) =>
      <ApprovalDraftView key={id} id={id} bare draft={draft} recipient={recipient} editing={edits[id] ?? draft.text} disabled={busy} onChange={(text) => setEdits((current) => ({ ...current, [id]: text }))} />)}</div>,
  }
}

/**
 * Everything a person can do with a card, wherever it is shown: mark it seen,
 * dismiss it, put it away for later, say whether it was useful, use one of its
 * buttons, or reply. A reply and a button the Selu carries out both continue
 * in the Selu chat.
 */
export function useCardControls({ timezone, inChat, onReply, onStarted }: {
  timezone: string
  /** In the Selu chat a card stays where it arrived, so what happened to it is on screen. */
  inChat: boolean
  /** Take the person to the Selu chat, answering this card. */
  onReply: (cardId: string) => void
  /** The Selu has started doing what a button said. */
  onStarted: (done: ActionDone) => void
}) {
  const copy = useTranslations(messages)
  const locale = useLanguage() === 'de' ? 'de-DE' : 'en-US'
  const cache = useQueryClient()
  const notices = useNotices()
  // Someone else, or another device, may have got there first.
  const readAgain = () => readApprovalsAgain(cache)
  const formatBackAt = (value: string | Date) => formatInTimeZone(value, locale, timezone, BACK_AT)

  const setState = useMutation({
    mutationFn: ({ card, state }: { card: Card; state: 'seen' | 'opened' | 'dismissed' }) => forYouApi.setCardState(card.id, state),
    onSuccess: (card) => showCardEverywhere(cache, card),
    onError: (error) => { notices.error(error, copy.updateError); readAgain() },
  })
  const snooze = useMutation({
    mutationFn: ({ card, until }: { card: Card; until: Date }) => forYouApi.snoozeCard(card.id, until),
    onSuccess: (card, { until }) => {
      showCardEverywhere(cache, card)
      // Under "For you" the card is gone now; say where it went.
      if (!inChat) notices.success(copy.putAway, copy.comesBack.replace('{time}', formatBackAt(card.snoozed_until ?? until)))
    },
    onError: (error) => { notices.error(error, copy.snoozeError); readAgain() },
  })
  const feedback = useMutation({
    mutationFn: ({ card, value }: { card: Card; value: CardFeedback }) => forYouApi.giveFeedback(card.id, value),
    onMutate: ({ card, value }) => showCardEverywhere(cache, { ...card, feedback: value }, false),
    onSuccess: (card) => showCardEverywhere(cache, card, false),
    onError: (error, { card }) => {
      showCardEverywhere(cache, card, false)
      notices.error(error, copy.feedbackError)
    },
  })
  const act = useMutation({
    mutationFn: ({ card, action, drafts }: { card: Card; action: CardAction; drafts?: Record<string, string> }) => forYouApi.performAction(card.id, action.id, drafts),
    onSuccess: (done, { action }) => {
      showCardEverywhere(cache, done.card)
      if (action.kind === 'approve' || action.kind === 'deny') {
        // The answer is given; what the Selu makes of it follows by itself.
        void cache.invalidateQueries({ queryKey: ['approvals'] })
        notices.info(action.kind === 'approve' ? copy.allowed : copy.notAllowed)
      }
      // `reply`: the composer is open already. `connect`: the steps are opened by the card itself; nothing starts in the chat.
      else if (action.kind !== 'reply' && action.kind !== 'connect') onStarted(done)
    },
    onError: (error, { action }) => { notices.error(error, action.kind === 'approve' || action.kind === 'deny' ? copy.answerError : copy.actionError); readAgain() },
  })
  const remove = useMutation({
    mutationFn: ({ card }: { card: Card }) => forYouApi.removeCard(card.id),
    onSuccess: (_, { card }) => { dropCardEverywhere(cache, card.id); notices.success(copy.removed) },
    // It may be gone already, or have changed: show what is true now.
    onError: (error) => { notices.error(error, copy.removeError); readAgain(); void cache.invalidateQueries({ queryKey: ['conversation'] }) },
  })
  // What waits on cards that ask: a text in it may be changed before the yes.
  const waiting = useQuery({ queryKey: WAITING_APPROVALS_KEY, queryFn: api.waitingApprovals })
  const busyId = [setState, snooze, act, remove].find((mutation) => mutation.isPending)?.variables?.card.id ?? null

  return {
    copy, locale, timezone, busyId, formatBackAt,
    seen: (card: Card) => setState.mutate({ card, state: 'seen' }),
    opened: (card: Card) => setState.mutate({ card, state: 'opened' }),
    dismiss: (card: Card) => setState.mutate({ card, state: 'dismissed' }),
    /** Delete it for good, everywhere. */
    remove: (card: Card) => remove.mutate({ card }),
    snooze: (card: Card, until: Date) => snooze.mutate({ card, until }),
    feedback: (card: Card, value: CardFeedback) => feedback.mutate({ card, value }),
    act: (card: Card, action: CardAction, drafts?: Record<string, string>) => {
      // A button that leads to an answer sends nothing; the server only notes the card was opened, and the composer does not wait for that.
      if (action.kind === 'reply') onReply(card.id)
      act.mutate({ card, action, drafts })
    },
    /** The questions on a card whose text the person may change before saying yes. */
    draftsOn: (card: Card) => draftsOnCard(waiting.data?.approvals, card),
    reply: onReply,
  }
}

/**
 * One card: what the Selu noticed, why, and what to do with it. The same card
 * is stacked under "For you" on Today and sits inline in the Selu chat.
 */
export function CardView({ card, controls, time, highlighted = false, answeredBelow = false }: {
  card: Card; controls: CardControls; time: string; highlighted?: boolean
  /** The same question is kept above the composer with its yes and its no, so here it only says so. */
  answeredBelow?: boolean
}) {
  const { copy } = controls
  const isNew = card.status === 'pending' || card.status === 'delivered'
  const open = isOpenCard(card)
  const busy = controls.busyId === card.id
  const asks = isApprovalCard(card)
  const pinnedBelow = answeredBelow && open && asks
  const actions = open && !pinnedBelow ? cardActions(card) : []
  // A card that asks is answered with its yes or its no, not by writing back.
  const offersReply = asks || actions.some((action) => action.kind === 'reply')
  const side = feedbackSide(card.feedback)
  const closed = open ? null : closedLine(card, copy, controls.formatBackAt)
  // The first thing the card offers leads; a question is answered by replying.
  const leading = actions[0]?.id ?? (card.kind === 'question' ? 'reply' : null)
  // A card that says a skill has to be linked again opens the steps for it right here.
  const [linking, setLinking] = useState<string | null>(null)
  // The sheet is only there once it was asked for, and stays to close gently.
  const [linked, setLinked] = useState(false)
  const texts = useCardDrafts(card, controls)
  // Deleting is for good, so it is asked once more.
  const [removing, setRemoving] = useState(false)
  const press = (action: CardAction) => {
    if (action.kind === 'connect' && action.skill_id) { setLinked(true); setLinking(action.skill_id) }
    controls.act(card, action, action.kind === 'approve' ? texts.changed() : undefined)
  }

  return <article className={`for-you-card${isNew ? ' is-new' : ''}${open ? '' : ' is-closed'}${highlighted ? ' is-highlighted' : ''}${asks ? ' is-asking' : ''}`} aria-labelledby={`card-${card.id}`}>
    <span className="for-you-card-icon" aria-hidden="true">{asks ? <ShieldCheck /> : <Sparkles />}</span>
    <div className="for-you-card-copy">
      {asks && <span className="eyebrow for-you-card-kind">{copy.okayNeeded}</span>}
      <header>
        <h3 id={`card-${card.id}`}>{card.title}</h3>
        <span className="for-you-card-when">
          <time dateTime={card.created_at}>{time}</time>
          <button type="button" className="for-you-card-remove" disabled={busy} aria-label={copy.removeWhat.replace('{what}', card.title)} title={copy.remove} onClick={() => setRemoving(true)}><Trash2 aria-hidden="true" /></button>
        </span>
      </header>
      <div className="for-you-card-body">
        <ReactMarkdown remarkPlugins={REMARK_PLUGINS} components={{
          a: ({ href, children }) => <a href={href} target="_blank" rel="noopener noreferrer">{children}</a>,
        }}>{card.body_md}</ReactMarkdown>
      </div>
      {card.why && <details className="for-you-card-why"><summary>{copy.why}</summary><p>{card.why}</p></details>}
      {pinnedBelow && <footer><span className="for-you-card-closed">{copy.answerBelow}</span></footer>}
      {!pinnedBelow && texts.fields(busy)}
      {open && !pinnedBelow && <div className="for-you-card-actions">
        {actions.map((action, index) => <Fragment key={action.id}>
          <Button size="sm" variant={action.id === leading ? 'primary' : 'secondary'}
            leadingIcon={action.kind === 'reply' ? <Reply /> : undefined} disabled={busy || (action.kind === 'approve' && texts.blocked)} onClick={() => press(action)}>{action.label}</Button>
          {index === 0 && texts.drafts.length > 0 && (texts.edits
            ? <Button size="sm" variant="secondary" disabled={busy} onClick={texts.keep}>{t('draftKeep')}</Button>
            : <Button size="sm" variant="secondary" leadingIcon={<Pencil />} disabled={busy} onClick={texts.start}>{t('draftEdit')}</Button>)}
        </Fragment>)}
        {!offersReply && <Button size="sm" variant={leading === 'reply' ? 'primary' : 'secondary'} leadingIcon={<Reply />} disabled={busy} onClick={() => controls.reply(card.id)}>{copy.reply}</Button>}
      </div>}
      {asks ? closed && <footer><span className="for-you-card-closed">{closed}</span></footer> : <footer>
        <div className="for-you-card-feedback" role="group" aria-label={copy.feedbackLabel}>
          <button type="button" className="for-you-card-vote" aria-pressed={side === 'useful'} onClick={() => side !== 'useful' && controls.feedback(card, 'useful')}><ThumbsUp aria-hidden="true" />{copy.useful}</button>
          <button type="button" className="for-you-card-vote" aria-pressed={side === 'less'} onClick={() => side !== 'less' && controls.feedback(card, 'less_like_this')}><ThumbsDown aria-hidden="true" />{copy.lessLikeThis}</button>
        </div>
        {open ? <div className="for-you-card-tools">
          {isNew && <Button size="sm" variant="ghost" leadingIcon={<Check />} disabled={busy} onClick={() => controls.seen(card)}>{copy.gotIt}</Button>}
          <Menu label={copy.later} className="for-you-card-later" trigger={<><Clock3 aria-hidden="true" /><span>{copy.later}</span></>}
            items={snoozeChoices(Date.now(), controls.timezone).map((choice) => ({
              id: choice.id,
              label: <span className="for-you-later-choice"><span>{copy[LATER_LABEL[choice.id]]}</span><small>{controls.formatBackAt(choice.until)}</small></span>,
              textValue: copy[LATER_LABEL[choice.id]],
              disabled: busy,
              // The moment is worked out when it is chosen, not when the card was drawn.
              onSelect: () => controls.snooze(card, snoozeChoices(Date.now(), controls.timezone).find((fresh) => fresh.id === choice.id)?.until ?? choice.until),
            }))} />
          <Button size="sm" variant="ghost" leadingIcon={<X />} disabled={busy} onClick={() => controls.dismiss(card)}>{copy.dismiss}</Button>
        </div> : closed && <span className="for-you-card-closed">{closed}</span>}
        <p className="for-you-card-thanks" role="status">{side === 'useful' ? copy.thanksUseful : side === 'less' ? copy.thanksLess : ''}</p>
      </footer>}
    </div>
    {linked && <LinkSkillSheet skillId={linking} onClose={() => setLinking(null)} />}
    <ConfirmDialog open={removing} title={copy.removeTitle} message={open && asks ? `${copy.removeBody} ${copy.removeAsking}` : copy.removeBody}
      confirmLabel={copy.remove} cancelLabel={copy.removeCancel} destructive
      onCancel={() => setRemoving(false)} onConfirm={() => { setRemoving(false); controls.remove(card) }} />
  </article>
}

/**
 * A card that asks for the person's okay, kept above the composer in the Selu
 * chat until it is answered: what is asked, the no and the yes. It looks like
 * the question a conversation asks, because it is the same kind of question.
 */
export function PinnedApprovalCard({ card, controls, onShow }: { card: Card; controls: CardControls; /** Bring the card into view where it arrived in the chat. */ onShow?: () => void }) {
  const { copy } = controls
  const busy = controls.busyId === card.id
  const actions = cardActions(card)
  const texts = useCardDrafts(card, controls)
  return <section className="approval-card" aria-labelledby={`pinned-card-${card.id}`}>
    <div className="approval-icon"><ShieldCheck aria-hidden="true" /></div>
    <div className="approval-copy">
      <span className="eyebrow">{copy.okayNeeded}</span>
      <h2 id={`pinned-card-${card.id}`}>{onShow ? <button type="button" className="approval-show" onClick={onShow}>{card.title}</button> : card.title}</h2>
      <div className="approval-body">
        <ReactMarkdown remarkPlugins={REMARK_PLUGINS} components={{
          a: ({ href, children }) => <a href={href} target="_blank" rel="noopener noreferrer">{children}</a>,
        }}>{card.body_md}</ReactMarkdown>
      </div>
      {texts.fields(busy)}
      <div className="approval-actions">
        {[...actions].reverse().map((action) => <Fragment key={action.id}>
          {action.kind === 'approve' && texts.drafts.length > 0 && (texts.edits
            ? <button type="button" disabled={busy} onClick={texts.keep}>{t('draftKeep')}</button>
            : <button type="button" disabled={busy} onClick={texts.start}>{t('draftEdit')}</button>)}
          <button type="button" className={action.kind === 'approve' ? 'is-primary' : undefined} disabled={busy || (action.kind === 'approve' && texts.blocked)}
            onClick={() => controls.act(card, action, action.kind === 'approve' ? texts.changed() : undefined)}>{action.label}</button>
        </Fragment>)}
      </div>
    </div>
  </section>
}
