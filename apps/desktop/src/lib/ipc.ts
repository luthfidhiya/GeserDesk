// The only file that talks to the Rust shell. Everything else uses these.

import { Channel, invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { localizeError } from '@/lib/errors'
import { currentLang } from '@/lib/i18n'
import type {
  Choice,
  DaemonInfo,
  DeskSnapshot,
  DisplayDriver,
  LogLine,
  KeyAction,
  ReceivedCopy,
  SharedCopy,
  KeyEntries,
  Mode,
  Point,
  ScreenWord,
  Quality,
  Settings,
  Share,
  Size,
  Status,
  TransferProgress,
  Tuning,
  TrustedClient,
  TrustPrompt,
} from '@/types'

export const ipc = {
  loadSettings: () => invoke<Settings>('load_settings'),
  saveSettings: (settings: Settings) => invoke<void>('save_settings', { settings }),
  sessionStatus: () => invoke<Status>('session_status'),
  /** `null` while no daemon is running. */
  daemonInfo: () => invoke<DaemonInfo | null>('daemon_info'),
  /** Saves `settings`, then starts the client or server they select. */
  start: (settings: Settings) => invoke<void>('start_session', { settings }),
  /** Stop the session; the daemon that ran it leaves with it. */
  stop: () => invoke<void>('stop_session'),
  /** Stop the session and end the daemon, whoever started it. */
  shutdownDaemon: () => invoke<void>('shutdown_daemon'),
  ownFingerprint: (mode: Mode) => invoke<string | null>('own_fingerprint', { mode }),
  createDefaultConfig: (path: string) => invoke<void>('create_default_config', { path }),
  defaultConfigPath: () => invoke<string>('default_config_path'),
  readTuning: (path: string) => invoke<Tuning>('read_tuning', { path }),
  /** Takes effect at the next Start. */
  writeTuning: (path: string, tuning: Tuning) => invoke<void>('write_tuning', { path, tuning }),
  keyActions: () => invoke<KeyAction[]>('key_actions'),
  receivedFiles: () => invoke<ReceivedCopy[]>('received_files'),
  removeReceived: (path: string) => invoke<void>('remove_received', { path }),
  removeAllReceived: () => invoke<void>('remove_all_received'),
  openReceived: (path: string) => invoke<void>('open_received', { path }),
  /** Empty while no daemon runs. */
  sharedFiles: () => invoke<SharedCopy[]>('shared_files'),
  /** `null` forgets them all. */
  forgetShared: (id: number | null) => invoke<void>('forget_shared', { id }),
  readKeys: () => invoke<KeyEntries>('read_keys'),
  /** Checked first; takes effect at the next Start. */
  writeKeys: (entries: KeyEntries) => invoke<void>('write_keys', { entries }),
  configExists: (path: string) => invoke<boolean>('config_exists', { path }),

  /** `null` while no server is running. */
  deskState: () => invoke<DeskSnapshot | null>('desk_state'),
  /** Resolves to whether the layout was written to the config file. */
  saveLayout: (positions: Record<string, Point>, sizes: Record<string, Size | null>) =>
    invoke<boolean>('save_layout', { positions, sizes }),
  /** The clients the server's config trusts, read from the file (no server needed). */
  trustedClients: () => invoke<TrustedClient[]>('trusted_clients'),
  /** Turn a client's screen off or on; the server keeps it in its config. */
  setScreenDisabled: (name: string, disabled: boolean) => invoke<void>('set_screen_disabled', { name, disabled }),
  /** What a client gets when it asks to show this server's screen; kept in the config. `never` stops it at once. */
  setShare: (name: string, share: Share) => invoke<void>('set_share', { name, share }),
  /** How good the pictures of a wireless monitor are; kept in the config, and used at once. */
  setQuality: (quality: Quality) => invoke<void>('set_quality', { quality }),
  /** Answer a client that asks for this screen, or change what one shows; `null` is no, or stop. */
  showScreen: (name: string, choice: Choice | null, remember: boolean) =>
    invoke<void>('show_screen', { name, choice, remember }),
  approveClient: (name: string, fingerprint: string) =>
    invoke<void>('approve_client', { name, fingerprint }),
  dismissClient: (name: string, fingerprint: string) =>
    invoke<void>('dismiss_client', { name, fingerprint }),
  revokeClient: (name: string) => invoke<void>('revoke_client', { name }),

  currentPrompt: () => invoke<TrustPrompt | null>('current_server_prompt'),
  answerPrompt: (trust: boolean) => invoke<void>('answer_server_prompt', { trust }),

  logSnapshot: () => invoke<LogLine[]>('log_snapshot'),
  clearLog: () => invoke<void>('clear_log'),

  /** The "Tentang GeserDesk" box. */
  showAbout: () => invoke<void>('show_about'),
  /** Open (or raise) a tool window: `settings`, `screen`, `terminal`, `log`, ... */
  openTool: (tool: 'settings' | 'keys' | 'clipboard' | 'screen' | 'terminal' | 'log') => invoke<void>('open_tool', { tool }),
  /** Close a tool window, if it is open. */
  closeTool: (tool: 'screen') => invoke<void>('close_tool', { tool }),
  /** Run `geserdesk <line>` (the CLI beside the app). Output and the end arrive as events with the id it returns. */
  terminalRun: (line: string) => invoke<number>('terminal_run', { line }),
  terminalKill: () => invoke<void>('terminal_kill'),

  /**
   * Ask for the server's screen on this computer. `hear` gets the pictures (as an
   * `ArrayBuffer`, see `unpack`) and what happens to them. Resolves to the id for the two below.
   */
  screenStart: (hear: (message: ArrayBuffer | ScreenWord) => void) => {
    const page = new Channel<ArrayBuffer | ScreenWord>()
    page.onmessage = hear
    return invoke<number>('screen_start', { page })
  },
  screenShown: (id: number, seq: number) => invoke<void>('screen_shown', { id, seq }),
  screenKeyframe: (id: number) => invoke<void>('screen_keyframe', { id }),
  displayDriver: () => invoke<DisplayDriver>('display_driver'),
  /** Install or remove it. Windows asks for permission; resolves when it is done. */
  setDisplayDriver: (installed: boolean) => invoke<void>('set_display_driver', { installed }),
  screenStop: () => invoke<void>('screen_stop'),

  /** Stop the files pull in progress; what it staged is removed. */
  cancelTransfer: () => invoke<void>('cancel_transfer'),
  /** The latest pull report, for a progress window that opened after it was sent. */
  latestTransfer: () => invoke<TransferProgress | null>('latest_transfer'),
}

/** Subscribe to a shell event; returns the function that unsubscribes. */
export function on<T>(event: string, handler: (payload: T) => void): () => void {
  const un = listen<T>(event, (e) => handler(e.payload))
  return () => void un.then((f) => f())
}

export const EVENTS = {
  status: 'session://status',
  log: 'log://line',
  prompt: 'trust://prompt',
  daemon: 'daemon://info',
  approvals: 'ui://approvals',
  screenAsked: 'ui://screen-asked',
  settings: 'settings://changed',
  terminalOut: 'terminal://out',
  terminalExit: 'terminal://exit',
  transfer: 'transfer://progress',
} as const

/** Error text from a rejected command (the shell rejects with a string). */
/** What went wrong, in the window's language where the message is a known one. */
export function errorText(e: unknown): string {
  const text = typeof e === 'string' ? e : e instanceof Error ? e.message : String(e)
  return localizeError(text, currentLang())
}
