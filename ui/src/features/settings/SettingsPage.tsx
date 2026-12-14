import { useEffect, useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { Boxes, Globe2, KeyRound, ShieldCheck, Trash2 } from 'lucide-react'
import { ApiError, api } from '../../api'
import { defineTranslations, useLanguage, useTranslations } from '../../i18n'
import { useNotices, useQueryErrorNotice } from '../../notices'
import { Button, ConfirmDialog, EmptyState, Field, Input, PageHeader, StatusBadge } from '../../shared/ui'
import { AppPageShell } from '../shell/AppPageShell'
import { ManagementLoading, ManagementSheet, OverviewCard, OverviewGrid } from '../management/Management'
import { SystemBackLink } from '../system/SystemBackLink'
import { updatesApi, type UpdateSettings } from '../updates/api'
import { settingsApi, type CacheVolume } from './api'
import { parseMobilePairingTimestamp } from './mobilePairing'
import { SecretsSheet } from './SecretsSheet'
import './SettingsPage.css'

const messages = defineTranslations({
  eyebrow: 'System', title: 'Settings', description: 'Settings for this whole Selu: its web address, private details everyone shares, and stored files.', forbidden: 'Only an administrator can change these settings.', forbiddenBody: 'Your own settings — your phone, your password and your private details — are under “Your Selu”.', yourSelu: 'Go to Your Selu', manage: 'Manage', review: 'Review', storedFiles: 'Stored files', storageBody: 'Temporary files skills keep to work faster. Selu can safely recreate them when needed.', storedCountOne: '{count} set of files', storedCountMany: '{count} sets of files', sharedDetails: 'Shared private details', sharedBody: 'Keys and sign-in details that everyone on this Selu uses together.', savedCount: '{count} saved', storageTitle: 'Stored files', storageDescription: 'These files make repeat work faster. Removing one is safe; Selu recreates it when needed.', unknownSize: 'Size unavailable', lastUsed: 'Last used {date}', usedBy: 'Used by {name}', deleteCacheTitle: 'Remove these stored files?', deleteCacheBody: 'The files will be deleted. Selu may recreate them the next time they are needed.', cacheDeleted: 'Stored files removed', noCache: 'No stored files', noCacheBody: 'Temporary files will appear here when a skill creates them.', remove: 'Remove', cancel: 'Cancel', close: 'Close panel', loadError: 'Settings could not be loaded', saveError: 'Your change was not saved',
}, {
  eyebrow: 'System', title: 'Einstellungen', description: 'Einstellungen für dieses ganze Selu: seine Webadresse, private Angaben für alle und gespeicherte Dateien.', forbidden: 'Nur Administratoren können diese Einstellungen ändern.', forbiddenBody: 'Deine eigenen Einstellungen – dein Handy, dein Passwort und deine privaten Angaben – findest du unter „Dein Selu“.', yourSelu: 'Zu Dein Selu', manage: 'Verwalten', review: 'Ansehen', storedFiles: 'Gespeicherte Dateien', storageBody: 'Temporäre Dateien, mit denen Skills schneller arbeiten. Selu kann sie bei Bedarf sicher neu erstellen.', storedCountOne: '{count} Dateisatz', storedCountMany: '{count} Dateisätze', sharedDetails: 'Gemeinsame private Angaben', sharedBody: 'Schlüssel und Anmeldedaten, die alle auf diesem Selu gemeinsam verwenden.', savedCount: '{count} gespeichert', storageTitle: 'Gespeicherte Dateien', storageDescription: 'Diese Dateien beschleunigen wiederkehrende Aufgaben. Das Entfernen ist sicher; Selu erstellt sie bei Bedarf neu.', unknownSize: 'Größe nicht verfügbar', lastUsed: 'Zuletzt verwendet: {date}', usedBy: 'Verwendet von {name}', deleteCacheTitle: 'Diese gespeicherten Dateien entfernen?', deleteCacheBody: 'Die Dateien werden gelöscht. Selu erstellt sie möglicherweise neu, wenn sie das nächste Mal gebraucht werden.', cacheDeleted: 'Gespeicherte Dateien entfernt', noCache: 'Keine gespeicherten Dateien', noCacheBody: 'Temporäre Dateien erscheinen hier, sobald ein Skill sie erstellt.', remove: 'Entfernen', cancel: 'Abbrechen', close: 'Bereich schließen', loadError: 'Einstellungen konnten nicht geladen werden', saveError: 'Deine Änderung wurde nicht gespeichert',
})

const addressMessages = defineTranslations({
  title: 'Public web address', description: 'The secure address people and messaging services use to reach this Selu.', manage: 'Manage address', notSet: 'Not set', current: 'Current browser address: {address}', label: 'Public web address', hint: 'Use a full http or https address without a path.', useCurrent: 'Use current address', save: 'Save address', saved: 'Public web address saved', invalid: 'Enter a full http or https address without a path, such as https://selu.example.com.', saveFailed: 'The public web address was not saved', cancel: 'Cancel', close: 'Close panel',
}, {
  title: 'Öffentliche Webadresse', description: 'Die sichere Adresse, über die Personen und Nachrichtendienste dieses Selu erreichen.', manage: 'Adresse verwalten', notSet: 'Nicht festgelegt', current: 'Aktuelle Browseradresse: {address}', label: 'Öffentliche Webadresse', hint: 'Verwende eine vollständige http- oder https-Adresse ohne Pfad.', useCurrent: 'Aktuelle Adresse verwenden', save: 'Adresse speichern', saved: 'Öffentliche Webadresse gespeichert', invalid: 'Gib eine vollständige http- oder https-Adresse ohne Pfad ein, zum Beispiel https://selu.example.com.', saveFailed: 'Die öffentliche Webadresse wurde nicht gespeichert', cancel: 'Abbrechen', close: 'Bereich schließen',
})
type Copy = { [K in keyof typeof messages.en]: string }
type AddressCopy = { [K in keyof typeof addressMessages.en]: string }
type Sheet = 'system-secrets' | 'public-address' | 'storage' | null

/** Settings for the whole Selu. A person's own settings are `PersonalSettings`, shown under "Your Selu". */
export function SettingsPage() {
  const copy = useTranslations(messages), addressCopy = useTranslations(addressMessages), language = useLanguage(), cache = useQueryClient()
  const session = useQuery({ queryKey: ['session'], queryFn: api.session, staleTime: 60_000 })
  const admin = session.data?.is_admin === true
  const systemSecrets = useQuery({ queryKey: ['secrets', 'system'], queryFn: settingsApi.systemSecrets, enabled: admin })
  const updateSettings = useQuery({ queryKey: ['system-updates', 'settings'], queryFn: updatesApi.settings, enabled: admin, retry: false })
  const storage = useQuery({ queryKey: ['cache-volumes'], queryFn: settingsApi.cacheVolumes, enabled: admin })
  useQueryErrorNotice(systemSecrets.error ?? updateSettings.error ?? storage.error, copy.loadError)
  const [sheet, setSheet] = useState<Sheet>(null)
  const close = () => setSheet(null)
  const stored = storage.data?.length ?? 0

  return <AppPageShell active="system" width="wide">
    <SystemBackLink />
    <PageHeader eyebrow={copy.eyebrow} title={copy.title} description={copy.description} />
    {session.isPending ? <ManagementLoading /> : !admin ? <EmptyState icon={<ShieldCheck />} title={copy.forbidden} description={copy.forbiddenBody} action={<Link className="selu-ui-button is-secondary is-md system-link-button" to="/app/your-selu">{copy.yourSelu}</Link>} /> : <OverviewGrid>
      <OverviewCard icon={<Globe2 />} title={addressCopy.title} description={updateSettings.data?.public_origin || updateSettings.data?.current_origin || addressCopy.notSet} meta={addressCopy.description} actions={<Button size="sm" disabled={!updateSettings.data} onClick={() => setSheet('public-address')}>{addressCopy.manage}</Button>} />
      <OverviewCard icon={<KeyRound />} status={systemSecrets.data && <StatusBadge tone="info">{copy.savedCount.replace('{count}', String(systemSecrets.data.length))}</StatusBadge>} title={copy.sharedDetails} description={copy.sharedBody} actions={<Button size="sm" aria-label={`${copy.manage}: ${copy.sharedDetails}`} onClick={() => setSheet('system-secrets')}>{copy.manage}</Button>} />
      <OverviewCard icon={<Boxes />} status={storage.data && <StatusBadge>{(stored === 1 ? copy.storedCountOne : copy.storedCountMany).replace('{count}', String(stored))}</StatusBadge>} title={copy.storedFiles} description={copy.storageBody} actions={<Button size="sm" aria-label={`${copy.review}: ${copy.storedFiles}`} onClick={() => setSheet('storage')}>{copy.review}</Button>} />
    </OverviewGrid>}
    <SecretsSheet open={sheet === 'system-secrets'} shared items={systemSecrets.data ?? []} onClose={close} onChanged={() => void cache.invalidateQueries({ queryKey: ['secrets', 'system'] })} />
    <PublicAddressSheet open={sheet === 'public-address'} copy={addressCopy} settings={updateSettings.data} onClose={close} onSaved={() => { close(); void cache.invalidateQueries({ queryKey: ['system-updates', 'settings'] }) }} />
    <StorageSheet open={sheet === 'storage'} copy={copy} items={storage.data ?? []} language={language} onClose={close} onChanged={() => void cache.invalidateQueries({ queryKey: ['cache-volumes'] })} />
  </AppPageShell>
}

function PublicAddressSheet({ open, copy, settings, onClose, onSaved }: { open: boolean; copy: AddressCopy; settings?: UpdateSettings; onClose: () => void; onSaved: () => void }) {
  const notices = useNotices(), [origin, setOrigin] = useState(settings?.public_origin ?? ''), [validationError, setValidationError] = useState('')
  useEffect(() => { if (open && settings) { setOrigin(settings.public_origin); setValidationError('') } }, [open, settings])
  const save = useMutation({
    mutationFn: (public_origin: string) => updatesApi.save({ public_origin }),
    onSuccess: () => { notices.success(copy.saved); onSaved() },
    onError: (error) => {
      if (error instanceof ApiError && error.code === 'invalid_public_origin') setValidationError(copy.invalid)
      else notices.error(error, copy.saveFailed)
    },
  })
  if (!settings) return null
  const submit = () => {
    const nextOrigin = origin.trim()
    if (!isValidPublicOrigin(nextOrigin)) { setValidationError(copy.invalid); return }
    setValidationError('')
    save.mutate(nextOrigin)
  }
  return <ManagementSheet open={open} title={copy.title} description={copy.description} closeLabel={copy.close} onClose={onClose} busy={save.isPending} actions={<><Button onClick={onClose}>{copy.cancel}</Button><Button variant="primary" loading={save.isPending} onClick={submit}>{copy.save}</Button></>}>
    <div className="management-form">
      {validationError && <div className="management-inline-error" role="alert">{validationError}</div>}
      <Field label={copy.label} hint={<>{copy.hint}<br />{copy.current.replace('{address}', settings.current_origin)}</>}><div className="settings-address-fields"><Input type="url" value={origin} onChange={(event) => { setOrigin(event.target.value); setValidationError('') }} placeholder="https://selu.example.com" /><Button size="sm" onClick={() => { setOrigin(settings.current_origin); setValidationError('') }}>{copy.useCurrent}</Button></div></Field>
    </div>
  </ManagementSheet>
}

export function isValidPublicOrigin(value: string) {
  if (!value) return true
  try {
    const url = new URL(value)
    return (url.protocol === 'http:' || url.protocol === 'https:') && Boolean(url.hostname) && !url.username && !url.password && url.pathname === '/' && !url.search && !url.hash
  } catch {
    return false
  }
}

function StorageSheet({ open, copy, items, language, onClose, onChanged }: { open: boolean; copy: Copy; items: CacheVolume[]; language: string; onClose: () => void; onChanged: () => void }) {
  const notices = useNotices(), [removing, setRemoving] = useState<CacheVolume | null>(null)
  const remove = useMutation({ mutationFn: (id: string) => settingsApi.deleteCacheVolume(id), onSuccess: () => { notices.success(copy.cacheDeleted); setRemoving(null); onChanged() }, onError: (problem) => notices.error(problem, copy.saveError) })
  return <>
    <ManagementSheet open={open} title={copy.storageTitle} description={copy.storageDescription} closeLabel={copy.close} onClose={onClose}>
      {items.length ? <div className="settings-list">{items.map((item) => <div key={item.id}>
        <Boxes aria-hidden="true" />
        <span><strong>{item.capability}</strong><small>{[item.size_bytes == null ? copy.unknownSize : formatBytes(item.size_bytes), copy.lastUsed.replace('{date}', formatDate(item.last_used, language)), item.owner_display_name ? copy.usedBy.replace('{name}', item.owner_display_name) : ''].filter(Boolean).join(' · ')}</small></span>
        <Button size="sm" variant="ghost" leadingIcon={<Trash2 />} aria-label={`${copy.remove}: ${item.capability}`} onClick={() => setRemoving(item)}>{copy.remove}</Button>
      </div>)}</div> : <EmptyState icon={<Boxes />} title={copy.noCache} description={copy.noCacheBody} />}
    </ManagementSheet>
    <ConfirmDialog open={Boolean(removing)} title={copy.deleteCacheTitle} message={copy.deleteCacheBody} confirmLabel={copy.remove} cancelLabel={copy.cancel} destructive busy={remove.isPending} onCancel={() => setRemoving(null)} onConfirm={() => removing && remove.mutate(removing.id)} />
  </>
}

function formatDate(value: string, language: string) {
  const date = new Date(parseMobilePairingTimestamp(value))
  return Number.isNaN(date.valueOf()) ? '' : new Intl.DateTimeFormat(language, { dateStyle: 'medium', timeStyle: 'short' }).format(date)
}

export function formatBytes(value: number) { if (value < 1024) return `${value} B`; const units = ['KB', 'MB', 'GB', 'TB']; let amount = value / 1024, unit = 0; while (amount >= 1024 && unit < units.length - 1) { amount /= 1024; unit += 1 } return `${amount.toFixed(amount >= 10 ? 0 : 1)} ${units[unit]}` }
