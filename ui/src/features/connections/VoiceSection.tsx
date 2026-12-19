import { useEffect, useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { AudioLines } from 'lucide-react'
import { defineTranslations, useTranslations } from '../../i18n'
import { useNotices, useQueryErrorNotice } from '../../notices'
import { Button, Field, Input, SecretField, Select, StatusBadge } from '../../shared/ui'
import { ManagementLoading, ManagementSection, ManagementSheet, OverviewCard, OverviewGrid } from '../management/Management'
import { connectionsApi, type VoiceKind, type VoiceRefusal, type VoiceSettingsView } from './api'
import { serviceName } from './serviceName'
import { canSaveVoice, voiceOfferingsFor } from './usage'

export const voiceMessages = defineTranslations({
  title: 'How Selu talks with you',
  description: 'When you talk with Selu instead of writing, it can hold the conversation itself: it listens while it speaks, and you can talk over it. Without this, your phone listens and reads the answers aloud by itself, and in the browser you can only write.',
  loadError: 'The voice choice could not be loaded',
  retry: 'Try again',
  card: 'Voice',
  cardBody: 'Which service gives Selu its ears and its voice.',
  off: 'The phone’s own voice',
  speechToSpeech: 'One voice model listens, thinks and speaks',
  voiceFront: 'A voice in front, Selu thinks as always',
  choose: 'Choose',
  change: 'Change',
  kind: 'How Selu talks',
  offHint: 'Nothing is sent to a voice service. Your phone turns what you say into text and reads the answer aloud. In the browser there is no talking, only writing.',
  speechToSpeechHint: 'The quickest to answer. The voice model does the thinking in the conversation; it uses your skills and what Selu knows, and Selu checks everything it wants to do.',
  voiceFrontHint: 'The voice only listens and speaks. Everything is thought through by the same model that answers you in writing, so answers are as good as written ones and take a moment longer.',
  service: 'Voice service',
  pickService: 'Choose a service…',
  needsKey: '{service} — connect it above first',
  model: 'Voice model',
  voice: 'Voice',
  voiceGerman: '{voice} (made for German)',
  thinking: 'Model that thinks during a conversation',
  thinkingHint: 'A quicker model here makes spoken answers come sooner.',
  sameAsMain: 'Same as the main model',
  pickModel: 'Choose a model…',
  silence: 'End after silence (seconds)',
  silenceHint: 'A conversation ends by itself when nobody has said anything for this long. From {min} to {max}.',
  silenceInvalid: 'Enter a number from {min} to {max}.',
  privacy: 'While you talk, the sound of your voice goes through your Selu to this service, together with what Selu needs to answer. Your phone and browser never talk to the service themselves.',
  save: 'Save',
  cancel: 'Cancel',
  close: 'Close panel',
  saved: 'Voice saved',
  saveError: 'The voice was not saved',
  check: 'Try it',
  checking: 'Trying…',
  checkLabel: 'Try the voice service',
  works: 'The voice service answers',
  worksBody: 'Selu could open a connection to it. Nothing was said or sent.',
  checkError: 'The voice service could not be tried',
  needsAttention: 'Needs attention',
  problemTitle: 'The voice doesn’t work right now',
  problemFallback: 'Until this is sorted out, phones and browsers use their own voice.',
  reasonCredentials: 'The voice service didn’t accept the access key. Check that it is the right one, still valid, and entered completely.',
  reasonNotPermitted: 'The access key works, but it isn’t allowed to hold voice conversations. Give it that permission at the service, then try again.',
  reasonModelUnavailable: 'The service doesn’t offer this voice model to your account, or not in this region. Pick another model or region, or switch the model on at the service.',
  reasonUnreachable: 'Selu couldn’t reach the voice service. Check that this Selu can get out to the internet, then try again.',
  reasonOther: 'The voice service turned the connection down. Selu’s log has what it said.',
  reasonNotSetUp: 'The voice service is missing its access key. Open the voice and enter it.',
  awsTitle: 'Access key for Amazon’s voice',
  awsHint: 'Amazon’s voice doesn’t accept the Bedrock key Selu writes with. It needs an AWS access key of its own, allowed to use Bedrock models.',
  awsKeyId: 'Access key ID',
  awsSecret: 'Secret access key',
  awsSecretNew: 'Encrypted when saved and never shown again.',
  awsSecretExisting: 'Leave both empty to keep the key that is saved.',
  awsRegion: 'AWS region',
  awsRegionHint: 'Amazon’s voice exists in these regions only.',
  show: 'Show value',
  hide: 'Hide value',
}, {
  title: 'Wie Selu mit dir spricht',
  description: 'Wenn du mit Selu sprichst statt zu schreiben, kann es das Gespräch selbst führen: Es hört zu, während es spricht, und du kannst ihm ins Wort fallen. Ohne das hört dein Handy selbst zu und liest die Antworten vor, und im Browser kannst du nur schreiben.',
  loadError: 'Die Auswahl der Stimme konnte nicht geladen werden',
  retry: 'Erneut versuchen',
  card: 'Stimme',
  cardBody: 'Welcher Dienst Selu Ohren und Stimme gibt.',
  off: 'Die Stimme des Handys',
  speechToSpeech: 'Ein Sprachmodell hört zu, denkt und spricht',
  voiceFront: 'Eine Stimme vorn, Selu denkt wie immer',
  choose: 'Auswählen',
  change: 'Ändern',
  kind: 'Wie Selu spricht',
  offHint: 'Nichts geht an einen Sprachdienst. Dein Handy macht aus dem, was du sagst, Text und liest die Antwort vor. Im Browser kannst du dann nicht sprechen, nur schreiben.',
  speechToSpeechHint: 'Antwortet am schnellsten. Das Sprachmodell denkt im Gespräch selbst; es nutzt deine Fähigkeiten und das, was Selu weiß, und Selu prüft alles, was es tun möchte.',
  voiceFrontHint: 'Die Stimme hört nur zu und spricht. Gedacht wird mit demselben Modell, das dir auch schriftlich antwortet – die Antworten sind so gut wie geschriebene und brauchen einen Moment länger.',
  service: 'Sprachdienst',
  pickService: 'Dienst auswählen…',
  needsKey: '{service} – zuerst oben verbinden',
  model: 'Sprachmodell',
  voice: 'Stimme',
  voiceGerman: '{voice} (für Deutsch gemacht)',
  thinking: 'Modell, das im Gespräch denkt',
  thinkingHint: 'Mit einem schnelleren Modell kommen gesprochene Antworten früher.',
  sameAsMain: 'Wie das Hauptmodell',
  pickModel: 'Modell auswählen…',
  silence: 'Beenden nach Stille (Sekunden)',
  silenceHint: 'Ein Gespräch endet von selbst, wenn so lange niemand etwas gesagt hat. Von {min} bis {max}.',
  silenceInvalid: 'Gib eine Zahl von {min} bis {max} ein.',
  privacy: 'Während du sprichst, geht der Ton deiner Stimme über dein Selu an diesen Dienst – zusammen mit dem, was Selu zum Antworten braucht. Dein Handy und dein Browser sprechen nie selbst mit dem Dienst.',
  save: 'Speichern',
  cancel: 'Abbrechen',
  close: 'Bereich schließen',
  saved: 'Stimme gespeichert',
  saveError: 'Die Stimme wurde nicht gespeichert',
  check: 'Ausprobieren',
  checking: 'Wird ausprobiert…',
  checkLabel: 'Sprachdienst ausprobieren',
  works: 'Der Sprachdienst antwortet',
  worksBody: 'Selu konnte eine Verbindung zu ihm öffnen. Es wurde nichts gesagt und nichts gesendet.',
  checkError: 'Der Sprachdienst konnte nicht ausprobiert werden',
  needsAttention: 'Braucht dich',
  problemTitle: 'Die Stimme funktioniert gerade nicht',
  problemFallback: 'Bis das geklärt ist, nutzen Handys und Browser ihre eigene Stimme.',
  reasonCredentials: 'Der Sprachdienst hat den Zugangsschlüssel nicht angenommen. Prüfe, ob es der richtige ist, ob er noch gilt und ob er vollständig eingetragen ist.',
  reasonNotPermitted: 'Der Zugangsschlüssel funktioniert, darf aber keine Sprachgespräche führen. Gib ihm beim Dienst diese Berechtigung und versuche es noch einmal.',
  reasonModelUnavailable: 'Der Dienst bietet dieses Sprachmodell für dein Konto nicht an, oder nicht in dieser Region. Wähle ein anderes Modell oder eine andere Region, oder schalte das Modell beim Dienst frei.',
  reasonUnreachable: 'Selu hat den Sprachdienst nicht erreicht. Prüfe, ob dieses Selu ins Internet kommt, und versuche es noch einmal.',
  reasonOther: 'Der Sprachdienst hat die Verbindung abgelehnt. Was er gesagt hat, steht in Selus Protokoll.',
  reasonNotSetUp: 'Dem Sprachdienst fehlt sein Zugangsschlüssel. Öffne die Stimme und trage ihn ein.',
  awsTitle: 'Zugangsschlüssel für Amazons Stimme',
  awsHint: 'Amazons Stimme nimmt den Bedrock-Schlüssel nicht an, mit dem Selu schreibt. Sie braucht einen eigenen AWS-Zugangsschlüssel, der Bedrock-Modelle nutzen darf.',
  awsKeyId: 'Zugangsschlüssel-ID',
  awsSecret: 'Geheimer Zugangsschlüssel',
  awsSecretNew: 'Wird beim Speichern verschlüsselt und danach nicht mehr angezeigt.',
  awsSecretExisting: 'Lass beide Felder leer, um den gespeicherten Schlüssel zu behalten.',
  awsRegion: 'AWS-Region',
  awsRegionHint: 'Amazons Stimme gibt es nur in diesen Regionen.',
  show: 'Wert anzeigen',
  hide: 'Wert ausblenden',
})
type Copy = { [K in keyof typeof voiceMessages.en]: string }
type Service = { id: string; display_name: string }

/** What an administrator reads when the voice service refused: what happened and what to do. */
export const voiceRefusalText = (reason: VoiceRefusal, copy: Pick<Copy, 'reasonCredentials' | 'reasonNotPermitted' | 'reasonModelUnavailable' | 'reasonUnreachable' | 'reasonOther' | 'reasonNotSetUp'>) =>
  reason === 'credentials' ? copy.reasonCredentials
    : reason === 'not_permitted' ? copy.reasonNotPermitted
      : reason === 'model_unavailable' ? copy.reasonModelUnavailable
        : reason === 'unreachable' ? copy.reasonUnreachable
          : reason === 'not_set_up' ? copy.reasonNotSetUp
            : copy.reasonOther

/** Why the voice doesn't work, if it doesn't: the key is missing, or the service last refused. */
export const voiceProblem = (view: Pick<VoiceSettingsView, 'settings' | 'ready' | 'problem'>): VoiceRefusal | null =>
  view.settings.kind === 'off' ? null : view.ready === false ? 'not_set_up' : view.problem?.reason ?? null

export const voiceKindName = (kind: VoiceKind, copy: Pick<Copy, 'off' | 'speechToSpeech' | 'voiceFront'>) =>
  kind === 'speech_to_speech' ? copy.speechToSpeech : kind === 'voice_front' ? copy.voiceFront : copy.off

/** Which voice service Selu talks through: one calm card, one sheet to choose. */
export function VoiceSection({ services }: { services: readonly Service[] }) {
  const copy = useTranslations(voiceMessages), cache = useQueryClient()
  const voice = useQuery({ queryKey: ['voice-settings'], queryFn: connectionsApi.voice, retry: false })
  useQueryErrorNotice(voice.error, copy.loadError)
  const [open, setOpen] = useState(false)
  const notices = useNotices()
  const name = (id: string) => ((found) => found ? serviceName(found) : id)(services.find((service) => service.id === id))
  // Opens a connection to the chosen service and closes it again; why it refuses then stands on the page.
  const check = useMutation({
    mutationFn: connectionsApi.checkVoice,
    onSuccess: (result) => { if (result.ok) notices.success(copy.works, copy.worksBody); void cache.invalidateQueries({ queryKey: ['voice-settings'] }) },
    onError: (problem) => notices.error(problem, copy.checkError),
  })
  const problem = voice.data ? voiceProblem(voice.data) : null
  return <ManagementSection title={copy.title} description={copy.description}>
    {voice.isPending ? <ManagementLoading cards={1} /> : voice.isError || !voice.data ? <div className="final-callout ai-services-retry"><span>{copy.loadError}</span><Button size="sm" loading={voice.isFetching} onClick={() => void voice.refetch()}>{copy.retry}</Button></div> : <>
      <OverviewGrid><OverviewCard
        icon={<AudioLines />}
        status={<StatusBadge tone={voice.data.settings.kind === 'off' ? 'neutral' : problem ? 'warning' : 'success'}>{voice.data.settings.kind === 'off' ? copy.off : problem ? copy.needsAttention : name(voice.data.settings.provider_id)}</StatusBadge>}
        title={copy.card}
        description={voice.data.settings.kind === 'off' ? copy.cardBody : voiceKindName(voice.data.settings.kind, copy)}
        meta={voice.data.settings.kind === 'off' ? undefined : <span className="ai-services-model-id">{voice.data.settings.model_id} · {voice.data.settings.voice}</span>}
        actions={<>
          {voice.data.settings.kind !== 'off' && <Button size="sm" aria-label={copy.checkLabel} loading={check.isPending} onClick={() => check.mutate()}>{check.isPending ? copy.checking : copy.check}</Button>}
          <Button size="sm" aria-label={`${voice.data.settings.kind === 'off' ? copy.choose : copy.change}: ${copy.card}`} onClick={() => setOpen(true)}>{voice.data.settings.kind === 'off' ? copy.choose : copy.change}</Button>
        </>}
      /></OverviewGrid>
      {problem && <div className="final-callout" role="status"><span><strong>{copy.problemTitle}</strong><br />{voiceRefusalText(problem, copy)} {copy.problemFallback}</span></div>}
      <VoiceSheet open={open} view={voice.data} services={services} name={name} copy={copy} onClose={() => setOpen(false)} onSaved={(saved) => { cache.setQueryData(['voice-settings'], saved); setOpen(false) }} />
    </>}
  </ManagementSection>
}

function VoiceSheet({ open, view, services, name, copy, onClose, onSaved }: { open: boolean; view: VoiceSettingsView; services: readonly Service[]; name: (id: string) => string; copy: Copy; onClose: () => void; onSaved: (saved: VoiceSettingsView) => void }) {
  const notices = useNotices()
  const [kind, setKind] = useState<VoiceKind>('off'), [service, setService] = useState(''), [model, setModel] = useState(''), [voice, setVoice] = useState('')
  const [thinkingService, setThinkingService] = useState(''), [thinkingModel, setThinkingModel] = useState(''), [silence, setSilence] = useState('60'), [error, setError] = useState('')
  const [awsKeyId, setAwsKeyId] = useState(''), [awsSecret, setAwsSecret] = useState(''), [awsRegion, setAwsRegion] = useState('')
  useEffect(() => {
    if (!open) return
    const current = view.settings
    setKind(current.kind); setService(current.provider_id); setModel(current.model_id); setVoice(current.voice)
    setThinkingService(current.thinking_provider_id); setThinkingModel(current.thinking_model_id); setSilence(String(current.silence_seconds)); setError('')
    // The stored key is never sent back: the fields start empty and stay empty to keep it.
    setAwsKeyId(''); setAwsSecret(''); setAwsRegion(current.aws_region || view.aws_regions?.[0] || '')
    // Only when the sheet opens: saving replaces `view`, which must not reset what is being edited.
  }, [open])
  const offerings = voiceOfferingsFor(view.offerings, kind)
  const offering = offerings.find((item) => item.provider_id === service)
  const thinkingModels = useQuery({ queryKey: ['provider-models', thinkingService], queryFn: () => connectionsApi.models(thinkingService), enabled: Boolean(open && kind === 'voice_front' && thinkingService), retry: false, staleTime: 60_000 })
  const limits = view.silence_seconds
  const input = { kind, provider_id: kind === 'off' ? '' : service, model_id: kind === 'off' ? '' : model, voice: kind === 'off' ? '' : voice, thinking_provider_id: kind === 'voice_front' ? thinkingService : '', thinking_model_id: kind === 'voice_front' && thinkingService ? thinkingModel : '' }
  const needsAwsKey = kind !== 'off' && Boolean(offering?.needs_aws_access_key)
  const awsKey = { needed: needsAwsKey, stored: Boolean(view.settings.aws_access_key_set), id: awsKeyId, secret: awsSecret }
  const save = useMutation({
    mutationFn: () => connectionsApi.setVoice({ ...input, silence_seconds: Number(silence), ...(needsAwsKey ? { aws_access_key_id: awsKeyId.trim(), aws_secret_access_key: awsSecret.trim(), aws_region: awsRegion } : {}) }),
    onSuccess: (saved) => { notices.success(copy.saved); onSaved(saved) },
    onError: (problem) => notices.error(problem, copy.saveError),
  })
  const fill = (text: string) => text.replace('{min}', String(limits.min)).replace('{max}', String(limits.max))
  const submit = () => {
    const seconds = Number(silence)
    if (!Number.isInteger(seconds) || seconds < limits.min || seconds > limits.max) { setError(fill(copy.silenceInvalid)); return }
    save.mutate()
  }
  // Choosing a kind or a service starts from what that service recommends.
  const pick = (nextKind: VoiceKind, nextService: string) => {
    const next = voiceOfferingsFor(view.offerings, nextKind).find((item) => item.provider_id === nextService)
    setKind(nextKind); setService(next ? nextService : ''); setModel(next?.models[0] ?? ''); setVoice(next?.default_voice ?? '')
  }
  const models = offering?.models ?? [], thinkingOptions = thinkingModels.data ?? []
  return <ManagementSheet
    open={open}
    title={copy.card}
    description={copy.description}
    closeLabel={copy.close}
    onClose={onClose}
    busy={save.isPending}
    actions={<><Button onClick={onClose} disabled={save.isPending}>{copy.cancel}</Button><Button variant="primary" loading={save.isPending} disabled={!canSaveVoice(input, awsKey)} onClick={submit}>{copy.save}</Button></>}
  >
    <div className="management-form">
      <Field label={copy.kind} hint={kind === 'speech_to_speech' ? copy.speechToSpeechHint : kind === 'voice_front' ? copy.voiceFrontHint : copy.offHint}>
        <Select value={kind} onChange={(event) => { const next = event.target.value as VoiceKind; pick(next, voiceOfferingsFor(view.offerings, next).find((item) => item.provider_ready)?.provider_id ?? '') }}>
          <option value="off">{copy.off}</option>
          <option value="speech_to_speech">{copy.speechToSpeech}</option>
          <option value="voice_front">{copy.voiceFront}</option>
        </Select>
      </Field>
      {kind !== 'off' && <>
        <Field label={copy.service}>
          <Select value={service} onChange={(event) => pick(kind, event.target.value)}>
            <option value="" disabled>{copy.pickService}</option>
            {offerings.map((item) => <option key={item.provider_id} value={item.provider_id} disabled={!item.provider_ready}>{item.provider_ready ? name(item.provider_id) : copy.needsKey.replace('{service}', name(item.provider_id))}</option>)}
          </Select>
        </Field>
        {offering && <>
          <Field label={copy.model}>
            <Select value={model} onChange={(event) => setModel(event.target.value)}>
              {model && !models.includes(model) && <option value={model}>{model}</option>}
              {models.map((item) => <option key={item} value={item}>{item}</option>)}
            </Select>
          </Field>
          <Field label={copy.voice}>
            <Select value={voice} onChange={(event) => setVoice(event.target.value)}>
              {voice && !offering.voices.some((item) => item.id === voice) && <option value={voice}>{voice}</option>}
              {offering.voices.map((item) => <option key={item.id} value={item.id}>{item.languages.includes('de') ? copy.voiceGerman.replace('{voice}', item.id) : item.id}</option>)}
            </Select>
          </Field>
        </>}
        {needsAwsKey && <>
          <p className="management-muted ai-services-flush"><strong>{copy.awsTitle}</strong><br />{copy.awsHint}</p>
          <Field label={copy.awsKeyId}><Input value={awsKeyId} autoComplete="off" spellCheck={false} onChange={(event) => setAwsKeyId(event.target.value)} /></Field>
          <Field label={copy.awsSecret} hint={view.settings.aws_access_key_set ? copy.awsSecretExisting : copy.awsSecretNew}><SecretField value={awsSecret} autoComplete="off" onChange={(event) => setAwsSecret(event.target.value)} showLabel={copy.show} hideLabel={copy.hide} /></Field>
          <Field label={copy.awsRegion} hint={copy.awsRegionHint}>
            <Select value={awsRegion} onChange={(event) => setAwsRegion(event.target.value)}>
              {(view.aws_regions ?? []).map((region) => <option key={region} value={region}>{region}</option>)}
            </Select>
          </Field>
        </>}
        {kind === 'voice_front' && <>
          <Field label={copy.thinking} hint={copy.thinkingHint}>
            <Select value={thinkingService} onChange={(event) => { setThinkingService(event.target.value); setThinkingModel('') }}>
              <option value="">{copy.sameAsMain}</option>
              {services.map((item) => <option key={item.id} value={item.id}>{serviceName(item)}</option>)}
              {thinkingService && !services.some((item) => item.id === thinkingService) && <option value={thinkingService}>{thinkingService}</option>}
            </Select>
          </Field>
          {thinkingService && <Field label={copy.model}>
            <Select value={thinkingModel} onChange={(event) => setThinkingModel(event.target.value)}>
              <option value="" disabled>{copy.pickModel}</option>
              {thinkingModel && !thinkingOptions.some((item) => item.id === thinkingModel) && <option value={thinkingModel}>{thinkingModel}</option>}
              {thinkingOptions.map((item) => <option key={item.id} value={item.id}>{item.name || item.id}</option>)}
            </Select>
          </Field>}
        </>}
        <Field label={copy.silence} hint={fill(copy.silenceHint)} error={error || undefined}><Input type="number" inputMode="numeric" min={limits.min} max={limits.max} step="1" value={silence} onChange={(event) => { setSilence(event.target.value); setError('') }} /></Field>
        <p className="management-muted ai-services-flush">{copy.privacy}</p>
      </>}
    </div>
  </ManagementSheet>
}
