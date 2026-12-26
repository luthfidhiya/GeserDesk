import { useCallback, useEffect, useState } from 'react'
import { Panel } from '@/components/Panel'
import { Button } from '@/components/ui/button'
import { useT } from '@/lib/i18n'
import { errorText, ipc } from '@/lib/ipc'
import { openDriver } from '@/lib/panels'
import type { DisplayDriver } from '@/types'

function useDriver() {
  const [driver, setDriver] = useState<DisplayDriver | null>(null)
  const look = useCallback(() => ipc.displayDriver().then(setDriver, () => {}), [])
  useEffect(() => void look(), [look])
  return { driver, look }
}

/** The driver that gives this computer an extra monitor: install it, or remove it again. */
export function DriverPanel({ busy, onChanged, onClose }: { busy: boolean; onChanged: () => void; onClose: () => void }) {
  const t = useT()
  const { driver, look } = useDriver()
  const [working, setWorking] = useState(false)
  const [problem, setProblem] = useState<string | null>(null)

  const change = async (installed: boolean) => {
    setWorking(true)
    setProblem(null)
    try {
      await ipc.setDisplayDriver(installed)
    } catch (e) {
      setProblem(errorText(e))
    }
    await look()
    setWorking(false)
    onChanged()
  }

  return (
    <Panel title={t('Driver monitor', 'Monitor driver')} onClose={onClose}>
      <p className="text-sm text-muted-foreground">
        {t(
          'Dipasang di komputer server, supaya client bisa jadi monitor tambahannya (mode Perluas di Monitor nirkabel). Mode Cermin dan komputer client tidak memerlukannya.',
          'For the server, so that a client can be one more monitor of it (the Extend mode of the wireless monitor). The Mirror mode and the clients do not need it.',
        )}
      </p>
      {driver && !driver.available && (
        <p className="text-sm">{t('Tidak tersedia untuk sistem di komputer ini.', "Not available for this computer's system.")}</p>
      )}
      {driver?.available && (
        <div className="flex items-center gap-3">
          <p className="flex-1 text-sm font-semibold" style={driver.installed ? { color: 'var(--ok)' } : undefined}>
            {driver.installed ? t('Terpasang', 'Installed') : t('Belum terpasang', 'Not installed')}
          </p>
          {!driver.installed && (
            <Button size="sm" disabled={working} onClick={() => void change(true)}>
              {working ? t('Memasang…', 'Installing…') : t('Pasang driver', 'Install driver')}
            </Button>
          )}
          {driver.installed && driver.ours && (
            <Button variant="outline" size="sm" disabled={working || busy} onClick={() => void change(false)}>
              {working ? t('Mencopot…', 'Removing…') : t('Copot', 'Remove')}
            </Button>
          )}
        </div>
      )}
      {problem && (
        <p className="text-sm" style={{ color: 'var(--bad)' }}>
          {problem}
        </p>
      )}
      {driver?.available && (
        <p className="text-xs text-muted-foreground">
          {!driver.installed
            ? t(
                'Windows meminta izin admin, lalu mungkin bertanya tentang penerbitnya: SignPath Foundation. Drivernya Virtual Display Driver (open source, MIT).',
                'Windows asks for an administrator, then perhaps about the publisher: SignPath Foundation. The driver is Virtual Display Driver (open source, MIT).',
              )
            : !driver.ours
              ? t('Dipasang oleh program lain, jadi dicopot dari sana.', 'Installed by another program, so remove it there.')
              : busy
                ? t('Sedang dipakai client. Hentikan dulu sebelum mencopot.', 'A client is using it. Stop that before removing it.')
                : t(
                    'Copot dulu sebelum memperbarui driver kartu grafis, lalu pasang lagi sesudahnya.',
                    'Remove it before updating the graphics driver, and install it again afterwards.',
                  )}
        </p>
      )}
    </Panel>
  )
}

/** One line for where clients are allowed to show the screen: the driver is missing, and where it is. */
export function DriverHint() {
  const t = useT()
  const { driver } = useDriver()
  if (!driver?.available || driver.installed) return null
  return (
    <div className="flex items-center gap-3 text-xs text-muted-foreground">
      <p className="flex-1">{t('Mode Perluas perlu driver monitor di komputer ini.', 'The Extend mode needs a monitor driver on this computer.')}</p>
      <Button variant="outline" size="sm" onClick={openDriver}>
        {t('Driver monitor', 'Monitor driver')}
      </Button>
    </div>
  )
}
