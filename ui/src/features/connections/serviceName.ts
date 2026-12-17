import { t } from '../../i18n'

/**
 * The name an AI service is shown under. Hosted services keep their own
 * names; the model the person runs themselves is named in their language.
 */
export function serviceName(service: { id: string; display_name: string }): string {
  return service.id === 'local' ? t('localModel') : service.display_name
}
