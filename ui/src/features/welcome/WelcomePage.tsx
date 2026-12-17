import { useEffect, useId, useState, type FormEvent, type ReactNode } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link, useNavigate } from '@tanstack/react-router'
import { Check } from 'lucide-react'
import { api } from '../../api'
import { SeluCharacter } from '../../components/SeluCharacter'
import { resolveLook } from '../../components/seluCharacterModel'
import { defineTranslations, useTranslations } from '../../i18n'
import { describeError, useNotices } from '../../notices'
import { Button, Field, Input, SecretField, Select } from '../../shared/ui'
import { connectionsApi, type Provider } from '../connections/api'
import { serviceName } from '../connections/serviceName'
import { modelDefaultsInput } from '../connections/usage'
import { PERSONA_KEY, seluApi, type Proactivity } from '../selu/api'
import { DEVICES_KEY, activityApi } from '../selu/activityApi'
import { settingsApi, type PairingToken } from '../settings/api'
import { MobilePairingQr } from '../settings/MobilePairingQr'
import { canThink, missingForService, reachState, stepsFor, suggestedModel, type WelcomeStep } from './welcome'
import './WelcomePage.css'

const messages = defineTranslations({
  eyebrow: 'First steps', progress: 'Step {step} of {count}', back: 'Back', next: 'Continue', later: 'Later', finish: 'Start', loading: 'One moment…',
  stepAccount: 'Your account', stepService: 'AI service', stepSelu: 'Your Selu', stepPhone: 'Your phone',
  serviceTitle: 'Give your Selu something to think with', serviceBody: 'Your Selu thinks with an AI service you choose. You bring your own access; nothing goes through us.',
  serviceChoose: 'Which service?', cloud: 'Online service', local: 'Runs on your own machine or network', connected: 'Connected',
  key: 'Access key', keyHint: 'Paste the access key you got from this service. It is stored encrypted and never shown again.', keySaved: 'A key is already saved. Leave this empty to keep it.', token: 'Access token',
  show: 'Show what you typed', hide: 'Hide what you typed', address: 'Server address', region: 'AWS region', localHint: 'Where your model server listens, for example http://localhost:11434 for Ollama or http://localhost:1234 for LM Studio.',
  connect: 'Connect and check', required: 'Fill in what is asked for above.', checkFailed: 'That did not work. Check the key or address and try again.',
  model: 'Which model should it think with?', modelHint: 'You can change this any time under System → AI services.', noModels: 'This service did not list any models. Check the key or address.', useModel: 'Use this model', modelSaved: 'Your Selu can think now.',
  serviceLater: 'Without an AI service your Selu cannot answer yet. You can connect one later under System → AI services.',
  seluTitle: 'Meet your Selu', seluBody: 'This is your Selu. It is yours alone: give it a name and tell it how forward it should be.',
  name: 'What do you want to call it?', nameHint: 'You can change its look and voice later under Your Selu.',
  proactivity: 'How often should it speak up?', quiet: 'Quiet', quietBody: 'Only when something really matters.', balanced: 'Balanced', balancedBody: 'What is useful now; the rest waits for a good moment.', eager: 'Eager', eagerBody: 'More things, and sooner.',
  seluSaved: 'Saved', saveFailed: 'That was not saved',
  phoneTitle: 'Let it reach you', phoneBody: 'Your Selu tells you when something needs you. For that it has to reach you when this page is closed.',
  phoneHow: 'Install the Selu app on your iPhone, open it, and scan this code.', makeCode: 'Show a code to scan', codePrivate: 'Anyone with this code could connect during the next five minutes. Keep it to yourself.',
  qrCode: 'Code to connect the Selu app', expiresIn: 'Expires in', expired: 'This code has expired.', newCode: 'Show a new code', regenerating: 'Making a new code…',
  phoneConnected: '{name} is connected. Your Selu can reach you there.', messengerConnected: 'Your Selu can reach you in your messenger.',
  noPhone: 'No iPhone?', messenger: 'Connect Telegram or iMessage instead',
  browserOnly: 'Without a phone or a messenger, your Selu can only tell you things here, while this page is open.',
  away: 'Away from home your phone needs a way to reach this machine. You find the steps under Your Selu → Away from home.',
  doneTitle: 'All set', doneBody: 'Say hello — or just tell it what you are waiting for.',
}, {
  eyebrow: 'Erste Schritte', progress: 'Schritt {step} von {count}', back: 'Zurück', next: 'Weiter', later: 'Später', finish: 'Los geht’s', loading: 'Einen Moment…',
  stepAccount: 'Dein Konto', stepService: 'KI-Dienst', stepSelu: 'Dein Selu', stepPhone: 'Dein Handy',
  serviceTitle: 'Gib deinem Selu etwas zum Denken', serviceBody: 'Dein Selu denkt mit einem KI-Dienst, den du auswählst. Du bringst deinen eigenen Zugang mit; nichts läuft über uns.',
  serviceChoose: 'Welcher Dienst?', cloud: 'Online-Dienst', local: 'Läuft auf deinem eigenen Rechner oder in deinem Netzwerk', connected: 'Verbunden',
  key: 'Zugangsschlüssel', keyHint: 'Füge den Zugangsschlüssel ein, den du von diesem Dienst bekommen hast. Er wird verschlüsselt gespeichert und nie wieder angezeigt.', keySaved: 'Ein Schlüssel ist schon gespeichert. Lass das Feld leer, um ihn zu behalten.', token: 'Zugangstoken',
  show: 'Eingabe anzeigen', hide: 'Eingabe verbergen', address: 'Serveradresse', region: 'AWS-Region', localHint: 'Wo dein Modell-Server erreichbar ist, zum Beispiel http://localhost:11434 für Ollama oder http://localhost:1234 für LM Studio.',
  connect: 'Verbinden und prüfen', required: 'Fülle aus, wonach oben gefragt wird.', checkFailed: 'Das hat nicht geklappt. Prüfe den Schlüssel oder die Adresse und versuche es noch einmal.',
  model: 'Mit welchem Modell soll es denken?', modelHint: 'Du kannst das jederzeit unter System → KI-Dienste ändern.', noModels: 'Dieser Dienst hat keine Modelle genannt. Prüfe den Schlüssel oder die Adresse.', useModel: 'Dieses Modell verwenden', modelSaved: 'Dein Selu kann jetzt denken.',
  serviceLater: 'Ohne KI-Dienst kann dein Selu noch nicht antworten. Du kannst später einen unter System → KI-Dienste verbinden.',
  seluTitle: 'Lerne dein Selu kennen', seluBody: 'Das ist dein Selu. Es gehört nur dir: Gib ihm einen Namen und sag ihm, wie oft es sich melden soll.',
  name: 'Wie möchtest du es nennen?', nameHint: 'Aussehen und Stimme kannst du später unter Dein Selu ändern.',
  proactivity: 'Wie oft soll es sich melden?', quiet: 'Ruhig', quietBody: 'Nur, wenn etwas wirklich wichtig ist.', balanced: 'Ausgewogen', balancedBody: 'Was jetzt nützlich ist; der Rest wartet auf einen guten Moment.', eager: 'Eifrig', eagerBody: 'Mehr Dinge, und früher.',
  seluSaved: 'Gespeichert', saveFailed: 'Das wurde nicht gespeichert',
  phoneTitle: 'Damit es dich erreicht', phoneBody: 'Dein Selu sagt dir Bescheid, wenn etwas dich braucht. Dafür muss es dich erreichen, auch wenn diese Seite geschlossen ist.',
  phoneHow: 'Installiere die Selu-App auf deinem iPhone, öffne sie und scanne diesen Code.', makeCode: 'Code zum Scannen anzeigen', codePrivate: 'Jede Person mit diesem Code könnte sich in den nächsten fünf Minuten verbinden. Behalte ihn für dich.',
  qrCode: 'Code zum Verbinden der Selu-App', expiresIn: 'Läuft ab in', expired: 'Dieser Code ist abgelaufen.', newCode: 'Neuen Code anzeigen', regenerating: 'Neuer Code wird erstellt…',
  phoneConnected: '{name} ist verbunden. Dein Selu kann dich dort erreichen.', messengerConnected: 'Dein Selu kann dich in deinem Messenger erreichen.',
  noPhone: 'Kein iPhone?', messenger: 'Stattdessen Telegram oder iMessage verbinden',
  browserOnly: 'Ohne Handy oder Messenger kann dein Selu dir nur hier etwas sagen, solange diese Seite geöffnet ist.',
  away: 'Unterwegs braucht dein Handy einen Weg zu diesem Rechner. Die Schritte findest du unter Dein Selu → Unterwegs.',
  doneTitle: 'Alles bereit', doneBody: 'Sag Hallo – oder erzähl ihm einfach, worauf du gerade wartest.',
})
type Copy = { [K in keyof typeof messages.en]: string }

/** The first minutes with a new Selu: something to think with, a name, and a way to reach you. */
export function WelcomePage() {
  const copy = useTranslations(messages), navigate = useNavigate()
  const session = useQuery({ queryKey: ['session'], queryFn: api.session, staleTime: 60_000 })
  const steps = stepsFor(session.data?.is_admin === true)
  const [index, setIndex] = useState(0)
  const step: WelcomeStep = steps[Math.min(index, steps.length - 1)]
  const last = index >= steps.length - 1
  const forward = () => { if (last) void navigate({ to: '/app' }); else setIndex(index + 1) }
  const labels: Record<WelcomeStep, string> = { service: copy.stepService, selu: copy.stepSelu, phone: copy.stepPhone }
  const nav = { copy, last, onBack: index > 0 ? () => setIndex(index - 1) : undefined, onForward: forward }

  return <main className="welcome-shell">
    <section className="welcome-card" aria-labelledby="welcome-title">
      <ol className="welcome-steps" aria-label={copy.progress.replace('{step}', String(index + 2)).replace('{count}', String(steps.length + 1))}>
        <li className="is-done"><Check aria-hidden="true" /><span>{copy.stepAccount}</span></li>
        {steps.map((name, position) => <li key={name} className={position < index ? 'is-done' : position === index ? 'is-current' : ''} aria-current={position === index ? 'step' : undefined}>
          {position < index ? <Check aria-hidden="true" /> : <b aria-hidden="true">{position + 2}</b>}<span>{labels[name]}</span>
        </li>)}
      </ol>
      {session.isPending ? <p className="welcome-muted" aria-busy="true">{copy.loading}</p> :
        step === 'service' ? <ServiceStep {...nav} /> : step === 'selu' ? <SeluStep {...nav} /> : <PhoneStep {...nav} />}
    </section>
  </main>
}

type StepProps = { copy: Copy; last: boolean; onBack?: () => void; onForward: () => void }

function StepFrame({ title, body, children, footer }: { title: string; body: string; children: ReactNode; footer: ReactNode }) {
  return <>
    <header className="welcome-heading"><h1 id="welcome-title">{title}</h1><p>{body}</p></header>
    <div className="welcome-body">{children}</div>
    <footer className="welcome-actions">{footer}</footer>
  </>
}

function ServiceStep({ copy, onBack, onForward }: StepProps) {
  const cache = useQueryClient(), notices = useNotices(), group = useId()
  const services = useQuery({ queryKey: ['providers'], queryFn: connectionsApi.list, retry: false })
  const defaults = useQuery({ queryKey: ['model-defaults'], queryFn: connectionsApi.modelDefaults, retry: false })
  const [chosenId, setChosenId] = useState(''), [key, setKey] = useState(''), [address, setAddress] = useState(''), [problem, setProblem] = useState(''), [model, setModel] = useState('')
  const service: Provider | undefined = services.data?.find((candidate) => candidate.id === chosenId)
  // Start on a service that is already connected, so coming back shows where things stand.
  useEffect(() => { if (!chosenId && services.data?.length) setChosenId((services.data.find((candidate) => candidate.configured) ?? services.data[0]).id) }, [chosenId, services.data])
  useEffect(() => { setKey(''); setProblem(''); setModel(''); setAddress(service?.base_url ?? service?.default_base_url ?? '') }, [service?.id]) // eslint-disable-line react-hooks/exhaustive-deps
  const models = useQuery({ queryKey: ['provider-models', service?.id], queryFn: () => connectionsApi.models(service!.id), enabled: Boolean(service?.configured), retry: false })
  useEffect(() => { if (models.data && !model) setModel(suggestedModel(models.data, defaults.data?.default_model.provider_id === service?.id ? defaults.data?.default_model.model_id ?? '' : '')) }, [models.data, model, defaults.data, service?.id])
  const connect = useMutation({
    mutationFn: async (target: Provider) => {
      await connectionsApi.configure(target.id, { api_key: key.trim() || undefined, base_url: target.requires_base_url ? address.trim() : undefined })
      await connectionsApi.test(target.id)
    },
    onSuccess: () => { setKey(''); setProblem(''); void cache.invalidateQueries({ queryKey: ['providers'] }); void cache.invalidateQueries({ queryKey: ['provider-models'] }) },
    onError: () => { setProblem(copy.checkFailed); void cache.invalidateQueries({ queryKey: ['providers'] }) },
  })
  const choose = useMutation({
    mutationFn: () => connectionsApi.setModelDefaults(modelDefaultsInput('main', service!.id, model, defaults.data?.default_model.temperature ?? 0.7)),
    onSuccess: async () => { await cache.invalidateQueries({ queryKey: ['model-defaults'] }); notices.success(copy.modelSaved); onForward() },
    onError: (error) => notices.error(error, copy.saveFailed),
  })
  const submit = (event: FormEvent) => {
    event.preventDefault()
    if (!service || connect.isPending) return
    if (missingForService(service, key, address)) { setProblem(copy.required); return }
    connect.mutate(service)
  }
  const ready = canThink(defaults.data)
  return <StepFrame title={copy.serviceTitle} body={copy.serviceBody} footer={<>
    {onBack && <Button onClick={onBack}>{copy.back}</Button>}
    <Button variant={ready ? 'primary' : 'ghost'} onClick={onForward}>{ready ? copy.next : copy.later}</Button>
  </>}>
    {services.isPending ? <p className="welcome-muted" aria-busy="true">{copy.loading}</p> : services.isError ? <p className="welcome-note" role="alert">{describeError(services.error).title}</p> : <>
      <fieldset className="welcome-choices">
        <legend>{copy.serviceChoose}</legend>
        {services.data.map((candidate) => <label key={candidate.id} className={`welcome-choice${candidate.id === chosenId ? ' is-chosen' : ''}`}>
          <input type="radio" name={group} checked={candidate.id === chosenId} onChange={() => setChosenId(candidate.id)} />
          <span>{serviceName(candidate)}</span>
          <small>{candidate.configured ? copy.connected : candidate.kind === 'local' ? copy.local : copy.cloud}</small>
        </label>)}
      </fieldset>
      {service && <form className="welcome-form" onSubmit={submit}>
        {problem && <div className="management-inline-error" role="alert">{problem}</div>}
        {service.requires_api_key && <Field label={service.id === 'bedrock' ? copy.token : copy.key} hint={service.has_api_key ? copy.keySaved : copy.keyHint}><SecretField value={key} onChange={(event) => { setKey(event.target.value); setProblem('') }} autoComplete="off" showLabel={copy.show} hideLabel={copy.hide} /></Field>}
        {service.requires_base_url && <Field label={service.id === 'bedrock' ? copy.region : copy.address} hint={service.id === 'local' ? copy.localHint : undefined}><Input value={address} onChange={(event) => { setAddress(event.target.value); setProblem('') }} placeholder={service.default_base_url ?? undefined} /></Field>}
        <Button type="submit" variant={service.configured ? 'secondary' : 'primary'} loading={connect.isPending}>{copy.connect}</Button>
      </form>}
      {service?.configured && <div className="welcome-form">
        {models.isPending ? <p className="welcome-muted" aria-busy="true">{copy.loading}</p> : !models.data?.length ? <p className="welcome-note" role="status">{copy.noModels}</p> : <>
          <Field label={copy.model} hint={copy.modelHint}><Select value={model} onChange={(event) => setModel(event.target.value)}>{models.data.map((option) => <option key={option.id} value={option.id}>{option.name}</option>)}</Select></Field>
          <Button variant="primary" loading={choose.isPending} disabled={!model} onClick={() => choose.mutate()}>{copy.useModel}</Button>
        </>}
      </div>}
      {!ready && <p className="welcome-muted">{copy.serviceLater}</p>}
    </>}
  </StepFrame>
}

function SeluStep({ copy, onBack, onForward }: StepProps) {
  const cache = useQueryClient(), notices = useNotices(), group = useId()
  const persona = useQuery({ queryKey: PERSONA_KEY, queryFn: seluApi.persona })
  const [name, setName] = useState(''), [proactivity, setProactivity] = useState<Proactivity>('balanced'), [loaded, setLoaded] = useState(false)
  useEffect(() => { if (persona.data && !loaded) { setName(persona.data.name); setProactivity(persona.data.proactivity); setLoaded(true) } }, [persona.data, loaded])
  const save = useMutation({
    mutationFn: () => seluApi.changePersona({ name: name.trim(), proactivity }),
    onSuccess: (saved) => { cache.setQueryData(PERSONA_KEY, saved); onForward() },
    onError: (error) => notices.error(error, copy.saveFailed),
  })
  const options: { value: Proactivity; label: string; body: string }[] = [
    { value: 'quiet', label: copy.quiet, body: copy.quietBody }, { value: 'balanced', label: copy.balanced, body: copy.balancedBody }, { value: 'eager', label: copy.eager, body: copy.eagerBody },
  ]
  return <StepFrame title={copy.seluTitle} body={copy.seluBody} footer={<>
    {onBack && <Button onClick={onBack}>{copy.back}</Button>}
    <Button variant="primary" loading={save.isPending} disabled={!persona.data || !name.trim()} onClick={() => save.mutate()}>{copy.next}</Button>
  </>}>
    {!persona.data ? <p className="welcome-muted" aria-busy="true">{copy.loading}</p> : <>
      <SeluCharacter look={resolveLook(persona.data.look)} state="pleased" name={name.trim() || persona.data.name} className="welcome-figure" />
      <form className="welcome-form" onSubmit={(event) => { event.preventDefault(); if (name.trim() && !save.isPending) save.mutate() }}>
        <Field label={copy.name} hint={copy.nameHint}><Input value={name} maxLength={40} onChange={(event) => setName(event.target.value)} /></Field>
      </form>
      <fieldset className="welcome-choices">
        <legend>{copy.proactivity}</legend>
        {options.map((option) => <label key={option.value} className={`welcome-choice${option.value === proactivity ? ' is-chosen' : ''}`}>
          <input type="radio" name={group} checked={option.value === proactivity} onChange={() => setProactivity(option.value)} />
          <span>{option.label}</span><small>{option.body}</small>
        </label>)}
      </fieldset>
    </>}
  </StepFrame>
}

function PhoneStep({ copy, onBack, onForward }: StepProps) {
  const notices = useNotices()
  const [pairing, setPairing] = useState<PairingToken | null>(null)
  // While a code is on screen, look every few seconds whether the phone has arrived.
  const devices = useQuery({ queryKey: DEVICES_KEY, queryFn: activityApi.devices, refetchInterval: pairing ? 3000 : false })
  const persona = useQuery({ queryKey: PERSONA_KEY, queryFn: seluApi.persona })
  const pair = useMutation({ mutationFn: settingsApi.createPairingToken, onSuccess: setPairing, onError: (error) => notices.error(error, copy.saveFailed) })
  const phones = devices.data?.devices ?? []
  const reach = reachState(phones.length, persona.data?.reach_options.length ?? 0)
  return <StepFrame title={copy.phoneTitle} body={copy.phoneBody} footer={<>
    {onBack && <Button onClick={onBack}>{copy.back}</Button>}
    <Button variant={reach === 'browser-only' ? 'ghost' : 'primary'} onClick={onForward}>{reach === 'browser-only' ? copy.later : copy.finish}</Button>
  </>}>
    {reach === 'phone' ? <>
      <p className="welcome-good" role="status"><Check aria-hidden="true" /> {copy.phoneConnected.replace('{name}', phones[0].name)}</p>
      <p className="welcome-muted">{copy.away}</p>
    </> : <>
      <p className="welcome-muted">{copy.phoneHow}</p>
      {pairing ? <>
        <MobilePairingQr serverUrl={pairing.server_url} otherServerUrls={pairing.other_server_urls} token={pairing.token} expiresAt={pairing.expires_at} labels={{ qrCode: copy.qrCode, expiresIn: copy.expiresIn, expired: copy.expired, regenerate: copy.newCode, regenerating: copy.regenerating }} onRegenerate={() => pair.mutate()} isRegenerating={pair.isPending} />
        <p className="welcome-muted">{copy.codePrivate}</p>
      </> : <Button variant="primary" loading={pair.isPending} onClick={() => pair.mutate()}>{copy.makeCode}</Button>}
      {reach === 'messenger' && <p className="welcome-good" role="status"><Check aria-hidden="true" /> {copy.messengerConnected}</p>}
      <p className="welcome-muted">{copy.noPhone} <Link to="/app/system/messaging">{copy.messenger}</Link></p>
      {reach === 'browser-only' && <p className="welcome-note">{copy.browserOnly}</p>}
    </>}
  </StepFrame>
}
