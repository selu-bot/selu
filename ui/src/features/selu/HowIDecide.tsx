import { useEffect, useState, type FormEvent } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Pause, Play, Plus, Trash2, Undo2, X } from 'lucide-react'
import { defineTranslations, useLanguage, useTranslations } from '../../i18n'
import { useNotices } from '../../notices'
import { Button, ConfirmDialog, Field, Input, StatusBadge } from '../../shared/ui'
import { ManagementSection, ManagementSheet } from '../management/Management'
import { ApiError } from '../../api'
import { CHOICES_KEY, LESSONS_KEY, RULES_KEY, rulesApi, type Lesson, type Rule, type RuleEffect, type StandingChoice, type Week } from './rulesApi'
import './Activity.css'
import './WhatIKnow.css'
import './HowIDecide.css'

const messages = defineTranslations({
  title: 'How I decide', description: 'What I tell you about and what I keep to myself. You can change any of it here, or just tell me in a conversation.',
  rules: 'What you want to hear about', rulesDescription: 'Things you told me, things you answered on a card, and habits I noticed.',
  noRules: 'Nothing written down yet', noRulesBody: 'Say “less like this” on something I tell you, or add what you always or never want to hear about.',
  add: 'Add', addTitle: 'What should I keep in mind?', about: 'What is it about?', aboutHint: 'In your own words, for example “mail from school” or “football results”.', required: 'Say in a few words what this is about.',
  effect: 'What should I do with it?',
  always_tell: 'Always tell me', never_tell: 'Never tell me', digest_only: 'Only in the daily summary', boost: 'More of this', damp: 'Less of this',
  sentence_always_tell: 'Always tell you: {text}', sentence_never_tell: 'Never tell you: {text}', sentence_digest_only: 'Only in the daily summary: {text}', sentence_boost: 'More of this: {text}', sentence_damp: 'Less of this: {text}', sentence_other: '{text}', sentence_own_words: '“{text}”',
  origin_stated: 'You said so', origin_feedback: 'From what you answered on a card', origin_learned: 'I noticed this myself', since: '{origin} · {date}',
  asking: 'I asked you about this', askingHint: 'Answer on the card under Today.', off: 'Switched off',
  switchOff: 'Switch off', switchOn: 'Switch on', remove: 'Remove', cancel: 'Cancel', close: 'Close', save: 'Save',
  removeTitle: 'Remove this?', removeBody: 'I will no longer follow it. If I noticed it myself, I won’t suggest it again.',
  added: 'Noted.', removed: 'Removed.', saveError: 'That didn’t work. Try again?', loadError: 'I couldn’t load this right now.', retry: 'Try again',
  week: 'The last seven days', weekDescription: 'What became of the things I told you.', weekNothing: 'I didn’t tell you anything in the last seven days.',
  told: 'Told you', opened: 'Opened', acted: 'Acted on', putAside: 'Put aside', notLookedAt: 'Not looked at', useful: 'Marked useful', lessLikeThis: 'Less like this',
  lessons: 'What I learned about working with you', lessonsDescription: 'Small lessons I draw from our conversations so I get things right next time.', lessonsFrom: 'Drawn from {count} of your requests.',
  noLessons: 'No lessons yet', noLessonsBody: 'They appear after we have worked together for a while.',
  following: 'I follow this', notSure: 'Not sure yet', paused: 'Paused', pause: 'Pause', follow: 'Follow this', wrong: 'That’s wrong',
  choices: 'What I do without asking', choicesDescription: 'You told me to just do these. Take one back and I ask again next time.',
  noChoices: 'Nothing yet', noChoicesBody: 'When you have said yes to the same thing a few times, I ask whether I should just do it.',
  choiceSince: '{skill} · since {date}', choiceSinceOnly: 'Since {date}', askAgain: 'Ask me again', askingAgain: 'I’ll ask again next time.',
  forgetAll: 'Forget all lessons', forgetTitle: 'Forget all lessons?', forgetBody: 'I start learning from scratch. What I know about you stays.', forgotten: 'All lessons forgotten.',
}, {
  title: 'Wie ich entscheide', description: 'Wovon ich dir erzähle und was ich für mich behalte. Du kannst alles hier ändern – oder es mir einfach im Gespräch sagen.',
  rules: 'Wovon du hören möchtest', rulesDescription: 'Was du mir gesagt hast, was du auf einer Karte geantwortet hast und Gewohnheiten, die mir aufgefallen sind.',
  noRules: 'Noch nichts notiert', noRulesBody: 'Sag „weniger davon“ bei etwas, das ich dir erzähle, oder füge hinzu, wovon du immer oder nie hören möchtest.',
  add: 'Hinzufügen', addTitle: 'Was soll ich mir merken?', about: 'Worum geht es?', aboutHint: 'In deinen Worten, zum Beispiel „Mails von der Schule“ oder „Fußballergebnisse“.', required: 'Sag in ein paar Worten, worum es geht.',
  effect: 'Was soll ich damit tun?',
  always_tell: 'Immer Bescheid sagen', never_tell: 'Nie Bescheid sagen', digest_only: 'Nur in der täglichen Zusammenfassung', boost: 'Mehr davon', damp: 'Weniger davon',
  sentence_always_tell: 'Immer Bescheid sagen: {text}', sentence_never_tell: 'Nie Bescheid sagen: {text}', sentence_digest_only: 'Nur in der täglichen Zusammenfassung: {text}', sentence_boost: 'Mehr davon: {text}', sentence_damp: 'Weniger davon: {text}', sentence_other: '{text}', sentence_own_words: '„{text}“',
  origin_stated: 'Das hast du gesagt', origin_feedback: 'Aus deiner Antwort auf einer Karte', origin_learned: 'Das ist mir selbst aufgefallen', since: '{origin} · {date}',
  asking: 'Dazu habe ich dich gefragt', askingHint: 'Antworte auf der Karte unter Heute.', off: 'Ausgeschaltet',
  switchOff: 'Ausschalten', switchOn: 'Einschalten', remove: 'Entfernen', cancel: 'Abbrechen', close: 'Schließen', save: 'Speichern',
  removeTitle: 'Das entfernen?', removeBody: 'Ich halte mich nicht mehr daran. Wenn es mir selbst aufgefallen war, schlage ich es nicht noch einmal vor.',
  added: 'Notiert.', removed: 'Entfernt.', saveError: 'Das hat nicht geklappt. Noch einmal versuchen?', loadError: 'Das konnte ich gerade nicht laden.', retry: 'Noch einmal versuchen',
  week: 'Die letzten sieben Tage', weekDescription: 'Was aus dem geworden ist, das ich dir erzählt habe.', weekNothing: 'In den letzten sieben Tagen habe ich dir nichts erzählt.',
  told: 'Erzählt', opened: 'Geöffnet', acted: 'Etwas damit gemacht', putAside: 'Weggelegt', notLookedAt: 'Nicht angesehen', useful: 'Als nützlich markiert', lessLikeThis: 'Weniger davon',
  lessons: 'Was ich über die Arbeit mit dir gelernt habe', lessonsDescription: 'Kleine Lektionen aus unseren Gesprächen, damit ich es beim nächsten Mal richtig mache.', lessonsFrom: 'Aus {count} deiner Anfragen gezogen.',
  noLessons: 'Noch keine Lektionen', noLessonsBody: 'Sie erscheinen, wenn wir eine Weile zusammengearbeitet haben.',
  following: 'Daran halte ich mich', notSure: 'Noch nicht sicher', paused: 'Pausiert', pause: 'Pausieren', follow: 'Daran halten', wrong: 'Das stimmt nicht',
  choices: 'Was ich ohne Nachfrage mache', choicesDescription: 'Das hast du mir erlaubt, einfach zu machen. Nimm etwas zurück, und ich frage beim nächsten Mal wieder.',
  noChoices: 'Noch nichts', noChoicesBody: 'Wenn du ein paar Mal Ja zu derselben Sache gesagt hast, frage ich, ob ich sie einfach machen soll.',
  choiceSince: '{skill} · seit {date}', choiceSinceOnly: 'Seit {date}', askAgain: 'Wieder nachfragen', askingAgain: 'Ich frage beim nächsten Mal wieder.',
  forgetAll: 'Alle Lektionen vergessen', forgetTitle: 'Alle Lektionen vergessen?', forgetBody: 'Ich fange von vorn an zu lernen. Was ich über dich weiß, bleibt.', forgotten: 'Alle Lektionen vergessen.',
})

type Copy = { [K in keyof typeof messages.en]: string }
export const EFFECTS: RuleEffect[] = ['always_tell', 'never_tell', 'digest_only', 'boost', 'damp']
const isEffect = (value: string): value is RuleEffect => (EFFECTS as string[]).includes(value)

/** The line under a standing choice: the skill it belongs to, when it is still there, and since when. */
export function choiceLine(copy: Pick<Copy, 'choiceSince' | 'choiceSinceOnly'>, choice: Pick<StandingChoice, 'skill'>, date: string): string {
  if (!date) return choice.skill ?? ''
  return choice.skill ? copy.choiceSince.replace('{skill}', choice.skill).replace('{date}', date) : copy.choiceSinceOnly.replace('{date}', date)
}

/** A rule as one sentence. An effect this version does not know shows the words alone. */
export function ruleSentence(copy: Pick<Copy, `sentence_${RuleEffect}` | 'sentence_other'>, rule: Pick<Rule, 'effect' | 'text'>): string {
  return (isEffect(rule.effect) ? copy[`sentence_${rule.effect}`] : copy.sentence_other).replace('{text}', rule.text)
}

/**
 * The rules in the order they are shown: the one the Selu is asking about
 * first, then what applies, then what is switched off. A state this version
 * does not know is left out rather than shown as if it applied.
 */
/**
 * A rule that says what it matches: the person's own words, and under them what it holds to, as the server wrote it.
 * A rule in words only has no second line.
 */
export function ruleLines(copy: Pick<Copy, `sentence_${RuleEffect}` | 'sentence_other' | 'sentence_own_words'>, rule: Pick<Rule, 'effect' | 'text' | 'match'>): { words: string; holdsTo: string | null } {
  const holdsTo = rule.match?.summary.trim() || null
  return holdsTo ? { words: copy.sentence_own_words.replace('{text}', rule.text), holdsTo } : { words: ruleSentence(copy, rule), holdsTo: null }
}

export function ruleGroups(rules: Rule[]): { asking: Rule[]; on: Rule[]; off: Rule[] } {
  return { asking: rules.filter((rule) => rule.state === 'proposed'), on: rules.filter((rule) => rule.state === 'active'), off: rules.filter((rule) => rule.state === 'off') }
}

/** The week as labelled numbers; the two marks only when someone used them. */
export function weekNumbers(copy: Pick<Copy, 'told' | 'opened' | 'acted' | 'putAside' | 'notLookedAt' | 'useful' | 'lessLikeThis'>, week: Week): { label: string; value: number }[] {
  if (week.told <= 0) return []
  const lines = [
    { label: copy.told, value: week.told }, { label: copy.opened, value: week.opened }, { label: copy.acted, value: week.acted },
    { label: copy.putAside, value: week.put_aside }, { label: copy.notLookedAt, value: week.not_looked_at },
  ]
  if (week.useful > 0) lines.push({ label: copy.useful, value: week.useful })
  if (week.less_like_this > 0) lines.push({ label: copy.lessLikeThis, value: week.less_like_this })
  return lines
}

/** "How I decide": the rules about what to tell, the week in numbers, and the lessons. */
export function HowIDecide() {
  const copy = useTranslations(messages)
  const language = useLanguage()
  const notices = useNotices()
  const cache = useQueryClient()
  const rules = useQuery({ queryKey: RULES_KEY, queryFn: rulesApi.list })
  const lessons = useQuery({ queryKey: LESSONS_KEY, queryFn: rulesApi.lessons })
  const choices = useQuery({ queryKey: CHOICES_KEY, queryFn: rulesApi.choices })
  const [adding, setAdding] = useState(false)
  const [removing, setRemoving] = useState<string | null>(null)
  const [forgetting, setForgetting] = useState(false)

  const refreshRules = () => cache.invalidateQueries({ queryKey: RULES_KEY })
  const refreshLessons = () => cache.invalidateQueries({ queryKey: LESSONS_KEY })
  const failed = (error: unknown) => notices.error(error, copy.saveError)
  const add = useMutation({ mutationFn: (input: { effect: RuleEffect; text: string }) => rulesApi.add(input.effect, input.text), onSuccess: () => { setAdding(false); void refreshRules(); notices.success(copy.added) }, onError: failed })
  const flip = useMutation({ mutationFn: (input: { id: string; on: boolean }) => rulesApi.switch(input.id, input.on), onSuccess: () => void refreshRules(), onError: failed })
  const remove = useMutation({ mutationFn: rulesApi.remove, onSuccess: () => { setRemoving(null); void refreshRules(); notices.success(copy.removed) }, onError: failed })
  const refreshChoices = () => cache.invalidateQueries({ queryKey: CHOICES_KEY })
  const withdraw = useMutation({
    mutationFn: rulesApi.withdrawChoice,
    onSuccess: () => { void refreshChoices(); notices.info(copy.askingAgain) },
    // Taken back somewhere else in the meantime: the list just reads again.
    onError: (error) => { if (error instanceof ApiError && error.status === 404) void refreshChoices(); else failed(error) },
  })
  const act = useMutation({ mutationFn: (input: { id: string; action: 'pause' | 'activate' | 'reject' }) => rulesApi.lesson(input.id, input.action), onSuccess: () => void refreshLessons(), onError: failed })
  const forget = useMutation({ mutationFn: rulesApi.forgetLessons, onSuccess: () => { setForgetting(false); void refreshLessons(); notices.success(copy.forgotten) }, onError: failed })

  const groups = ruleGroups(rules.data?.rules ?? [])
  const shown = [...groups.asking, ...groups.on, ...groups.off]
  const numbers = rules.data ? weekNumbers(copy, rules.data.week) : []
  const learned = lessons.data?.lessons ?? []
  const origin = (rule: Rule) => {
    const words = rule.origin === 'stated' ? copy.origin_stated : rule.origin === 'feedback' ? copy.origin_feedback : rule.origin === 'learned' ? copy.origin_learned : ''
    const date = formatDate(rule.created_at, language)
    return words && date ? copy.since.replace('{origin}', words).replace('{date}', date) : words || date
  }
  const retry = (query: { refetch: () => unknown }) => <p className="activity-note" role="status">
    {copy.loadError} <button type="button" className="activity-retry" onClick={() => void query.refetch()}>{copy.retry}</button>
  </p>

  return <>
    <ManagementSection title={copy.title} description={copy.description} actions={<Button size="sm" leadingIcon={<Plus />} onClick={() => setAdding(true)}>{copy.add}</Button>}>
      <div className="know-groups">
        <section className="know-group" aria-labelledby="decide-rules" aria-busy={rules.isPending || undefined}>
          <h3 id="decide-rules">{copy.rules}</h3>
          <p className="know-group-description">{copy.rulesDescription}</p>
          {rules.isError && !rules.data && retry(rules)}
          {rules.isSuccess && shown.length === 0 && <div className="activity-empty"><strong>{copy.noRules}</strong><p>{copy.noRulesBody}</p></div>}
          {shown.length > 0 && <div className="about-facts">{shown.map((rule) => <article className={rule.state === 'off' ? 'about-fact decide-off' : 'about-fact'} key={rule.id}>
            <div>
              {rule.state === 'proposed' && <StatusBadge tone="info">{copy.asking}</StatusBadge>}
              {rule.state === 'off' && <StatusBadge tone="neutral">{copy.off}</StatusBadge>}
              <p>{ruleLines(copy, rule).words}</p>
              {ruleLines(copy, rule).holdsTo && <p className="decide-holds-to">{ruleLines(copy, rule).holdsTo}</p>}
              <small>{rule.state === 'proposed' ? copy.askingHint : origin(rule)}</small>
            </div>
            {rule.state !== 'proposed' && <div className="about-fact-actions">
              <Button size="sm" variant="ghost" disabled={flip.isPending} loading={flip.isPending && flip.variables?.id === rule.id} leadingIcon={rule.state === 'off' ? <Play /> : <Pause />} onClick={() => flip.mutate({ id: rule.id, on: rule.state === 'off' })}>{rule.state === 'off' ? copy.switchOn : copy.switchOff}</Button>
              <Button size="sm" variant="ghost" leadingIcon={<Trash2 />} onClick={() => setRemoving(rule.id)}>{copy.remove}</Button>
            </div>}
          </article>)}</div>}
        </section>

        <section className="know-group" aria-labelledby="decide-choices" aria-busy={choices.isPending || undefined}>
          <h3 id="decide-choices">{copy.choices}</h3>
          <p className="know-group-description">{copy.choicesDescription}</p>
          {choices.isError && !choices.data && retry(choices)}
          {choices.isSuccess && choices.data.choices.length === 0 && <div className="activity-empty"><strong>{copy.noChoices}</strong><p>{copy.noChoicesBody}</p></div>}
          {choices.data && choices.data.choices.length > 0 && <div className="about-facts">{choices.data.choices.map((choice) => <article className="about-fact" key={choice.id}>
            <div>
              <p>{choice.what}</p>
              <small>{choiceLine(copy, choice, formatDate(choice.since, language))}</small>
            </div>
            <div className="about-fact-actions">
              <Button size="sm" variant="ghost" disabled={withdraw.isPending} loading={withdraw.isPending && withdraw.variables === choice.id} leadingIcon={<Undo2 />} onClick={() => withdraw.mutate(choice.id)}>{copy.askAgain}</Button>
            </div>
          </article>)}</div>}
        </section>

        {rules.data && <section className="know-group" aria-labelledby="decide-week">
          <h3 id="decide-week">{copy.week}</h3>
          <p className="know-group-description">{numbers.length > 0 ? copy.weekDescription : copy.weekNothing}</p>
          {numbers.length > 0 && <dl className="decide-week">{numbers.map((line) => <div key={line.label}><dt>{line.label}</dt><dd>{new Intl.NumberFormat(language).format(line.value)}</dd></div>)}</dl>}
        </section>}

        <section className="know-group" aria-labelledby="decide-lessons" aria-busy={lessons.isPending || undefined}>
          <h3 id="decide-lessons">{copy.lessons}</h3>
          <p className="know-group-description">{copy.lessonsDescription}{lessons.data && lessons.data.turns_looked_at > 0 ? ` ${copy.lessonsFrom.replace('{count}', new Intl.NumberFormat(language).format(lessons.data.turns_looked_at))}` : ''}</p>
          {lessons.isError && !lessons.data && retry(lessons)}
          {lessons.isSuccess && learned.length === 0 && <div className="activity-empty"><strong>{copy.noLessons}</strong><p>{copy.noLessonsBody}</p></div>}
          {learned.length > 0 && <>
            <div className="about-facts">{learned.map((lesson) => <article className={lesson.status === 'paused' ? 'about-fact decide-off' : 'about-fact'} key={lesson.id}>
              <div>
                <StatusBadge tone={lesson.status === 'active' ? 'success' : 'neutral'}>{lessonStatus(copy, lesson)}</StatusBadge>
                <p>{lesson.text}</p>
              </div>
              <div className="about-fact-actions">
                {lesson.status === 'active'
                  ? <Button size="sm" variant="ghost" disabled={act.isPending} leadingIcon={<Pause />} onClick={() => act.mutate({ id: lesson.id, action: 'pause' })}>{copy.pause}</Button>
                  : <Button size="sm" variant="ghost" disabled={act.isPending} leadingIcon={<Play />} onClick={() => act.mutate({ id: lesson.id, action: 'activate' })}>{copy.follow}</Button>}
                <Button size="sm" variant="ghost" disabled={act.isPending} leadingIcon={<X />} onClick={() => act.mutate({ id: lesson.id, action: 'reject' })}>{copy.wrong}</Button>
              </div>
            </article>)}</div>
            <div><Button size="sm" variant="ghost" leadingIcon={<Trash2 />} onClick={() => setForgetting(true)}>{copy.forgetAll}</Button></div>
          </>}
        </section>
      </div>
    </ManagementSection>
    <RuleSheet open={adding} copy={copy} busy={add.isPending} onClose={() => setAdding(false)} onSave={(input) => add.mutate(input)} />
    <ConfirmDialog open={removing !== null} title={copy.removeTitle} message={copy.removeBody} confirmLabel={copy.remove} cancelLabel={copy.cancel} destructive busy={remove.isPending} onCancel={() => setRemoving(null)} onConfirm={() => removing && remove.mutate(removing)} />
    <ConfirmDialog open={forgetting} title={copy.forgetTitle} message={copy.forgetBody} confirmLabel={copy.forgetAll} cancelLabel={copy.cancel} destructive busy={forget.isPending} onCancel={() => setForgetting(false)} onConfirm={() => forget.mutate()} />
  </>
}

function lessonStatus(copy: Copy, lesson: Lesson) { return lesson.status === 'active' ? copy.following : lesson.status === 'paused' ? copy.paused : copy.notSure }

function RuleSheet({ open, copy, busy, onClose, onSave }: { open: boolean; copy: Copy; busy: boolean; onClose: () => void; onSave: (input: { effect: RuleEffect; text: string }) => void }) {
  const [effect, setEffect] = useState<RuleEffect>('always_tell'), [text, setText] = useState(''), [error, setError] = useState('')
  useEffect(() => { if (open) { setEffect('always_tell'); setText(''); setError('') } }, [open])
  const submit = (event: FormEvent) => { event.preventDefault(); if (!text.trim()) { setError(copy.required); return } onSave({ effect, text: text.trim() }) }
  return <ManagementSheet open={open} title={copy.addTitle} closeLabel={copy.close} onClose={onClose} busy={busy} actions={<><Button onClick={onClose} disabled={busy}>{copy.cancel}</Button><Button variant="primary" loading={busy} type="submit" form="decide-rule-form">{copy.save}</Button></>}>
    <form id="decide-rule-form" className="management-form" onSubmit={submit}>
      <Field label={copy.about} hint={copy.aboutHint} error={error}><Input autoFocus value={text} maxLength={200} onChange={(event) => { setText(event.target.value); setError('') }} /></Field>
      <Field label={copy.effect}>
        <select className="selu-ui-control selu-ui-select" value={effect} onChange={(event) => setEffect(event.target.value as RuleEffect)}>
          {EFFECTS.map((value) => <option key={value} value={value}>{copy[value]}</option>)}
        </select>
      </Field>
    </form>
  </ManagementSheet>
}

function formatDate(value: string, language: string) { const date = new Date(value.includes('T') ? value : `${value.replace(' ', 'T')}Z`); return Number.isNaN(date.valueOf()) ? '' : new Intl.DateTimeFormat(language, { dateStyle: 'medium' }).format(date) }
