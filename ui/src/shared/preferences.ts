import { useEffect, useState } from 'react'

export type Theme = 'light' | 'dark'

export function useStoredBoolean(key: string, fallback: boolean) {
  const [value, setValue] = useState(() => localStorage.getItem(key) === null ? fallback : localStorage.getItem(key) === 'true')
  useEffect(() => localStorage.setItem(key, String(value)), [key, value])
  return [value, setValue] as const
}

export function useTheme() {
  const [theme, setTheme] = useState<Theme>(() => {
    const saved = localStorage.getItem('selu.theme')
    if (saved === 'light' || saved === 'dark') return saved
    return matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light'
  })
  useEffect(() => {
    localStorage.setItem('selu.theme', theme)
    document.documentElement.dataset.theme = theme
  }, [theme])
  return [theme, setTheme] as const
}

export type StartScreen = 'selu' | 'today'
const START_SCREEN_KEY = 'selu.startScreen'

/** Which of the two ways in this browser opens on: the Selu chat (the
 *  default) or Today. Kept in this browser only; the server does not know it. */
export function getStartScreen(): StartScreen {
  try {
    return localStorage.getItem(START_SCREEN_KEY) === 'today' ? 'today' : 'selu'
  } catch {
    return 'selu'
  }
}

export function startScreenPath(screen: StartScreen = getStartScreen()) {
  return screen === 'today' ? '/app/today' as const : '/app/selu' as const
}

export function useStartScreen() {
  const [screen, setScreen] = useState<StartScreen>(getStartScreen)
  useEffect(() => {
    try { localStorage.setItem(START_SCREEN_KEY, screen) } catch { /* private mode: the choice lasts for this visit */ }
  }, [screen])
  return [screen, setScreen] as const
}
