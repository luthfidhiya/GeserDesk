import { getCurrentWindow } from '@tauri-apps/api/window'
import { Maximize, Minimize, Square } from 'lucide-react'
import { useCallback, useEffect, useRef, useState } from 'react'
import { Button } from '@/components/ui/button'
import { useScreen } from '@/hooks/useScreen'
import { useSession } from '@/hooks/useSession'
import { useSettings } from '@/hooks/useSettings'
import { useTheme } from '@/hooks/useTheme'
import { localizeError } from '@/lib/errors'
import { useLang, useT } from '@/lib/i18n'

/** The bar over the picture goes away when the mouse has been still this long. */
const BAR_MS = 2500

/**
 * This computer as a monitor of the server. Opening the window asks for it, closing it ends it; whether it
 * is one more monitor or a copy is chosen at the server.
 */
export default function ScreenWindow() {
  const { settings } = useSettings()
  const session = useSession()
  useTheme(settings?.theme)
  const t = useT()
  const lang = useLang()
  const canvas = useRef<HTMLCanvasElement>(null)
  const { state, stats, start } = useScreen(canvas)
  const [full, setFull] = useState(false)
  const [bar, setBar] = useState(true)
  const isServer = session.status.kind === 'server_running'
  const showing = state.kind === 'showing'

  const fill = useCallback((on: boolean) => {
    setFull(on)
    // The title bar is outside this page (`Frame.tsx`); index.css hides it.
    document.documentElement.toggleAttribute('data-fullscreen', on)
    void getCurrentWindow().setFullscreen(on)
  }, [])

  useEffect(() => start(), [start])
  const close = () => void getCurrentWindow().close()

  // It is a monitor now: fill the screen, and give it back at the end. A break in between is no end.
  const filled = showing || (state.kind === 'waiting' && state.why !== null)
  useEffect(() => {
    if (!filled) return
    fill(true)
    return () => fill(false)
  }, [filled, fill])

  useEffect(() => {
    if (!filled) return
    const key = (e: KeyboardEvent) => {
      if (e.key !== 'F11' && !(e.key === 'Escape' && full)) return
      e.preventDefault()
      fill(!full)
    }
    window.addEventListener('keydown', key)
    return () => window.removeEventListener('keydown', key)
  }, [filled, full, fill])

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

  const say = (why: string) => localizeError(why, lang)

  return (
    <div className="relative h-full">
      {/* Always there: the picture is drawn on it from the moment it comes. */}
      <div className="absolute inset-0 bg-black" style={{ cursor: showing && !bar ? 'none' : undefined }}>
        <canvas ref={canvas} className={showing ? 'h-full w-full object-contain' : 'hidden'} />
        {!showing && (
          <div className="flex h-full flex-col items-center justify-center gap-3 px-6 text-center text-sm text-white">
            {state.kind === 'failed' ? (
              <>
                <p className="text-base font-semibold">{t('Monitor nirkabel berhenti', 'The wireless monitor stopped')}</p>
                <p className="text-white/70">
                  {isServer
                    ? t('Komputer ini server. Mulai dari komputer client.', 'This computer is the server. Start from a client.')
                    : say(state.why)}
                </p>
              </>
            ) : state.kind === 'asking' ? (
              <>
                <p className="text-base font-semibold">{t('Menunggu jawaban di server…', 'Waiting for an answer at the server…')}</p>
                <p className="text-white/70">
                  {t('Di server, pilih Perluas atau Cermin untuk komputer ini.', 'On the server, choose Extend or Mirror for this computer.')}
                </p>
              </>
            ) : (
              <>
                <p>
                  {state.kind === 'waiting' && state.why
                    ? t('Mencoba menyambung lagi…', 'Trying to connect again…')
                    : t('Menghubungi server…', 'Contacting the server…')}
                </p>
                {state.kind === 'waiting' && state.why && <p className="text-white/70">{say(state.why)}</p>}
              </>
            )}
            <div className="flex gap-2">
              {state.kind === 'failed' && !isServer && (
                <Button size="sm" variant="secondary" onClick={start}>
                  {t('Coba lagi', 'Try again')}
                </Button>
              )}
              <Button size="sm" variant="secondary" onClick={close}>
                {state.kind === 'failed' ? t('Tutup', 'Close') : t('Batal', 'Cancel')}
              </Button>
            </div>
          </div>
        )}
        {showing && (
          <div
            className={`absolute left-1/2 top-3 flex -translate-x-1/2 items-center gap-2 rounded-lg bg-black/75 px-3 py-1.5 text-xs text-white transition-opacity ${bar ? '' : 'pointer-events-none opacity-0'}`}
          >
            <span className="tabular-nums">
              {stats.fps} fps · {stats.delayMs} ms
            </span>
            <Button variant="secondary" size="sm" onClick={() => fill(!full)}>
              {full ? <Minimize /> : <Maximize />}
              {full ? t('Keluar layar penuh (Esc)', 'Leave full screen (Esc)') : t('Layar penuh (F11)', 'Full screen (F11)')}
            </Button>
            <Button variant="destructive" size="sm" onClick={close}>
              <Square />
              {t('Hentikan', 'Stop')}
            </Button>
          </div>
        )}
      </div>
    </div>
  )
}
