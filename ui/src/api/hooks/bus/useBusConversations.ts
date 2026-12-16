import { useQuery, useMutation, useQueryClient } from '@tanstack/react-query'
import { apiGet, apiPost } from '../../client'

// --------------- Conversations ---------------

export interface BusConversation {
  conversation_id: string
  namespace: string
  tenant: string
  participants: string[]
  state: string
  topic_subject?: string | null
  events_topic?: string | null
  description?: string | null
  labels?: Record<string, string>
  created_at: string
  updated_at: string
}

export interface ListBusConversationsResponse {
  conversations: BusConversation[]
  count: number
}

export interface BusReplayMessage {
  partition: number
  offset: number
  /** Server emits `timestamp` on the replay endpoint, not `produced_at`. */
  timestamp: string
  sender?: string | null
  payload: unknown
  headers: Record<string, string>
}

export interface BusReplayResponse {
  conversation_id: string
  events_topic: string
  messages: BusReplayMessage[]
  next_cursor?: string | null
  exit_reason: string
}

export function useBusConversations(
  filter: { state?: string; participant?: string } = {},
) {
  return useQuery({
    queryKey: ['bus', 'conversations', filter],
    queryFn: async () => {
      const res = await apiGet<ListBusConversationsResponse>('/v1/bus/conversations', filter)
      return res.conversations
    },
    refetchInterval: 10_000,
  })
}

export function useBusConversation(
  id: string | undefined,
) {
  return useQuery({
    queryKey: ['bus', 'conversations', id],
    queryFn: () =>
      apiGet<BusConversation>(
        `/v1/bus/conversations/${encodeURIComponent(id ?? '')}`,
      ),
    enabled: !!id,
    refetchInterval: 10_000,
  })
}

export function useBusConversationMessages(
  id: string | undefined,
  params: { limit?: number; as_agent?: string } = {},
) {
  return useQuery({
    queryKey: ['bus', 'conversations', id, 'messages', params],
    queryFn: () =>
      apiGet<BusReplayResponse>(
        `/v1/bus/conversations/${encodeURIComponent(id ?? '')}/messages`,
        params,
      ),
    enabled: !!id,
    // Threads update as agents post; poll faster than the list view.
    refetchInterval: 5_000,
  })
}

// --------------- Approvals (Phase 6c) ---------------

export type BusApprovalStatus =
  | 'pending'
  | 'approving' // Phase 10: operator approved, produce in flight
  | 'approved'
  | 'rejected'
  | 'expired'

export interface BusApprovalView {
  approval_id: string
  namespace: string
  tenant: string
  conversation_id: string
  correlation_token: string
  envelope_kind: string
  status: BusApprovalStatus
  reason?: string | null
  created_at: string
  expires_at: string
  decided_by?: string | null
  decided_at?: string | null
  decision_note?: string | null
  produced_partition?: number | null
  produced_offset?: number | null
  produced_at?: string | null
  delivery_error?: string | null
  envelope: unknown
}

export interface ListBusApprovalsResponse {
  approvals: BusApprovalView[]
  count: number
}

export function useBusApprovals(
  filter: { status?: BusApprovalStatus; conversation_id?: string } = {},
) {
  return useQuery({
    queryKey: ['bus', 'approvals', filter],
    queryFn: () =>
      apiGet<ListBusApprovalsResponse>(
        '/v1/bus/approvals',
        filter,
      ),
    enabled: true,
    // Approvals are operator-actioned — short refresh interval so a
    // pending request shows up within seconds of a parking POST.
    refetchInterval: 5_000,
  })
}

export function useBusApproval(
  id: string | undefined,
) {
  return useQuery({
    queryKey: ['bus', 'approvals', id],
    queryFn: () =>
      apiGet<BusApprovalView>(
        `/v1/bus/approvals/${encodeURIComponent(id ?? '')}`,
      ),
    enabled: !!id,
    refetchInterval: 5_000,
  })
}

export interface BusApprovalDecision {
  decided_by: string
  decision_note?: string
}

export interface BusApprovalDecisionResponse {
  approval: BusApprovalView
  receipt: { call_id: string; partition: number; offset: number } | null
}

export function useApproveBusApproval() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: ({
      id,
      decision,
    }: {
      id: string
      decision: BusApprovalDecision
    }) =>
      apiPost<BusApprovalDecisionResponse>(
        `/v1/bus/approvals/${encodeURIComponent(id)}/approve`,
        decision,
      ),
    onSettled: () => void qc.invalidateQueries({ queryKey: ['bus', 'approvals'] }),
  })
}

export function useRejectBusApproval() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: ({
      id,
      decision,
    }: {
      id: string
      decision: BusApprovalDecision
    }) =>
      apiPost(
        `/v1/bus/approvals/${encodeURIComponent(id)}/reject`,
        decision,
      ),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ['bus', 'approvals'] }),
  })
}
