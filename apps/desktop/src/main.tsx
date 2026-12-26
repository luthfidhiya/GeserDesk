import { StrictMode, useEffect, useState, type ReactNode } from 'react'
import { createRoot } from 'react-dom/client'
import App from './App'
import TransferPopup from './TransferPopup'
import AdvancedWindow from './windows/AdvancedWindow'
import { useSettings } from './hooks/useSettings'
import { LangProvider, pick, setCurrentLang, type Lang } from './lib/i18n'
import { EVENTS, ipc, on } from './lib/ipc'
import { openClients, openDriver } from './lib/panels'
import Frame, { type Menu } from './windows/Frame'
import ClipboardWindow from './windows/ClipboardWindow'
import KeysWindow from './windows/KeysWindow'
import LogWindow from './windows/LogWindow'
import ScreenWindow from './windows/ScreenWindow'
import TerminalWindow from './windows/TerminalWindow'
import type { DaemonInfo, Mode } from './types'
import './index.css'

// Until the saved theme loads, follow the system so the first paint is not the wrong colour
// (useTheme takes over from there).
document.documentElement.classList.toggle('dark', window.matchMedia('(prefers-color-scheme: dark)').matches)

// The same bundle serves the small transfer-progress window `transfer_window.rs`
// opens and the tool windows `windows.rs` opens (no router: one query parameter
// each is simpler than a routing library for a few extra pages).
const params = new URLSearchParams(window.location.search)
const tools = {
  settings: { Page: AdvancedWindow, title: ['Pengaturan lanjutan', 'Advanced settings'] },
  keys: { Page: KeysWindow, title: ['Tombol khusus', 'Special keys'] },
  clipboard: { Page: ClipboardWindow, title: ['Clipboard', 'Clipboard'] },
  screen: { Page: ScreenWindow, title: ['Monitor nirkabel', 'Wireless monitor'] },
  terminal: { Page: TerminalWindow, title: ['Terminal', 'Terminal'] },
  log: { Page: LogWindow, title: ['Log', 'Log'] },
} as const

/** The menus of the main window's title bar, in the window's language. */
function mainMenus(lang: Lang, setLang: (l: Lang) => void, mode: Mode | undefined): Menu[] {
  const t = (id: string, en: string) => pick(lang, id, en)
  const mark = (l: Lang) => (lang === l ? '✓ ' : '\u2003')
  return [
    {
      label: t('Alat', 'Tools'),
      items: [
        { label: t('Pengaturan lanjutan', 'Advanced settings'), run: () => void ipc.openTool('settings') },
        { label: t('Tombol khusus', 'Special keys'), run: () => void ipc.openTool('keys') },
        { label: 'Clipboard', run: () => void ipc.openTool('clipboard') },
        { label: t('Daftar client', 'Clients'), run: openClients },
        { label: t('Driver monitor', 'Monitor driver'), run: openDriver },
        { label: 'Terminal', run: () => void ipc.openTool('terminal') },
        { label: 'Log', run: () => void ipc.openTool('log') },
      ],
    },
    // A client starts it; what it shows is chosen at the server, which has its own bar for that.
    ...(mode === 'client'
      ? [
          {
            label: t('Monitor nirkabel', 'Wireless monitor'),
            items: [
              { label: t('Mulai', 'Start'), run: () => void ipc.openTool('screen') },
              { label: t('Hentikan', 'Stop'), run: () => void ipc.closeTool('screen') },
            ],
          },
        ]
      : []),
    {
      label: t('Bahasa', 'Language'),
      items: [
        { label: `${mark('id')}Bahasa Indonesia`, run: () => setLang('id') },
        { label: `${mark('en')}English`, run: () => setLang('en') },
      ],
    },
    { label: t('Bantuan', 'Help'), items: [{ label: t('Tentang GeserDesk', 'About GeserDesk'), run: () => void ipc.showAbout() }] },
  ]
}

/** The main window with its title bar; the menus follow what this computer is. */
function MainWindow({ lang, setLang }: { lang: Lang; setLang: (l: Lang) => void }) {
  const { settings } = useSettings()
  const [daemon, setDaemon] = useState<DaemonInfo | null>(null)
  const [chosen, setChosen] = useState<Mode | null>(null)
  useEffect(() => {
    void ipc.daemonInfo().then(setDaemon)
    return on<DaemonInfo | null>(EVENTS.daemon, setDaemon)
  }, [])
  return (
    <Frame menus={mainMenus(lang, setLang, daemon?.mode ?? chosen ?? settings?.mode)}>
      <App onMode={setChosen} />
    </Frame>
  )
}

/** Every page speaks the saved language, and follows it when another window changes it. */
function Localized({ children }: { children: (lang: Lang, setLang: (l: Lang) => void) => ReactNode }) {
  const { settings, update } = useSettings()
  const lang: Lang = settings?.language ?? 'id'
  setCurrentLang(lang)
  useEffect(() => {
    document.documentElement.lang = lang
  }, [lang])
  return <LangProvider value={lang}>{children(lang, (l) => update((s) => ({ ...s, language: l })))}</LangProvider>
}

const tool = params.get('window') as keyof typeof tools | null
const page = tool && tools[tool]
const Root = page
  ? () => (
      <Localized>
        {(lang) => (
          <Frame title={pick(lang, page.title[0], page.title[1])}>
            <page.Page />
          </Frame>
        )}
      </Localized>
    )
  : params.get('popup') === 'transfer'
    ? () => <Localized>{() => <TransferPopup />}</Localized>
    : () => (
        <Localized>
          {(lang, setLang) => <MainWindow lang={lang} setLang={setLang} />}
        </Localized>
      )

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <Root />
  </StrictMode>,
)
