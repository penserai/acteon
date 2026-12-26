import { useQuery, useMutation, useQueryClient } from '@tanstack/react-query'
import { useIdentity } from './useIdentity'
import { apiGet, apiPost, apiPut, apiDelete, encodePathSegment } from '../client'
import type {
  QuotaPolicy,
  QuotaUsage,
  QuotaListResponse,
  CreateQuotaRequest,
  CreateQuotaResponse,
  UpdateQuotaRequest,
} from '../../types'

export function useQuotas(params: {
  provider?: string
  principal?: string
  cursor?: string
}, pageIndex = 0) {
  const { data: identity } = useIdentity()
  return useQuery({
    queryKey: ['quotas', identity, 'list', params, pageIndex],
    queryFn: () => apiGet<QuotaListResponse>('/v1/quotas', { ...params, limit: 100 }),
    enabled: !!identity,
    staleTime: 0,
    refetchInterval: 30000,
  })
}

export function useQuota(id: string | undefined) {
  const { data: identity } = useIdentity()
  return useQuery({
    queryKey: ['quotas', identity, 'detail', id],
    queryFn: () => apiGet<QuotaPolicy>(`/v1/quotas/${encodePathSegment(id!)}`),
    enabled: !!id && !!identity,
  })
}

export function useQuotaUsage(id: string | undefined) {
  const { data: identity } = useIdentity()
  return useQuery({
    queryKey: ['quotas', identity, 'usage', id],
    queryFn: () => apiGet<QuotaUsage>(`/v1/quotas/${encodePathSegment(id!)}/usage`),
    enabled: !!id && !!identity,
    refetchInterval: 15000,
  })
}

export function useCreateQuota() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: (request: CreateQuotaRequest) =>
      apiPost<CreateQuotaResponse>('/v1/quotas', request),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ['quotas'] }),
  })
}

export function useUpdateQuota() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: ({ id, body }: { id: string; body: UpdateQuotaRequest }) =>
      apiPut<QuotaPolicy>(`/v1/quotas/${encodePathSegment(id)}`, body),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ['quotas'] }),
  })
}

export function useDeleteQuota() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: (id: string) => apiDelete(`/v1/quotas/${encodePathSegment(id)}`),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ['quotas'] }),
  })
}
