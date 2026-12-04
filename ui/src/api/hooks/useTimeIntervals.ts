import { useQuery, useMutation, useQueryClient } from '@tanstack/react-query'
import { apiGet, apiPost, apiPut, apiDelete } from '../client'
import { useIdentity } from './useIdentity'
import type {
  CreateTimeIntervalRequest,
  TimeInterval,
  UpdateTimeIntervalRequest,
} from '../../types'

export interface ListTimeIntervalsParams {
  limit?: number
  offset?: number
  cursor?: string
}

export interface TimeIntervalPage {
  time_intervals: TimeInterval[]
  count: number
  next_cursor?: string | null
  examined?: number
  index_migration?: boolean
}

export function useTimeIntervals(params: ListTimeIntervalsParams = {}, pageIndex = 0) {
  const { data: identity } = useIdentity()
  return useQuery({
    queryKey: ['time-intervals', identity, params, pageIndex],
    queryFn: () =>
      apiGet<TimeIntervalPage>('/v1/time-intervals', {
        limit: params.limit ?? 100,
        offset: params.offset,
        cursor: params.cursor,
      }),
    enabled: !!identity,
    staleTime: 0,
  })
}

export function useTimeIntervalDetail(
  name: string | undefined,
) {
  const { data: identity } = useIdentity()
  return useQuery({
    queryKey: ['time-interval', identity, name],
    queryFn: () =>
      apiGet<TimeInterval>(
        `/v1/time-intervals/${encodeURIComponent(name!)}`,
      ),
    enabled: !!name && !!identity,
  })
}

export function useCreateTimeInterval() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: (body: CreateTimeIntervalRequest) =>
      apiPost<TimeInterval>('/v1/time-intervals', body),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ['time-intervals'] }),
  })
}

export function useUpdateTimeInterval() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: ({
      name,
      body,
    }: {
      name: string
      body: UpdateTimeIntervalRequest
    }) =>
      apiPut<TimeInterval>(
        `/v1/time-intervals/${encodeURIComponent(name)}`,
        body,
      ),
    onSuccess: (_, vars) => {
      void qc.invalidateQueries({ queryKey: ['time-intervals'] })
      void qc.invalidateQueries({
        queryKey: ['time-interval', vars.name],
      })
    },
  })
}

export function useDeleteTimeInterval() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: ({
      name,
    }: {
      name: string
    }) =>
      apiDelete(
        `/v1/time-intervals/${encodeURIComponent(name)}`,
      ),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ['time-intervals'] }),
  })
}
