import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
// The styles come first: `style.css` opens with the order of the cascade
// layers, and a page's own stylesheet must not name a layer before it does.
import './style.css'
import './styles/primitives.css'
import App from './App'

createRoot(document.getElementById('root')!).render(<StrictMode><App /></StrictMode>)
