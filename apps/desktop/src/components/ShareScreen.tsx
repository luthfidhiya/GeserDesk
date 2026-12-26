import { Switch } from '@/components/ui/switch'
import { useT } from '@/lib/i18n'
import type { VideoMode } from '@/types'

/** Whether a client may show this server's screen, and whether it does right now. */
export function ShareScreenRow({
  name,
  allowed,
  watching,
  onChange,
}: {
  name: string
  allowed: boolean
  watching: VideoMode | null
  onChange: (share: boolean) => void
}) {
  const t = useT()
  return (
    <div className="flex items-center gap-2 text-xs text-muted-foreground">
      <Switch
        size="sm"
        checked={allowed}
        onCheckedChange={onChange}
        aria-label={t(`Izinkan ${name} menampilkan layar ini`, `Let ${name} show this screen`)}
      />
      <span>{t('Boleh menampilkan layar komputer ini', "May show this computer's screen")}</span>
      {watching && (
        <span className="ml-auto font-medium" style={{ color: 'var(--warn)' }}>
          {watching === 'extend' ? t('Jadi monitor tambahan', 'Is an extra monitor') : t('Sedang melihat layar', 'Is seeing the screen')}
        </span>
      )}
    </div>
  )
}
