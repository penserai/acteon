import { useQuery, useMutation, useQueryClient } from '@tanstack/react-query'
import { apiGet, apiPost, apiPut, apiDelete, encodePathSegment } from '../client'
import { useIdentity } from './useIdentity'
import type {
  RecurringAction,
  RecurringActionListResponse,
  CreateRecurringActionRequest,
  CreateRecurringActionResponse,
  UpdateRecurringActionRequest,
  PauseResumeResponse,
} from '../../types'

export function useRecurringActions(
  params: { status?: string; limit?: number; offset?: number; cursor?: string } = {},
  pageIndex = 0,
) {
  const { data: identity } = useIdentity()
  return useQuery({
    queryKey: ['recurring', identity, params, pageIndex],
    queryFn: () =>
      apiGet<RecurringActionListResponse>('/v1/recurring', {
        limit: params.limit ?? 100,
        status: params.status,
        offset: params.offset,
        cursor: params.cursor,
      }),
    enabled: !!identity,
    staleTime: 0,
    refetchInterval: 30000,
  })
}

export function useRecurringAction(id: string | undefined) {
  const { data: identity } = useIdentity()
  return useQuery({
    queryKey: ['recurring', identity, id],
    queryFn: () => apiGet<RecurringAction>(`/v1/recurring/${encodePathSegment(id!)}`),
    enabled: !!id && !!identity,
    refetchInterval: 30000,
  })
}

export function useCreateRecurring() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: (request: CreateRecurringActionRequest) =>
      apiPost<CreateRecurringActionResponse>('/v1/recurring', request),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ['recurring'] }),
  })
}

export function useUpdateRecurring() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: ({ id, body }: {
      id: string; body: UpdateRecurringActionRequest
    }) => apiPut<RecurringAction>(`/v1/recurring/${encodePathSegment(id)}`, body),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ['recurring'] }),
  })
}

export function useDeleteRecurring() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: ({ id }: { id: string }) =>
      apiDelete(`/v1/recurring/${encodePathSegment(id)}`),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ['recurring'] }),
  })
}

export function usePauseRecurring() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: ({ id }: { id: string }) =>
      apiPost<PauseResumeResponse>(`/v1/recurring/${encodePathSegment(id)}/pause`, {}),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ['recurring'] }),
  })
}

export function useResumeRecurring() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: ({ id }: { id: string }) =>
      apiPost<PauseResumeResponse>(`/v1/recurring/${encodePathSegment(id)}/resume`, {}),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ['recurring'] }),
  })
}
