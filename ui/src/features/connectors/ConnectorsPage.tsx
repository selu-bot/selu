import { useEffect, useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { AlertTriangle, CheckCircle2, Globe2, MessagesSquare, Plus, RefreshCw, Send, ShieldCheck, Trash2, Waypoints } from 'lucide-react'
import { ApiError } from '../../api'
import { defineTranslations, useTranslations } from '../../i18n'
import { useNotices, useQueryErrorNotice } from '../../notices'
import { Button, ConfirmDialog, EmptyState, Field, Input, PageHeader, SecretField, Select, StatusBadge } from '../../shared/ui'
import { ManagementLoading, ManagementSection, ManagementSheet, OverviewCard, OverviewGrid } from '../management/Management'
import '../management/final-management.css'
import { AppPageShell } from '../shell/AppPageShell'
import { SystemBackLink } from '../system/SystemBackLink'
import { connectorsApi, type Connector, type ConnectorKind, type ConnectorUser, type ImessageChat, type PersonInput, type TelegramChat } from './api'

export const connectorMessages = defineTranslations({
  eyebrow: 'System', title: 'Messaging', description: 'Choose where people can talk with Selu. Each connection stays private to the people you allow.', add: 'Add connection', connected: 'Connected', web: 'Web chat', webBody: 'Talk with Selu in this browser.', telegram: 'Telegram', telegramBody: 'Use a Telegram bot to talk with Selu.', imessage: 'iMessage', imessageBody: 'Connect Messages through your BlueBubbles server.', manage: 'Manage', owner: 'Owner', name: 'Name', nameHint: 'A friendly name that helps you recognize this connection.', chooseType: 'How should people reach Selu?', back: 'Back', cancel: 'Cancel', close: 'Close panel', create: 'Create connection', remove: 'Remove', removeTitle: 'Remove this connection?', removeBody: 'Messages from this connection will stop reaching Selu. This cannot be undone.', removed: 'Connection removed', created: 'Connection created', saved: 'Connection updated', loadError: 'Connections could not be loaded', saveError: 'The connection was not saved', forbidden: 'Only an administrator can manage messaging connections.', forbiddenBody: 'Ask an administrator to add or change a messaging connection.', retry: 'Try again', noConnections: 'No messaging connections yet', noConnectionsBody: 'Add one when you are ready to talk with Selu somewhere new.', required: 'Complete the required details.', invalidUrl: 'Enter a full http or https web address.', serverUrl: 'BlueBubbles server address', serverHint: 'Include http or https and the port shown by BlueBubbles.', serverPassword: 'BlueBubbles password', findChats: 'Find conversations', chooseChat: 'Choose a conversation', chatLoadError: 'Conversations could not be loaded. Check the private details and try again.', callbackOverride: 'Advanced callback address', callbackOverrideHint: 'Usually leave this empty. Use it only when BlueBubbles must call a different Selu address.', botToken: 'Telegram bot token', botHint: 'Create a bot with BotFather, then paste its private token here.', telegramHttps: 'Telegram needs a secure web address', telegramHttpsBody: 'Open Selu through https or save a secure public web address under System → Settings before connecting Telegram.', people: 'Allowed people', peopleBody: 'Only these senders can use this connection.', addPerson: 'Allow person', person: 'Person', sender: 'Sender address', senderTelegram: 'Telegram user ID', senderImessage: 'Phone number or email', personAdded: 'Person allowed', personRemoved: 'Person removed', noPeople: 'No sender mappings yet', senderRequired: 'Choose a person and enter their matching sender.', troubleshooting: 'Connection check', refreshConnection: 'Refresh connection', registered: 'Telegram is connected', notRegistered: 'Telegram is not connected', pending: '{count} messages waiting', lastError: 'Last problem', secureRequired: 'A secure https address is required.', advanced: 'Advanced details', active: 'Active', conversation: 'Conversation', privateValue: 'This value stays private and is never shown again.', show: 'Show value', hide: 'Hide value', setupPeopleHint: 'You can add allowed people after the connection is created.', unknown: 'Not available', details: 'Connection details',
}, {
  eyebrow: 'System', title: 'Nachrichten', description: 'Wähle, wo Personen mit Selu sprechen können. Jede Verbindung bleibt auf die erlaubten Personen beschränkt.', add: 'Verbindung hinzufügen', connected: 'Verbunden', web: 'Webchat', webBody: 'Sprich in diesem Browser mit Selu.', telegram: 'Telegram', telegramBody: 'Sprich über einen Telegram-Bot mit Selu.', imessage: 'iMessage', imessageBody: 'Verbinde Nachrichten über deinen BlueBubbles-Server.', manage: 'Verwalten', owner: 'Verantwortliche Person', name: 'Name', nameHint: 'Ein verständlicher Name, an dem du diese Verbindung erkennst.', chooseType: 'Wie sollen Personen Selu erreichen?', back: 'Zurück', cancel: 'Abbrechen', close: 'Bereich schließen', create: 'Verbindung erstellen', remove: 'Entfernen', removeTitle: 'Diese Verbindung entfernen?', removeBody: 'Nachrichten aus dieser Verbindung erreichen Selu danach nicht mehr. Das lässt sich nicht rückgängig machen.', removed: 'Verbindung entfernt', created: 'Verbindung erstellt', saved: 'Verbindung aktualisiert', loadError: 'Verbindungen konnten nicht geladen werden', saveError: 'Die Verbindung wurde nicht gespeichert', forbidden: 'Nur Administratoren können Nachrichtenverbindungen verwalten.', forbiddenBody: 'Bitte einen Administrator, eine Nachrichtenverbindung hinzuzufügen oder zu ändern.', retry: 'Erneut versuchen', noConnections: 'Noch keine Nachrichtenverbindungen', noConnectionsBody: 'Füge eine hinzu, wenn du Selu an einem neuen Ort erreichen möchtest.', required: 'Fülle die erforderlichen Angaben aus.', invalidUrl: 'Gib eine vollständige http- oder https-Webadresse ein.', serverUrl: 'BlueBubbles-Serveradresse', serverHint: 'Gib http oder https und den in BlueBubbles angezeigten Port an.', serverPassword: 'BlueBubbles-Passwort', findChats: 'Unterhaltungen finden', chooseChat: 'Unterhaltung auswählen', chatLoadError: 'Unterhaltungen konnten nicht geladen werden. Prüfe die privaten Angaben und versuche es erneut.', callbackOverride: 'Erweiterte Rückrufadresse', callbackOverrideHint: 'Normalerweise leer lassen. Nur verwenden, wenn BlueBubbles eine andere Selu-Adresse aufrufen muss.', botToken: 'Telegram-Bot-Token', botHint: 'Erstelle mit BotFather einen Bot und füge hier sein privates Token ein.', telegramHttps: 'Telegram braucht eine sichere Webadresse', telegramHttpsBody: 'Öffne Selu über https oder speichere vor dem Verbinden eine sichere öffentliche Webadresse unter System → Einstellungen.', people: 'Erlaubte Personen', peopleBody: 'Nur diese Absender können diese Verbindung nutzen.', addPerson: 'Person erlauben', person: 'Person', sender: 'Absenderadresse', senderTelegram: 'Telegram-Benutzer-ID', senderImessage: 'Telefonnummer oder E-Mail', personAdded: 'Person erlaubt', personRemoved: 'Person entfernt', noPeople: 'Noch keine Absenderzuordnung', senderRequired: 'Wähle eine Person und gib den passenden Absender ein.', troubleshooting: 'Verbindung prüfen', refreshConnection: 'Verbindung erneuern', registered: 'Telegram ist verbunden', notRegistered: 'Telegram ist nicht verbunden', pending: '{count} wartende Nachrichten', lastError: 'Letztes Problem', secureRequired: 'Eine sichere https-Adresse ist erforderlich.', advanced: 'Erweiterte Angaben', active: 'Aktiv', conversation: 'Unterhaltung', privateValue: 'Dieser Wert bleibt privat und wird nie wieder angezeigt.', show: 'Wert anzeigen', hide: 'Wert ausblenden', setupPeopleHint: 'Erlaubte Personen kannst du nach dem Erstellen der Verbindung hinzufügen.', unknown: 'Nicht verfügbar', details: 'Verbindungsdetails',
})
type Copy = { [K in keyof typeof connectorMessages.en]: string }

export function ConnectorsPage() {
  const copy = useTranslations(connectorMessages), notices = useNotices(), cache = useQueryClient()
  const snapshot = useQuery({ queryKey: ['connectors'], queryFn: connectorsApi.list, retry: false })
  const forbidden = snapshot.error instanceof ApiError && snapshot.error.status === 403
  useQueryErrorNotice(forbidden ? null : snapshot.error, copy.loadError)
  const [adding, setAdding] = useState(false), [kind, setKind] = useState<ConnectorKind | null>(null), [selected, setSelected] = useState<Connector | null>(null), [removing, setRemoving] = useState<Connector | null>(null)
  const refresh = () => cache.invalidateQueries({ queryKey: ['connectors'] })
  const remove = useMutation({ mutationFn: (pipeId: string) => connectorsApi.remove(pipeId), onSuccess: () => { setRemoving(null); setSelected(null); notices.success(copy.removed); void refresh() }, onError: (error) => notices.error(error, copy.saveError) })
  const closeAdd = () => { setAdding(false); setKind(null) }
  const created = () => { closeAdd(); notices.success(copy.created); void refresh() }
  return <AppPageShell active="system" width="wide">
    <SystemBackLink />
    <PageHeader eyebrow={copy.eyebrow} title={copy.title} description={copy.description} actions={<Button variant="primary" leadingIcon={<Plus />} onClick={() => setAdding(true)}>{copy.add}</Button>} />
    {snapshot.isPending ? <ManagementLoading cards={4} /> : forbidden ? <EmptyState icon={<ShieldCheck />} title={copy.forbidden} description={copy.forbiddenBody} /> : snapshot.isError ? <EmptyState icon={<AlertTriangle />} title={copy.loadError} action={<Button onClick={() => void snapshot.refetch()}>{copy.retry}</Button>} /> : snapshot.data?.connectors.length ? <OverviewGrid>{snapshot.data.connectors.map((connector) => <OverviewCard key={connector.pipe_id} icon={kindIcon(connector.kind)} status={<StatusBadge tone={connector.active ? 'success' : 'neutral'}>{copy.connected}</StatusBadge>} title={connector.name} description={kindDescription(copy, connector.kind)} meta={`${copy.owner}: ${connector.owner_name}`} actions={<Button size="sm" onClick={() => setSelected(connector)}>{copy.manage}</Button>} />)}</OverviewGrid> : <EmptyState icon={<Waypoints />} title={copy.noConnections} description={copy.noConnectionsBody} action={<Button variant="primary" leadingIcon={<Plus />} onClick={() => setAdding(true)}>{copy.add}</Button>} />}
    <AddConnectorSheet open={adding} kind={kind} copy={copy} users={snapshot.data?.users ?? []} telegramReady={snapshot.data?.telegram_https_ready ?? false} onKind={setKind} onBack={() => setKind(null)} onClose={closeAdd} onCreated={created} />
    <ConnectorSheet connector={selected} users={snapshot.data?.users ?? []} telegramReady={snapshot.data?.telegram_https_ready ?? false} copy={copy} onClose={() => setSelected(null)} onRemove={(connector) => setRemoving(connector)} onChanged={() => { const current = selected; void refresh().then(() => { if (!current) return; const next = cache.getQueryData<Awaited<ReturnType<typeof connectorsApi.list>>>(['connectors'])?.connectors.find((item) => item.pipe_id === current.pipe_id); if (next) setSelected(next) }) }} />
    <ConfirmDialog open={Boolean(removing)} title={copy.removeTitle} message={copy.removeBody} confirmLabel={copy.remove} cancelLabel={copy.cancel} destructive busy={remove.isPending} onCancel={() => setRemoving(null)} onConfirm={() => removing && remove.mutate(removing.pipe_id)} />
  </AppPageShell>
}

function AddConnectorSheet({ open, kind, copy, users, telegramReady, onKind, onBack, onClose, onCreated }: { open: boolean; kind: ConnectorKind | null; copy: Copy; users: ConnectorUser[]; telegramReady: boolean; onKind: (kind: ConnectorKind) => void; onBack: () => void; onClose: () => void; onCreated: () => void }) {
  const body = !kind ? <div className="final-choice-grid">{(['web', 'telegram', 'imessage'] as ConnectorKind[]).map((option) => <button key={option} className="final-choice" onClick={() => onKind(option)}>{kindIcon(option)}<strong>{kindTitle(copy, option)}</strong><span>{kindDescription(copy, option)}</span></button>)}</div> : <SetupForm kind={kind} copy={copy} users={users} telegramReady={telegramReady} onCreated={onCreated} />
  return <ManagementSheet open={open} title={kind ? kindTitle(copy, kind) : copy.chooseType} description={kind ? kindDescription(copy, kind) : copy.description} closeLabel={copy.close} onClose={onClose} actions={kind ? <Button leadingIcon={<span>‹</span>} onClick={onBack}>{copy.back}</Button> : undefined}>{body}</ManagementSheet>
}

function SetupForm({ kind, copy, users, telegramReady, onCreated }: { kind: ConnectorKind; copy: Copy; users: ConnectorUser[]; telegramReady: boolean; onCreated: () => void }) {
  const notices = useNotices()
  const [name, setName] = useState(''), [owner, setOwner] = useState(users[0]?.id ?? ''), [server, setServer] = useState(''), [password, setPassword] = useState(''), [token, setToken] = useState(''), [chat, setChat] = useState(''), [advancedCallback, setAdvancedCallback] = useState(''), [error, setError] = useState('')
  const [telegramChats, setTelegramChats] = useState<TelegramChat[]>([]), [imessageChats, setImessageChats] = useState<ImessageChat[]>([])
  useEffect(() => { setName(''); setOwner(users[0]?.id ?? ''); setServer(''); setPassword(''); setToken(''); setChat(''); setAdvancedCallback(''); setError(''); setTelegramChats([]); setImessageChats([]) }, [kind, users])
  const searchTelegram = useMutation({ mutationFn: () => connectorsApi.telegramChats(token), onSuccess: (result) => result.ok ? setTelegramChats(result.chats ?? []) : setError(copy.chatLoadError), onError: () => setError(copy.chatLoadError) })
  const searchImessage = useMutation({
    mutationFn: () => {
      if (!isHttpUrl(server)) throw new Error('invalid-url')
      return connectorsApi.imessageChats(server, password)
    },
    onSuccess: (result) => result.ok ? setImessageChats(result.chats ?? []) : setError(copy.chatLoadError),
    onError: (problem) => setError(problem instanceof Error && problem.message === 'invalid-url' ? copy.invalidUrl : copy.chatLoadError),
  })
  const create = useMutation({ mutationFn: async () => {
    if (!name.trim()) throw new Error('required')
    if (kind === 'web') {
      if (!owner) throw new Error('required')
      await connectorsApi.createWebChat({ owner_user_id: owner, name: name.trim() })
      return
    }
    if (kind === 'telegram') { if (!telegramReady || !token.trim() || !chat) throw new Error('required'); await connectorsApi.createTelegram({ name: name.trim(), bot_token: token.trim(), chat_id: chat, people: [] }); return }
    if (kind === 'imessage') {
      if (!server.trim() || !password || !chat) throw new Error('required')
      if (!isHttpUrl(server) || (advancedCallback.trim() && !isHttpUrl(advancedCallback))) throw new Error('invalid-url')
      await connectorsApi.createImessage({ name: name.trim(), server_url: server.trim(), server_password: password, chat_guid: chat, callback_base_url: advancedCallback.trim() || undefined, people: [] })
    }
  }, onSuccess: () => onCreated(), onError: (problem) => {
    if (problem instanceof Error && problem.message === 'required') setError(copy.required)
    else if (problem instanceof Error && problem.message === 'invalid-url') setError(copy.invalidUrl)
    else if (problem instanceof ApiError && problem.code === 'invalid_connector_url') setError(copy.invalidUrl)
    else notices.error(problem, copy.saveError)
  } })
  return <div className="management-form">
    {error && <div className="management-inline-error" role="alert">{error}</div>}
    {kind === 'telegram' && !telegramReady && <div className="final-callout is-danger"><strong>{copy.telegramHttps}</strong><br />{copy.telegramHttpsBody}</div>}
    <Field label={copy.name} hint={copy.nameHint}><Input value={name} onChange={(event) => { setName(event.target.value); setError('') }} /></Field>
    {kind === 'web' && <Field label={copy.owner}><Select value={owner} onChange={(event) => { setOwner(event.target.value); setError('') }}><option value="">—</option>{users.map((user) => <option key={user.id} value={user.id}>{user.display_name} ({user.username})</option>)}</Select></Field>}
    {kind === 'telegram' && <><Field label={copy.botToken} hint={copy.botHint}><SecretField value={token} onChange={(event) => { setToken(event.target.value); setTelegramChats([]); setChat('') }} autoComplete="off" showLabel={copy.show} hideLabel={copy.hide} /></Field><Button leadingIcon={<RefreshCw />} loading={searchTelegram.isPending} disabled={!telegramReady || !token.trim()} onClick={() => searchTelegram.mutate()}>{copy.findChats}</Button><ChatPicker chats={telegramChats.map((item) => ({ id: item.chat_id, name: item.display_name, detail: item.last_message || item.chat_type }))} selected={chat} onSelect={setChat} copy={copy} /></>}
    {kind === 'imessage' && <><Field label={copy.serverUrl} hint={copy.serverHint}><Input type="url" value={server} onChange={(event) => { setServer(event.target.value); setImessageChats([]); setChat(''); setError('') }} placeholder="http://bluebubbles.local:1234" /></Field><Field label={copy.serverPassword} hint={copy.privateValue}><SecretField value={password} onChange={(event) => { setPassword(event.target.value); setImessageChats([]); setChat(''); setError('') }} autoComplete="off" showLabel={copy.show} hideLabel={copy.hide} /></Field><Button leadingIcon={<RefreshCw />} loading={searchImessage.isPending} disabled={!server.trim() || !password} onClick={() => searchImessage.mutate()}>{copy.findChats}</Button><ChatPicker chats={imessageChats.map((item) => ({ id: item.guid, name: item.display_name, detail: item.last_message || item.participants.join(', ') }))} selected={chat} onSelect={setChat} copy={copy} /><details><summary>{copy.advanced}</summary><div><Field label={copy.callbackOverride} hint={copy.callbackOverrideHint} optional={copy.advanced}><Input type="url" value={advancedCallback} onChange={(event) => { setAdvancedCallback(event.target.value); setError('') }} /></Field></div></details></>}
    {kind !== 'web' && <p className="management-muted">{copy.setupPeopleHint}</p>}
    <Button variant="primary" loading={create.isPending} disabled={kind === 'telegram' && !telegramReady} onClick={() => create.mutate()}>{copy.create}</Button>
  </div>
}

function ChatPicker({ chats, selected, onSelect, copy }: { chats: Array<{ id: string; name: string; detail: string }>; selected: string; onSelect: (id: string) => void; copy: Copy }) { if (!chats.length) return null; return <Field label={copy.chooseChat}><div className="final-chat-results">{chats.map((chat) => <button type="button" key={chat.id} className={`final-chat-result${selected === chat.id ? ' is-selected' : ''}`} onClick={() => onSelect(chat.id)}><span><strong>{chat.name || chat.id}</strong><small>{chat.detail}</small></span>{selected === chat.id && <CheckCircle2 />}</button>)}</div></Field> }

function ConnectorSheet({ connector, users, telegramReady, copy, onClose, onRemove, onChanged }: { connector: Connector | null; users: ConnectorUser[]; telegramReady: boolean; copy: Copy; onClose: () => void; onRemove: (connector: Connector) => void; onChanged: () => void }) {
  const notices = useNotices(), [userId, setUserId] = useState(users[0]?.id ?? ''), [sender, setSender] = useState('')
  useEffect(() => { setUserId(users[0]?.id ?? ''); setSender('') }, [connector, users])
  const add = useMutation({ mutationFn: (input: PersonInput) => connectorsApi.addPerson(connector!.pipe_id, input), onSuccess: () => { setSender(''); notices.success(copy.personAdded); onChanged() }, onError: (error) => notices.error(error, copy.saveError) })
  const removePerson = useMutation({ mutationFn: (refId: string) => connectorsApi.removePerson(connector!.pipe_id, refId), onSuccess: () => { notices.success(copy.personRemoved); onChanged() }, onError: (error) => notices.error(error, copy.saveError) })
  const webhook = useQuery({ queryKey: ['connector', connector?.pipe_id, 'telegram-webhook'], queryFn: () => connectorsApi.telegramWebhook(connector!.pipe_id), enabled: connector?.kind === 'telegram', retry: false })
  const refreshWebhook = useMutation({ mutationFn: () => connectorsApi.refreshTelegramWebhook(connector!.pipe_id), onSuccess: () => { notices.success(copy.saved); void webhook.refetch() }, onError: (error) => notices.error(error, copy.saveError) })
  const allow = () => { if (!userId || !sender.trim()) { notices.info(copy.senderRequired); return } add.mutate({ user_id: userId, sender_ref: sender.trim() }) }
  return <ManagementSheet open={Boolean(connector)} title={connector?.name ?? copy.details} description={connector ? kindDescription(copy, connector.kind) : undefined} closeLabel={copy.close} onClose={onClose} actions={connector ? <Button variant="danger" leadingIcon={<Trash2 />} onClick={() => onRemove(connector)}>{copy.remove}</Button> : undefined}>
    {connector && <div className="final-section-stack">
      <ManagementSection title={copy.details}><div className="final-list"><Info label={copy.owner} value={connector.owner_name} /><Info label={copy.active} value={copy.connected} />{connector.server_url && <Info label={copy.serverUrl} value={connector.server_url} />}{connector.chat_ref && <Info label={copy.conversation} value={connector.chat_ref} />}</div></ManagementSection>
      {connector.kind === 'telegram' && <ManagementSection title={copy.troubleshooting} actions={<Button size="sm" leadingIcon={<RefreshCw />} loading={refreshWebhook.isPending} disabled={!telegramReady} onClick={() => refreshWebhook.mutate()}>{copy.refreshConnection}</Button>}><div className="final-section-stack">{!telegramReady && <div className="final-callout is-danger">{copy.secureRequired}</div>}{webhook.isPending ? <ManagementLoading cards={1} /> : webhook.data ? <><StatusBadge tone={webhook.data.registered ? 'success' : 'warning'}>{webhook.data.registered ? copy.registered : copy.notRegistered}</StatusBadge><Info label={copy.pending.replace('{count}', String(webhook.data.pending_updates))} value={webhook.data.url || copy.unknown} />{webhook.data.last_error && <div className="final-callout is-danger">{copy.lastError}: {webhook.data.last_error}</div>}</> : <div className="final-callout is-danger">{copy.chatLoadError}</div>}</div></ManagementSection>}
      {connector.kind !== 'web' && <ManagementSection title={copy.people} description={copy.peopleBody}><div className="final-section-stack">{connector.people.length ? <div className="final-list">{connector.people.map((person) => <div className="final-list-row" key={person.ref_id}><div className="final-list-copy"><strong>{person.display_name}</strong><small>{person.sender_ref}</small></div><Button size="sm" variant="ghost" loading={removePerson.isPending && removePerson.variables === person.ref_id} onClick={() => removePerson.mutate(person.ref_id)}>{copy.remove}</Button></div>)}</div> : <p className="management-muted">{copy.noPeople}</p>}
        <div className="final-inline-fields"><Field label={copy.person}><Select value={userId} onChange={(event) => setUserId(event.target.value)}><option value="">—</option>{users.map((user) => <option value={user.id} key={user.id}>{user.display_name} ({user.username})</option>)}</Select></Field><Field label={senderLabel(copy, connector.kind)}><Input value={sender} onChange={(event) => setSender(event.target.value)} /></Field><Button variant="primary" loading={add.isPending} onClick={allow}>{copy.addPerson}</Button></div>
      </div></ManagementSection>}
    </div>}
  </ManagementSheet>
}

function Info({ label, value }: { label: string; value: string }) { return <div className="final-list-row"><div className="final-list-copy"><strong>{label}</strong><small>{value}</small></div></div> }
function isHttpUrl(value: string) {
  try {
    const url = new URL(value.trim())
    return (url.protocol === 'http:' || url.protocol === 'https:')
      && Boolean(url.hostname)
      && !url.username
      && !url.password
      && !url.hash
  } catch {
    return false
  }
}
function kindTitle(copy: Copy, kind: ConnectorKind) { return copy[kind] }
function kindDescription(copy: Copy, kind: ConnectorKind) { return copy[`${kind}Body` as 'webBody'] }
function senderLabel(copy: Copy, kind: ConnectorKind) { if (kind === 'telegram') return copy.senderTelegram; if (kind === 'imessage') return copy.senderImessage; return copy.sender }
function kindIcon(kind: ConnectorKind) { if (kind === 'web') return <Globe2 />; if (kind === 'telegram') return <Send />; return <MessagesSquare /> }
