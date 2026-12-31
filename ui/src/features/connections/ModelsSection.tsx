import { useEffect, useState, type ReactNode } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Brain, Image, Sparkles } from 'lucide-react'
import { defineTranslations, useTranslations } from '../../i18n'
import { useNotices, useQueryErrorNotice } from '../../notices'
import { Button, Field, Input, Select, StatusBadge } from '../../shared/ui'
import { ManagementLoading, ManagementSection, ManagementSheet, OverviewCard, OverviewGrid } from '../management/Management'
import { connectionsApi, type DocumentReading, type ModelDefaults, type ModelSelection, type ToolPictures } from './api'
import { serviceName } from './serviceName'
import { canSaveModel, isChosen, isValidCreativity, modelDefaultsInput, type ModelSlot } from './usage'

const messages = defineTranslations({
  title: 'Which models Selu uses',
  description: 'A model is the part of an AI service that does the thinking. Bigger models are cleverer and cost more; smaller ones are quick and cheap.',
  loadError: 'The model choices could not be loaded',
  retry: 'Try again',
  connectFirst: 'Connect an AI service above first. Then you can choose its models here.',
  main: 'Main model',
  mainBody: 'Answers you and does the real work. Pick the best model you are happy to pay for.',
  utility: 'Background model',
  utilityBody: 'A smaller, cheaper model for background thinking: naming conversations, noticing facts, writing summaries.',
  image: 'Picture model',
  imageBody: 'Used when you ask Selu to make or change a picture.',
  notChosen: 'Not chosen yet',
  usesMain: 'Uses the main model',
  noPictures: 'No pictures',
  choose: 'Choose',
  change: 'Change',
  service: 'AI service',
  model: 'Model',
  pickService: 'Choose a service…',
  pickModel: 'Choose a model…',
  sameAsMain: 'Same as the main model',
  none: 'None — Selu makes no pictures',
  modelsLoading: 'Loading models…',
  modelsError: 'The models of this service could not be loaded. Check that the service is connected.',
  more: 'More options',
  creativity: 'Creativity',
  creativityHint: 'From 0 to 2. Lower is more predictable, higher is more playful. Most people leave this at 0.7.',
  creativityInvalid: 'Enter a number from 0 to 2.',
  pictures: 'Pictures from skills',
  picturesHint: 'A skill can show Selu a picture, for example a web page or a table that is a picture. Selu then looks at it itself instead of relying on recognised text. Pictures make a request cost a little more.',
  picturesAuto: 'Automatic: when the model can look at pictures',
  picturesOn: 'Always: for a model that can see but Selu does not know',
  picturesOff: 'Never: text only',
  picturesShown: 'With the model chosen now, Selu looks at pictures.',
  picturesNotShown: 'With the model chosen now, Selu works with text only.',
  documents: 'PDFs you send',
  documentsHint: 'How Selu reads a PDF you add to a message. Long PDFs are always read piece by piece, so they never cost more than the pages Selu needs.',
  documentsAuto: 'Automatic: the best way for the model',
  documentsText: 'As text: short PDFs are read as their text',
  documentsTools: 'Piece by piece: Selu looks up only the pages it needs',
  documentsAsFile: 'With the model chosen now, Selu gets a short PDF as it is, with its pictures and tables.',
  documentsAsText: 'With the model chosen now, Selu reads the text of a short PDF and looks at single pages when it has to.',
  utilityHint: 'Leave this on “Same as the main model” if you do not want a second model. A small model here keeps the cost of background thinking low.',
  save: 'Save',
  cancel: 'Cancel',
  close: 'Close panel',
  saved: 'Model saved',
  saveError: 'The model was not saved',
}, {
  title: 'Welche Modelle Selu verwendet',
  description: 'Ein Modell ist der Teil eines KI-Dienstes, der das Denken übernimmt. Größere Modelle sind klüger und kosten mehr; kleinere sind schnell und günstig.',
  loadError: 'Die Modellauswahl konnte nicht geladen werden',
  retry: 'Erneut versuchen',
  connectFirst: 'Verbinde zuerst oben einen KI-Dienst. Danach kannst du hier seine Modelle auswählen.',
  main: 'Hauptmodell',
  mainBody: 'Antwortet dir und erledigt die eigentliche Arbeit. Wähle das beste Modell, das du bezahlen möchtest.',
  utility: 'Hintergrundmodell',
  utilityBody: 'Ein kleineres, günstigeres Modell für das Denken im Hintergrund: Unterhaltungen benennen, Fakten bemerken, Zusammenfassungen schreiben.',
  image: 'Bildmodell',
  imageBody: 'Wird verwendet, wenn du Selu bittest, ein Bild zu erstellen oder zu ändern.',
  notChosen: 'Noch nicht ausgewählt',
  usesMain: 'Verwendet das Hauptmodell',
  noPictures: 'Keine Bilder',
  choose: 'Auswählen',
  change: 'Ändern',
  service: 'KI-Dienst',
  model: 'Modell',
  pickService: 'Dienst auswählen…',
  pickModel: 'Modell auswählen…',
  sameAsMain: 'Wie das Hauptmodell',
  none: 'Keins – Selu erstellt keine Bilder',
  modelsLoading: 'Modelle werden geladen…',
  modelsError: 'Die Modelle dieses Dienstes konnten nicht geladen werden. Prüfe, ob der Dienst verbunden ist.',
  more: 'Weitere Optionen',
  creativity: 'Kreativität',
  creativityHint: 'Von 0 bis 2. Niedriger ist berechenbarer, höher verspielter. Die meisten lassen den Wert bei 0,7.',
  creativityInvalid: 'Gib eine Zahl von 0 bis 2 ein.',
  pictures: 'Bilder von Skills',
  picturesHint: 'Ein Skill kann Selu ein Bild zeigen, zum Beispiel eine Webseite oder eine Tabelle, die ein Bild ist. Selu sieht es sich dann selbst an, statt sich auf erkannten Text zu verlassen. Mit Bildern kostet eine Anfrage etwas mehr.',
  picturesAuto: 'Automatisch: wenn das Modell Bilder ansehen kann',
  picturesOn: 'Immer: für ein Modell, das sehen kann, das Selu aber nicht kennt',
  picturesOff: 'Nie: nur Text',
  picturesShown: 'Mit dem jetzt gewählten Modell sieht sich Selu Bilder an.',
  picturesNotShown: 'Mit dem jetzt gewählten Modell arbeitet Selu nur mit Text.',
  documents: 'PDFs, die du sendest',
  documentsHint: 'Wie Selu ein PDF liest, das du einer Nachricht hinzufügst. Lange PDFs werden immer Stück für Stück gelesen und kosten so nie mehr als die Seiten, die Selu braucht.',
  documentsAuto: 'Automatisch: so, wie es für das Modell am besten ist',
  documentsText: 'Als Text: kurze PDFs werden als ihr Text gelesen',
  documentsTools: 'Stück für Stück: Selu schlägt nur die Seiten nach, die es braucht',
  documentsAsFile: 'Mit dem jetzt gewählten Modell bekommt Selu ein kurzes PDF so, wie es ist, mit Bildern und Tabellen.',
  documentsAsText: 'Mit dem jetzt gewählten Modell liest Selu den Text eines kurzen PDFs und sieht sich einzelne Seiten an, wenn es nötig ist.',
  utilityHint: 'Lass hier „Wie das Hauptmodell“ stehen, wenn du kein zweites Modell möchtest. Ein kleines Modell hält die Kosten für das Denken im Hintergrund niedrig.',
  save: 'Speichern',
  cancel: 'Abbrechen',
  close: 'Bereich schließen',
  saved: 'Modell gespeichert',
  saveError: 'Das Modell wurde nicht gespeichert',
})
type Copy = { [K in keyof typeof messages.en]: string }

const selectionOf = (defaults: ModelDefaults, slot: ModelSlot): ModelSelection =>
  slot === 'main' ? defaults.default_model : slot === 'utility' ? defaults.default_utility_model : defaults.default_image_model

/** The main, background and picture model: three calm cards, one sheet to choose. */
export function ModelsSection() {
  const copy = useTranslations(messages), cache = useQueryClient()
  const defaults = useQuery({ queryKey: ['model-defaults'], queryFn: connectionsApi.modelDefaults, retry: false })
  useQueryErrorNotice(defaults.error, copy.loadError)
  const [slot, setSlot] = useState<ModelSlot | null>(null)
  const slots: Array<{ slot: ModelSlot; icon: ReactNode; title: string; body: string; empty: string; emptyTone: 'warning' | 'neutral' }> = [
    { slot: 'main', icon: <Brain />, title: copy.main, body: copy.mainBody, empty: copy.notChosen, emptyTone: 'warning' },
    { slot: 'utility', icon: <Sparkles />, title: copy.utility, body: copy.utilityBody, empty: copy.usesMain, emptyTone: 'neutral' },
    { slot: 'image', icon: <Image />, title: copy.image, body: copy.imageBody, empty: copy.noPictures, emptyTone: 'neutral' },
  ]
  return <ManagementSection title={copy.title} description={copy.description}>
    {defaults.isPending ? <ManagementLoading /> : defaults.isError || !defaults.data ? <div className="final-callout ai-services-retry"><span>{copy.loadError}</span><Button size="sm" loading={defaults.isFetching} onClick={() => void defaults.refetch()}>{copy.retry}</Button></div> : <>
      {!defaults.data.providers.length && <div className="final-callout">{copy.connectFirst}</div>}
      <OverviewGrid>{slots.map((item) => {
        const selection = selectionOf(defaults.data, item.slot), chosen = isChosen(selection)
        const service = ((found) => found ? serviceName(found) : selection.provider_id)(defaults.data.providers.find((provider) => provider.id === selection.provider_id))
        return <OverviewCard
          key={item.slot}
          icon={item.icon}
          status={<StatusBadge tone={chosen ? 'success' : item.emptyTone}>{chosen ? service : item.empty}</StatusBadge>}
          title={item.title}
          description={item.body}
          meta={chosen ? <span className="ai-services-model-id">{selection.model_id}</span> : undefined}
          actions={<Button size="sm" variant={!chosen && item.slot === 'main' ? 'primary' : 'secondary'} disabled={!defaults.data.providers.length} aria-label={`${chosen ? copy.change : copy.choose}: ${item.title}`} onClick={() => setSlot(item.slot)}>{chosen ? copy.change : copy.choose}</Button>}
        />
      })}</OverviewGrid>
      <ModelSheet slot={slot} defaults={defaults.data} copy={copy} onClose={() => setSlot(null)} onSaved={async () => { await cache.invalidateQueries({ queryKey: ['model-defaults'] }); void cache.invalidateQueries({ queryKey: ['skills'] }); setSlot(null) }} />
    </>}
  </ManagementSection>
}

function ModelSheet({ slot, defaults, copy, onClose, onSaved }: { slot: ModelSlot | null; defaults: ModelDefaults; copy: Copy; onClose: () => void; onSaved: () => Promise<void> }) {
  const notices = useNotices()
  const [service, setService] = useState(''), [model, setModel] = useState(''), [creativity, setCreativity] = useState('0.7'), [pictures, setPictures] = useState<ToolPictures>('auto'), [documents, setDocuments] = useState<DocumentReading>('auto'), [error, setError] = useState('')
  useEffect(() => {
    if (!slot) return
    const current = selectionOf(defaults, slot)
    setService(current.provider_id); setModel(current.model_id); setCreativity(String(defaults.default_model.temperature ?? 0.7)); setPictures(defaults.tool_pictures ?? 'auto'); setDocuments(defaults.documents ?? 'auto'); setError('')
    // Only when the sheet opens: saving reloads `defaults`, which must not reset what is being edited.
  }, [slot])
  const models = useQuery({ queryKey: ['provider-models', service], queryFn: () => connectionsApi.models(service), enabled: Boolean(slot && service), retry: false, staleTime: 60_000 })
  const save = useMutation({
    mutationFn: async () => { await connectionsApi.setModelDefaults(modelDefaultsInput(slot!, service, model, Number(creativity), defaults.tool_pictures ? pictures : undefined, defaults.documents ? documents : undefined)); await onSaved() },
    onSuccess: () => notices.success(copy.saved),
    onError: (problem) => notices.error(problem, copy.saveError),
  })
  const submit = () => {
    if (!slot) return
    if (slot === 'main' && !isValidCreativity(creativity)) { setError(copy.creativityInvalid); return }
    save.mutate()
  }
  // Keep the saved model selectable even when the service does not list it (or its list cannot be loaded).
  const options = models.data ?? []
  const listed = !model || options.some((item) => item.id === model)
  const title = slot === 'utility' ? copy.utility : slot === 'image' ? copy.image : copy.main
  const body = slot === 'utility' ? copy.utilityBody : slot === 'image' ? copy.imageBody : copy.mainBody
  return <ManagementSheet
    open={Boolean(slot)}
    title={title}
    description={body}
    closeLabel={copy.close}
    onClose={onClose}
    busy={save.isPending}
    actions={<><Button onClick={onClose} disabled={save.isPending}>{copy.cancel}</Button><Button variant="primary" loading={save.isPending} disabled={!slot || !canSaveModel(slot, service, model)} onClick={submit}>{copy.save}</Button></>}
  >
    <div className="management-form">
      {slot === 'utility' && <p className="management-muted ai-services-flush">{copy.utilityHint}</p>}
      <Field label={copy.service}>
        <Select value={service} onChange={(event) => { setService(event.target.value); setModel('') }}>
          <option value="" disabled={slot === 'main'}>{slot === 'main' ? copy.pickService : slot === 'utility' ? copy.sameAsMain : copy.none}</option>
          {defaults.providers.map((provider) => <option key={provider.id} value={provider.id}>{serviceName(provider)}</option>)}
          {service && !defaults.providers.some((provider) => provider.id === service) && <option value={service}>{service}</option>}
        </Select>
      </Field>
      {service && <Field label={copy.model} hint={models.isPending ? copy.modelsLoading : undefined} error={models.isError ? copy.modelsError : undefined}>
        <Select value={model} onChange={(event) => setModel(event.target.value)}>
          <option value="" disabled>{copy.pickModel}</option>
          {!listed && <option value={model}>{model}</option>}
          {options.map((item) => <option key={item.id} value={item.id}>{item.name || item.id}</option>)}
        </Select>
      </Field>}
      {slot === 'main' && <details>
        <summary>{copy.more}</summary>
        <div><Field label={copy.creativity} hint={copy.creativityHint} error={error || undefined}><Input type="number" inputMode="decimal" min="0" max="2" step="0.1" value={creativity} onChange={(event) => { setCreativity(event.target.value); setError('') }} /></Field></div>
        {defaults.tool_pictures && <div><Field label={copy.pictures} hint={`${copy.picturesHint} ${pictures === defaults.tool_pictures ? (defaults.tool_pictures_shown ? copy.picturesShown : copy.picturesNotShown) : ''}`.trim()}>
          <Select value={pictures} onChange={(event) => setPictures(event.target.value as ToolPictures)}>
            <option value="auto">{copy.picturesAuto}</option>
            <option value="on">{copy.picturesOn}</option>
            <option value="off">{copy.picturesOff}</option>
          </Select>
        </Field></div>}
        {defaults.documents && <div><Field label={copy.documents} hint={`${copy.documentsHint} ${documents === 'auto' && defaults.documents === 'auto' ? (defaults.documents_as_file ? copy.documentsAsFile : copy.documentsAsText) : ''}`.trim()}>
          <Select value={documents} onChange={(event) => setDocuments(event.target.value as DocumentReading)}>
            <option value="auto">{copy.documentsAuto}</option>
            <option value="text">{copy.documentsText}</option>
            <option value="tools">{copy.documentsTools}</option>
          </Select>
        </Field></div>}
      </details>}
    </div>
  </ManagementSheet>
}
