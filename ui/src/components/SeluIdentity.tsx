import { createContext, useContext, type ReactNode } from 'react'

export type SeluIdentity = { name: string; look?: unknown }

const BRAND: SeluIdentity = { name: 'Selu' }
const Context = createContext<SeluIdentity>(BRAND)

/** Tells everything inside which Selu it belongs to: the person's name for it
 *  and its stored look. Outside, the brand name and look are used. */
export function SeluIdentityProvider({ name, look, children }: { name?: string | null; look?: unknown; children: ReactNode }) {
  return <Context.Provider value={{ name: name?.trim() || BRAND.name, look }}>{children}</Context.Provider>
}

export const useSeluIdentity = () => useContext(Context)
