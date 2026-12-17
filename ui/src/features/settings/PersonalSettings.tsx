import { useEffect, useRef, useState, type FormEvent } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Copy, KeyRound, LockKeyhole, Route, Smartphone } from 'lucide-react'
import { defineTranslations, useLanguage, useTranslations } from '../../i18n'
import { useNotices, useQueryErrorNotice } from '../../notices'
import { Button, EmptyState, Field, SecretField, StatusBadge } from '../../shared/ui'
import { ManagementSheet, OverviewCard, OverviewGrid } from '../management/Management'
import { settingsApi, type PairingToken } from './api'
import { MobilePairingQr } from './MobilePairingQr'
import { parseMobilePairingTimestamp } from './mobilePairing'
import { ReachSheet, reachMessages } from './ReachSheet'
import { SecretsSheet } from './SecretsSheet'
import './SettingsPage.css'

const messages = defineTranslations({
  account: 'Password', accountBody: 'Change your password and sign out everywhere else.', changePassword: 'Change password', mobile: 'Phone', mobileBody: 'Pair your phone using a five-minute, one-time code.', pair: 'Pair a phone', privateDetails: 'Your private details', privateBody: 'Keys and sign-in details only you use. Selu can use them without ever showing them.', manage: 'Manage', savedCount: '{count} saved', currentPassword: 'Current password', newPassword: 'New password', confirmPassword: 'Repeat new password', passwordHint: 'Use at least 8 characters.', passwordMismatch: 'The new passwords do not match.', passwordSaved: 'Password changed', sessionsRevoked: '{count} other sessions were signed out.', savePassword: 'Change password', pairingTitle: 'Pair the mobile app', pairingDescription: 'Create a code, then enter it in the Selu mobile app within five minutes.', scanCode: 'Scan this QR code with the Selu mobile app.', scanCodeHint: 'The QR code expires with the one-time code after five minutes and can only be used once.', qrCode: 'Pairing QR code for the Selu mobile app', expiresIn: 'Expires in', pairingExpired: 'This pairing code has expired.', regenerating: 'Creating a new code…', createCode: 'Create pairing code', newCode: 'Create another code', code: 'One-time code', server: 'Selu address', expires: 'Expires {date}', copied: 'Copied', copy: 'Copy', copyFailed: 'Could not copy', copyFailedBody: 'Select the value and copy it manually.', pairingPrivate: 'Anyone with this code could pair during the next five minutes. Keep it private.', cancel: 'Cancel', close: 'Close panel', required: 'Complete all required fields.', show: 'Show value', hide: 'Hide value', loadError: 'Your settings could not be loaded', saveError: 'Your change was not saved',
}, {
  account: 'Passwort', accountBody: 'Ändere dein Passwort und melde dich überall sonst ab.', changePassword: 'Passwort ändern', mobile: 'Handy', mobileBody: 'Verbinde dein Handy mit einem einmaligen Code, der fünf Minuten gilt.', pair: 'Handy verbinden', privateDetails: 'Deine privaten Angaben', privateBody: 'Schlüssel und Anmeldedaten, die nur du verwendest. Selu kann sie nutzen, ohne sie je anzuzeigen.', manage: 'Verwalten', savedCount: '{count} gespeichert', currentPassword: 'Aktuelles Passwort', newPassword: 'Neues Passwort', confirmPassword: 'Neues Passwort wiederholen', passwordHint: 'Verwende mindestens 8 Zeichen.', passwordMismatch: 'Die neuen Passwörter stimmen nicht überein.', passwordSaved: 'Passwort geändert', sessionsRevoked: '{count} weitere Sitzungen wurden abgemeldet.', savePassword: 'Passwort ändern', pairingTitle: 'Mobile App verbinden', pairingDescription: 'Erstelle einen Code und gib ihn innerhalb von fünf Minuten in der Selu-App ein.', scanCode: 'Scanne diesen QR-Code mit der mobilen Selu-App.', scanCodeHint: 'Der QR-Code läuft zusammen mit dem einmaligen Code nach fünf Minuten ab und kann nur einmal verwendet werden.', qrCode: 'QR-Code zum Verbinden der mobilen Selu-App', expiresIn: 'Läuft ab in', pairingExpired: 'Dieser Verbindungscode ist abgelaufen.', regenerating: 'Neuer Code wird erstellt…', createCode: 'Verbindungscode erstellen', newCode: 'Neuen Code erstellen', code: 'Einmaliger Code', server: 'Selu-Adresse', expires: 'Gültig bis {date}', copied: 'Kopiert', copy: 'Kopieren', copyFailed: 'Kopieren nicht möglich', copyFailedBody: 'Markiere den Wert und kopiere ihn manuell.', pairingPrivate: 'Jede Person mit diesem Code könnte sich in den nächsten fünf Minuten verbinden. Halte ihn privat.', cancel: 'Abbrechen', close: 'Bereich schließen', required: 'Fülle alle erforderlichen Felder aus.', show: 'Wert anzeigen', hide: 'Wert ausblenden', loadError: 'Deine Einstellungen konnten nicht geladen werden', saveError: 'Deine Änderung wurde nicht gespeichert',
})
type Messages = { [K in keyof typeof messages.en]: string }
type Sheet = 'password' | 'mobile' | 'reach' | 'secrets' | null

/**
 * The settings every person has: pair a phone, change the password, and their
 * own saved private details. It brings its own sheets and no page shell, so it
 * can sit inside any page.
 */
export function PersonalSettings() {
  const copy = useTranslations(messages), reachCopy = useTranslations(reachMessages), language = useLanguage(), notices = useNotices(), cache = useQueryClient()
  const secrets = useQuery({ queryKey: ['secrets', 'user'], queryFn: settingsApi.userSecrets })
  useQueryErrorNotice(secrets.error, copy.loadError)
  const [sheet, setSheet] = useState<Sheet>(null), [pairing, setPairing] = useState<PairingToken | null>(null)
  const pair = useMutation({ mutationFn: settingsApi.createPairingToken, onSuccess: setPairing, onError: (error) => notices.error(error, copy.saveError) })
  const close = () => { setSheet(null); setPairing(null) }
  return <>
    <OverviewGrid>
      <OverviewCard icon={<Smartphone />} title={copy.mobile} description={copy.mobileBody} actions={<Button size="sm" onClick={() => setSheet('mobile')}>{copy.pair}</Button>} />
      <OverviewCard icon={<Route />} title={reachCopy.card} description={reachCopy.cardBody} actions={<Button size="sm" aria-label={`${reachCopy.open}: ${reachCopy.card}`} onClick={() => setSheet('reach')}>{reachCopy.open}</Button>} />
      <OverviewCard icon={<LockKeyhole />} title={copy.account} description={copy.accountBody} actions={<Button size="sm" onClick={() => setSheet('password')}>{copy.changePassword}</Button>} />
      <OverviewCard icon={<KeyRound />} status={secrets.data && <StatusBadge>{copy.savedCount.replace('{count}', String(secrets.data.length))}</StatusBadge>} title={copy.privateDetails} description={copy.privateBody} actions={<Button size="sm" aria-label={`${copy.manage}: ${copy.privateDetails}`} onClick={() => setSheet('secrets')}>{copy.manage}</Button>} />
    </OverviewGrid>
    <PasswordSheet open={sheet === 'password'} copy={copy} onClose={close} />
    <MobileSheet open={sheet === 'mobile'} copy={copy} pairing={pairing} busy={pair.isPending} onCreate={() => pair.mutate()} onClose={close} language={language} />
    <ReachSheet open={sheet === 'reach'} onClose={close} />
    <SecretsSheet open={sheet === 'secrets'} shared={false} items={secrets.data ?? []} onClose={close} onChanged={() => void cache.invalidateQueries({ queryKey: ['secrets', 'user'] })} />
  </>
}

function PasswordSheet({ open, copy, onClose }: { open: boolean; copy: Messages; onClose: () => void }) {
  const notices = useNotices(), form = useRef<HTMLFormElement>(null)
  const [current, setCurrent] = useState(''), [next, setNext] = useState(''), [confirm, setConfirm] = useState(''), [error, setError] = useState('')
  useEffect(() => { if (open) { setCurrent(''); setNext(''); setConfirm(''); setError('') } }, [open])
  const change = useMutation({
    mutationFn: () => settingsApi.changePassword(current, next),
    onSuccess: (receipt) => { notices.success(copy.passwordSaved, copy.sessionsRevoked.replace('{count}', String(receipt.other_sessions_revoked))); onClose() },
    onError: (problem) => notices.error(problem, copy.saveError),
  })
  const submit = (event: FormEvent) => {
    event.preventDefault()
    if (next.length < 8 || next !== confirm || !current) { setError(next !== confirm ? copy.passwordMismatch : copy.required); return }
    change.mutate()
  }
  return <ManagementSheet open={open} title={copy.changePassword} description={copy.accountBody} closeLabel={copy.close} onClose={onClose} busy={change.isPending} actions={<><Button onClick={onClose} disabled={change.isPending}>{copy.cancel}</Button><Button variant="primary" loading={change.isPending} onClick={() => form.current?.requestSubmit()}>{copy.savePassword}</Button></>}>
    <form ref={form} className="management-form" onSubmit={submit}>
      {error && <div className="management-inline-error" role="alert">{error}</div>}
      <Field label={copy.currentPassword}><SecretField value={current} onChange={(event) => setCurrent(event.target.value)} autoComplete="current-password" showLabel={copy.show} hideLabel={copy.hide} /></Field>
      <Field label={copy.newPassword} hint={copy.passwordHint}><SecretField value={next} onChange={(event) => setNext(event.target.value)} autoComplete="new-password" showLabel={copy.show} hideLabel={copy.hide} /></Field>
      <Field label={copy.confirmPassword}><SecretField value={confirm} onChange={(event) => setConfirm(event.target.value)} autoComplete="new-password" showLabel={copy.show} hideLabel={copy.hide} /></Field>
    </form>
  </ManagementSheet>
}

function MobileSheet({ open, copy, pairing, busy, onCreate, onClose, language }: { open: boolean; copy: Messages; pairing: PairingToken | null; busy: boolean; onCreate: () => void; onClose: () => void; language: string }) {
  const notices = useNotices()
  const copyValue = async (value: string) => {
    try { await navigator.clipboard.writeText(value); notices.success(copy.copied) } catch { notices.notify({ kind: 'error', title: copy.copyFailed, body: copy.copyFailedBody }) }
  }
  return <ManagementSheet open={open} title={copy.pairingTitle} description={copy.pairingDescription} closeLabel={copy.close} onClose={onClose} actions={<Button variant="primary" loading={busy} onClick={onCreate}>{pairing ? copy.newCode : copy.createCode}</Button>}>
    {pairing ? <div className="settings-pairing">
      <p className="management-inline-error">{copy.pairingPrivate}</p>
      <div className="settings-pairing__scan">
        <p className="settings-pairing__scan-title">{copy.scanCode}</p>
        <p className="management-muted">{copy.scanCodeHint}</p>
        <MobilePairingQr serverUrl={pairing.server_url} otherServerUrls={pairing.other_server_urls} token={pairing.token} expiresAt={pairing.expires_at} labels={{ qrCode: copy.qrCode, expiresIn: copy.expiresIn, expired: copy.pairingExpired, regenerate: copy.newCode, regenerating: copy.regenerating }} onRegenerate={onCreate} isRegenerating={busy} />
      </div>
      <Field label={copy.code}><div className="settings-copy"><code>{pairing.token}</code><Button size="sm" leadingIcon={<Copy />} onClick={() => void copyValue(pairing.token)}>{copy.copy}</Button></div></Field>
      <Field label={copy.server}><div className="settings-copy"><code>{pairing.server_url}</code><Button size="sm" leadingIcon={<Copy />} onClick={() => void copyValue(pairing.server_url)}>{copy.copy}</Button></div></Field>
      <p className="management-muted">{copy.expires.replace('{date}', formatPairingDate(pairing.expires_at, language))}</p>
    </div> : <EmptyState icon={<Smartphone />} title={copy.mobile} description={copy.mobileBody} />}
  </ManagementSheet>
}

function formatPairingDate(value: string, language: string) {
  const date = new Date(parseMobilePairingTimestamp(value))
  return Number.isNaN(date.valueOf()) ? '' : new Intl.DateTimeFormat(language, { dateStyle: 'medium', timeStyle: 'short' }).format(date)
}
