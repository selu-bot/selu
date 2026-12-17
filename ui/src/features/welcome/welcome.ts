import type { ModelDefaults, Provider } from '../connections/api'

export type WelcomeStep = 'service' | 'selu' | 'phone'

/** The steps this person goes through. Only an administrator connects the AI service. */
export function stepsFor(isAdmin: boolean): WelcomeStep[] {
  return isAdmin ? ['service', 'selu', 'phone'] : ['selu', 'phone']
}

/** Whether a model to think with is chosen — without one the Selu cannot answer. */
export function canThink(defaults: Pick<ModelDefaults, 'default_model'> | undefined): boolean {
  return Boolean(defaults?.default_model.provider_id && defaults.default_model.model_id)
}

/** What must be typed before a service can be connected: nothing for one that is already set up. */
export function missingForService(service: Pick<Provider, 'requires_api_key' | 'requires_base_url' | 'has_api_key'>, key: string, address: string): boolean {
  return (service.requires_api_key && !service.has_api_key && !key.trim()) || (service.requires_base_url && !address.trim())
}

/**
 * The model suggested first from a service's list: the one already chosen if
 * it is on offer, otherwise the first in the list.
 */
export function suggestedModel(models: ReadonlyArray<{ id: string }>, chosen: string): string {
  return models.some((model) => model.id === chosen) ? chosen : models[0]?.id ?? ''
}

/** How the Selu can reach this person when the browser is closed. */
export function reachState(phones: number, messengers: number): 'phone' | 'messenger' | 'browser-only' {
  return phones > 0 ? 'phone' : messengers > 0 ? 'messenger' : 'browser-only'
}
