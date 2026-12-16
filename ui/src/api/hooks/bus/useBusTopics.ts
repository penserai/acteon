import { useQuery, useMutation, useQueryClient } from '@tanstack/react-query'
import { apiGet, apiPost, apiDelete } from '../../client'

// --------------- Topics ---------------

export interface BusTopic {
  name: string
  namespace: string
  tenant: string
  kafka_name: string
  partitions: number
  replication_factor: number
  retention_ms?: number | null
  description?: string | null
  labels?: Record<string, string>
  schema_subject?: string | null
  schema_version?: number | null
  created_at: string
  updated_at: string
}

export interface ListBusTopicsResponse {
  topics: BusTopic[]
  count: number
}

export interface CreateBusTopicReq {
  name: string
  partitions?: number
  replication_factor?: number
  retention_ms?: number
  description?: string
  labels?: Record<string, string>
}

export function useBusTopics() {
  return useQuery({
    queryKey: ['bus', 'topics'],
    queryFn: async () => {
      const res = await apiGet<ListBusTopicsResponse>('/v1/bus/topics')
      return res.topics
    },
    refetchInterval: 10_000,
  })
}

export function useCreateBusTopic() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: (req: CreateBusTopicReq) => apiPost<BusTopic>('/v1/bus/topics', req),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ['bus', 'topics'] }),
  })
}

export function useDeleteBusTopic() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: ({ name }: { name: string }) =>
      apiDelete<void>(
        `/v1/bus/topics/${encodeURIComponent(name)}`,
      ),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ['bus', 'topics'] }),
  })
}

// --------------- Subscriptions ---------------

export interface BusSubscription {
  id: string
  topic: string
  namespace: string
  tenant: string
  starting_offset: string
  ack_mode: string
  dead_letter_topic?: string | null
  ack_timeout_ms: number
  description?: string | null
  labels?: Record<string, string>
  created_at: string
  updated_at: string
}

export interface ListBusSubscriptionsResponse {
  subscriptions: BusSubscription[]
  count: number
}

export interface CreateBusSubscriptionReq {
  id: string
  topic: string
  starting_offset?: string
  ack_mode?: string
  dead_letter_topic?: string
  ack_timeout_ms?: number
  description?: string
  labels?: Record<string, string>
}

export interface BusLagPartition {
  partition: number
  committed: number
  high_water_mark: number
  lag: number
}

export interface BusLag {
  subscription_id: string
  topic: string
  partitions: BusLagPartition[]
  total_lag: number
}

export function useBusSubscriptions(
  filter: { topic?: string } = {},
) {
  return useQuery({
    queryKey: ['bus', 'subscriptions', filter],
    queryFn: async () => {
      const res = await apiGet<ListBusSubscriptionsResponse>('/v1/bus/subscriptions', filter)
      return res.subscriptions
    },
    refetchInterval: 10_000,
  })
}

export function useBusSubscriptionLag(id: string | undefined) {
  return useQuery({
    queryKey: ['bus', 'subscriptions', id, 'lag'],
    queryFn: () => apiGet<BusLag>(`/v1/bus/subscriptions/${encodeURIComponent(id ?? '')}/lag`),
    // Lag is the metric operators care about most; refresh more
    // aggressively so a stuck consumer pops out within seconds.
    refetchInterval: 5_000,
    enabled: !!id,
  })
}

export function useCreateBusSubscription() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: (req: CreateBusSubscriptionReq) =>
      apiPost<BusSubscription>('/v1/bus/subscriptions', req),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ['bus', 'subscriptions'] }),
  })
}

export function useDeleteBusSubscription() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: (id: string) =>
      apiDelete<void>(`/v1/bus/subscriptions/${encodeURIComponent(id)}`),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ['bus', 'subscriptions'] }),
  })
}
