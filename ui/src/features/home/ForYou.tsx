import { useEffect, useState, type FormEvent } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Check, Copy, DoorOpen, Reply, Sparkles, Trash2, X } from 'lucide-react'
import ReactMarkdown from 'react-markdown'
import remarkGfm from 'remark-gfm'
import { defineTranslations, useLanguage, useTranslations } from '../../i18n'
import { useNotices } from '../../notices'
import { formatInTimeZone } from '../../shared/dateTime'
import { Button, ConfirmDialog, Field, Input } from '../../shared/ui'
import { ManagementSheet } from '../management/Management'
import { OPEN_CARDS_KEY, forYouApi, isOpenCard, openCardEvents, showCardEverywhere, type Card, type CreatedDoor, type InboundDoor } from './forYouApi'
import './ForYou.css'

const messages = defineTranslations(
  {
    eyebrow: 'Noticed for you',
    title: 'For you',
    empty: 'Nothing needs you right now. Selu will put it here when something does.',
    loadError: 'Couldn’t load what Selu noticed.',
    retry: 'Try again',
    why: 'Why you’re seeing this',
    gotIt: 'Got it',
    dismiss: 'Dismiss',
    reply: 'Reply',
    seen: 'Seen',
    updateError: 'Couldn’t update this',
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
  },
  {
    eyebrow: 'Für dich bemerkt',
    title: 'Für dich',
    empty: 'Gerade braucht dich nichts. Selu legt es hier ab, sobald sich das ändert.',
    loadError: 'Was Selu bemerkt hat, konnte nicht geladen werden.',
    retry: 'Erneut versuchen',
    why: 'Warum du das siehst',
    gotIt: 'Verstanden',
    dismiss: 'Ausblenden',
    reply: 'Antworten',
    seen: 'Gesehen',
    updateError: 'Das konnte nicht geändert werden',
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
  },
)

type CopyText = ReturnType<typeof useTranslations<typeof messages.en>>
export type CardCopy = Pick<CopyText, 'why' | 'gotIt' | 'seen' | 'reply' | 'dismiss' | 'updateError'>
/** The words on a card, for the places that show one outside "For you". */
export const useCardCopy = (): CardCopy => useTranslations(messages)

const DOORS_KEY = ['inbound-doors'] as const
const REMARK_PLUGINS = [remarkGfm]
const EXAMPLE_BODY = '{ "kind": "appliance.finished", "title": "The washing machine has finished" }'

/** "For you": what Selu noticed on its own, live from the events stream. */
export function ForYou({ timezone, onReply }: { timezone: string; onReply: (cardId: string) => void }) {
  const copy = useTranslations(messages)
  const language = useLanguage()
  const cache = useQueryClient()
  const notices = useNotices()
  const [doorOpen, setDoorOpen] = useState(false)
  const cards = useQuery({ queryKey: OPEN_CARDS_KEY, queryFn: forYouApi.cards })
  const cursor = cards.data?.event_cursor

  useEffect(() => {
    if (cursor === undefined) return
    const source = openCardEvents(
      cursor,
      (card) => showCardEverywhere(cache, card),
      () => void cache.invalidateQueries({ queryKey: OPEN_CARDS_KEY }),
    )
    return () => source.close()
  }, [cache, cursor])

  const setState = useMutation({
    mutationFn: ({ id, state }: { id: string; state: 'seen' | 'dismissed' }) => forYouApi.setCardState(id, state),
    onSuccess: (card) => showCardEverywhere(cache, card),
    onError: (error) => notices.error(error, copy.updateError),
  })
  const items = cards.data?.cards ?? []
  const locale = language === 'de' ? 'de-DE' : 'en-US'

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
    <div className="for-you-list" aria-live="polite" aria-busy={cards.isPending || undefined}>
      {items.map((card) => <ForYouCard
        key={card.id}
        card={card}
        copy={copy}
        time={formatInTimeZone(card.created_at, locale, timezone, { hour: 'numeric', minute: '2-digit' })}
        busy={setState.isPending && setState.variables?.id === card.id}
        onSeen={() => setState.mutate({ id: card.id, state: 'seen' })}
        onDismiss={() => setState.mutate({ id: card.id, state: 'dismissed' })}
        onReply={() => onReply(card.id)}
      />)}
      {cards.isError && items.length === 0 && <p className="for-you-quiet" role="status">
        {copy.loadError} <button type="button" className="text-link" onClick={() => void cards.refetch()}>{copy.retry}</button>
      </p>}
      {cards.isSuccess && items.length === 0 && <p className="for-you-quiet">{copy.empty}</p>}
    </div>
    <InboundDoorSheet open={doorOpen} copy={copy} locale={locale} timezone={timezone} onClose={() => setDoorOpen(false)} />
  </section>
}

/** One card: what Selu noticed, why, and what to do with it. Shown under "For you" and inline in the Selu chat. */
export function ForYouCard({ card, copy, time, busy, onSeen, onDismiss, onReply, highlighted = false }: {
  card: Card; copy: CardCopy; time: string; busy: boolean; onSeen: () => void; onDismiss: () => void; onReply?: () => void; highlighted?: boolean
}) {
  const isNew = card.status === 'pending' || card.status === 'delivered'
  const open = isOpenCard(card)
  return <article className={`for-you-card${isNew ? ' is-new' : ''}${open ? '' : ' is-closed'}${highlighted ? ' is-highlighted' : ''}`} aria-labelledby={`card-${card.id}`}>
    <span className="for-you-card-icon" aria-hidden="true"><Sparkles /></span>
    <div className="for-you-card-copy">
      <header>
        <h3 id={`card-${card.id}`}>{card.title}</h3>
        <time dateTime={card.created_at}>{time}</time>
      </header>
      <div className="for-you-card-body">
        <ReactMarkdown remarkPlugins={REMARK_PLUGINS} components={{
          a: ({ href, children }) => <a href={href} target="_blank" rel="noopener noreferrer">{children}</a>,
        }}>{card.body_md}</ReactMarkdown>
      </div>
      {card.why && <details className="for-you-card-why"><summary>{copy.why}</summary><p>{card.why}</p></details>}
      <footer>
        {isNew
          ? <Button size="sm" variant="primary" leadingIcon={<Check />} disabled={busy} onClick={onSeen}>{copy.gotIt}</Button>
          : <span className="for-you-card-seen"><Check aria-hidden="true" />{copy.seen}</span>}
        {onReply && <Button size="sm" variant="secondary" leadingIcon={<Reply />} onClick={onReply}>{copy.reply}</Button>}
        {open && <Button size="sm" variant="ghost" leadingIcon={<X />} disabled={busy} onClick={onDismiss}>{copy.dismiss}</Button>}
      </footer>
    </div>
  </article>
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

/** The server writes these times as UTC without a zone ("2026-12-14 09:30:00"). */
export function serverTime(value: string) {
  return /[zZ]|[+-]\d\d:\d\d$/.test(value) ? value : `${value.replace(' ', 'T')}Z`
}
