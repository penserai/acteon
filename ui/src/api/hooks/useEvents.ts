import { useIdentity } from './useIdentity'
import { useQuery, useMutation, useQueryClient } from '@tanstack/react-query'
import { apiGet, apiPut } from '../client'
import type { EventState } from '../../types'

export interface EventPage {
  events: EventState[]
  count: number
  next_cursor?: string | null
  examined?: number
  index_migration?: boolean
}

export function useEvents(params: { status?: string; limit?: number; cursor?: string } = {}, pageIndex = 0) {
  const { data: identity } = useIdentity()
  return useQuery({
    queryKey: ['events', identity, params, pageIndex],
    queryFn: () => apiGet<EventPage>('/v1/events', { limit: 100, ...params }),
    enabled: !!identity,
    staleTime: 0,
  })
}

export function useEventDetail(fingerprint: string | undefined) {
  const { data: identity } = useIdentity()
  return useQuery({
    queryKey: ['event', identity, fingerprint],
    queryFn: () => apiGet<EventState>(`/v1/events/${encodeURIComponent(fingerprint!)}`),
    enabled: !!fingerprint && !!identity,
  })
}

export function useTransitionEvent() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: ({ fingerprint, to }: { fingerprint: string; to: string }) =>
      apiPut(`/v1/events/${encodeURIComponent(fingerprint)}/transition`, { to }),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: ['events'] })
      void qc.invalidateQueries({ queryKey: ['event'] })
    },
  })
}
