import { createContext, useContext } from 'react'

export const OpenDiagnostic = createContext<((taskId: string) => void) | null>(null)

export function useDiagnose() {
  const open = useContext(OpenDiagnostic)
  if (!open) throw new Error('Missing DiagnosticOverlay')
  return open
}
