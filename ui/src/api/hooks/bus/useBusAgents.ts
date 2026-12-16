import { useQuery, useMutation, useQueryClient } from '@tanstack/react-query'
import { apiGet, apiPost, apiPut, apiDelete } from '../../client'

// --------------- Agents ---------------

export interface BusAgent {
  agent_id: string
  namespace: string
  tenant: string
  display_name?: string | null
  capabilities: string[]
  inbox_topic: string
  status: string
  has_agent_card?: boolean
  last_heartbeat_at?: string | null
  heartbeat_ttl_ms: number
  description?: string | null
  labels?: Record<string, string>
  created_at: string
  updated_at: string
  // Operator lifecycle state — defaults to "active" when a server
  // pre-dating the field returns the agent without it.
  admin_state?: string
  admin_reason?: string | null
  admin_set_by?: string | null
  admin_set_at?: string | null
  admin_expires_at?: string | null
}

export interface ListBusAgentsResponse {
  agents: BusAgent[]
  count: number
}

export function useBusAgents(
  filter: { status?: string; admin_state?: string } = {},
) {
  return useQuery({
    queryKey: ['bus', 'agents', filter],
    queryFn: async () => {
      const res = await apiGet<ListBusAgentsResponse>('/v1/bus/agents', filter)
      return res.agents
    },
    // Heartbeats matter — refresh fast so the operator can see an
    // agent flip to `unhealthy` within a few seconds of the TTL
    // elapsing.
    refetchInterval: 5_000,
  })
}

export function useDeleteBusAgent() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: ({ agentId }: { agentId: string }) =>
      apiDelete<void>(
        `/v1/bus/agents/${encodeURIComponent(agentId)}`,
      ),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ['bus', 'agents'] }),
  })
}

// Admin-state mutation. The server validates `expires_at` is only
// supplied alongside `suspended`; this hook just shuttles the body
// over the wire and invalidates the agent list on success.
export interface SetBusAgentAdminState {
  admin_state: 'active' | 'suspended' | 'banned'
  reason?: string
  expires_at?: string  // RFC-3339
}

export function useSetBusAgentAdminState() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: ({
      agentId,
      body,
    }: {
      agentId: string
      body: SetBusAgentAdminState
    }) =>
      apiPut<BusAgent>(
        `/v1/bus/agents/${encodeURIComponent(agentId)}/admin-state`,
        body,
      ),
    onSuccess: (_data, vars) => {
      void qc.invalidateQueries({ queryKey: ['bus', 'agents'] })
      void qc.invalidateQueries({
        queryKey: ['bus', 'agent', vars.agentId],
      })
    },
  })
}

// Single-agent fetch used by the detail page.
export function useBusAgent(agentId?: string) {
  return useQuery({
    queryKey: ['bus', 'agent', agentId],
    queryFn: () =>
      apiGet<BusAgent>(
        `/v1/bus/agents/${encodeURIComponent(agentId!)}`,
      ),
    enabled: !!agentId,
    refetchInterval: 5_000,
  })
}

export interface RegisterBusAgentReq {
  agent_id: string
  display_name?: string
  capabilities?: string[]
  inbox_topic?: string
  heartbeat_ttl_ms?: number
  labels?: Record<string, string>
}

export function useRegisterBusAgent() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: (req: RegisterBusAgentReq) => apiPost<BusAgent>('/v1/bus/agents', req),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ['bus', 'agents'] }),
  })
}

// --------------- A2A AgentCard ---------------

// The card body is the full A2A AgentCard JSON; the server validates
// camelCase shape + identity match against the path. We type the
// minimum the UI needs to render and otherwise pass through.
export interface AgentCard {
  agentId: string
  namespace: string
  tenant: string
  name: string
  description?: string | null
  version: string
  capabilities?: Record<string, unknown>
  skills?: Array<{ id: string; name: string; description?: string }>
  interfaces?: Array<Record<string, unknown>>
  // Catch-all for the rest of the A2A spec the UI doesn't render
  // explicitly but should round-trip through edit/save.
  [key: string]: unknown
}

export function useBusAgentCard(agentId?: string) {
  return useQuery({
    queryKey: ['bus', 'agent', agentId, 'card'],
    queryFn: async () => {
      // 404 means "no card yet" — return null instead of throwing so
      // the detail page can render its empty state without an error
      // banner.
      try {
        return await apiGet<AgentCard>(
          `/v1/bus/agents/${encodeURIComponent(agentId!)}/card`,
        )
      } catch (e) {
        if (e instanceof Error && /404/.test(e.message)) return null
        throw e
      }
    },
    enabled: !!agentId,
  })
}

export function useUpsertBusAgentCard() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: ({
      agentId,
      card,
    }: {
      agentId: string
      card: AgentCard
    }) =>
      apiPut<AgentCard>(
        `/v1/bus/agents/${encodeURIComponent(agentId)}/card`,
        cardInput(card),
      ),
    onSuccess: (_d, v) => {
      void qc.invalidateQueries({
        queryKey: ['bus', 'agent', v.agentId, 'card'],
      })
      void qc.invalidateQueries({ queryKey: ['bus', 'agents'] })
    },
  })
}

export function useDeleteBusAgentCard() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: ({
      agentId,
    }: {
      agentId: string
    }) =>
      apiDelete<void>(
        `/v1/bus/agents/${encodeURIComponent(agentId)}/card`,
      ),
    onSuccess: (_d, v) => {
      void qc.invalidateQueries({
        queryKey: ['bus', 'agent', v.agentId, 'card'],
      })
      void qc.invalidateQueries({ queryKey: ['bus', 'agents'] })
    },
  })
}

function cardInput(card: AgentCard) {
  const input: Partial<AgentCard> = { ...card }
  delete input.namespace
  delete input.tenant
  return input
}
