// Panels over the main window are opened from places that do not own them (the menu in
// the title bar, a button in a tab), so they ask by an event on the window.

/** How to ask for a panel, and how to be told (which returns how to stop). */
function panel(event: string) {
  return {
    ask: () => void window.dispatchEvent(new Event(event)),
    told: (open: () => void) => {
      window.addEventListener(event, open)
      return () => window.removeEventListener(event, open)
    },
  }
}

/** The clients panel. */
export const { ask: openClients, told: onOpenClients } = panel('geserdesk:open-clients')

/** The panel of the driver for an extra monitor. */
export const { ask: openDriver, told: onOpenDriver } = panel('geserdesk:open-driver')
