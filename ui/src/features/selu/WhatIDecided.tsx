import { useEffect, useState, type FormEvent } from 'react'
import { useInfiniteQuery, useMutation, useQueryClient } from '@tanstack/react-query'
import { MessageCircleQuestion } from 'lucide-react'
import { ApiError } from '../../api'
import { defineTranslations, useLanguage, useTranslations } from '../../i18n'
import { useNotices } from '../../notices'
import { Button, Field, Input, StatusBadge } from '../../shared/ui'
import { ManagementSheet } from '../management/Management'
import { DECISIONS_KEY, decisionsApi, type Decision, type LessonDraft, type Outcome, type Said, type Show } from './decisionsApi'
import { RULES_KEY, rulesApi } from './rulesApi'

const messages = defineTranslations({
  title: 'What I decided lately',
  description: 'What came in during the last {days} days and what I did with it. If I got one wrong, tell me: that is how I learn what matters to you.',
  showAll: 'Everything', showNotTold: 'Not told', showTold: 'Told', showLabel: 'Which ones to show',
  told: 'Told you', in_summary: 'In a summary', kept: 'Kept for your summary', not_told: 'Not told', looking: 'Still looking',
  empty: 'Nothing came in yet', emptyBody: 'As soon as something arrives in what I watch, you can see here what I did with it.',
  emptyFiltered: 'Nothing here', emptyFilteredBody: 'Nothing of this kind in the last {days} days.',
  loadError: 'Couldn’t load this.', retry: 'Try again', more: 'Show more',
  shouldHaveTold: 'You should have told me', notNeeded: 'I didn’t need this',
  saidShould: 'You said: I should have told you', saidNot: 'You said: you didn’t need this',
  sheetShould: 'I should have told you this', sheetNot: 'You didn’t need this',
  decided: 'What I did', words: 'Want to add a few words?', wordsHint: 'For example why it matters to you. You can leave this empty.',
  tellNow: 'Bring it up now as well', tellNowHint: 'I put it under For you and into our conversation.',
  next: 'Continue', cancel: 'Cancel', close: 'Close',
  lessonTitle: 'What I take from that', lessonIntro: 'From now on I would keep this in mind for everything that comes in, not only for this one. Change the words if I got it wrong.',
  lessonOwn: 'I couldn’t put it in better words myself this time, so here is a start. Change it until it says what you mean.',
  lesson: 'In one sentence', lessonRequired: 'Write a sentence, or choose not to keep anything.',
  keep: 'Keep this', dontKeep: 'Don’t keep anything',
  kept_done: 'Kept. You’ll find it under “What you want to hear about”.', broughtUp: 'It’s under For you now.',
  sayError: 'That didn’t work. Try again?', keepError: 'Couldn’t keep that. Try again?', tellError: 'Couldn’t bring it up. You can try again from the list.',
}, {
  title: 'Was ich zuletzt entschieden habe',
  description: 'Was in den letzten {days} Tagen angekommen ist und was ich damit gemacht habe. Wenn ich falsch lag, sag es mir: So lerne ich, was dir wichtig ist.',
  showAll: 'Alles', showNotTold: 'Nicht gesagt', showTold: 'Gesagt', showLabel: 'Was angezeigt wird',
  told: 'Dir gesagt', in_summary: 'In einer Zusammenfassung', kept: 'Für die Zusammenfassung aufgehoben', not_told: 'Nicht gesagt', looking: 'Sehe ich mir noch an',
  empty: 'Noch ist nichts angekommen', emptyBody: 'Sobald etwas dort ankommt, worauf ich achte, siehst du hier, was ich damit gemacht habe.',
  emptyFiltered: 'Hier ist nichts', emptyFilteredBody: 'Nichts davon in den letzten {days} Tagen.',
  loadError: 'Das konnte nicht geladen werden.', retry: 'Noch einmal versuchen', more: 'Mehr anzeigen',
  shouldHaveTold: 'Das hättest du mir sagen sollen', notNeeded: 'Das brauchte ich nicht',
  saidShould: 'Du hast gesagt: Das hätte ich dir sagen sollen', saidNot: 'Du hast gesagt: Das brauchtest du nicht',
  sheetShould: 'Das hätte ich dir sagen sollen', sheetNot: 'Das brauchtest du nicht',
  decided: 'Was ich gemacht habe', words: 'Magst du ein paar Worte dazu sagen?', wordsHint: 'Zum Beispiel, warum es dir wichtig ist. Du kannst das auch leer lassen.',
  tellNow: 'Bring es jetzt auch gleich zur Sprache', tellNowHint: 'Ich lege es unter Für dich und in unsere Unterhaltung.',
  next: 'Weiter', cancel: 'Abbrechen', close: 'Schließen',
  lessonTitle: 'Was ich daraus mitnehme', lessonIntro: 'Das würde ich von jetzt an bei allem beachten, was ankommt, nicht nur bei diesem einen. Ändere die Worte, wenn ich danebenliege.',
  lessonOwn: 'Besser konnte ich es diesmal nicht selbst sagen, deshalb hier ein Anfang. Ändere ihn, bis er sagt, was du meinst.',
  lesson: 'In einem Satz', lessonRequired: 'Schreib einen Satz, oder entscheide dich, nichts zu behalten.',
  keep: 'Das behalten', dontKeep: 'Nichts behalten',
  kept_done: 'Behalten. Du findest es unter „Worüber du etwas hören möchtest“.', broughtUp: 'Es steht jetzt unter Für dich.',
  sayError: 'Das hat nicht geklappt. Noch einmal versuchen?', keepError: 'Das konnte nicht behalten werden. Noch einmal versuchen?', tellError: 'Das konnte nicht zur Sprache gebracht werden. Du kannst es in der Liste noch einmal versuchen.',
})
type Copy = Record<keyof typeof messages.en, string>

const SHOWS: Show[] = ['all', 'not_told', 'told']
const KNOWN: Outcome[] = ['told', 'in_summary', 'kept', 'not_told', 'looking']

/** The words and the colour for what became of a thing; an outcome this app does not know yet reads as "not told". */
export function outcomeBadge(copy: Pick<Copy, 'told' | 'in_summary' | 'kept' | 'not_told' | 'looking'>, outcome: Outcome): { label: string; tone: 'success' | 'info' | 'neutral' } {
  const known = (KNOWN.includes(outcome) ? outcome : 'not_told') as keyof typeof copy
  return { label: copy[known], tone: known === 'told' || known === 'in_summary' ? 'success' : known === 'looking' ? 'info' : 'neutral' }
}

/** What the person can say about a decision: about something they were told, that they did not need it; about anything else, that they should have been told. Nothing while it is still being looked at. */
export function whatCanBeSaid(decision: Pick<Decision, 'outcome'>): Said | null {
  if (decision.outcome === 'looking') return null
  return decision.outcome === 'told' || decision.outcome === 'in_summary' ? 'not_needed' : 'should_have_told'
}

/** Where it came from and when, on one line; parts that are not known are left out. */
export function decisionLine(decision: Pick<Decision, 'from' | 'what' | 'came_at'>, language: string): string {
  // The server's times carry no zone and are UTC.
  const date = new Date(/[zZ]|[+-]\d\d:\d\d$/.test(decision.came_at) ? decision.came_at : `${decision.came_at.replace(' ', 'T')}Z`)
  const when = Number.isNaN(date.valueOf()) ? '' : new Intl.DateTimeFormat(language, { dateStyle: 'medium', timeStyle: 'short' }).format(date)
  return [decision.what, decision.from, when].filter(Boolean).join(' · ')
}

/** "What I decided lately": what came in, what became of it and why, with a way to say it was wrong. */
export function WhatIDecided() {
  const copy = useTranslations(messages)
  const language = useLanguage()
  const [show, setShow] = useState<Show>('all')
  const [teaching, setTeaching] = useState<Decision | null>(null)
  const pages = useInfiniteQuery({
    queryKey: [...DECISIONS_KEY, show],
    queryFn: ({ pageParam }) => decisionsApi.list(show, pageParam),
    initialPageParam: null as string | null,
    getNextPageParam: (last) => last.next_before,
  })
  const decisions = pages.data?.pages.flatMap((page) => page.decisions) ?? []
  const days = String(pages.data?.pages[0]?.shown_days ?? 14)
  const showLabel = (value: Show) => value === 'all' ? copy.showAll : value === 'told' ? copy.showTold : copy.showNotTold

  return <section className="know-group" aria-labelledby="decide-decided" aria-busy={pages.isPending || undefined}>
    <h3 id="decide-decided">{copy.title}</h3>
    <p className="know-group-description">{copy.description.replace('{days}', days)}</p>
    <div className="decide-show" role="group" aria-label={copy.showLabel}>
      {SHOWS.map((value) => <button type="button" key={value} className="decide-show-option" aria-pressed={show === value} onClick={() => setShow(value)}>{showLabel(value)}</button>)}
    </div>
    {pages.isError && !pages.data && <p className="activity-note" role="status">
      {copy.loadError} <button type="button" className="activity-retry" onClick={() => void pages.refetch()}>{copy.retry}</button>
    </p>}
    {pages.isSuccess && decisions.length === 0 && <div className="activity-empty">
      <strong>{show === 'all' ? copy.empty : copy.emptyFiltered}</strong>
      <p>{show === 'all' ? copy.emptyBody : copy.emptyFilteredBody.replace('{days}', days)}</p>
    </div>}
    {decisions.length > 0 && <div className="about-facts">{decisions.map((decision) => {
      const badge = outcomeBadge(copy, decision.outcome), can = whatCanBeSaid(decision)
      return <article className="about-fact" key={decision.id}>
        <div>
          <StatusBadge tone={badge.tone}>{badge.label}</StatusBadge>
          <p>{decision.title}</p>
          <p className="decide-holds-to">{decision.reason}</p>
          <small>{decisionLine(decision, language)}</small>
          {(decision.said === 'should_have_told' || decision.said === 'not_needed') && <small className="decide-said">{decision.said === 'should_have_told' ? copy.saidShould : copy.saidNot}</small>}
        </div>
        {can && <div className="about-fact-actions">
          <Button size="sm" variant="ghost" leadingIcon={<MessageCircleQuestion />} onClick={() => setTeaching(decision)}>{can === 'should_have_told' ? copy.shouldHaveTold : copy.notNeeded}</Button>
        </div>}
      </article>
    })}</div>}
    {pages.hasNextPage && <div><Button size="sm" variant="ghost" loading={pages.isFetchingNextPage} onClick={() => void pages.fetchNextPage()}>{copy.more}</Button></div>}
    <TeachSheet decision={teaching} copy={copy} onClose={() => setTeaching(null)} />
  </section>
}

/** Two steps: say it was wrong (with a few words, and whether to bring it up now), then accept or reword what the Selu takes from it. */
function TeachSheet({ decision, copy, onClose }: { decision: Decision | null; copy: Copy; onClose: () => void }) {
  const notices = useNotices()
  const cache = useQueryClient()
  const [words, setWords] = useState(''), [tellNow, setTellNow] = useState(true)
  const [draft, setDraft] = useState<LessonDraft | null>(null), [lesson, setLesson] = useState('')
  const [failure, setFailure] = useState(''), [missing, setMissing] = useState(false)
  const said = decision ? whatCanBeSaid(decision) : null
  const offersTelling = said === 'should_have_told' && !!decision?.can_tell_now
  useEffect(() => { if (decision) { setWords(''); setTellNow(true); setDraft(null); setLesson(''); setFailure(''); setMissing(false) } }, [decision])
  const refresh = () => void cache.invalidateQueries({ queryKey: DECISIONS_KEY })
  const explain = (error: unknown, fallback: string) => (error instanceof ApiError && error.explanation) || fallback

  const bringUp = useMutation({
    mutationFn: decisionsApi.tellNow,
    onSuccess: () => { refresh(); void cache.invalidateQueries({ queryKey: ['cards'] }); notices.success(copy.broughtUp) },
    // Told in the meantime: that is what was wanted.
    onError: (error) => { if (error instanceof ApiError && error.code === 'decision.already_told') refresh(); else notices.error(error, copy.tellError) },
  })
  const say = useMutation({
    mutationFn: (input: { id: string; said: Said; words: string }) => decisionsApi.say(input.id, input.said, input.words),
    onSuccess: (result, input) => { setDraft(result); setLesson(result.text); setFailure(''); refresh(); if (offersTelling && tellNow) bringUp.mutate(input.id) },
    onError: (error) => setFailure(explain(error, copy.sayError)),
  })
  const keep = useMutation({
    mutationFn: rulesApi.add,
    onSuccess: () => { void cache.invalidateQueries({ queryKey: RULES_KEY }); notices.success(copy.kept_done); onClose() },
    onError: (error) => setFailure(explain(error, copy.keepError)),
  })
  const busy = say.isPending || keep.isPending

  const submit = (event: FormEvent) => {
    event.preventDefault()
    if (!decision || !said) return
    if (!draft) { say.mutate({ id: decision.id, said, words }); return }
    const text = lesson.trim()
    if (!text) { setMissing(true); return }
    keep.mutate({ effect: draft.effect, text })
  }

  return <ManagementSheet open={decision !== null} title={draft ? copy.lessonTitle : said === 'not_needed' ? copy.sheetNot : copy.sheetShould} closeLabel={copy.close} onClose={onClose} busy={busy}
    actions={draft
      ? <><Button onClick={onClose} disabled={busy}>{copy.dontKeep}</Button><Button variant="primary" loading={keep.isPending} type="submit" form="decide-teach-form">{copy.keep}</Button></>
      : <><Button onClick={onClose} disabled={busy}>{copy.cancel}</Button><Button variant="primary" loading={say.isPending} type="submit" form="decide-teach-form">{copy.next}</Button></>}>
    {decision && <form id="decide-teach-form" className="management-form" onSubmit={submit}>
      {failure && !busy && <div className="management-inline-error" role="alert">{failure}</div>}
      {!draft && <>
        <div className="decide-thing">
          <strong>{decision.title}</strong>
          <span>{copy.decided}: {decision.reason}</span>
        </div>
        <Field label={copy.words} hint={copy.wordsHint}><Input autoFocus value={words} maxLength={300} onChange={(event) => setWords(event.target.value)} /></Field>
        {offersTelling && <div className="management-choice-list">
          <label className="management-choice"><input type="checkbox" checked={tellNow} onChange={(event) => setTellNow(event.target.checked)} /><span>{copy.tellNow}<small>{copy.tellNowHint}</small></span></label>
        </div>}
      </>}
      {draft && <>
        <p className="know-group-description" role="status">{draft.worded_by_selu ? copy.lessonIntro : copy.lessonOwn}</p>
        <Field label={copy.lesson} error={missing ? copy.lessonRequired : ''}><Input autoFocus value={lesson} maxLength={300} onChange={(event) => { setLesson(event.target.value); setMissing(false) }} /></Field>
      </>}
    </form>}
  </ManagementSheet>
}
