import { useEffect, useRef, useState, type FormEvent } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Pause, Play, Plus, Trash2, Undo2, X } from 'lucide-react'
import { defineTranslations, useLanguage, useTranslations } from '../../i18n'
import { useNotices } from '../../notices'
import { Button, ConfirmDialog, Field, Input, StatusBadge } from '../../shared/ui'
import { ManagementSection, ManagementSheet } from '../management/Management'
import { ApiError } from '../../api'
import { CHOICES_KEY, LESSONS_KEY, MATCHABLE_KEY, RULES_KEY, rulesApi, type Lesson, type NewRule, type Offered, type OfferedField, type OfferedKind, type Rule, type RuleEffect, type StandingChoice, type Week } from './rulesApi'
import { WhatIDecided } from './WhatIDecided'
import './Activity.css'
import './WhatIKnow.css'
import './HowIDecide.css'

const messages = defineTranslations({
  title: 'How I decide', description: 'What I tell you about and what I keep to myself. You can change any of it here, or just tell me in a conversation.',
  rules: 'What you want to hear about', rulesDescription: 'Things you told me, things you answered on a card, and habits I noticed.',
  noRules: 'Nothing written down yet', noRulesBody: 'Say “less like this” on something I tell you, or add what you always or never want to hear about.',
  add: 'Add', addTitle: 'What should I keep in mind?', about: 'What is it about?', aboutHint: 'In your own words, for example “mail from school” or “football results”.', required: 'Say in a few words what this is about.',
  effect: 'What should I do with it?',
  how: 'How will I know it?', pick: 'Pick what it is about', pickHint: 'I keep this every time, without having to judge it.', words: 'Describe it in your own words', wordsHint: 'I’ll try to follow it, but I can’t promise it: I have to judge each time whether it fits.',
  what: 'What happens?', whatRequired: 'Pick at least one thing.', fromSkill: 'From {skill}', any: 'Any', typeOne: 'Leave empty for any', nothingToChoose: 'There is nothing to choose from yet.',
  person: 'Only about', anyone: 'Anyone', watch: 'Only in', anything: 'Anything I watch',
  eachTime: 'Every single time', eachTimeHint: 'Also when I told you about the same thing earlier today.', evenAtNight: 'Even at night', evenAtNightHint: 'Also during your quiet hours and when you don’t want to be disturbed.',
  ownWords: 'In your own words (optional)', ownWordsHint: 'Shown in the list so you recognise it.',
  wish: 'A wish', wishHint: 'I try to follow this, but I can’t promise it. Add it again and pick what it is about, and I keep it every time.', missing: 'Something is missing',
  pickLoadError: 'I couldn’t load what you can pick from.',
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
  choices: 'What I do without asking', choicesDescription: 'You told me to just do these — some of them only for one person. Take one back and I ask again next time.',
  noChoices: 'Nothing yet', noChoicesBody: 'When you have said yes to the same thing a few times, I ask whether I should just do it.',
  choiceSince: '{skill} · since {date}', choiceSinceOnly: 'Since {date}', choiceFor: '{what} — for {name}', askAgain: 'Ask me again', askingAgain: 'I’ll ask again next time.',
  forgetAll: 'Forget all lessons', forgetTitle: 'Forget all lessons?', forgetBody: 'I start learning from scratch. What I know about you stays.', forgotten: 'All lessons forgotten.',
}, {
  title: 'Wie ich entscheide', description: 'Wovon ich dir erzähle und was ich für mich behalte. Du kannst alles hier ändern – oder es mir einfach im Gespräch sagen.',
  rules: 'Wovon du hören möchtest', rulesDescription: 'Was du mir gesagt hast, was du auf einer Karte geantwortet hast und Gewohnheiten, die mir aufgefallen sind.',
  noRules: 'Noch nichts notiert', noRulesBody: 'Sag „weniger davon“ bei etwas, das ich dir erzähle, oder füge hinzu, wovon du immer oder nie hören möchtest.',
  add: 'Hinzufügen', addTitle: 'Was soll ich mir merken?', about: 'Worum geht es?', aboutHint: 'In deinen Worten, zum Beispiel „Mails von der Schule“ oder „Fußballergebnisse“.', required: 'Sag in ein paar Worten, worum es geht.',
  effect: 'Was soll ich damit tun?',
  how: 'Woran erkenne ich es?', pick: 'Auswählen, worum es geht', pickHint: 'Daran halte ich mich jedes Mal, ohne es einschätzen zu müssen.', words: 'In deinen eigenen Worten beschreiben', wordsHint: 'Ich versuche, mich daran zu halten, kann es aber nicht versprechen: Ich muss jedes Mal einschätzen, ob es passt.',
  what: 'Was passiert?', whatRequired: 'Wähle mindestens eine Sache aus.', fromSkill: 'Von {skill}', any: 'Egal', typeOne: 'Leer lassen für egal', nothingToChoose: 'Hier gibt es noch nichts zur Auswahl.',
  person: 'Nur bei', anyone: 'Egal wer', watch: 'Nur in', anything: 'Alles, worauf ich achte',
  eachTime: 'Jedes einzelne Mal', eachTimeHint: 'Auch wenn ich dir heute schon von derselben Sache erzählt habe.', evenAtNight: 'Auch nachts', evenAtNightHint: 'Auch in deiner Ruhezeit und wenn du nicht gestört werden möchtest.',
  ownWords: 'In deinen eigenen Worten (optional)', ownWordsHint: 'Steht in der Liste, damit du es wiedererkennst.',
  wish: 'Ein Wunsch', wishHint: 'Ich versuche, mich daran zu halten, kann es aber nicht versprechen. Füge es noch einmal hinzu und wähle aus, worum es geht – dann halte ich mich jedes Mal daran.', missing: 'Etwas fehlt',
  pickLoadError: 'Ich konnte nicht laden, was du auswählen kannst.',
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
  choices: 'Was ich ohne Nachfrage mache', choicesDescription: 'Das hast du mir erlaubt, einfach zu machen – manches nur für eine Person. Nimm etwas zurück, und ich frage beim nächsten Mal wieder.',
  noChoices: 'Noch nichts', noChoicesBody: 'Wenn du ein paar Mal Ja zu derselben Sache gesagt hast, frage ich, ob ich sie einfach machen soll.',
  choiceSince: '{skill} · seit {date}', choiceSinceOnly: 'Seit {date}', choiceFor: '{what} – für {name}', askAgain: 'Wieder nachfragen', askingAgain: 'Ich frage beim nächsten Mal wieder.',
  forgetAll: 'Alle Lektionen vergessen', forgetTitle: 'Alle Lektionen vergessen?', forgetBody: 'Ich fange von vorn an zu lernen. Was ich über dich weiß, bleibt.', forgotten: 'Alle Lektionen vergessen.',
})

type Copy = { [K in keyof typeof messages.en]: string }
export const EFFECTS: RuleEffect[] = ['always_tell', 'never_tell', 'digest_only', 'boost', 'damp']
const isEffect = (value: string): value is RuleEffect => (EFFECTS as string[]).includes(value)

/** What a standing choice allows: the action, and for whom when it only holds for one person. */
export function choiceWhat(copy: Pick<Copy, 'choiceFor'>, choice: Pick<StandingChoice, 'what' | 'recipient'>): string {
  const name = choice.recipient?.trim()
  return name ? copy.choiceFor.replace('{what}', choice.what).replace('{name}', name) : choice.what
}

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

/** "Always" or "never" in words only is a wish: nothing but the Selu's judgement decides whether it fits. */
export function isWish(rule: Pick<Rule, 'effect' | 'match'>): boolean {
  return (rule.effect === 'always_tell' || rule.effect === 'never_tell') && !rule.match
}

/** "Always" and "never" are the two things that can be promised. */
export const isPromise = (effect: RuleEffect) => effect === 'always_tell' || effect === 'never_tell'

/**
 * What the picked things have in common: a detail can only be asked for, and a rule only narrowed to a person or to
 * something watched, when every one of them has it. Nothing here knows what any of them is.
 */
export function sharedChoices(kinds: OfferedKind[], picked: string[]): { fields: OfferedField[]; person: boolean; watch: boolean } {
  const chosen = kinds.filter((kind) => picked.includes(kind.kind))
  if (chosen.length === 0) return { fields: [], person: false, watch: false }
  const fields = chosen[0].fields.filter((field) => chosen.every((kind) => kind.fields.some((other) => other.field === field.field)))
  return { fields, person: chosen.every((kind) => kind.person), watch: chosen.every((kind) => kind.watch) }
}

export type RuleForm = { effect: RuleEffect; picking: boolean; text: string; kinds: string[]; where: Record<string, string>; person: string; watch: string; eachTime: boolean; evenAtNight: boolean }
export const EMPTY_RULE_FORM: RuleForm = { effect: 'always_tell', picking: true, text: '', kinds: [], where: {}, person: '', watch: '', eachTime: true, evenAtNight: false }

/**
 * What is sent for the sheet as it stands, or which part is still missing. Only what the picked things have in common
 * is sent, so a detail chosen before the selection changed is not carried along.
 */
export function newRule(form: RuleForm, offered: Offered | undefined): { rule: NewRule } | { missing: 'text' | 'kinds' } {
  const text = form.text.trim()
  if (!isPromise(form.effect) || !form.picking || !offered) return text ? { rule: { effect: form.effect, text } } : { missing: 'text' }
  const kinds = offered.kinds.map((kind) => kind.kind).filter((kind) => form.kinds.includes(kind))
  if (kinds.length === 0) return { missing: 'kinds' }
  const shared = sharedChoices(offered.kinds, kinds)
  // A value, a person or something watched that is no longer offered is not sent: the sheet shows it as not chosen.
  const where = Object.fromEntries(shared.fields.map((field) => [field.field, (form.where[field.field] ?? '').trim(), field.values] as const).filter(([, value, values]) => value && (!values || values.includes(value))).map(([field, value]) => [field, value] as const))
  const person = shared.person && offered.people.some((person) => person.id === form.person) ? form.person : ''
  const watch = shared.watch && offered.watches.some((watch) => watch.id === form.watch) ? form.watch : ''
  const tell = form.effect === 'always_tell'
  return { rule: {
    effect: form.effect, ...(text ? { text } : {}),
    match: { kinds, ...(Object.keys(where).length > 0 ? { where } : {}), ...(person ? { person } : {}), ...(watch ? { watch } : {}) },
    ...(tell ? { each_time: form.eachTime, even_in_quiet_hours: form.evenAtNight } : {}),
  } }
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
  const [addFailure, setAddFailure] = useState('')
  const [removing, setRemoving] = useState<string | null>(null)
  const [forgetting, setForgetting] = useState(false)

  const refreshRules = () => cache.invalidateQueries({ queryKey: RULES_KEY })
  const refreshLessons = () => cache.invalidateQueries({ queryKey: LESSONS_KEY })
  const failed = (error: unknown) => notices.error(error, copy.saveError)
  const add = useMutation({
    mutationFn: rulesApi.add,
    onSuccess: () => { setAdding(false); void refreshRules(); notices.success(copy.added) },
    // Said in the sheet, where the person is looking: a notice would be behind it. When something picked is gone in
    // the meantime, the sheet reads again what there is.
    onError: (error) => {
      if (error instanceof ApiError && error.code === 'rule.match_invalid') void cache.invalidateQueries({ queryKey: MATCHABLE_KEY })
      setAddFailure((error instanceof ApiError && error.explanation) || copy.saveError)
    },
  })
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
    <ManagementSection title={copy.title} description={copy.description} actions={<Button size="sm" leadingIcon={<Plus />} onClick={() => { setAddFailure(''); setAdding(true) }}>{copy.add}</Button>}>
      <div className="know-groups">
        <WhatIDecided />
        <section className="know-group" aria-labelledby="decide-rules" aria-busy={rules.isPending || undefined}>
          <h3 id="decide-rules">{copy.rules}</h3>
          <p className="know-group-description">{copy.rulesDescription}</p>
          {rules.isError && !rules.data && retry(rules)}
          {rules.isSuccess && shown.length === 0 && <div className="activity-empty"><strong>{copy.noRules}</strong><p>{copy.noRulesBody}</p></div>}
          {shown.length > 0 && <div className="about-facts">{shown.map((rule) => <article className={rule.state === 'off' ? 'about-fact decide-off' : 'about-fact'} key={rule.id}>
            <div>
              {rule.state === 'proposed' && <StatusBadge tone="info">{copy.asking}</StatusBadge>}
              {rule.state === 'off' && <StatusBadge tone="neutral">{copy.off}</StatusBadge>}
              {rule.state !== 'proposed' && isWish(rule) && <StatusBadge tone="neutral" dot={false}>{copy.wish}</StatusBadge>}
              {rule.match?.no_longer_there && <StatusBadge tone="warning">{copy.missing}</StatusBadge>}
              <p>{ruleLines(copy, rule).words}</p>
              {ruleLines(copy, rule).holdsTo && <p className="decide-holds-to">{ruleLines(copy, rule).holdsTo}</p>}
              {rule.state !== 'proposed' && isWish(rule) && <p className="decide-holds-to">{copy.wishHint}</p>}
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
              <p>{choiceWhat(copy, choice)}</p>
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
    <RuleSheet open={adding} copy={copy} busy={add.isPending} failure={addFailure} onClose={() => setAdding(false)} onSave={(input) => { setAddFailure(''); add.mutate(input) }} />
    <ConfirmDialog open={removing !== null} title={copy.removeTitle} message={copy.removeBody} confirmLabel={copy.remove} cancelLabel={copy.cancel} destructive busy={remove.isPending} onCancel={() => setRemoving(null)} onConfirm={() => removing && remove.mutate(removing)} />
    <ConfirmDialog open={forgetting} title={copy.forgetTitle} message={copy.forgetBody} confirmLabel={copy.forgetAll} cancelLabel={copy.cancel} destructive busy={forget.isPending} onCancel={() => setForgetting(false)} onConfirm={() => forget.mutate()} />
  </>
}

function lessonStatus(copy: Copy, lesson: Lesson) { return lesson.status === 'active' ? copy.following : lesson.status === 'paused' ? copy.paused : copy.notSure }

function RuleSheet({ open, copy, busy, failure, onClose, onSave }: { open: boolean; copy: Copy; busy: boolean; failure: string; onClose: () => void; onSave: (input: NewRule) => void }) {
  const problem = useRef<HTMLDivElement>(null), kindsProblem = useRef<HTMLParagraphElement>(null)
  const [form, setForm] = useState<RuleForm>(EMPTY_RULE_FORM), [error, setError] = useState<'text' | 'kinds' | null>(null)
  const offered = useQuery({ queryKey: MATCHABLE_KEY, queryFn: rulesApi.matchable, enabled: open })
  useEffect(() => { if (open) { setForm(EMPTY_RULE_FORM); setError(null) } }, [open])
  // What went wrong is brought into view: the sheet is longer than a phone's screen.
  useEffect(() => { if (failure && !busy) problem.current?.scrollIntoView({ block: 'nearest' }) }, [failure, busy])
  useEffect(() => { if (error === 'kinds') kindsProblem.current?.scrollIntoView({ block: 'nearest' }) }, [error])
  const change = (changes: Partial<RuleForm>) => { setForm((current) => ({ ...current, ...changes })); setError(null) }
  const promise = isPromise(form.effect), picking = promise && form.picking
  const shared = sharedChoices(offered.data?.kinds ?? [], form.kinds)
  const submit = (event: FormEvent) => {
    event.preventDefault()
    // Still loading or not loaded: nothing can be picked yet, so nothing is sent as if it had been.
    if (picking && !offered.data) return
    const result = newRule(form, offered.data)
    if ('missing' in result) setError(result.missing)
    else onSave(result.rule)
  }
  return <ManagementSheet open={open} title={copy.addTitle} closeLabel={copy.close} onClose={onClose} busy={busy} actions={<><Button onClick={onClose} disabled={busy}>{copy.cancel}</Button><Button variant="primary" loading={busy} disabled={picking && !offered.data} type="submit" form="decide-rule-form">{copy.save}</Button></>}>
    <form id="decide-rule-form" className="management-form" onSubmit={submit}>
      {failure && !busy && <div ref={problem} className="management-inline-error" role="alert">{failure}</div>}
      <Field label={copy.effect}>
        <select className="selu-ui-control selu-ui-select" autoFocus value={form.effect} onChange={(event) => change({ effect: event.target.value as RuleEffect })}>
          {EFFECTS.map((value) => <option key={value} value={value}>{copy[value]}</option>)}
        </select>
      </Field>
      {promise && <fieldset className="decide-fieldset">
        <legend>{copy.how}</legend>
        <div className="management-choice-list">
          <label className="management-choice"><input type="radio" name="decide-how" checked={form.picking} onChange={() => change({ picking: true })} /><span>{copy.pick}<small>{copy.pickHint}</small></span></label>
          <label className="management-choice"><input type="radio" name="decide-how" checked={!form.picking} onChange={() => change({ picking: false })} /><span>{copy.words}<small>{copy.wordsHint}</small></span></label>
        </div>
      </fieldset>}
      {picking && offered.isError && !offered.data && <p className="activity-note" role="status">{copy.pickLoadError} <button type="button" className="activity-retry" onClick={() => void offered.refetch()}>{copy.retry}</button></p>}
      {picking && offered.data && <>
        <fieldset className="decide-fieldset" aria-describedby={error === 'kinds' ? 'decide-kinds-error' : undefined}>
          <legend>{copy.what}</legend>
          <div className="management-choice-list">
            {offered.data.kinds.map((kind) => <label className="management-choice" key={kind.kind}>
              <input type="checkbox" checked={form.kinds.includes(kind.kind)} onChange={(event) => change({ kinds: event.target.checked ? [...form.kinds, kind.kind] : form.kinds.filter((other) => other !== kind.kind) })} />
              <span>{kind.label}{kind.from && <small>{copy.fromSkill.replace('{skill}', kind.from)}</small>}</span>
            </label>)}
          </div>
          {error === 'kinds' && <p ref={kindsProblem} id="decide-kinds-error" className="management-inline-error" role="alert">{copy.whatRequired}</p>}
        </fieldset>
        {shared.fields.map((field) => <Field key={field.field} label={field.label} hint={field.values ? (field.values.length === 0 ? copy.nothingToChoose : undefined) : copy.typeOne}>
          {field.values
            ? <select className="selu-ui-control selu-ui-select" value={field.values.includes(form.where[field.field] ?? '') ? form.where[field.field] : ''} onChange={(event) => change({ where: { ...form.where, [field.field]: event.target.value } })}>
              <option value="">{copy.any}</option>
              {field.values.map((value) => <option key={value} value={value}>{value}</option>)}
            </select>
            : <><Input list={`decide-seen-${field.field}`} value={form.where[field.field] ?? ''} maxLength={80} onChange={(event) => change({ where: { ...form.where, [field.field]: event.target.value } })} />
              <datalist id={`decide-seen-${field.field}`}>{field.seen_lately.map((value) => <option key={value} value={value} />)}</datalist></>}
        </Field>)}
        {shared.person && offered.data.people.length > 0 && <Field label={copy.person}>
          <select className="selu-ui-control selu-ui-select" value={form.person} onChange={(event) => change({ person: event.target.value })}>
            <option value="">{copy.anyone}</option>
            {offered.data.people.map((person) => <option key={person.id} value={person.id}>{person.name}</option>)}
          </select>
        </Field>}
        {shared.watch && offered.data.watches.length > 0 && <Field label={copy.watch}>
          <select className="selu-ui-control selu-ui-select" value={form.watch} onChange={(event) => change({ watch: event.target.value })}>
            <option value="">{copy.anything}</option>
            {offered.data.watches.map((watch) => <option key={watch.id} value={watch.id}>{watch.name}</option>)}
          </select>
        </Field>}
        {form.effect === 'always_tell' && <div className="management-choice-list">
          <label className="management-choice"><input type="checkbox" checked={form.eachTime} onChange={(event) => change({ eachTime: event.target.checked })} /><span>{copy.eachTime}<small>{copy.eachTimeHint}</small></span></label>
          <label className="management-choice"><input type="checkbox" checked={form.evenAtNight} onChange={(event) => change({ evenAtNight: event.target.checked })} /><span>{copy.evenAtNight}<small>{copy.evenAtNightHint}</small></span></label>
        </div>}
        <Field label={copy.ownWords} hint={copy.ownWordsHint}><Input value={form.text} maxLength={200} onChange={(event) => change({ text: event.target.value })} /></Field>
      </>}
      {!picking && <Field label={copy.about} hint={copy.aboutHint} error={error === 'text' ? copy.required : ''}><Input value={form.text} maxLength={200} onChange={(event) => change({ text: event.target.value })} /></Field>}
    </form>
  </ManagementSheet>
}

function formatDate(value: string, language: string) { const date = new Date(value.includes('T') ? value : `${value.replace(' ', 'T')}Z`); return Number.isNaN(date.valueOf()) ? '' : new Intl.DateTimeFormat(language, { dateStyle: 'medium' }).format(date) }
