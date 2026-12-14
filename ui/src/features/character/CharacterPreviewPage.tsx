import { useState } from 'react'
import { BrandMark } from '../../components/BrandMark'
import { SeluCharacter, describeSeluState } from '../../components/SeluCharacter'
import { SELU_STATES, resolveLook, seluCatalogue, type SeluLook, type SeluState } from '../../components/seluCharacterModel'
import { defineTranslations, useLanguage, useTranslations } from '../../i18n'
import './CharacterPreviewPage.css'

const messages = defineTranslations(
  {
    title: 'Meet your Selu',
    intro: 'Every mood and every look in one place. If your device is set to reduce motion, Selu holds still and changes gently.',
    tryTitle: 'Try a mood',
    tryHint: 'Choose a mood to see how Selu changes.',
    nameLabel: 'Name',
    statesTitle: 'Moods',
    shapesTitle: 'Body and ears',
    colorsTitle: 'Colours',
    freeColor: 'Your own colours',
    freeColorNudged: 'Too pale, so Selu adjusted it',
    accessoriesTitle: 'Things to wear',
    wornTogether: 'Worn together',
    dressedUp: 'A full look in every mood',
    unknownTitle: 'A look this version does not know',
    unknownHint: 'Parts that are not known fall back to the classic Selu.',
    brandTitle: 'The classic Selu',
    'state.resting': 'Resting',
    'state.thinking': 'Thinking',
    'state.has-something': 'Has something for you',
    'state.pleased': 'Pleased',
    'state.sorry': 'Sorry',
    'state.asleep': 'Asleep',
    'body.round': 'Round',
    'body.square': 'Squarer',
    'body.tall': 'Taller',
    'body.drop': 'Drop',
    'ears.round': 'round ears',
    'ears.pointed': 'pointed ears',
    'ears.floppy': 'floppy ears',
    'ears.none': 'no ears',
    'palette.blush': 'Blush',
    'palette.sunrise': 'Sunrise',
    'palette.lilac': 'Lilac',
    'palette.sky': 'Sky',
    'palette.mint': 'Mint',
    'accessory.glasses': 'Glasses',
    'accessory.hat': 'Hat',
    'accessory.beanie': 'Beanie',
    'accessory.bow': 'Bow',
    'accessory.headphones': 'Headphones',
    'accessory.scarf': 'Scarf',
    'accessory.bowtie': 'Bow tie',
  },
  {
    title: 'Lerne dein Selu kennen',
    intro: 'Jede Stimmung und jedes Aussehen an einem Ort. Wenn dein Gerät Bewegungen reduziert, hält Selu still und wechselt sanft.',
    tryTitle: 'Stimmung ausprobieren',
    tryHint: 'Wähle eine Stimmung und sieh, wie Selu sich verändert.',
    nameLabel: 'Name',
    statesTitle: 'Stimmungen',
    shapesTitle: 'Körper und Ohren',
    colorsTitle: 'Farben',
    freeColor: 'Deine eigenen Farben',
    freeColorNudged: 'Zu blass, deshalb hat Selu sie angepasst',
    accessoriesTitle: 'Zum Anziehen',
    wornTogether: 'Zusammen getragen',
    dressedUp: 'Ein ganzes Aussehen in jeder Stimmung',
    unknownTitle: 'Ein Aussehen, das diese Version nicht kennt',
    unknownHint: 'Unbekannte Teile werden durch das klassische Selu ersetzt.',
    brandTitle: 'Das klassische Selu',
    'state.resting': 'Ruhig',
    'state.thinking': 'Denkt nach',
    'state.has-something': 'Hat etwas für dich',
    'state.pleased': 'Freut sich',
    'state.sorry': 'Tut ihm leid',
    'state.asleep': 'Schläft',
    'body.round': 'Rund',
    'body.square': 'Eckiger',
    'body.tall': 'Höher',
    'body.drop': 'Tropfen',
    'ears.round': 'runde Ohren',
    'ears.pointed': 'spitze Ohren',
    'ears.floppy': 'Schlappohren',
    'ears.none': 'keine Ohren',
    'palette.blush': 'Rosé',
    'palette.sunrise': 'Sonnenaufgang',
    'palette.lilac': 'Flieder',
    'palette.sky': 'Himmel',
    'palette.mint': 'Minze',
    'accessory.glasses': 'Brille',
    'accessory.hat': 'Hut',
    'accessory.beanie': 'Mütze',
    'accessory.bow': 'Schleife',
    'accessory.headphones': 'Kopfhörer',
    'accessory.scarf': 'Schal',
    'accessory.bowtie': 'Fliege',
  },
)

const dressedUp: SeluLook = { body: 'tall', ears: 'pointed', colors: { from: '#8fd3ff', to: '#3a6ff2' }, accessories: ['glasses', 'scarf'] }
const freeColors: SeluLook = { colors: { from: '#f6a13c', to: '#d9482b' } }
const paleColors: SeluLook = { colors: { from: '#fff6c9', to: '#fdfdfd' } }
const unknownLook = { body: 'cube-from-the-future', ears: 'antennae', palette: 'aurora', accessories: ['jetpack'] }

export function CharacterPreviewPage() {
  const copy = useTranslations(messages) as Record<string, string>
  const language = useLanguage()
  const [state, setState] = useState<SeluState>('resting')
  const [name, setName] = useState('Mira')
  // A fresh key replays a one-off mood when it is chosen again.
  const [round, setRound] = useState(0)
  const label = (group: string, id: string) => copy[`${group}.${id}`] ?? id

  return <main className="character-preview">
    <header>
      <h1>{copy.title}</h1>
      <p>{copy.intro}</p>
    </header>

    <section className="character-stage" aria-labelledby="character-try">
      <h2 id="character-try">{copy.tryTitle}</h2>
      <p>{copy.tryHint}</p>
      <div className="character-stage-row">
        <SeluCharacter key={round} look={dressedUp} state={state} name={name} size={144} />
        <div className="character-stage-controls">
          <label>{copy.nameLabel}<input value={name} onChange={(event) => setName(event.target.value)} /></label>
          <div className="character-chips" role="group" aria-label={copy.tryTitle}>
            {SELU_STATES.map((id) => <button key={id} type="button" aria-pressed={state === id} onClick={() => { setState(id); if (id === state) setRound((value) => value + 1) }}>{label('state', id)}</button>)}
          </div>
          <p className="character-caption" aria-hidden="true">{describeSeluState(state, name, language)}</p>
        </div>
      </div>
    </section>

    <Section title={copy.statesTitle}>
      {SELU_STATES.map((id) => <Tile key={id} caption={label('state', id)}><SeluCharacter state={id} name={name} announce={false} size={88} /></Tile>)}
    </Section>

    <Section title={copy.dressedUp}>
      {SELU_STATES.map((id) => <Tile key={id} caption={label('state', id)}><SeluCharacter look={dressedUp} state={id} name={name} announce={false} size={88} /></Tile>)}
    </Section>

    <Section title={copy.shapesTitle}>
      {seluCatalogue.bodies.flatMap((body) => seluCatalogue.ears.map((ears) => <Tile key={`${body.id}-${ears.id}`} caption={`${label('body', body.id)}, ${label('ears', ears.id)}`}>
        <SeluCharacter look={{ body: body.id, ears: ears.id }} name={name} announce={false} size={72} />
      </Tile>))}
    </Section>

    <Section title={copy.colorsTitle}>
      {seluCatalogue.palettes.map((palette) => <Tile key={palette.id} caption={label('palette', palette.id)}><SeluCharacter look={{ palette: palette.id }} name={name} announce={false} size={72} /></Tile>)}
      <Tile caption={copy.freeColor}><SeluCharacter look={freeColors} name={name} announce={false} size={72} /></Tile>
      <Tile caption={resolveLook(paleColors).nudged ? copy.freeColorNudged : copy.freeColor}><SeluCharacter look={paleColors} name={name} announce={false} size={72} /></Tile>
    </Section>

    <Section title={copy.accessoriesTitle}>
      {seluCatalogue.accessories.map((part) => <Tile key={part.id} caption={label('accessory', part.id)}><SeluCharacter look={{ accessories: [part.id] }} name={name} announce={false} size={72} /></Tile>)}
      {seluCatalogue.bodies.map((body) => <Tile key={body.id} caption={`${copy.wornTogether}: ${label('body', body.id)}`}>
        <SeluCharacter look={{ body: body.id, ears: 'floppy', palette: 'lilac', accessories: ['hat', 'glasses', 'bowtie', 'headphones'] }} name={name} announce={false} size={72} />
      </Tile>)}
    </Section>

    <Section title={copy.unknownTitle} hint={copy.unknownHint}>
      <Tile caption={copy.unknownTitle}><SeluCharacter look={unknownLook} name={name} announce={false} size={72} /></Tile>
      <Tile caption={copy.brandTitle}><BrandMark animated /></Tile>
      <Tile caption={copy.brandTitle}><BrandMark compact /></Tile>
    </Section>
  </main>
}

function Section({ title, hint, children }: { title: string; hint?: string; children: React.ReactNode }) {
  return <section>
    <h2>{title}</h2>
    {hint && <p>{hint}</p>}
    <div className="character-grid">{children}</div>
  </section>
}

function Tile({ caption, children }: { caption: string; children: React.ReactNode }) {
  return <figure className="character-tile">{children}<figcaption>{caption}</figcaption></figure>
}
