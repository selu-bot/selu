import { useEffect, useState } from 'react'
import { useMutation } from '@tanstack/react-query'
import { KeyRound, Plus } from 'lucide-react'
import { defineTranslations, useTranslations } from '../../i18n'
import { useNotices } from '../../notices'
import { Button, ConfirmDialog, EmptyState, Field, Input, SecretField } from '../../shared/ui'
import { ManagementSheet } from '../management/Management'
import { settingsApi, type SecretMetadata } from './api'
import './SettingsPage.css'

const messages = defineTranslations({
  personalTitle: 'Private details', sharedTitle: 'Shared private details', description: 'Selu stores values encrypted. Existing values can be replaced or removed, but never viewed.', add: 'Add a private detail', helper: 'Belongs to', helperHint: 'The short name the skill gave you for this value, for example calendar or github.', valueName: 'Name', valueNameHint: 'A short label such as token or api_key.', secretValue: 'Private value', secretHint: 'This value is encrypted and will not be displayed again.', replace: 'Replace', remove: 'Remove', save: 'Save value', saved: 'Private detail saved', deleteTitle: 'Remove this private detail?', deleteBody: 'Selu will no longer be able to use this value.', deleted: 'Private detail removed', empty: 'No private details saved', emptyBody: 'Most are saved for you when you connect a skill. Add one here only when a skill asks for it.', cancel: 'Cancel', close: 'Close panel', required: 'Complete all required fields.', show: 'Show value', hide: 'Hide value', saveError: 'Your change was not saved',
}, {
  personalTitle: 'Private Angaben', sharedTitle: 'Gemeinsame private Angaben', description: 'Selu speichert Werte verschlüsselt. Vorhandene Werte können ersetzt oder entfernt, aber nie angezeigt werden.', add: 'Private Angabe hinzufügen', helper: 'Gehört zu', helperHint: 'Der kurze Name, den dir der Skill für diesen Wert genannt hat, zum Beispiel calendar oder github.', valueName: 'Name', valueNameHint: 'Eine kurze Bezeichnung wie token oder api_key.', secretValue: 'Privater Wert', secretHint: 'Dieser Wert wird verschlüsselt und danach nicht mehr angezeigt.', replace: 'Ersetzen', remove: 'Entfernen', save: 'Wert speichern', saved: 'Private Angabe gespeichert', deleteTitle: 'Diese private Angabe entfernen?', deleteBody: 'Selu kann diesen Wert danach nicht mehr verwenden.', deleted: 'Private Angabe entfernt', empty: 'Keine privaten Angaben gespeichert', emptyBody: 'Die meisten werden für dich gespeichert, wenn du einen Skill verbindest. Füge hier nur dann eine hinzu, wenn ein Skill danach fragt.', cancel: 'Abbrechen', close: 'Bereich schließen', required: 'Fülle alle erforderlichen Felder aus.', show: 'Wert anzeigen', hide: 'Wert ausblenden', saveError: 'Deine Änderung wurde nicht gespeichert',
})

/**
 * Saved private details: a person's own (`shared` false) or the ones every
 * person on this Selu shares (`shared` true, administrators only).
 */
export function SecretsSheet({ open, shared, items, onClose, onChanged }: { open: boolean; shared: boolean; items: SecretMetadata[]; onClose: () => void; onChanged: () => void }) {
  const copy = useTranslations(messages), notices = useNotices()
  const [editing, setEditing] = useState<SecretMetadata | 'new' | null>(null), [removing, setRemoving] = useState<SecretMetadata | null>(null)
  const [owner, setOwner] = useState(''), [name, setName] = useState(''), [value, setValue] = useState(''), [error, setError] = useState('')
  useEffect(() => { if (!open) setEditing(null) }, [open])
  useEffect(() => { if (editing) { setOwner(editing === 'new' ? '' : editing.capability_id); setName(editing === 'new' ? '' : editing.name); setValue(''); setError('') } }, [editing])
  const put = useMutation({
    mutationFn: () => shared ? settingsApi.putSystemSecret(owner.trim(), name.trim(), value) : settingsApi.putUserSecret(owner.trim(), name.trim(), value),
    onSuccess: () => { notices.success(copy.saved); setEditing(null); onChanged() },
    onError: (problem) => notices.error(problem, copy.saveError),
  })
  const remove = useMutation({
    mutationFn: (item: SecretMetadata) => shared ? settingsApi.deleteSystemSecret(item.capability_id, item.name) : settingsApi.deleteUserSecret(item.capability_id, item.name),
    onSuccess: () => { notices.success(copy.deleted); setRemoving(null); onChanged() },
    onError: (problem) => notices.error(problem, copy.saveError),
  })
  const save = () => { if (!owner.trim() || !name.trim() || !value.trim()) { setError(copy.required); return } put.mutate() }
  return <>
    <ManagementSheet
      open={open}
      title={shared ? copy.sharedTitle : copy.personalTitle}
      description={copy.description}
      closeLabel={copy.close}
      onClose={onClose}
      busy={put.isPending}
      actions={!editing ? <Button variant="primary" leadingIcon={<Plus />} onClick={() => setEditing('new')}>{copy.add}</Button> : <><Button onClick={() => setEditing(null)} disabled={put.isPending}>{copy.cancel}</Button><Button variant="primary" loading={put.isPending} onClick={save}>{copy.save}</Button></>}
    >
      {editing ? <div className="management-form">
        {error && <div className="management-inline-error" role="alert">{error}</div>}
        <Field label={copy.helper} hint={copy.helperHint}><Input value={owner} disabled={editing !== 'new'} onChange={(event) => setOwner(event.target.value)} autoCapitalize="none" spellCheck={false} /></Field>
        <Field label={copy.valueName} hint={copy.valueNameHint}><Input value={name} disabled={editing !== 'new'} onChange={(event) => setName(event.target.value)} autoCapitalize="none" spellCheck={false} /></Field>
        <Field label={copy.secretValue} hint={copy.secretHint}><SecretField value={value} onChange={(event) => setValue(event.target.value)} autoComplete="off" showLabel={copy.show} hideLabel={copy.hide} /></Field>
      </div> : items.length ? <div className="settings-list">{items.map((item) => <div key={`${item.capability_id}:${item.name}`}>
        <KeyRound aria-hidden="true" />
        <span><strong>{item.name}</strong><small>{item.capability_id}</small></span>
        <Button size="sm" aria-label={`${copy.replace}: ${item.name}`} onClick={() => setEditing(item)}>{copy.replace}</Button>
        <Button size="sm" variant="ghost" aria-label={`${copy.remove}: ${item.name}`} onClick={() => setRemoving(item)}>{copy.remove}</Button>
      </div>)}</div> : <EmptyState icon={<KeyRound />} title={copy.empty} description={copy.emptyBody} />}
    </ManagementSheet>
    <ConfirmDialog open={Boolean(removing)} title={copy.deleteTitle} message={copy.deleteBody} confirmLabel={copy.remove} cancelLabel={copy.cancel} destructive busy={remove.isPending} onCancel={() => setRemoving(null)} onConfirm={() => removing && remove.mutate(removing)} />
  </>
}
