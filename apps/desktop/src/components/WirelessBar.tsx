import { useState } from 'react'
import { Panel } from '@/components/Panel'
import { QualityRow } from '@/components/ShareScreen'
import { Button } from '@/components/ui/button'
import { Checkbox } from '@/components/ui/checkbox'
import { useT } from '@/lib/i18n'
import { errorText, ipc } from '@/lib/ipc'
import { openDriver } from '@/lib/panels'
import type { Choice, DeskSnapshot, Quality, Screen, VideoMode } from '@/types'

/** Why `name` cannot be one more monitor now, or `null` when it can. */
function useNoExtend(desk: DeskSnapshot, name: string): string | null {
  const t = useT()
  if (desk.extra_monitor === 'unsupported') return t('Perluas belum tersedia di Linux.', 'Extend is not available on Linux yet.')
  if (desk.extra_monitor !== 'ready') return t('Perluas perlu driver monitor.', 'Extend needs the monitor driver.')
  const other = desk.screens.find((s) => s.name !== name && s.watching?.mode === 'extend')
  if (other) return t(`${other.name} sudah jadi monitor tambahan.`, `${other.name} is the extra monitor already.`)
  return null
}

/** Send a choice to the server; what went wrong, if anything. */
function useChoose(refresh: () => Promise<void>) {
  const [problem, setProblem] = useState<string | null>(null)
  const attempt = async (what: Promise<void>) => {
    try {
      await what
      setProblem(null)
    } catch (e) {
      setProblem(errorText(e))
    }
    await refresh()
  }
  const choose = (name: string, choice: Choice | null, remember: boolean) => attempt(ipc.showScreen(name, choice, remember))
  const setQuality = (quality: Quality) => attempt(ipc.setQuality(quality))
  return { choose, setQuality, problem }
}

/** A client asks to be a wireless monitor: what should it show? */
export function ScreenRequest({ desk, screen, refresh, onClose }: { desk: DeskSnapshot; screen: Screen; refresh: () => Promise<void>; onClose: () => void }) {
  const t = useT()
  const [remember, setRemember] = useState(true)
  const { choose, problem } = useChoose(refresh)
  const noExtend = useNoExtend(desk, screen.name)
  const pick = (mode: VideoMode | null) => void choose(screen.name, mode && { mode, monitor: null }, remember)
  const option = 'space-y-1 rounded-lg border p-3 text-left hover:bg-muted disabled:pointer-events-none disabled:opacity-50'
  return (
    <Panel title={t('Monitor nirkabel', 'Wireless monitor')} onClose={onClose}>
      <p className="text-sm">
        <b>{screen.name}</b> {t('ingin menjadi monitor nirkabel komputer ini.', 'wants to be a wireless monitor of this computer.')}
      </p>
      <div className="grid grid-cols-2 gap-2">
        <button className={option} disabled={noExtend !== null} onClick={() => pick('extend')}>
          <span className="block text-sm font-semibold">{t('Perluas', 'Extend')}</span>
          <span className="block text-xs text-muted-foreground">{t('Jadi monitor tambahan untuk menaruh jendela.', 'One more monitor to put windows on.')}</span>
        </button>
        <button className={option} onClick={() => pick('mirror')}>
          <span className="block text-sm font-semibold">{t('Cermin', 'Mirror')}</span>
          <span className="block text-xs text-muted-foreground">{t('Menampilkan salinan layar ini.', 'Shows a copy of this screen.')}</span>
        </button>
      </div>
      {noExtend && (
        <div className="flex items-center gap-3 text-xs text-muted-foreground">
          <p className="flex-1">{noExtend}</p>
          {desk.extra_monitor === 'no_driver' && (
            <Button variant="outline" size="sm" onClick={openDriver}>
              {t('Driver monitor', 'Monitor driver')}
            </Button>
          )}
        </div>
      )}
      <p className="text-xs text-muted-foreground">
        {t(
          'Semua yang tampil di layar itu akan terlihat di sana. Selama jadi monitor, mouse dan keyboard tidak mengendalikan komputer itu.',
          'Everything on that screen will be seen there. While it is a monitor, the mouse and keyboard do not control that computer.',
        )}
      </p>
      <div className="flex items-center justify-between gap-3">
        <label className="flex items-center gap-2 text-sm">
          <Checkbox checked={remember} onCheckedChange={(on) => setRemember(on === true)} />
          {t('Ingat pilihan ini', 'Remember this choice')}
        </label>
        <Button variant="outline" size="sm" onClick={() => pick(null)}>
          {t('Tolak', 'Refuse')}
        </Button>
      </div>
      {problem && (
        <p className="text-sm" style={{ color: 'var(--bad)' }}>
          {problem}
        </p>
      )}
    </Panel>
  )
}

/** One line for each client that is a wireless monitor, or asks to be: what it shows, to change or stop. */
export function WirelessBar({ desk, refresh, onAnswer }: { desk: DeskSnapshot; refresh: () => Promise<void>; onAnswer: () => void }) {
  const { choose, setQuality, problem } = useChoose(refresh)
  const those = desk.screens.filter((s) => s.watching || s.asking)
  if (those.length === 0) return null
  return (
    <div className="space-y-2 rounded-lg border px-3 py-2 text-sm" style={{ borderColor: 'var(--warn)' }}>
      {those.map((s) => (
        <Line key={s.name} desk={desk} screen={s} choose={(c, remember) => void choose(s.name, c, remember)} onAnswer={onAnswer} />
      ))}
      {those.some((s) => s.watching) && <QualityRow quality={desk.quality} onChange={(q) => void setQuality(q)} />}
      {problem && <p style={{ color: 'var(--bad)' }}>{problem}</p>}
    </div>
  )
}

interface LineProps {
  desk: DeskSnapshot
  screen: Screen
  choose: (choice: Choice | null, remember: boolean) => void
  onAnswer: () => void
}

function Line({ desk, screen, choose, onAnswer }: LineProps) {
  const t = useT()
  const noExtend = useNoExtend(desk, screen.name)
  const now = screen.watching
  if (!now) {
    return (
      <div className="flex items-center gap-2">
        <span className="flex-1">
          <b>{screen.name}</b> {t('ingin menjadi monitor nirkabel.', 'wants to be a wireless monitor.')}
        </span>
        <Button size="sm" onClick={onAnswer}>
          {t('Jawab', 'Answer')}
        </Button>
      </div>
    )
  }
  // Changing it here changes what is remembered, unless the person is asked each time anyway.
  const show = (choice: Choice) => choose(choice, screen.share !== 'ask')
  const local = desk.screens.find((s) => s.local)?.monitors ?? []
  const primary = Math.max(0, local.findIndex((m) => m.x === 0 && m.y === 0))
  return (
    <div className="flex flex-wrap items-center gap-2">
      <span className="flex-1">
        <b>{screen.name}</b>{' '}
        {now.mode === 'extend' ? t('jadi monitor tambahan', 'is an extra monitor') : t('mencerminkan layar ini', 'mirrors this screen')}
      </span>
      {now.mode === 'mirror' &&
        local.length > 1 &&
        local.map((m, i) => (
          <Button
            key={`${m.x},${m.y}`}
            variant={i === (now.monitor ?? primary) ? 'default' : 'outline'}
            size="sm"
            title={`${m.w}×${m.h}`}
            onClick={() => show({ mode: 'mirror', monitor: i })}
          >
            #{i + 1}
          </Button>
        ))}
      <Button
        variant="outline"
        size="sm"
        disabled={now.mode === 'mirror' && noExtend !== null}
        title={now.mode === 'mirror' ? (noExtend ?? undefined) : undefined}
        onClick={() => show({ mode: now.mode === 'extend' ? 'mirror' : 'extend', monitor: null })}
      >
        {now.mode === 'extend' ? t('Ganti ke Cermin', 'Change to Mirror') : t('Ganti ke Perluas', 'Change to Extend')}
      </Button>
      <Button variant="destructive" size="sm" onClick={() => choose(null, false)}>
        {t('Hentikan', 'Stop')}
      </Button>
    </div>
  )
}
