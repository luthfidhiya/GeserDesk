import { getCurrentWindow } from '@tauri-apps/api/window'
import { Copy, Maximize, Minimize, MonitorUp, Square } from 'lucide-react'
import { useCallback, useEffect, useRef, useState } from 'react'
import { Button } from '@/components/ui/button'
import { useScreen } from '@/hooks/useScreen'
import { useSession } from '@/hooks/useSession'
import { useSettings } from '@/hooks/useSettings'
import { useTheme } from '@/hooks/useTheme'
import { localizeError } from '@/lib/errors'
import { useLang, useT } from '@/lib/i18n'
import type { VideoMode } from '@/types'

/** The bar over the picture goes away when the mouse has been still this long. */
const BAR_MS = 2500

/** This computer as a monitor of the server: one more to work on, or a copy of one it has. */
export default function ScreenWindow() {
  const { settings } = useSettings()
  const session = useSession()
  useTheme(settings?.theme)
  const t = useT()
  const lang = useLang()
  const canvas = useRef<HTMLCanvasElement>(null)
  const { state, monitors, monitor, stats, start, stop } = useScreen(canvas)
  const [mode, setMode] = useState<VideoMode>('extend')
  const [full, setFull] = useState(false)
  const [bar, setBar] = useState(true)
  const open = state.kind === 'waiting' || state.kind === 'showing'
  const showing = state.kind === 'showing'

  const fill = useCallback((on: boolean) => {
    setFull(on)
    // The title bar is outside this page (`Frame.tsx`); index.css hides it.
    document.documentElement.toggleAttribute('data-fullscreen', on)
    void getCurrentWindow().setFullscreen(on)
  }, [])

  // It is a monitor now: fill the screen, and give it back at the end.
  useEffect(() => {
    if (!open) return
    fill(true)
    return () => fill(false)
  }, [open, fill])

  useEffect(() => {
    if (!open) return
    const key = (e: KeyboardEvent) => {
      if (e.key !== 'F11' && !(e.key === 'Escape' && full)) return
      e.preventDefault()
      fill(!full)
    }
    window.addEventListener('keydown', key)
    return () => window.removeEventListener('keydown', key)
  }, [open, full, fill])

  // The bar: there at first and while the mouse moves.
  useEffect(() => {
    if (!showing) return
    let timer = window.setTimeout(() => setBar(false), BAR_MS)
    const moved = () => {
      setBar(true)
      window.clearTimeout(timer)
      timer = window.setTimeout(() => setBar(false), BAR_MS)
    }
    window.addEventListener('mousemove', moved)
    return () => {
      window.removeEventListener('mousemove', moved)
      window.clearTimeout(timer)
      setBar(true)
    }
  }, [showing])

  // Nobody touches this computer while it is only a monitor; keep its screen on.
  useEffect(() => {
    if (!showing) return
    let over = false
    let lock: WakeLockSentinel | undefined
    navigator.wakeLock?.request('screen').then(
      (l) => (over ? void l.release() : (lock = l)),
      () => {},
    )
    return () => {
      over = true
      void lock?.release()
    }
  }, [showing])

  const choices: { mode: VideoMode; icon: typeof Copy; title: string; text: string }[] = [
    {
      mode: 'extend',
      icon: MonitorUp,
      title: t('Perluas', 'Extend'),
      text: t(
        'Komputer ini jadi monitor tambahan. Jendela di server bisa digeser ke sini.',
        'This computer becomes one more monitor. Windows on the server can be moved here.',
      ),
    },
    {
      mode: 'mirror',
      icon: Copy,
      title: t('Cermin', 'Mirror'),
      text: t('Menampilkan salinan monitor server yang dipilih.', "Shows a copy of the server's monitor you choose."),
    },
  ]
  const say = (why: string) => localizeError(why, lang)

  return (
    <div className="relative h-full">
      {/* Always there: the picture is drawn on it from the moment it is asked for. */}
      <div className={open ? 'absolute inset-0 bg-black' : 'hidden'} style={{ cursor: showing && !bar ? 'none' : undefined }}>
        <canvas ref={canvas} className={showing ? 'h-full w-full object-contain' : 'hidden'} />
        {state.kind === 'waiting' && (
          <div className="flex h-full flex-col items-center justify-center gap-3 px-6 text-center text-sm text-white">
            <p>
              {state.why
                ? t('Mencoba menyambung lagi…', 'Trying to connect again…')
                : t('Meminta layar server…', "Asking for the server's screen…")}
            </p>
            {state.why && <p className="text-white/60">{say(state.why)}</p>}
            <Button variant="secondary" size="sm" onClick={stop}>
              {t('Batal', 'Cancel')}
            </Button>
          </div>
        )}
        {showing && (
          <div
            className={`absolute left-1/2 top-3 flex -translate-x-1/2 items-center gap-2 rounded-lg bg-black/75 px-3 py-1.5 text-xs text-white transition-opacity ${bar ? '' : 'pointer-events-none opacity-0'}`}
          >
            <span className="tabular-nums">
              {stats.fps} fps · {stats.delayMs} ms
            </span>
            {mode === 'mirror' &&
              monitors.length > 1 &&
              monitors.map((m, i) => (
                <Button
                  key={`${m.x},${m.y}`}
                  variant={i === monitor ? 'default' : 'secondary'}
                  size="sm"
                  title={`${m.w}×${m.h}`}
                  onClick={() => i !== monitor && start('mirror', i)}
                >
                  Monitor {i + 1}
                </Button>
              ))}
            <Button variant="secondary" size="sm" onClick={() => fill(!full)}>
              {full ? <Minimize /> : <Maximize />}
              {full ? t('Keluar layar penuh (Esc)', 'Leave full screen (Esc)') : t('Layar penuh (F11)', 'Full screen (F11)')}
            </Button>
            <Button variant="destructive" size="sm" onClick={stop}>
              <Square />
              {t('Hentikan', 'Stop')}
            </Button>
          </div>
        )}
      </div>

      {!open && (
        <div className="flex h-full flex-col gap-4 overflow-y-auto px-5 py-4">
          <p className="text-sm text-muted-foreground">
            {t('Jadikan komputer ini monitor untuk server.', 'Make this computer a monitor for the server.')}
          </p>
          <div className="grid gap-3 sm:grid-cols-2" role="radiogroup">
            {choices.map((c) => (
              <button
                key={c.mode}
                role="radio"
                aria-checked={mode === c.mode}
                className={`space-y-1 rounded-lg border p-4 text-left hover:bg-muted ${mode === c.mode ? 'border-primary ring-1 ring-primary' : ''}`}
                onClick={() => setMode(c.mode)}
              >
                <span className="flex items-center gap-2 font-semibold">
                  <c.icon size={18} /> {c.title}
                </span>
                <span className="block text-sm text-muted-foreground">{c.text}</span>
              </button>
            ))}
          </div>
          <div className="flex items-center gap-3">
            <Button onClick={() => start(mode, null)}>{t('Tampilkan', 'Show')}</Button>
            {session.status.kind !== 'connected' && (
              <p className="text-sm" style={{ color: 'var(--warn)' }}>
                {session.status.kind === 'server_running'
                  ? t(
                      'Komputer ini server. Buka jendela ini di komputer client; izinnya di sini: Alat, Daftar client.',
                      'This computer is the server. Open this window on a client; it is allowed here: Tools, Clients.',
                    )
                  : t(
                      'Komputer ini belum tersambung ke server sebagai client.',
                      'This computer is not connected to the server as a client yet.',
                    )}
              </p>
            )}
          </div>
          {state.kind === 'failed' && state.why && (
            <p className="text-sm" style={{ color: 'var(--bad)' }}>
              {say(state.why)}
            </p>
          )}
          {mode === 'extend' && (
            <p className="text-xs text-muted-foreground">
              {t(
                'Selama jadi monitor tambahan, mouse server bergerak ke sini sebagai bagian dari desktopnya, dan keyboard server mengetik di jendela server.',
                "While this is an extra monitor, the server's mouse comes here as part of its own desktop, and its keyboard types into the server's windows.",
              )}
            </p>
          )}
        </div>
      )}
    </div>
  )
}
