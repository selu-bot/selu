import { useEffect, useId, useRef, useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { ChevronRight, Dices, MessageSquareHeart, Undo2 } from 'lucide-react'
import { SeluCharacter } from '../../components/SeluCharacter'
import { ACCESSORY_SLOTS, WEB_STATES, characterLook, characterOf, parseLook, resolveLook, seluCatalogue, surpriseLook, withOwnColours, withPalette, type SeluLook, type SeluState } from '../../components/seluCharacterModel'
import { defineTranslations, useTranslations } from '../../i18n'
import { describeError, useNotices, useQueryErrorNotice } from '../../notices'
import { useStartScreen, type StartScreen } from '../../shared/preferences'
import { Button, EmptyState, Field, Input, PageHeader, Textarea } from '../../shared/ui'
import { ApiError } from '../../api'
import { characterLabels } from '../character/labels'
import { ManagementLoading, ManagementSection } from '../management/Management'
import { AppPageShell } from '../shell/AppPageShell'
import { PERSONA_KEY, seluApi, type ChatCards, type Persona, type PersonaChange } from './api'
import { PersonalSettings } from '../settings/PersonalSettings'
import { Activity } from './Activity'
import { OnYourPhone } from './OnYourPhone'
import { HowIDecide } from './HowIDecide'
import { WhatICanDo } from './WhatICanDo'
import { WhatIKnow } from './WhatIKnow'
import { WhatIWatch } from './WhatIWatch'
import './YourSeluPage.css'

const messages = defineTranslations(
  {
    eyebrow: 'Your Selu',
    title: 'Make {name} yours',
    description: 'Choose a name, a look and a manner. Everything you change here is saved straight away.',
    loadError: 'Couldn’t load your Selu',
    loadErrorBody: 'Selu may still be starting, or it needs an update.',
    retry: 'Try again',
    saveError: 'Couldn’t save that',
    preview: 'Preview',
    tryMood: 'See a mood',
    whoTitle: 'Name',
    whoDescription: 'What you call each other.',
    name: 'Its name',
    nameHint: 'Up to 40 characters.',
    nameRequired: 'Your Selu needs a name.',
    nickname: 'What it calls you',
    nicknameHint: 'Leave empty to use your own name.',
    lookTitle: 'Look',
    lookDescription: 'The same look shows up on your phone.',
    characters: 'Ready-made',
    charactersHint: 'Pick one, then change whatever you like.',
    surprise: 'Surprise me',
    undoLook: 'Back to how it was',
    body: 'Shape',
    ears: 'Ears',
    colour: 'Colour',
    ownColours: 'Your own colours',
    colourTop: 'Top',
    colourBottom: 'Bottom',
    nudged: 'We adjusted this colour a little so the face stays easy to see.',
    nothing: 'Nothing',
    mannerTitle: 'Manner',
    mannerDescription: 'How it talks with you.',
    warmth: 'Warmth',
    warmth0: 'Matter-of-fact', warmth1: 'Friendly', warmth2: 'Warm', warmth3: 'Affectionate',
    humour: 'Humour',
    humour0: 'None', humour1: 'A little', humour2: 'Playful', humour3: 'Lots',
    brevity: 'Length of replies',
    brevity0: 'Chatty', brevity1: 'Relaxed', brevity2: 'Short', brevity3: 'Very short',
    formality: 'In German it says',
    formalityDu: 'du', formalitySie: 'Sie',
    instructions: 'Anything else it should keep in mind',
    instructionsHint: 'In your own words — for example “Always give me the short version first.”',
    speakTitle: 'When it speaks up',
    speakDescription: 'How much it tells you unasked, and how much it does without asking first.',
    proactivity: 'How often it speaks up',
    proactivityQuiet: 'Quiet', proactivityQuietBody: 'Only when something really matters.',
    proactivityBalanced: 'Balanced', proactivityBalancedBody: 'What is useful now; the rest waits for a good moment.',
    proactivityEager: 'Eager', proactivityEagerBody: 'More things, and sooner.',
    independence: 'How much it does by itself',
    independenceCareful: 'Careful', independenceCarefulBody: 'Asks you before it changes anything for you.',
    independenceBalanced: 'Balanced', independenceBalancedBody: 'Does what only concerns you and can be taken back — a reminder, an entry in your calendar — and tells you. Asks before anything other people see.',
    independenceTrusted: 'Trusted', independenceTrustedBody: 'Also sends and shares for you, and tells you. Still asks before it deletes anything, spends money or does anything else that can’t be taken back.',
    chatCardsTitle: 'Cards in the chat', chatCardsDescription: 'What I bring up by myself is always on Today. Here you choose how much of it also shows in our chat.',
    chatCards: 'How they show in our chat',
    chatCardsFull: 'In the chat, in full', chatCardsFullBody: 'Every card shows whole where it arrived.',
    chatCardsLine: 'As one small line', chatCardsLineBody: 'Cards that came by themselves fold into one line. A card that asks you something, or that you talked about, stays.',
    chatCardsToday: 'Not in the chat', chatCardsTodayBody: 'They are only on Today. A card that asks you something still shows.',
    workTitle: 'Bigger jobs', workDescription: 'How long it keeps at one thing you asked for. When it has to stop before it is done, it tells you how far it got — say “go on” and it picks up from there.',
    taskLength: 'How long it keeps going',
    taskLengthShort: 'Short', taskLengthShortBody: 'Stops sooner and tells you where it stands. Good when you mostly ask quick things.',
    taskLengthNormal: 'Normal', taskLengthNormalBody: 'Enough to look something up across several pages or to work through a handful of mails.',
    taskLengthLong: 'Long', taskLengthLongBody: 'Stays on a bigger job for up to an hour. Uses more of your AI service.',
    taskExtend: 'When its time is nearly up and it is still finding new things', taskExtendOn: 'Give it a little more', taskExtendOff: 'Stop and tell me',
    taskStuck: 'When the same thing keeps going wrong', taskStuckOn: 'Stop early and tell me', taskStuckOff: 'Keep trying',
    privateMode: 'Who reads what it watches', privateModeOff: 'Your AI service', privateModeOffBody: 'What comes in from the things it watches is read by the AI service you chose.', privateModeOn: 'Only your own machine', privateModeOnBody: 'Only a model running on your own machine reads what comes in. Without one, new things are kept unread and counted in your briefing. Conversations you start still use your AI service.', quietHours: 'Quiet hours',
    quietHoursHint: 'In this time it keeps things for later instead of notifying you.',
    quietFrom: 'From', quietTo: 'Until',
    dayStart: 'Your day starts at', dayStartHint: 'That is when the morning summary comes. Until you set a time, I go by the end of quiet hours and by when you usually start.', dayStartReset: 'Go by quiet hours again',
    briefing: 'Morning summary',
    briefingAlways: 'Every day', briefingWhenUseful: 'When there is something to say', briefingNever: 'Never',
    browserTitle: 'This browser',
    browserDescription: 'Only for the browser you are using right now.',
    startScreen: 'Open Selu on',
    startSelu: 'The chat with {name}', startToday: 'Today',
    accountTitle: 'Your phone and your account',
    feedback: 'Tell us what you think of Selu',
  },
  {
    eyebrow: 'Dein Selu',
    title: 'Mach {name} zu deinem',
    description: 'Such einen Namen, ein Aussehen und eine Art aus. Alles, was du hier änderst, wird sofort gespeichert.',
    loadError: 'Dein Selu konnte nicht geladen werden',
    loadErrorBody: 'Vielleicht startet Selu noch oder braucht ein Update.',
    retry: 'Erneut versuchen',
    saveError: 'Das konnte nicht gespeichert werden',
    preview: 'Vorschau',
    tryMood: 'Stimmung ansehen',
    whoTitle: 'Name',
    whoDescription: 'Wie ihr euch nennt.',
    name: 'Sein Name',
    nameHint: 'Bis zu 40 Zeichen.',
    nameRequired: 'Dein Selu braucht einen Namen.',
    nickname: 'Wie es dich nennt',
    nicknameHint: 'Leer lassen, um deinen eigenen Namen zu verwenden.',
    lookTitle: 'Aussehen',
    lookDescription: 'Auf deinem Handy sieht es genauso aus.',
    characters: 'Fertige Figuren',
    charactersHint: 'Such dir eine aus und ändere dann, was du magst.',
    surprise: 'Überrasch mich',
    undoLook: 'Zurück zu vorher',
    body: 'Form',
    ears: 'Ohren',
    colour: 'Farbe',
    ownColours: 'Eigene Farben',
    colourTop: 'Oben',
    colourBottom: 'Unten',
    nudged: 'Wir haben diese Farbe leicht angepasst, damit das Gesicht gut zu erkennen bleibt.',
    nothing: 'Nichts',
    mannerTitle: 'Art',
    mannerDescription: 'Wie es mit dir spricht.',
    warmth: 'Wärme',
    warmth0: 'Sachlich', warmth1: 'Freundlich', warmth2: 'Warm', warmth3: 'Herzlich',
    humour: 'Humor',
    humour0: 'Keiner', humour1: 'Ein wenig', humour2: 'Verspielt', humour3: 'Viel',
    brevity: 'Länge der Antworten',
    brevity0: 'Ausführlich', brevity1: 'Locker', brevity2: 'Kurz', brevity3: 'Sehr kurz',
    formality: 'Auf Deutsch sagt es',
    formalityDu: 'du', formalitySie: 'Sie',
    instructions: 'Was es sonst noch beachten soll',
    instructionsHint: 'In deinen eigenen Worten – zum Beispiel „Gib mir immer zuerst die Kurzfassung.“',
    speakTitle: 'Wann es sich meldet',
    speakDescription: 'Wie viel es dir von sich aus sagt und wie viel es tut, ohne vorher zu fragen.',
    proactivity: 'Wie oft es sich meldet',
    proactivityQuiet: 'Ruhig', proactivityQuietBody: 'Nur, wenn etwas wirklich wichtig ist.',
    proactivityBalanced: 'Ausgewogen', proactivityBalancedBody: 'Was jetzt nützlich ist; der Rest wartet auf einen guten Moment.',
    proactivityEager: 'Eifrig', proactivityEagerBody: 'Mehr Dinge, und früher.',
    independence: 'Wie viel es selbst erledigt',
    independenceCareful: 'Vorsichtig', independenceCarefulBody: 'Fragt dich, bevor es etwas für dich verändert.',
    independenceBalanced: 'Ausgewogen', independenceBalancedBody: 'Erledigt selbst, was nur dich betrifft und sich zurücknehmen lässt – eine Erinnerung, einen Kalendereintrag – und sagt es dir. Fragt, bevor andere etwas davon sehen.',
    independenceTrusted: 'Vertraut', independenceTrustedBody: 'Verschickt und teilt auch für dich und sagt es dir. Fragt weiterhin, bevor es etwas löscht, Geld ausgibt oder sonst etwas tut, das sich nicht zurücknehmen lässt.',
    chatCardsTitle: 'Karten im Chat', chatCardsDescription: 'Was ich von mir aus anspreche, steht immer unter Heute. Hier wählst du, wie viel davon auch in unserem Chat erscheint.',
    chatCards: 'Wie sie in unserem Chat erscheinen',
    chatCardsFull: 'Im Chat, ganz', chatCardsFullBody: 'Jede Karte steht ganz da, wo sie angekommen ist.',
    chatCardsLine: 'Als eine kleine Zeile', chatCardsLineBody: 'Karten, die von selbst kamen, werden zu einer Zeile. Eine Karte, die dich etwas fragt oder über die ihr gesprochen habt, bleibt.',
    chatCardsToday: 'Nicht im Chat', chatCardsTodayBody: 'Sie stehen nur unter Heute. Eine Karte, die dich etwas fragt, erscheint trotzdem.',
    workTitle: 'Größere Aufgaben', workDescription: 'Wie lange es an einer Sache bleibt, um die du es gebeten hast. Wenn es aufhören muss, bevor es fertig ist, sagt es dir, wie weit es gekommen ist – sag „mach weiter“, und es macht dort weiter.',
    taskLength: 'Wie lange es dranbleibt',
    taskLengthShort: 'Kurz', taskLengthShortBody: 'Hört früher auf und sagt dir, wo es steht. Gut, wenn du meist kurze Dinge fragst.',
    taskLengthNormal: 'Normal', taskLengthNormalBody: 'Genug, um etwas über mehrere Seiten hinweg nachzuschlagen oder eine Handvoll Mails durchzugehen.',
    taskLengthLong: 'Lang', taskLengthLongBody: 'Bleibt bis zu einer Stunde an einer größeren Aufgabe. Nutzt deinen KI-Dienst stärker.',
    taskExtend: 'Wenn die Zeit fast um ist und es noch Neues findet', taskExtendOn: 'Etwas mehr Zeit geben', taskExtendOff: 'Aufhören und Bescheid sagen',
    taskStuck: 'Wenn immer wieder dasselbe schiefgeht', taskStuckOn: 'Früh aufhören und Bescheid sagen', taskStuckOff: 'Weiter versuchen',
    privateMode: 'Wer liest, worauf es achtet', privateModeOff: 'Dein KI-Dienst', privateModeOffBody: 'Was bei den Dingen ankommt, auf die es achtet, liest der KI-Dienst, den du gewählt hast.', privateModeOn: 'Nur dein eigener Rechner', privateModeOnBody: 'Nur ein Modell auf deinem eigenen Rechner liest, was ankommt. Ohne ein solches Modell bleibt Neues ungelesen und wird in deiner Zusammenfassung gezählt. Gespräche, die du beginnst, nutzen weiterhin deinen KI-Dienst.', quietHours: 'Ruhezeit',
    quietHoursHint: 'In dieser Zeit hebt es Dinge für später auf, statt dich zu benachrichtigen.',
    quietFrom: 'Von', quietTo: 'Bis',
    dayStart: 'Dein Tag beginnt um', dayStartHint: 'Dann kommt die Zusammenfassung am Morgen. Solange du keine Zeit festlegst, richte ich mich nach dem Ende der Ruhezeit und danach, wann du meistens anfängst.', dayStartReset: 'Wieder nach der Ruhezeit richten',
    briefing: 'Zusammenfassung am Morgen',
    briefingAlways: 'Jeden Tag', briefingWhenUseful: 'Wenn es etwas zu sagen gibt', briefingNever: 'Nie',
    browserTitle: 'Dieser Browser',
    browserDescription: 'Gilt nur für den Browser, den du gerade benutzt.',
    startScreen: 'Selu öffnen mit',
    startSelu: 'Dem Chat mit {name}', startToday: 'Heute',
    accountTitle: 'Dein Handy und dein Konto',
    feedback: 'Sag uns, was du von Selu hältst',
  },
)

type Copy = Record<keyof typeof messages.en, string>
type Labels = Record<string, string>

const NAME_LIMIT = 40
const INSTRUCTIONS_LIMIT = 2000
const LOOK_SAVE_DELAY = 350

/** A look with one part changed, the way it is stored. Choosing a palette
 *  drops the free colours, because those would win over it — except that a
 *  palette an older app does not know is written with its own two colours,
 *  so that app draws them too (`withPalette`). */
export function changeLook(look: SeluLook, change: { body?: string; ears?: string; palette?: string; colors?: { from: string; to: string } }): SeluLook {
  const next: SeluLook = { ...look, ...change }
  if (change.palette !== undefined && change.colors === undefined) return withPalette(next, change.palette)
  return next
}

/** A look with this accessory put on (taking the place of whatever was in its
 *  slot), or with the slot emptied when `id` is null. */
export function wearAccessory(look: SeluLook, slot: string, id: string | null, catalogue = seluCatalogue): SeluLook {
  const slotOf = (accessory: string) => catalogue.accessories.find((part) => part.id === accessory)?.slot
  const kept = (look.accessories ?? []).filter((accessory) => slotOf(accessory) !== slot)
  return { ...look, accessories: id ? [...kept, id] : kept }
}

export function YourSeluPage() {
  const copy = useTranslations(messages)
  const labels: Labels = useTranslations(characterLabels)
  const cache = useQueryClient()
  const notices = useNotices()
  const persona = useQuery({ queryKey: PERSONA_KEY, queryFn: seluApi.persona })
  useQueryErrorNotice(persona.error, copy.loadError)

  const save = useMutation({
    mutationKey: ['selu', 'change'],
    mutationFn: seluApi.changePersona,
    onMutate: (changes: PersonaChange) => {
      cache.setQueryData<Persona>(PERSONA_KEY, (current) => current && { ...current, ...changes })
    },
    onSuccess: (saved) => {
      // While another change is on its way, its optimistic value stays in charge.
      if (cache.isMutating({ mutationKey: ['selu', 'change'] }) <= 1) cache.setQueryData(PERSONA_KEY, saved)
    },
    onError: (error) => {
      // The server explains what was wrong with a value in plain words.
      const said = error instanceof ApiError && error.status === 422 ? error.explanation : undefined
      notices.notify({ kind: 'error', title: copy.saveError, body: said || describeError(error, copy.saveError).body })
      void cache.invalidateQueries({ queryKey: PERSONA_KEY })
    },
  })
  const change = save.mutate

  // The look follows the pointer at once; the server hears about it when the
  // pointer rests, so dragging through a colour picker is one save, not fifty.
  const lookTimer = useRef<number | null>(null)
  const pendingLook = useRef<SeluLook | null>(null)
  const setLook = (look: SeluLook) => {
    cache.setQueryData<Persona>(PERSONA_KEY, (current) => current && { ...current, look })
    pendingLook.current = look
    if (lookTimer.current !== null) window.clearTimeout(lookTimer.current)
    lookTimer.current = window.setTimeout(flushLook, LOOK_SAVE_DELAY)
  }
  const flushLook = () => {
    if (lookTimer.current !== null) window.clearTimeout(lookTimer.current)
    lookTimer.current = null
    if (pendingLook.current) change({ look: pendingLook.current })
    pendingLook.current = null
  }
  const flushRef = useRef(flushLook)
  flushRef.current = flushLook
  useEffect(() => () => flushRef.current(), [])

  // What the look was before a ready-made character or a surprise replaced it.
  const [lookBefore, setLookBefore] = useState<SeluLook | null>(null)
  const [mood, setMood] = useState<SeluState>('resting')
  const [startScreen, setStartScreen] = useStartScreen()

  if (persona.isPending) return <AppPageShell active="your-selu" width="wide"><ManagementLoading cards={2} /></AppPageShell>
  if (!persona.data) return <AppPageShell active="your-selu" width="wide">
    <EmptyState title={copy.loadError} description={copy.loadErrorBody} action={<Button variant="primary" onClick={() => void persona.refetch()} disabled={persona.isFetching}>{copy.retry}</Button>} />
  </AppPageShell>

  const data = persona.data
  const name = data.name.trim() || 'Selu'
  const look = parseLook(data.look)
  const resolved = resolveLook(look)
  const withName = (text: string) => text.replace('{name}', name)
  const replaceLook = (next: SeluLook) => {
    // The look from before the first of them, however many are tried after it.
    setLookBefore((before) => before ?? look)
    setLook(next)
    setMood('pleased')
  }

  return <AppPageShell active="your-selu" width="wide">
    <PageHeader eyebrow={copy.eyebrow} title={withName(copy.title)} description={copy.description} />
    <div className="your-selu">
      <aside className="your-selu-preview" aria-label={copy.preview}>
        <SeluCharacter look={look} state={mood} name={name} className="your-selu-figure" />
        <strong>{name}</strong>
        <ChoiceRow label={copy.tryMood} value={mood} onChange={setMood} compact
          options={WEB_STATES.map((state) => ({ value: state, label: labels[`state.${state}`] ?? state }))} />
      </aside>

      <div className="your-selu-sections">
        <ManagementSection title={copy.whoTitle} description={copy.whoDescription}>
          <div className="management-form">
            <div className="management-form-row">
              <TextSetting label={copy.name} hint={copy.nameHint} value={data.name} maxLength={NAME_LIMIT} required requiredMessage={copy.nameRequired} onSave={(value) => change({ name: value })} />
              <TextSetting label={copy.nickname} hint={copy.nicknameHint} value={data.user_nickname ?? ''} maxLength={NAME_LIMIT} onSave={(value) => change({ user_nickname: value || null })} />
            </div>
          </div>
        </ManagementSection>

        <ManagementSection title={copy.lookTitle} description={copy.lookDescription}>
          <div className="management-form">
            <PartRow label={copy.characters} hint={copy.charactersHint} value={characterOf(look) ?? ''} onChange={(id) => { const next = characterLook(id); if (next) replaceLook(next) }}
              options={seluCatalogue.characters.map((preset) => ({ value: preset.id, label: labels[`character.${preset.id}`] ?? preset.id, look: characterLook(preset.id) ?? {} }))}
              actions={<>
                <Button onClick={() => replaceLook(surpriseLook())}><Dices aria-hidden="true" />{copy.surprise}</Button>
                {lookBefore && <Button variant="ghost" onClick={() => { setLook(lookBefore); setLookBefore(null) }}><Undo2 aria-hidden="true" />{copy.undoLook}</Button>}
              </>} />
            <PartRow label={copy.body} value={resolved.body.id} onChange={(id) => setLook(changeLook(look, { body: id }))}
              options={seluCatalogue.bodies.map((part) => ({ value: part.id, label: labels[`body.${part.id}`] ?? part.id, look: { ...look, body: part.id } }))} />
            <PartRow label={copy.ears} value={resolved.ears.id} onChange={(id) => setLook(changeLook(look, { ears: id }))}
              options={seluCatalogue.ears.map((part) => ({ value: part.id, label: labels[`ears.${part.id}`] ?? part.id, look: { ...look, ears: part.id } }))} />
            <ColourRow copy={copy} labels={labels} look={look} onChange={setLook} />
            {ACCESSORY_SLOTS.map((slot) => {
              const parts = seluCatalogue.accessories.filter((part) => part.slot === slot)
              if (parts.length === 0) return null
              const worn = resolved.accessories.find((part) => part.slot === slot)?.id ?? ''
              return <PartRow key={slot} folded label={labels[`slot.${slot}`] ?? slot} chosen={worn ? labels[`accessory.${worn}`] ?? worn : copy.nothing} value={worn} onChange={(id) => setLook(wearAccessory(look, slot, id || null))}
                options={[
                  { value: '', label: copy.nothing, look: wearAccessory(look, slot, null) },
                  ...parts.map((part) => ({ value: part.id, label: labels[`accessory.${part.id}`] ?? part.id, look: wearAccessory(look, slot, part.id) })),
                ]} />
            })}
          </div>
        </ManagementSection>

        <ManagementSection title={copy.mannerTitle} description={copy.mannerDescription}>
          <div className="management-form">
            <ChoiceRow label={copy.warmth} value={data.warmth} onChange={(warmth) => change({ warmth })}
              options={[{ value: 0, label: copy.warmth0 }, { value: 1, label: copy.warmth1 }, { value: 2, label: copy.warmth2 }, { value: 3, label: copy.warmth3 }]} />
            <ChoiceRow label={copy.humour} value={data.humour} onChange={(humour) => change({ humour })}
              options={[{ value: 0, label: copy.humour0 }, { value: 1, label: copy.humour1 }, { value: 2, label: copy.humour2 }, { value: 3, label: copy.humour3 }]} />
            <ChoiceRow label={copy.brevity} value={data.brevity} onChange={(brevity) => change({ brevity })}
              options={[{ value: 0, label: copy.brevity0 }, { value: 1, label: copy.brevity1 }, { value: 2, label: copy.brevity2 }, { value: 3, label: copy.brevity3 }]} />
            <ChoiceRow label={copy.formality} value={data.formality} onChange={(formality) => change({ formality })}
              options={[{ value: 'du', label: copy.formalityDu }, { value: 'sie', label: copy.formalitySie }]} />
            <TextSetting multiline label={copy.instructions} hint={copy.instructionsHint} value={data.custom_instructions ?? ''} maxLength={INSTRUCTIONS_LIMIT} onSave={(value) => change({ custom_instructions: value || null })} />
          </div>
        </ManagementSection>

        <ManagementSection title={copy.speakTitle} description={copy.speakDescription}>
          <div className="management-form">
            <ChoiceRow label={copy.proactivity} value={data.proactivity} onChange={(proactivity) => change({ proactivity })} cards
              options={[
                { value: 'quiet', label: copy.proactivityQuiet, description: copy.proactivityQuietBody },
                { value: 'balanced', label: copy.proactivityBalanced, description: copy.proactivityBalancedBody },
                { value: 'eager', label: copy.proactivityEager, description: copy.proactivityEagerBody },
              ]} />
            <ChoiceRow label={copy.independence} value={data.independence} onChange={(independence) => change({ independence })} cards
              options={[
                { value: 'careful', label: copy.independenceCareful, description: copy.independenceCarefulBody },
                { value: 'balanced', label: copy.independenceBalanced, description: copy.independenceBalancedBody },
                { value: 'trusted', label: copy.independenceTrusted, description: copy.independenceTrustedBody },
              ]} />
            <fieldset className="your-selu-row">
              <legend>{copy.quietHours}</legend>
              <p className="your-selu-hint">{copy.quietHoursHint}</p>
              <div className="your-selu-times">
                <TimeSetting label={copy.quietFrom} value={data.quiet_start_local} onSave={(value) => change({ quiet_start_local: value })} />
                <TimeSetting label={copy.quietTo} value={data.quiet_end_local} onSave={(value) => change({ quiet_end_local: value })} />
              </div>
            </fieldset>
            <fieldset className="your-selu-row">
              <legend>{copy.dayStart}</legend>
              <p className="your-selu-hint">{copy.dayStartHint}</p>
              <div className="your-selu-times">
                <TimeSetting label={copy.dayStart} hideLabel value={dayStartShown(data)} onSave={(value) => change({ day_start_local: value })} />
                {data.day_start_local !== null && <button type="button" className="text-link" onClick={() => change({ day_start_local: null })}>{copy.dayStartReset}</button>}
              </div>
            </fieldset>
            <ChoiceRow label={copy.briefing} value={data.briefing_mode} onChange={(briefing_mode) => change({ briefing_mode })}
              options={[{ value: 'always', label: copy.briefingAlways }, { value: 'when_useful', label: copy.briefingWhenUseful }, { value: 'never', label: copy.briefingNever }]} />
            <ChoiceRow<'service' | 'own'> label={copy.privateMode} value={data.private_mode ? 'own' : 'service'} onChange={(value) => change({ private_mode: value === 'own' })} cards
              options={[
                { value: 'service', label: copy.privateModeOff, description: copy.privateModeOffBody },
                { value: 'own', label: copy.privateModeOn, description: copy.privateModeOnBody },
              ]} />
          </div>
        </ManagementSection>

        <ManagementSection title={copy.chatCardsTitle} description={copy.chatCardsDescription}>
          <ChoiceRow<ChatCards> label={copy.chatCards} value={data.chat_cards ?? 'line'} onChange={(chat_cards) => change({ chat_cards })} cards
            options={[
              { value: 'full', label: copy.chatCardsFull, description: copy.chatCardsFullBody },
              { value: 'line', label: copy.chatCardsLine, description: copy.chatCardsLineBody },
              { value: 'today', label: copy.chatCardsToday, description: copy.chatCardsTodayBody },
            ]} />
        </ManagementSection>

        <ManagementSection title={copy.workTitle} description={copy.workDescription}>
          <div className="management-form">
            <ChoiceRow label={copy.taskLength} value={data.task_length ?? 'normal'} onChange={(task_length) => change({ task_length })} cards
              options={[
                { value: 'short', label: copy.taskLengthShort, description: copy.taskLengthShortBody },
                { value: 'normal', label: copy.taskLengthNormal, description: copy.taskLengthNormalBody },
                { value: 'long', label: copy.taskLengthLong, description: copy.taskLengthLongBody },
              ]} />
            <ChoiceRow<'more' | 'stop'> label={copy.taskExtend} value={data.task_extend === false ? 'stop' : 'more'} onChange={(value) => change({ task_extend: value === 'more' })}
              options={[{ value: 'more', label: copy.taskExtendOn }, { value: 'stop', label: copy.taskExtendOff }]} />
            <ChoiceRow<'stop' | 'go'> label={copy.taskStuck} value={data.task_stop_when_stuck === false ? 'go' : 'stop'} onChange={(value) => change({ task_stop_when_stuck: value === 'stop' })}
              options={[{ value: 'stop', label: copy.taskStuckOn }, { value: 'go', label: copy.taskStuckOff }]} />
          </div>
        </ManagementSection>

        <ManagementSection title={copy.browserTitle} description={copy.browserDescription}>
          <ChoiceRow<StartScreen> label={copy.startScreen} value={startScreen} onChange={setStartScreen}
            options={[{ value: 'selu', label: withName(copy.startSelu) }, { value: 'today', label: copy.startToday }]} />
        </ManagementSection>

        <OnYourPhone name={name} />

        <WhatICanDo />

        <WhatIWatch />

        <WhatIKnow />

        <HowIDecide />

        <Activity name={name} />

        <section className="your-selu-account" aria-label={copy.accountTitle}>
          <h2>{copy.accountTitle}</h2>
          <PersonalSettings />
        </section>

        <Link to="/app/feedback" className="your-selu-link"><MessageSquareHeart aria-hidden="true" /><span>{copy.feedback}</span><ChevronRight aria-hidden="true" /></Link>
      </div>
    </div>
  </AppPageShell>
}

type Option<T> = { value: T; label: string; description?: string }

/** One choice out of a few, as a row of buttons that behaves like radio buttons. */
function ChoiceRow<T extends string | number>({ label, value, options, onChange, cards = false, compact = false }: {
  label: string; value: T; options: Option<T>[]; onChange: (value: T) => void; cards?: boolean; compact?: boolean
}) {
  const group = useId()
  return <fieldset className={`your-selu-row${compact ? ' is-compact' : ''}`}>
    <legend>{label}</legend>
    <div className={`your-selu-choices${cards ? ' is-cards' : ''}`}>
      {options.map((option) => <label key={String(option.value)} className={`your-selu-choice${option.value === value ? ' is-chosen' : ''}`}>
        <input type="radio" name={group} checked={option.value === value} onChange={() => onChange(option.value)} />
        <span>{option.label}</span>
        {option.description && <small>{option.description}</small>}
      </label>)}
    </div>
  </fieldset>
}

/** A choice between parts of the character, each shown as the Selu would
 *  look with it. The whole tile chooses. `folded` keeps a long row closed
 *  until it is asked for, with what is chosen named beside its title. */
function PartRow({ label, hint, chosen, value, options, onChange, actions, folded = false }: {
  label: string; hint?: string; chosen?: string; value: string; options: (Option<string> & { look: SeluLook })[]; onChange: (value: string) => void
  actions?: React.ReactNode; folded?: boolean
}) {
  const group = useId()
  const [open, setOpen] = useState(!folded)
  const parts = <div className="your-selu-parts">
    {options.map((option) => <label key={option.value} className={`your-selu-part${option.value === value ? ' is-chosen' : ''}`}>
      <input type="radio" name={group} checked={option.value === value} onChange={() => onChange(option.value)} onClick={() => { if (option.value === value) onChange(option.value) }} />
      <SeluCharacter look={option.look} animated={false} decorative className="your-selu-part-figure" />
      <span>{option.label}</span>
    </label>)}
  </div>
  if (folded) return <details className="your-selu-row your-selu-fold" open={open} onToggle={(event) => setOpen(event.currentTarget.open)}>
    <summary><span>{label}</span><small>{chosen}</small><ChevronRight aria-hidden="true" /></summary>
    {open && <fieldset className="your-selu-row"><legend className="sr-only">{label}</legend>{parts}</fieldset>}
  </details>
  return <fieldset className="your-selu-row">
    <legend>{label}</legend>
    {hint && <p className="your-selu-hint">{hint}</p>}
    {actions && <div className="your-selu-actions">{actions}</div>}
    {parts}
  </fieldset>
}

function ColourRow({ copy, labels, look, onChange }: { copy: Copy; labels: Labels; look: SeluLook; onChange: (look: SeluLook) => void }) {
  const group = useId()
  const resolved = resolveLook(look)
  const own = resolved.palette === null
  // The pickers start from what is on screen, so switching to own colours changes nothing at first.
  const picked = own && look.colors ? look.colors : { from: resolved.from, to: resolved.to }
  const pick = (colors: { from: string; to: string }) => onChange(withOwnColours(look, colors))
  return <fieldset className="your-selu-row">
    <legend>{copy.colour}</legend>
    <div className="your-selu-swatches">
      {seluCatalogue.palettes.map((palette) => <label key={palette.id} className={`your-selu-swatch${resolved.palette === palette.id ? ' is-chosen' : ''}`} title={labels[`palette.${palette.id}`] ?? palette.id}>
        <input type="radio" name={group} checked={resolved.palette === palette.id} onChange={() => onChange(changeLook(look, { palette: palette.id }))} />
        <i style={{ background: `linear-gradient(180deg, ${palette.from}, ${palette.to})` }} aria-hidden="true" />
        <span>{labels[`palette.${palette.id}`] ?? palette.id}</span>
      </label>)}
      <label className={`your-selu-swatch${own ? ' is-chosen' : ''}`}>
        <input type="radio" name={group} checked={own} onChange={() => pick(picked)} />
        <i className="is-own" style={own ? { background: `linear-gradient(180deg, ${resolved.from}, ${resolved.to})` } : undefined} aria-hidden="true" />
        <span>{copy.ownColours}</span>
      </label>
    </div>
    {own && <div className="your-selu-own">
      <label><span>{copy.colourTop}</span><input type="color" value={picked.from} onChange={(event) => pick({ from: event.target.value, to: picked.to })} /></label>
      <label><span>{copy.colourBottom}</span><input type="color" value={picked.to} onChange={(event) => pick({ from: picked.from, to: event.target.value })} /></label>
      {resolved.nudged && <p className="your-selu-hint" role="status">{copy.nudged}</p>}
    </div>}
  </fieldset>
}

/** A text field that saves when you leave it (or press Enter in a one-line field). */
function TextSetting({ label, hint, value, maxLength, multiline = false, required = false, requiredMessage, onSave }: {
  label: string; hint?: string; value: string; maxLength: number; multiline?: boolean; required?: boolean; requiredMessage?: string; onSave: (value: string) => void
}) {
  const [draft, setDraft] = useState(value)
  const [missing, setMissing] = useState(false)
  useEffect(() => setDraft(value), [value])
  const commit = () => {
    const next = draft.trim()
    if (required && !next) { setMissing(true); setDraft(value); return }
    if (next !== value) onSave(next)
    else setDraft(value)
  }
  const shared = {
    value: draft, maxLength,
    onBlur: commit,
  }
  return <Field label={label} hint={hint} error={missing ? requiredMessage : undefined}>
    {multiline
      ? <Textarea rows={4} {...shared} onChange={(event) => { setDraft(event.target.value); setMissing(false) }} />
      : <Input {...shared} onChange={(event) => { setDraft(event.target.value); setMissing(false) }} onKeyDown={(event) => { if (event.key === 'Enter') event.currentTarget.blur() }} />}
  </Field>
}

/** The time shown for the start of the day: the person's own or learned one, otherwise the end of quiet hours. */
export function dayStartShown(persona: { day_start_local: string | null; quiet_end_local: string }): string {
  return persona.day_start_local ?? persona.quiet_end_local
}

function TimeSetting({ label, value, onSave, hideLabel = false }: { label: string; value: string; onSave: (value: string) => void; hideLabel?: boolean }) {
  const [draft, setDraft] = useState(value)
  useEffect(() => setDraft(value), [value])
  return <label className="your-selu-time">
    {!hideLabel && <span>{label}</span>}
    <input type="time" className="selu-ui-control" aria-label={hideLabel ? label : undefined} value={draft} onChange={(event) => setDraft(event.target.value)}
      onBlur={() => { if (/^\d{2}:\d{2}$/.test(draft) && draft !== value) onSave(draft); else setDraft(value) }} />
  </label>
}
