// Mirrors of the Rust types the shell sends over IPC
// (crates/geserdesk-app and crates/geserdesk-server/src/admin.rs).

export interface Rect {
  x: number
  y: number
  w: number
  h: number
}

export interface Point {
  x: number
  y: number
}

export interface Size {
  w: number
  h: number
}

/** The server config's port, switching and sharing settings (crates/geserdesk-server/src/config.rs). */
export interface Tuning {
  port: number
  switch_delay_ms: number
  switch_double_tap_ms: number
  switch_corner_size: number
  jump_zone_size: number
  scroll_lock_locks: boolean
  clipboard_sharing: boolean
  clipboard_files: boolean
}

export type Mode = 'client' | 'server'
export type Theme = 'system' | 'light' | 'dark'
export type Language = 'id' | 'en'

export interface Settings {
  mode: Mode
  client: { server: string; name: string; log_only: boolean }
  server: { config: string }
  theme: Theme
  language: Language
  /** Received copies of files older than this many days are removed at Start; 0 keeps them. */
  clipboard_keep_days: number
}

export type Status =
  | { kind: 'stopped' }
  | { kind: 'connecting' }
  | { kind: 'connected' }
  | { kind: 'awaiting_approval'; detail: string }
  | { kind: 'retrying'; detail: string }
  | { kind: 'fatal'; detail: string }
  | { kind: 'server_running' }
  | { kind: 'error'; detail: string }

/** The daemon the app is attached to (the process that owns the session). */
export interface DaemonInfo {
  protocol: number
  app_version: string
  pid: number
  /** The kind of session running now, if any. */
  mode: Mode | null
  /** Who started it: `cli` or `app`. */
  started_by: string
  /** False when it speaks another protocol: it can only be read and ended. */
  compatible: boolean
}

export interface TrustPrompt {
  server: string
  fingerprint: string
}

export interface LogLine {
  time: string
  level: 'ERROR' | 'WARN' | 'INFO' | 'DEBUG' | 'TRACE'
  text: string
}

export type TransferState =
  | { kind: 'running' }
  | { kind: 'done' }
  | { kind: 'cancelled' }
  | { kind: 'failed'; detail: string }

/** One report of a files pull in progress, or just finished (crates/geserdesk-app/src/transfer.rs). */
export interface TransferProgress {
  seq: number
  /** The other machine's screen name, or "server" when pulling from it. */
  peer: string
  file: string
  file_index: number
  file_count: number
  bytes_done: number
  bytes_total: number
  state: TransferState
}

export interface Screen {
  name: string
  local: boolean
  connected: boolean
  placeholder: boolean
  origin: Point
  /** How much of the desk it covers: its real extent, or what it was stretched to. */
  size: Size
  monitors: Rect[]
  trusted_fingerprint: string | null
  /** Turned off: nothing connects as it until it is turned on again. */
  disabled: boolean
  /** What it gets when it asks to show the server's screen. */
  share: Share
  /** It asks now, and the person at the server must choose. */
  asking: boolean
  /** What it shows now. The cursor does not go to it meanwhile. */
  watching: Choice | null
}

/** A copy of a monitor of the server's, or a new one of its own (wireless monitor). */
export type VideoMode = 'mirror' | 'extend'

/** What a client gets that asks for the server's screen; `ask` is the person's to choose each time. */
export type Share = 'ask' | 'never' | VideoMode

/** How good the pictures are, and what they cost: 30, 30 and 60 a second at most. */
export type Quality = 'saver' | 'balanced' | 'max'

/** What a client shows; for a copy, of which monitor (`null` is the primary one). */
export interface Choice {
  mode: VideoMode
  monitor: number | null
}

/** Whether a client can be an extra monitor of the server. */
export type ExtraSupport = 'unsupported' | 'no_driver' | 'ready'

/** The driver behind an extra monitor, on this computer (crates/geserdesk-video/src/driver.rs). */
export interface DisplayDriver {
  /** This app carries one for this system. */
  available: boolean
  installed: boolean
  /** This app installed it, so it may remove it. */
  ours: boolean
}

/** What the wireless monitor window is told, besides the pictures (src-tauri/src/commands/screen.rs). */
export type ScreenWord =
  /** The person at the server is choosing. */
  | { kind: 'asking' }
  | { kind: 'start'; size: Size; mode: VideoMode }
  | { kind: 'ended'; why: string | null; retry: boolean }

/** A client the server trusts: the screen name it may use and its certificate. */
export interface TrustedClient {
  name: string
  fingerprint: string
  /** Its screen is turned off. */
  disabled: boolean
  /** What it gets when it asks to show the server's screen. */
  share: Share
}

export interface Pending {
  name: string
  fingerprint: string
  addr: string
  replaces: string | null
  age_s: number
  /** The config does not list this name: approving adds it as a new screen. */
  new_screen?: boolean
}

export interface DeskSnapshot {
  local: string
  screens: Screen[]
  config_path: string | null
  tls: boolean
  server_fingerprint: string | null
  pending: Pending[]
  /** Whether this system can show its screen on a client at all. */
  shows_screen: boolean
  extra_monitor: ExtraSupport
  /** The extra monitor there is now (also among the local screen's monitors), and whose. */
  extra: { client: string; place: Rect } | null
  /** How good the pictures of a wireless monitor are. */
  quality: Quality
}

/** Where a machine sits on the desk and, when stretched, how big it is there. */
export interface Placement extends Point {
  /** Desk size; both absent means the machine's real size. */
  w?: number
  h?: number
}

/** Placements being edited, by screen name. */
export type Draft = Record<string, Placement>

export type Tab = 'control' | 'layout'

/** This machine's `keys.toml`: key combinations that mean an action, and how an action is done. */
export interface KeyEntries {
  rules: { trigger: string; action: string }[]
  ways: { action: string; way: string }[]
  /** Lines the machine would skip as the file is now (read only). */
  problems?: string[]
}

/** A special-key action as the code knows it. */
export interface KeyAction {
  name: string
  /** Whether this machine does it with nothing set up. */
  built_in: boolean
}

/** A copy of files this machine received: one pulled folder. */
export interface ReceivedCopy {
  path: string
  /** Empty when the folder has no note. */
  peer: string
  /** Seconds since 1970. */
  time: number
  names: string[]
  files: number
  bytes: number
}

/** A copy of files this machine offered this session. */
export interface SharedCopy {
  id: number
  time: number
  names: string[]
  files: number
  bytes: number
}
