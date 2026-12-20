import { useEffect, useState, type FormEvent } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { Copy, DoorOpen, Trash2 } from 'lucide-react'
import { api, type WaitingApproval } from '../../api'
import { ApprovalCard } from '../../components/ConversationMessage'
import { defineTranslations, t, useLanguage, useTranslations } from '../../i18n'
import { useNotices } from '../../notices'
import { formatInTimeZone } from '../../shared/dateTime'
import { Button, ConfirmDialog, Field, Input } from '../../shared/ui'
import { ManagementSheet } from '../management/Management'
import { CardView, useCardControls } from './CardView'
import { MAIN_CONVERSATION_KEY, seluApi } from '../selu/api'
import { HOME_KEY, WAITING_APPROVALS_KEY, dropCardEverywhere, forYouApi, inOrder, isApprovalCard, openCardEvents, readApprovalsAgain, showCardEverywhere, type Card, type CreatedDoor, type InboundDoor } from './forYouApi'
import { QuietLine } from './QuietLine'
import './ForYou.css'

const messages = defineTranslations(
  {
    eyebrow: 'Noticed for you',
    title: 'For you',
    empty: 'Nothing needs you right now. Selu will put it here when something does.',
    loadError: 'Couldn’t load what Selu noticed.',
    retry: 'Try again',
    letThingsIn: 'Let things in from outside',
    doorTitle: 'Let things in from outside',
    doorDescription: 'Give another app or device a way to tell Selu when something happens — a washing machine that has finished, a door that opened. Selu looks at it and only tells you when it is worth it.',
    doorName: 'What is it for?',
    doorNamePlaceholder: 'For example: Washing machine',
    doorNameHint: 'A name helps you tell it apart later.',
    doorNameMissing: 'Give it a name first.',
    create: 'Create address',
    createError: 'Couldn’t create the address',
    createdTitle: 'Ready. Keep these two safe.',
    createdBody: 'The key is shown only this once. Anyone who has both can send things to your Selu.',
    address: 'Address',
    key: 'Key',
    copy: 'Copy',
    copied: 'Copied',
    copyFailed: 'Couldn’t copy',
    copyFailedBody: 'Select the text and copy it by hand.',
    howTitle: 'For the person setting it up',
    howBody: 'Send a POST request to the address, with the key as a Bearer token and a JSON body like this:',
    existing: 'Already set up',
    lastUsed: 'Last used {date}',
    neverUsed: 'Not used yet',
    remove: 'Remove',
    removeTitle: 'Remove “{name}”?',
    removeBody: 'Whatever uses this address will no longer reach Selu. This cannot be undone.',
    removed: 'Removed',
    removeError: 'Couldn’t remove it',
    cancel: 'Cancel',
    close: 'Close',
    done: 'Done',
    another: 'Create another',
    askedInConversation: 'Asked in a conversation',
    askedInNamed: 'Asked in “{title}”',
    askedInSeluChat: 'Asked in your chat with Selu',
    showWhereAsked: 'Show where this was asked',
    answerError: 'Couldn’t pass on your answer',
  },
  {
    eyebrow: 'Für dich bemerkt',
    title: 'Für dich',
    empty: 'Gerade braucht dich nichts. Selu legt es hier ab, sobald sich das ändert.',
    loadError: 'Was Selu bemerkt hat, konnte nicht geladen werden.',
    retry: 'Erneut versuchen',
    letThingsIn: 'Dinge von außen hereinlassen',
    doorTitle: 'Dinge von außen hereinlassen',
    doorDescription: 'Gib einer anderen App oder einem Gerät einen Weg, Selu Bescheid zu geben, wenn etwas passiert – eine fertige Waschmaschine, eine geöffnete Tür. Selu schaut es sich an und meldet sich nur, wenn es sich lohnt.',
    doorName: 'Wofür ist es?',
    doorNamePlaceholder: 'Zum Beispiel: Waschmaschine',
    doorNameHint: 'Mit einem Namen erkennst du es später wieder.',
    doorNameMissing: 'Gib zuerst einen Namen ein.',
    create: 'Adresse erstellen',
    createError: 'Die Adresse konnte nicht erstellt werden',
    createdTitle: 'Fertig. Bewahre beides sicher auf.',
    createdBody: 'Der Schlüssel wird nur dieses eine Mal angezeigt. Wer beides hat, kann deinem Selu etwas schicken.',
    address: 'Adresse',
    key: 'Schlüssel',
    copy: 'Kopieren',
    copied: 'Kopiert',
    copyFailed: 'Kopieren nicht möglich',
    copyFailedBody: 'Markiere den Text und kopiere ihn von Hand.',
    howTitle: 'Für die Person, die es einrichtet',
    howBody: 'Sende eine POST-Anfrage an die Adresse, mit dem Schlüssel als Bearer-Token und einem JSON-Inhalt wie diesem:',
    existing: 'Bereits eingerichtet',
    lastUsed: 'Zuletzt genutzt am {date}',
    neverUsed: 'Noch nicht genutzt',
    remove: 'Entfernen',
    removeTitle: '„{name}“ entfernen?',
    removeBody: 'Was diese Adresse nutzt, erreicht Selu dann nicht mehr. Das lässt sich nicht rückgängig machen.',
    removed: 'Entfernt',
    removeError: 'Das konnte nicht entfernt werden',
    cancel: 'Abbrechen',
    close: 'Schließen',
    done: 'Fertig',
    another: 'Weitere erstellen',
    askedInConversation: 'In einer Unterhaltung gefragt',
    askedInNamed: 'In „{title}“ gefragt',
    askedInSeluChat: 'In deinem Chat mit Selu gefragt',
    showWhereAsked: 'Zeigen, wo das gefragt wurde',
    answerError: 'Deine Antwort konnte nicht weitergegeben werden',
  },
)

type CopyText = ReturnType<typeof useTranslations<typeof messages.en>>

const DOORS_KEY = ['inbound-doors'] as const
const EXAMPLE_BODY = '{ "kind": "appliance.finished", "title": "The washing machine has finished" }'

/** "For you": what Selu noticed on its own, live from the events stream. */
export function ForYou({ timezone, onReply, onShow }: {
  timezone: string
  /** Go to the Selu chat to answer this card. */
  onReply: (cardId: string) => void
  /** Go to the Selu chat where this card is, to see what the Selu does with it. */
  onShow: (cardId: string) => void
}) {
  const copy = useTranslations(messages)
  const language = useLanguage()
  const cache = useQueryClient()
  const [doorOpen, setDoorOpen] = useState(false)
  const home = useQuery({ queryKey: HOME_KEY, queryFn: forYouApi.home })
  const cursor = home.data?.event_cursor

  useEffect(() => {
    if (cursor === undefined) return
    const source = openCardEvents(
      cursor,
      (card) => showCardEverywhere(cache, card),
      () => { void cache.invalidateQueries({ queryKey: HOME_KEY }); void cache.invalidateQueries({ queryKey: ['approvals'] }) },
      // Answered on the phone: it leaves this list at once.
      () => readApprovalsAgain(cache),
      // What the Selu did last is part of what Today says.
      () => void cache.invalidateQueries({ queryKey: HOME_KEY }),
      // Deleted, or no longer kept: it leaves at once.
      (cardId) => dropCardEverywhere(cache, cardId),
    )
    return () => source.close()
  }, [cache, cursor])

  // A button the Selu carries out continues in the Selu chat, at the card.
  const controls = useCardControls({ timezone, inChat: false, onReply, onStarted: (done) => onShow(done.card.id) })
  const items = inOrder(home.data?.cards ?? [])
  const locale = language === 'de' ? 'de-DE' : 'en-US'

  // What a conversation is waiting for. A question on a card is answered on
  // its card; these were asked while the person was writing with the Selu.
  const notices = useNotices()
  const waiting = useQuery({ queryKey: WAITING_APPROVALS_KEY, queryFn: api.waitingApprovals })
  const main = useQuery({ queryKey: MAIN_CONVERSATION_KEY, queryFn: seluApi.mainConversation, staleTime: Infinity, retry: 1 })
  const asked = askedInConversations(waiting.data?.approvals)
  const decide = useMutation({
    mutationFn: ({ approval, approved, draft }: { approval: WaitingApproval; approved: boolean; draft?: string }) => api.decideApproval(approval.id, approved, draft),
    onSuccess: (_result, { approval, approved }) => {
      readApprovalsAgain(cache)
      if (approval.conversation_id) void cache.invalidateQueries({ queryKey: ['conversation', approval.conversation_id] })
      notices.info(approved ? t('approvalGranted') : t('approvalDenied'))
    },
    onError: (error) => { notices.error(error, copy.answerError); readApprovalsAgain(cache) },
  })

  const shown = (card: Card) => <CardView
    key={card.id}
    card={card}
    controls={controls}
    time={formatInTimeZone(card.created_at, locale, timezone, { hour: 'numeric', minute: '2-digit' })}
  />

  return <section className="for-you" aria-labelledby="for-you-title">
    <header className="today-section-heading">
      <div className="today-heading-copy">
        <span className="eyebrow">{copy.eyebrow}</span>
        <h2 id="for-you-title">{copy.title}</h2>
      </div>
      <button type="button" className="text-link for-you-door-link" onClick={() => setDoorOpen(true)}>
        <DoorOpen aria-hidden="true" />{copy.letThingsIn}
      </button>
    </header>
    <div className="for-you-list" aria-live="polite" aria-busy={home.isPending || undefined}>
      {/* What needs an okay leads, then what conversations wait for, then the rest: as the phone has it. */}
      {items.filter(isApprovalCard).map(shown)}
      {asked.map((approval) => {
        const inSeluChat = approval.conversation_id !== null && approval.conversation_id === main.data?.id
        return <ApprovalCard
          key={approval.id}
          approval={{ approval_id: approval.id, tool_name: approval.tool_name, message: approval.summary, arguments: approval.arguments, draft: approval.draft, recipient: approval.recipient }}
          busy={decide.isPending && decide.variables?.approval.id === approval.id}
          onDecision={(approved, draft) => decide.mutate({ approval, approved, draft })}
          extra={approval.conversation_id && <p className="approval-where">
            {whereAsked(approval, inSeluChat, copy)}{' · '}
            {inSeluChat
              ? <Link to="/app/selu" className="text-link">{copy.showWhereAsked}</Link>
              : <Link to="/app/conversations/$conversationId" params={{ conversationId: approval.conversation_id }} className="text-link">{copy.showWhereAsked}</Link>}
          </p>}
        />
      })}
      {items.filter((card) => !isApprovalCard(card)).map(shown)}
      {home.isError && items.length === 0 && asked.length === 0 && <p className="for-you-quiet" role="status">
        {copy.loadError} <button type="button" className="text-link" onClick={() => void home.refetch()}>{copy.retry}</button>
      </p>}
      {home.data && items.length === 0 && asked.length === 0 && <QuietLine home={home.data} timezone={timezone} fallback={copy.empty} />}
    </div>
    <InboundDoorSheet open={doorOpen} copy={copy} locale={locale} timezone={timezone} onClose={() => setDoorOpen(false)} />
  </section>
}

function InboundDoorSheet({ open, copy, locale, timezone, onClose }: {
  open: boolean; copy: CopyText; locale: string; timezone: string; onClose: () => void
}) {
  const cache = useQueryClient()
  const notices = useNotices()
  const [name, setName] = useState('')
  const [nameError, setNameError] = useState('')
  const [created, setCreated] = useState<CreatedDoor | null>(null)
  const [removing, setRemoving] = useState<InboundDoor | null>(null)
  const doors = useQuery({ queryKey: DOORS_KEY, queryFn: forYouApi.doors, enabled: open })

  // The key must not linger once the sheet is closed.
  useEffect(() => {
    if (!open) { setName(''); setNameError(''); setCreated(null) }
  }, [open])

  const create = useMutation({
    mutationFn: (doorName: string) => forYouApi.createDoor(doorName),
    onSuccess: (door) => {
      setCreated(door)
      setName('')
      void cache.invalidateQueries({ queryKey: DOORS_KEY })
    },
    onError: (error) => notices.error(error, copy.createError),
  })
  const remove = useMutation({
    mutationFn: (door: InboundDoor) => forYouApi.removeDoor(door.id),
    onSuccess: (_result, door) => {
      setRemoving(null)
      if (created?.source.id === door.id) setCreated(null)
      void cache.invalidateQueries({ queryKey: DOORS_KEY })
      notices.success(copy.removed, door.name)
    },
    onError: (error) => notices.error(error, copy.removeError),
  })
  const submit = (event: FormEvent) => {
    event.preventDefault()
    const doorName = name.trim()
    if (!doorName) { setNameError(copy.doorNameMissing); return }
    if (!create.isPending) create.mutate(doorName)
  }
  const copyValue = async (value: string) => {
    try {
      await navigator.clipboard.writeText(value)
      notices.success(copy.copied)
    } catch {
      notices.notify({ kind: 'error', title: copy.copyFailed, body: copy.copyFailedBody })
    }
  }
  const existing = (doors.data?.sources ?? []).filter((door) => door.id !== created?.source.id)

  return <>
    <ManagementSheet
      open={open}
      title={copy.doorTitle}
      description={copy.doorDescription}
      closeLabel={copy.close}
      onClose={onClose}
      busy={create.isPending}
      actions={created
        ? <><Button onClick={() => setCreated(null)}>{copy.another}</Button><Button variant="primary" onClick={onClose}>{copy.done}</Button></>
        : <><Button onClick={onClose} disabled={create.isPending}>{copy.cancel}</Button><Button variant="primary" type="submit" form="inbound-door-form" loading={create.isPending}>{copy.create}</Button></>}
    >
      <div className="management-form">
        {created ? <div className="for-you-door-receipt" role="status">
          <div><strong>{copy.createdTitle}</strong><p>{copy.createdBody}</p></div>
          <CopyValue label={copy.address} value={created.url} copyLabel={copy.copy} onCopy={copyValue} />
          <CopyValue label={copy.key} value={created.token} copyLabel={copy.copy} onCopy={copyValue} />
          <details>
            <summary>{copy.howTitle}</summary>
            <p>{copy.howBody}</p>
            <code>{EXAMPLE_BODY}</code>
          </details>
        </div> : <form id="inbound-door-form" onSubmit={submit}>
          <Field label={copy.doorName} hint={copy.doorNameHint} error={nameError || undefined}>
            <Input value={name} maxLength={60} placeholder={copy.doorNamePlaceholder} autoComplete="off"
              onChange={(event) => { setName(event.target.value); setNameError('') }} />
          </Field>
        </form>}
        {existing.length > 0 && <section className="for-you-doors" aria-labelledby="inbound-doors-title">
          <h3 id="inbound-doors-title">{copy.existing}</h3>
          <ul>
            {existing.map((door) => <li key={door.id}>
              <span>
                <strong>{door.name}</strong>
                <small>{door.last_used_at
                  ? copy.lastUsed.replace('{date}', formatInTimeZone(serverTime(door.last_used_at), locale, timezone, { dateStyle: 'medium', timeStyle: 'short' }))
                  : copy.neverUsed}</small>
              </span>
              <Button size="sm" variant="ghost" leadingIcon={<Trash2 />} onClick={() => setRemoving(door)}>{copy.remove}</Button>
            </li>)}
          </ul>
        </section>}
      </div>
    </ManagementSheet>
    <ConfirmDialog
      open={Boolean(removing)}
      title={copy.removeTitle.replace('{name}', removing?.name ?? '')}
      message={copy.removeBody}
      confirmLabel={copy.remove}
      cancelLabel={copy.cancel}
      destructive
      busy={remove.isPending}
      onConfirm={() => removing && remove.mutate(removing)}
      onCancel={() => setRemoving(null)}
    />
  </>
}

function CopyValue({ label, value, copyLabel, onCopy }: { label: string; value: string; copyLabel: string; onCopy: (value: string) => void }) {
  return <Field label={label}>
    <div className="final-copy-value">
      <code>{value}</code>
      <Button size="sm" leadingIcon={<Copy />} onClick={() => onCopy(value)}>{copyLabel}</Button>
    </div>
  </Field>
}

/**
 * What still waits for a yes or no and was asked in a conversation, oldest
 * first. What the Selu asks on its own is left out: that is
 * on a card, and the card is under "For you" already.
 */
export function askedInConversations(approvals: WaitingApproval[] | undefined): WaitingApproval[] {
  return (approvals ?? []).filter((approval) => approval.status === 'pending' && approval.mode !== 'proactive' && !approval.card_id)
    .sort((left, right) => serverTime(left.created_at).localeCompare(serverTime(right.created_at)) || left.id.localeCompare(right.id))
}

/** The line that says where a question was asked: the Selu chat, the conversation by its title, or just "a conversation". */
export function whereAsked(
  approval: Pick<WaitingApproval, 'conversation_title'>,
  inSeluChat: boolean,
  copy: { askedInSeluChat: string; askedInConversation: string; askedInNamed: string },
): string {
  if (inSeluChat) return copy.askedInSeluChat
  const title = approval.conversation_title?.trim()
  return title ? copy.askedInNamed.replace('{title}', title) : copy.askedInConversation
}

/** The server writes these times as UTC without a zone ("2026-12-14 09:30:00"). */
export function serverTime(value: string) {
  return /[zZ]|[+-]\d\d:\d\d$/.test(value) ? value : `${value.replace(' ', 'T')}Z`
}
