import { useQuery, useMutation, useQueryClient } from '@tanstack/react-query'
import { apiGet, apiPost } from '../client'
import { useIdentity } from './useIdentity'
import type { DlqStats, DlqPage, DlqRecord, DlqClaim, PermitReference } from '../../types'

export function useDlqStats() {
  const { data: identity } = useIdentity()
  return useQuery({ queryKey: ['dlq', identity, 'stats'], queryFn: () => apiGet<DlqStats>('/v1/dlq/stats'), enabled: !!identity, refetchInterval: 15000 })
}
export function useDlqEntries(cursor: string | undefined, includeResolved: boolean, enabled: boolean) {
  const { data: identity } = useIdentity()
  return useQuery({ queryKey: ['dlq', identity, 'entries', cursor, includeResolved],
    queryFn: () => apiGet<DlqPage>('/v1/dlq/entries', { cursor, limit: 50, include_resolved: String(includeResolved) }), enabled: enabled && !!identity })
}
export function useDlqEntry(id: string) {
  const { data: identity } = useIdentity()
  return useQuery({ queryKey: ['dlq', identity, 'entry', id], queryFn: () => apiGet<DlqRecord>(`/v1/dlq/entries/${encodeURIComponent(id)}`), enabled: !!identity, refetchInterval: 5000 })
}
type RecoveryCommand = { operation: 'claim' | 'replay' | 'acknowledge' | 'discard' | 'resolve'; body: unknown; permits?: PermitReference[] }
export function useDlqRecovery(id: string) {
  const qc = useQueryClient()
  return useMutation({ retry: false,
    mutationFn: ({ operation, body, permits }: RecoveryCommand) => apiPost<DlqRecord | DlqClaim>(`/v1/dlq/entries/${encodeURIComponent(id)}/${operation}`, body,
      permits === undefined ? undefined : { 'x-acteon-execution-permits': JSON.stringify(permits) }),
    // A lost response may still have committed. Always inspect before further work.
    onSettled: () => void qc.invalidateQueries({ queryKey: ['dlq'] }),
  })
}
