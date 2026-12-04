import { useQuery, useMutation, useQueryClient } from '@tanstack/react-query'
import { apiGet, apiPost, apiPut, apiDelete } from '../client'
import { useIdentity } from './useIdentity'
import type { CreateSilenceRequest, Silence, UpdateSilenceRequest } from '../../types'

export interface ListSilencesParams {
  includeExpired?: boolean
  limit?: number
  offset?: number
  cursor?: string
}

export interface SilencePage {
  silences: Silence[]
  count: number
  next_cursor?: string | null
  examined?: number
  index_migration?: boolean
}

export function useSilences(params: ListSilencesParams = {}, pageIndex = 0) {
  const { data: identity } = useIdentity()
  return useQuery({
    queryKey: ['silences', identity, params, pageIndex],
    queryFn: () =>
      apiGet<SilencePage>('/v1/silences', {
        include_expired: params.includeExpired ? 'true' : undefined,
        limit: params.limit ?? 100,
        offset: params.offset,
        cursor: params.cursor,
      }),
    enabled: !!identity,
    staleTime: 0,
  })
}

export function useSilenceDetail(id: string | undefined) {
  const { data: identity } = useIdentity()
  return useQuery({
    queryKey: ['silence', identity, id],
    queryFn: () => apiGet<Silence>(`/v1/silences/${encodeURIComponent(id!)}`),
    enabled: !!id && !!identity,
  })
}

export function useCreateSilence() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: (body: CreateSilenceRequest) => apiPost<Silence>('/v1/silences', body),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ['silences'] }),
  })
}

export function useUpdateSilence() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: ({ id, body }: { id: string; body: UpdateSilenceRequest }) =>
      apiPut<Silence>(`/v1/silences/${encodeURIComponent(id)}`, body),
    onSuccess: (_, vars) => {
      void qc.invalidateQueries({ queryKey: ['silences'] })
      void qc.invalidateQueries({ queryKey: ['silence', vars.id] })
    },
  })
}

export function useExpireSilence() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: (id: string) => apiDelete(`/v1/silences/${encodeURIComponent(id)}`),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ['silences'] }),
  })
}
