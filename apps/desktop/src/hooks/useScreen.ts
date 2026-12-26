import { useCallback, useEffect, useRef, useState, type RefObject } from 'react'
import { ipc } from '@/lib/ipc'
import { FrameCounter, Player, unpack } from '@/lib/video'
import type { Rect, ScreenWord, VideoMode } from '@/types'

/** How long to wait before asking again after the connection broke. */
const RETRY_MS = 2000

export type ScreenState =
  | { kind: 'idle' }
  /** Asked for; `why` when it is being tried again. */
  | { kind: 'waiting'; why: string | null }
  | { kind: 'showing' }
  | { kind: 'failed'; why: string }

export interface ScreenStats {
  fps: number
  delayMs: number
}

/** The server's screen, drawn on `canvas` from `start` until `stop`. */
export function useScreen(canvas: RefObject<HTMLCanvasElement | null>) {
  const [state, setState] = useState<ScreenState>({ kind: 'idle' })
  const [monitors, setMonitors] = useState<Rect[]>([])
  const [monitor, setMonitor] = useState(0)
  const [stats, setStats] = useState<ScreenStats>({ fps: 0, delayMs: 0 })
  /** Undoes the showing now; what arrives for an earlier one is ignored. */
  const end = useRef<() => void>(() => {})

  const start = useCallback(
    (mode: VideoMode, wanted: number | null) => {
      end.current()
      const target = canvas.current
      if (!target) return
      let over = false
      let retry: number | undefined
      let player: Player | null = null
      const counter = new FrameCounter()
      let delayMs = 0
      const ticking = window.setInterval(() => setStats({ fps: counter.count(performance.now()), delayMs }), 500)

      const stop = () => {
        over = true
        window.clearTimeout(retry)
        window.clearInterval(ticking)
        player?.close()
      }
      const fail = (why: string) => {
        stop()
        void ipc.screenStop()
        setState({ kind: 'failed', why })
      }

      const connect = () => {
        let id: Promise<number>
        const mine = new Player(target, {
          shown: (seq) => {
            counter.add(performance.now())
            void id.then((n) => ipc.screenShown(n, seq))
          },
          needKey: () => void id.then((n) => ipc.screenKeyframe(n)),
          failed: fail,
        })
        player = mine
        const hear = (message: ArrayBuffer | ScreenWord) => {
          if (over || player !== mine) return
          if (message instanceof ArrayBuffer) {
            const picture = unpack(message)
            delayMs = picture.delayMs
            mine.show(picture)
          } else if (message.kind === 'start') {
            mine.start(message.size)
            setMonitors(message.monitors)
            setMonitor(message.monitor)
            setState({ kind: 'showing' })
          } else {
            mine.close()
            player = null
            if (!message.retry) return fail(message.why ?? '')
            setState({ kind: 'waiting', why: message.why })
            retry = window.setTimeout(connect, RETRY_MS)
          }
        }
        id = ipc.screenStart(mode, wanted, hear)
        id.catch((e) => !over && fail(String(e)))
      }

      end.current = stop
      setStats({ fps: 0, delayMs: 0 })
      setState({ kind: 'waiting', why: null })
      connect()
    },
    [canvas],
  )

  const stop = useCallback(() => {
    end.current()
    void ipc.screenStop()
    setState({ kind: 'idle' })
  }, [])

  useEffect(() => () => end.current(), [])

  return { state, monitors, monitor, stats, start, stop }
}
