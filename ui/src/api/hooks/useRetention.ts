import { useQuery, useMutation, useQueryClient } from '@tanstack/react-query'
import { useIdentity } from './useIdentity'
import { apiGet, apiPost, apiPut, apiDelete, encodePathSegment } from '../client'
import type {
  RetentionPolicy,
  RetentionListResponse,
  CreateRetentionRequest,
  CreateRetentionResponse,
  UpdateRetentionRequest,
} from '../../types'

export function useRetentionPolicies(cursor?: string, pageIndex = 0) {
  const { data: identity } = useIdentity()
  return useQuery({
    // Migration may return the same cursor while its durable checkpoint advances.
    queryKey: ['retention', identity, 'list', cursor, pageIndex],
    queryFn: () => apiGet<RetentionListResponse>('/v1/retention', { cursor, limit: 100 }),
    enabled: !!identity,
    staleTime: 0,
    refetchInterval: 30000,
  })
}

export function useRetentionPolicy(id: string | undefined) {
  const { data: identity } = useIdentity()
  return useQuery({
    queryKey: ['retention', identity, 'detail', id],
    queryFn: () => apiGet<RetentionPolicy>(`/v1/retention/${encodePathSegment(id!)}`),
    enabled: !!id && !!identity,
  })
}

export function useCreateRetention() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: (request: CreateRetentionRequest) =>
      apiPost<CreateRetentionResponse>('/v1/retention', request),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ['retention'] }),
  })
}

export function useUpdateRetention() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: ({ id, body }: { id: string; body: UpdateRetentionRequest }) =>
      apiPut<RetentionPolicy>(`/v1/retention/${encodePathSegment(id)}`, body),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ['retention'] }),
  })
}

export function useDeleteRetention() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: (id: string) => apiDelete(`/v1/retention/${encodePathSegment(id)}`),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ['retention'] }),
  })
}
